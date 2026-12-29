//! Everything that makes hostile archives harmless: path validation, the
//! extraction sandbox (symlink-aware directory creation) and resource budgets.

use crate::error::{Error, IoContext, Result};
use std::path::{Component, Path, PathBuf};

/// Resource limits for untrusted input. Defaults are generous for real-world
/// archives and still stop classic zip bombs (42.zip, quines, huge-ratio streams).
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_total_bytes: u64,
    pub max_entry_bytes: u64,
    pub max_entries: u64,
    /// Abort when `written > ratio * archive_size` once `ratio_min_bytes` were written.
    pub max_ratio: u64,
    pub ratio_min_bytes: u64,
    pub max_path_depth: usize,
    pub max_path_len: usize,
}

impl Default for Limits {
    fn default() -> Self {
        const GIB: u64 = 1 << 30;
        Limits {
            max_total_bytes: 64 * GIB,
            max_entry_bytes: 32 * GIB,
            max_entries: 2_000_000,
            max_ratio: 2_000,
            ratio_min_bytes: 256 << 20,
            max_path_depth: 64,
            max_path_len: 4096,
        }
    }
}

fn unsafe_path(entry: &str, reason: &'static str) -> Error {
    Error::UnsafePath { entry: entry.to_string(), reason }
}

/// Turn an untrusted archive path into a *relative path of plain components*.
///
/// Rejects (does not silently repair): NUL bytes, absolute paths, Windows
/// drive/UNC prefixes, any `..`, over-long / over-deep paths.
/// Normalises: `\` → `/`, empty and `.` components are dropped.
/// An empty result means "the archive root" (callers skip it).
pub fn sanitize_entry_path(raw: &str, limits: &Limits) -> Result<PathBuf> {
    if raw.contains('\0') {
        return Err(unsafe_path(raw, "NUL byte"));
    }
    if raw.len() > limits.max_path_len {
        return Err(unsafe_path(raw, "path too long"));
    }
    let norm = raw.replace('\\', "/");
    if norm.starts_with('/') {
        return Err(unsafe_path(raw, "absolute path"));
    }
    let b = norm.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Err(unsafe_path(raw, "drive prefix"));
    }
    let mut out = PathBuf::new();
    let mut depth = 0usize;
    for comp in norm.split('/') {
        match comp {
            "" | "." => {}
            ".." => return Err(unsafe_path(raw, "parent directory component")),
            c if c.len() > 255 => return Err(unsafe_path(raw, "component too long")),
            c => {
                depth += 1;
                if depth > limits.max_path_depth {
                    return Err(unsafe_path(raw, "path too deep"));
                }
                out.push(c);
            }
        }
    }
    // Belt and braces: after our own normalisation only Normal components may remain.
    if out.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(unsafe_path(raw, "non-normal component"));
    }
    Ok(out)
}

/// Cheap predicate for the UI (shows a warning badge next to hostile entries).
pub fn is_path_safe(raw: &str) -> bool {
    sanitize_entry_path(raw, &Limits::default()).is_ok()
}

/// Is a symlink with this `target`, placed at `link_rel` (relative to the root),
/// guaranteed to stay inside the root? Purely lexical; the sandbox additionally
/// refuses to ever *traverse* a symlink when writing.
pub fn symlink_target_is_safe(link_rel: &Path, target: &str) -> bool {
    if target.is_empty() || target.contains('\0') || target.starts_with('/') {
        return false;
    }
    let t = target.replace('\\', "/");
    let tb = t.as_bytes();
    if tb.len() >= 2 && tb[0].is_ascii_alphabetic() && tb[1] == b':' {
        return false;
    }
    let mut depth = link_rel.components().count().saturating_sub(1) as i64;
    for comp in t.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => depth += 1,
        }
    }
    true
}

/// Running totals enforcing [`Limits`] while data is produced.
pub struct Budget {
    limits: Limits,
    entries: u64,
    total: u64,
    input_size: u64,
}

impl Budget {
    pub fn new(limits: Limits, input_size: u64) -> Self {
        Budget { limits, entries: 0, total: 0, input_size }
    }
    pub fn limits(&self) -> &Limits {
        &self.limits
    }
    pub fn count_entry(&mut self) -> Result<()> {
        self.entries += 1;
        if self.entries > self.limits.max_entries {
            return Err(Error::LimitExceeded(format!(
                "more than {} entries (possible archive bomb)",
                self.limits.max_entries
            )));
        }
        Ok(())
    }
    /// Call for every chunk produced; `entry_total` is the entry's running size.
    pub fn add_bytes(&mut self, n: u64, entry_total: u64) -> Result<()> {
        self.total = self.total.saturating_add(n);
        if entry_total > self.limits.max_entry_bytes {
            return Err(Error::LimitExceeded(format!(
                "a single entry exceeds {} bytes",
                self.limits.max_entry_bytes
            )));
        }
        if self.total > self.limits.max_total_bytes {
            return Err(Error::LimitExceeded(format!(
                "uncompressed size exceeds {} bytes",
                self.limits.max_total_bytes
            )));
        }
        if self.total > self.limits.ratio_min_bytes
            && self.total > self.input_size.max(1).saturating_mul(self.limits.max_ratio)
        {
            return Err(Error::LimitExceeded(format!(
                "compression ratio above {}:1 (zip bomb?)",
                self.limits.max_ratio
            )));
        }
        Ok(())
    }
}

/// The extraction root. All creation goes through here so that no component of
/// a destination path can be (or be replaced by) a symlink we would follow.
///
/// Limitation (documented in the roadmap): checks are `lstat`-based, so a
/// *concurrent local attacker* racing the extractor could still win a TOCTOU.
/// Hardening path: `openat2(RESOLVE_BENEATH)` / `cap-std` on Linux.
pub struct Sandbox {
    root: PathBuf,
}

impl Sandbox {
    /// Creates the root if needed. Returns the sandbox and whether we created it.
    pub fn create(root: &Path) -> Result<(Sandbox, bool)> {
        let existed = root.exists();
        std::fs::create_dir_all(root).ctx(|| format!("create {}", root.display()))?;
        let root = root
            .canonicalize()
            .ctx(|| format!("resolve {}", root.display()))?;
        Ok((Sandbox { root }, !existed))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Ensure every directory of `rel` exists, one component at a time, refusing
    /// symlinks and non-directories. Newly created dirs are appended to `created`.
    pub fn ensure_dir(&self, rel: &Path, created: &mut Vec<PathBuf>) -> Result<PathBuf> {
        let mut cur = self.root.clone();
        for comp in rel.components() {
            let Component::Normal(c) = comp else {
                return Err(unsafe_path(&rel.to_string_lossy(), "non-normal component"));
            };
            cur.push(c);
            match std::fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(unsafe_path(
                        &rel.to_string_lossy(),
                        "path traverses a symlink",
                    ))
                }
                Ok(m) if m.is_dir() => {}
                Ok(_) => {
                    return Err(unsafe_path(
                        &rel.to_string_lossy(),
                        "a file is in the way of a directory",
                    ))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    match std::fs::create_dir(&cur) {
                        Ok(()) => created.push(cur.clone()),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(Error::io(format!("mkdir {}", cur.display()), e)),
                    }
                }
                Err(e) => return Err(Error::io(format!("stat {}", cur.display()), e)),
            }
        }
        Ok(cur)
    }

    /// Directory that will hold `rel` (created as needed); returns the final path.
    pub fn prepare_file(&self, rel: &Path, created: &mut Vec<PathBuf>) -> Result<PathBuf> {
        let name = rel
            .file_name()
            .ok_or_else(|| unsafe_path(&rel.to_string_lossy(), "empty file name"))?;
        let parent = match rel.parent() {
            Some(p) if !p.as_os_str().is_empty() => self.ensure_dir(p, created)?,
            _ => self.root.clone(),
        };
        Ok(parent.join(name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(p: &str) -> Result<PathBuf> {
        sanitize_entry_path(p, &Limits::default())
    }

    #[test]
    fn rejects_hostile_paths() {
        for bad in ["../x", "a/../../b", "/etc/passwd", "C:\\win\\x", "c:/x", "a/\0b", "..\\x", "a/b/.."] {
            assert!(s(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn normalises_benign_paths() {
        assert_eq!(s("a/./b//c").unwrap(), PathBuf::from("a/b/c"));
        assert_eq!(s("dir\\file.txt").unwrap(), PathBuf::from("dir/file.txt"));
        assert_eq!(s("./").unwrap(), PathBuf::new());
        assert!(s(&"a/".repeat(100)).is_err(), "depth limit");
    }

    #[test]
    fn symlink_targets() {
        let l = Path::new("a/b/link");
        assert!(symlink_target_is_safe(l, "../x"));
        assert!(symlink_target_is_safe(l, "../../x"));
        assert!(!symlink_target_is_safe(l, "../../../x"));
        assert!(!symlink_target_is_safe(l, "/etc"));
        assert!(!symlink_target_is_safe(Path::new("link"), ".."));
    }

    #[test]
    fn ratio_limit_trips() {
        let mut b = Budget::new(Limits { ratio_min_bytes: 1000, max_ratio: 10, ..Limits::default() }, 100);
        assert!(b.add_bytes(900, 900).is_ok());
        assert!(b.add_bytes(200, 1100).is_err());
    }
}
