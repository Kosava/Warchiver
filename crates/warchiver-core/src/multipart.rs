//! Detection and validation of split / multi-volume archive sets.

use crate::error::{Error, IoContext, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitScheme {
    /// `a.7z.001`, `a.7z.002` – plain byte split (7-Zip, `split -d`, HJSplit)
    Numeric,
    /// `a.tar.gz.part01`
    PartN,
    /// `a.z01`, `a.z02`, … + final `a.zip` (spanned zip)
    ZipSpanned,
    /// `a.part1.rar`, `a.part2.rar`
    RarPartN,
    /// `a.rar` + `a.r00`, `a.r01`, …
    RarOld,
}

#[derive(Debug, Clone)]
pub struct PartSet {
    pub scheme: SplitScheme,
    /// Existing parts in reading order.
    pub parts: Vec<PathBuf>,
    /// File names of parts that should exist but do not.
    pub missing: Vec<String>,
}

impl PartSet {
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty()
    }
    /// Can the volumes simply be read back-to-back as one byte stream?
    pub fn concatenable(&self) -> bool {
        matches!(self.scheme, SplitScheme::Numeric | SplitScheme::PartN)
    }
}

struct Split {
    scheme: SplitScheme,
    /// logical name without the split suffix (`a.7z`, `movie`)
    base: String,
    /// text before the number (`a.7z.`, `movie.part`)
    prefix: String,
    suffix: &'static str,
    first: u32,
    width: usize,
}

fn trailing_digits(s: &str) -> (&str, &str) {
    let idx = s.rfind(|c: char| !c.is_ascii_digit()).map(|i| i + 1).unwrap_or(0);
    s.split_at(idx)
}

fn parse_split(name: &str) -> Option<Split> {
    let lower = name.to_ascii_lowercase();
    // `name` and `lower` have identical byte offsets for ASCII lowering.
    if let Some(stem) = lower.strip_suffix(".rar") {
        let (head, digits) = trailing_digits(stem);
        if let Some(head) = head.strip_suffix(".part") {
            if !digits.is_empty() {
                return Some(Split {
                    scheme: SplitScheme::RarPartN,
                    base: name[..head.len()].to_string(),
                    prefix: format!("{}.part", &name[..head.len()]),
                    suffix: ".rar",
                    first: 1,
                    width: digits.len(),
                });
            }
        }
        return None;
    }
    let (head, digits) = trailing_digits(&lower);
    if digits.is_empty() || head.is_empty() {
        // `.z01` / `.r00` end in digits too, handled below via head
        return None;
    }
    let n = digits.len();
    if let Some(h) = head.strip_suffix(".part") {
        return Some(Split {
            scheme: SplitScheme::PartN,
            base: name[..h.len()].to_string(),
            prefix: format!("{}.part", &name[..h.len()]),
            suffix: "",
            first: 1,
            width: n,
        });
    }
    if n >= 2 {
        if let Some(h) = head.strip_suffix(".z") {
            return Some(Split {
                scheme: SplitScheme::ZipSpanned,
                base: name[..h.len()].to_string(),
                prefix: format!("{}.z", &name[..h.len()]),
                suffix: "",
                first: 1,
                width: n,
            });
        }
        if let Some(h) = head.strip_suffix(".r") {
            return Some(Split {
                scheme: SplitScheme::RarOld,
                base: name[..h.len()].to_string(),
                prefix: format!("{}.r", &name[..h.len()]),
                suffix: "",
                first: 0,
                width: n,
            });
        }
    }
    if n >= 3 {
        if let Some(h) = head.strip_suffix('.') {
            return Some(Split {
                scheme: SplitScheme::Numeric,
                base: name[..h.len()].to_string(),
                prefix: format!("{}.", &name[..h.len()]),
                suffix: "",
                first: 1,
                width: n,
            });
        }
    }
    None
}

/// Logical archive name with split suffix and archive extension removed:
/// `movie.7z.001` → `movie`, `a.tar.gz` → `a`. Used to name target folders.
pub fn archive_stem(file_name: &str) -> String {
    let mut s = match parse_split(file_name) {
        Some(sp) => sp.base,
        None => file_name.to_string(),
    };
    const EXTS: [&str; 15] = [
        ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst", ".tgz", ".tbz2", ".txz", ".tzst", ".tar",
        ".zip", ".7z", ".rar", ".gz", ".bz2", ".xz",
    ];
    let lower = s.to_ascii_lowercase();
    let mut stripped = false;
    for e in EXTS {
        if lower.ends_with(e) {
            s.truncate(s.len() - e.len());
            stripped = true;
            break;
        }
    }
    if !stripped && lower.ends_with(".zst") {
        s.truncate(s.len() - 4);
    }
    if s.is_empty() { "archive".into() } else { s }
}

/// Scan `dir` for `prefix<digits>suffix` siblings (case-insensitive).
pub(crate) fn scan_numbered(dir: &Path, prefix: &str, suffix: &str) -> Result<BTreeMap<u32, PathBuf>> {
    let (p, sfx) = (prefix.to_ascii_lowercase(), suffix.to_ascii_lowercase());
    let mut map = BTreeMap::new();
    let rd = std::fs::read_dir(dir).ctx(|| format!("read directory {}", dir.display()))?;
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_ascii_lowercase();
        let Some(rest) = name.strip_prefix(&p) else { continue };
        let Some(num) = rest.strip_suffix(&sfx) else { continue };
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(n) = num.parse::<u32>() {
            map.entry(n).or_insert_with(|| ent.path());
        }
    }
    Ok(map)
}

fn sibling_exists(dir: &Path, name: &str) -> bool {
    let want = name.to_ascii_lowercase();
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().to_ascii_lowercase() == want))
        .unwrap_or(false)
}

/// If `path` belongs to a multipart set, return the whole set (parts ordered,
/// gaps reported in `missing`). Returns `None` for ordinary single files.
pub fn detect(path: &Path) -> Result<Option<PartSet>> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| Error::InvalidInput(format!("{} has no file name", path.display())))?;
    let lower = name.to_ascii_lowercase();

    // The *last* volume of a spanned zip / the *first* of an old-style rar
    // carry ordinary extensions; recognise them through their siblings.
    let split = if let Some(b) = lower.strip_suffix(".zip").map(|_| &name[..name.len() - 4]) {
        if sibling_exists(dir, &format!("{b}.z01")) { parse_split(&format!("{b}.z01")) } else { None }
    } else if let Some(b) = lower.strip_suffix(".rar").map(|_| &name[..name.len() - 4]) {
        if parse_split(&name).is_some() {
            parse_split(&name)
        } else if sibling_exists(dir, &format!("{b}.r00")) {
            parse_split(&format!("{b}.r00"))
        } else {
            None
        }
    } else {
        parse_split(&name)
    };
    let Some(sp) = split else { return Ok(None) };

    let found = scan_numbered(dir, &sp.prefix, sp.suffix)?;
    let mk = |n: u32| format!("{}{:0w$}{}", sp.prefix, n, sp.suffix, w = sp.width);
    let mut parts = Vec::new();
    let mut missing = Vec::new();

    // Volumes that precede the numbered range
    if sp.scheme == SplitScheme::RarOld {
        let first = dir.join(format!("{}.rar", sp.base));
        if first.exists() || sibling_exists(dir, &format!("{}.rar", sp.base)) {
            parts.push(first);
        } else {
            missing.push(format!("{}.rar", sp.base));
        }
    }
    if let Some(&max) = found.keys().next_back() {
        for n in sp.first..=max {
            match found.get(&n) {
                Some(p) => parts.push(p.clone()),
                None => missing.push(mk(n)),
            }
        }
    } else {
        missing.push(mk(sp.first));
    }
    if sp.scheme == SplitScheme::ZipSpanned {
        let last = dir.join(format!("{}.zip", sp.base));
        if sibling_exists(dir, &format!("{}.zip", sp.base)) {
            parts.push(last);
        } else {
            missing.push(format!("{}.zip", sp.base));
        }
    }
    Ok(Some(PartSet { scheme: sp.scheme, parts, missing }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn touch(d: &Path, names: &[&str]) {
        for n in names {
            fs::write(d.join(n), b"x").unwrap();
        }
    }

    #[test]
    fn stems() {
        assert_eq!(archive_stem("a.tar.gz"), "a");
        assert_eq!(archive_stem("movie.7z.001"), "movie");
        assert_eq!(archive_stem("x.part02.rar"), "x");
        assert_eq!(archive_stem("big.tar.gz.part01"), "big");
        assert_eq!(archive_stem("notes.txt.gz"), "notes.txt");
        assert_eq!(archive_stem("DATA.ZIP"), "DATA");
    }

    #[test]
    fn numeric_set_complete_from_any_part() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), &["a.7z.001", "a.7z.002", "a.7z.003", "other.zip"]);
        let set = detect(&d.path().join("a.7z.002")).unwrap().unwrap();
        assert!(set.is_complete() && set.parts.len() == 3 && set.concatenable());
        assert!(set.parts[0].ends_with("a.7z.001"));
        assert!(detect(&d.path().join("other.zip")).unwrap().is_none());
    }

    #[test]
    fn gap_and_missing_first_are_reported() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), &["a.7z.001", "a.7z.003"]);
        let set = detect(&d.path().join("a.7z.001")).unwrap().unwrap();
        assert_eq!(set.missing, vec!["a.7z.002"]);
        touch(d.path(), &["b.part2.rar", "b.part3.rar"]);
        let set = detect(&d.path().join("b.part2.rar")).unwrap().unwrap();
        assert_eq!(set.scheme, SplitScheme::RarPartN);
        assert_eq!(set.missing, vec!["b.part1.rar"]);
    }

    #[test]
    fn spanned_zip_and_old_rar() {
        let d = tempfile::tempdir().unwrap();
        touch(d.path(), &["z.z01", "z.z02", "z.zip", "r.rar", "r.r00", "r.r01"]);
        let z = detect(&d.path().join("z.zip")).unwrap().unwrap();
        assert!(z.is_complete() && z.parts.len() == 3 && z.parts[2].ends_with("z.zip"));
        let r = detect(&d.path().join("r.rar")).unwrap().unwrap();
        assert!(r.is_complete() && r.parts.len() == 3 && r.parts[0].ends_with("r.rar"));
        touch(d.path(), &["lonely.zip"]);
        assert!(detect(&d.path().join("lonely.zip")).unwrap().is_none());
    }
}
