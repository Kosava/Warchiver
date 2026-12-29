//! Safe extraction: every member passes `sanitize_entry_path`, the `Sandbox`,
//! the `Budget`, and is written through a random-named temp file that is
//! atomically renamed into place only after it was fully and successfully read.

use crate::backends::{self, WalkCfg};
use crate::entry::{Entry, EntryKind};
use crate::error::{Error, IoContext, Result};
use crate::format::{self, ArchiveFormat};
use crate::io_util::open_source;
use crate::list::{self, ListOptions};
use crate::multipart::archive_stem;
use crate::progress::{CancelToken, Progress, ProgressSink};
use crate::safety::{self, Budget, Limits, Sandbox};
use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverwritePolicy {
    Skip,
    /// `name (1).ext` – the safe default, never destroys data
    Rename,
    Overwrite,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymlinkPolicy {
    /// Never create symlinks (default).
    Skip,
    /// Create only relative links whose target stays inside the root.
    WithinRoot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubfolderMode {
    Never,
    /// WinRAR "Extract to <name>\"
    Always,
    /// "Smart": only when the archive has more than one top-level item
    IfMultipleRoots,
}

#[derive(Debug, Clone)]
pub struct ExtractOptions {
    pub overwrite: OverwritePolicy,
    pub symlinks: SymlinkPolicy,
    pub subfolder: SubfolderMode,
    pub limits: Limits,
    pub password: Option<String>,
    /// Hostile paths: `false` aborts the whole extraction (default), `true` skips them with a warning.
    pub skip_unsafe_entries: bool,
    pub preserve_mtime: bool,
    /// Remove what this run created when it fails or is cancelled.
    pub cleanup_on_error: bool,
    /// Decode and validate everything but write nothing ("Test archive").
    pub dry_run: bool,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        ExtractOptions {
            overwrite: OverwritePolicy::Rename,
            symlinks: SymlinkPolicy::Skip,
            subfolder: SubfolderMode::IfMultipleRoots,
            limits: Limits::default(),
            password: None,
            skip_unsafe_entries: false,
            preserve_mtime: true,
            cleanup_on_error: true,
            dry_run: false,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Selection {
    All,
    /// Sanitised relative paths; a directory selects everything below it.
    Paths(Vec<PathBuf>),
}

impl Selection {
    pub fn paths<'a>(items: impl IntoIterator<Item = &'a str>) -> Selection {
        let lim = Limits::default();
        Selection::Paths(
            items
                .into_iter()
                .filter_map(|p| safety::sanitize_entry_path(p, &lim).ok())
                .collect(),
        )
    }
    fn matches(&self, rel: &Path) -> bool {
        match self {
            Selection::All => true,
            Selection::Paths(v) => v.iter().any(|s| rel.starts_with(s)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Skipped {
    pub entry: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct ExtractSummary {
    pub dest: PathBuf,
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub skipped: Vec<Skipped>,
}

struct Ctx<'a> {
    sandbox: Option<Sandbox>,
    opts: &'a ExtractOptions,
    selection: &'a Selection,
    budget: Budget,
    sink: &'a dyn ProgressSink,
    cancel: &'a CancelToken,
    progress: Progress,
    counter: Arc<AtomicU64>,
    start: Instant,
    last_emit: Instant,
    created_files: Vec<PathBuf>,
    created_dirs: Vec<PathBuf>,
    skipped: Vec<Skipped>,
    files: u64,
    dirs: u64,
    bytes: u64,
    buf: Vec<u8>,
}

fn unique_path(p: &Path) -> PathBuf {
    let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let ext = p.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    for i in 1..100_000 {
        let cand = p.with_file_name(format!("{stem} ({i}){ext}"));
        if std::fs::symlink_metadata(&cand).is_err() {
            return cand;
        }
    }
    p.to_path_buf()
}

#[cfg(unix)]
fn create_symlink(target: &str, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}
#[cfg(not(unix))]
fn create_symlink(_: &str, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "symlinks unsupported here"))
}

impl<'a> Ctx<'a> {
    fn skip(&mut self, entry: &str, reason: impl Into<String>) {
        self.skipped.push(Skipped { entry: entry.to_string(), reason: reason.into() });
    }

    fn emit(&mut self, force: bool) {
        if !force && self.last_emit.elapsed() < Duration::from_millis(80) {
            return;
        }
        self.last_emit = Instant::now();
        let secs = self.start.elapsed().as_secs_f64();
        self.progress.bytes_per_sec = if secs > 0.05 { self.progress.bytes_done as f64 / secs } else { 0.0 };
        self.progress.input_done = self.counter.load(Ordering::Relaxed);
        self.sink.report(&self.progress);
    }

    /// Entry point for every archive member.
    fn handle(&mut self, e: &Entry, data: &mut dyn Read) -> Result<()> {
        self.cancel.check()?;
        self.budget.count_entry()?;
        let rel = match safety::sanitize_entry_path(&e.path, self.budget.limits()) {
            Ok(p) => p,
            Err(err @ Error::UnsafePath { .. }) if self.opts.skip_unsafe_entries => {
                self.skip(&e.path, err.to_string());
                return Ok(());
            }
            Err(err) => return Err(err),
        };
        if rel.as_os_str().is_empty() || !self.selection.matches(&rel) {
            return Ok(());
        }
        self.progress.current = e.path.clone();
        match e.kind {
            EntryKind::Dir => self.make_dir(&rel, e.mode)?,
            EntryKind::File => self.write_file(&rel, data, e)?,
            EntryKind::Symlink => {
                let target = match &e.link_target {
                    Some(t) => t.clone(),
                    None => {
                        let mut s = String::new();
                        data.take(4096).read_to_string(&mut s).ctx(|| format!("read link {}", e.path))?;
                        s
                    }
                };
                self.make_symlink(&rel, &e.path, &target)?;
            }
            EntryKind::Hardlink => self.skip(&e.path, "hardlinks are never created"),
            EntryKind::Other => self.skip(&e.path, "special file (device/fifo/sparse) skipped"),
        }
        self.progress.files_done += 1;
        self.emit(false);
        Ok(())
    }

    fn copy(&mut self, data: &mut dyn Read, out: &mut dyn Write, name: &str) -> Result<u64> {
        let mut buf = std::mem::take(&mut self.buf);
        let mut entry_total = 0u64;
        loop {
            self.cancel.check()?;
            let n = data.read(&mut buf).map_err(|e| Error::io(format!("read {name}"), e))?;
            if n == 0 {
                break;
            }
            entry_total += n as u64;
            self.budget.add_bytes(n as u64, entry_total)?;
            out.write_all(&buf[..n]).map_err(|e| Error::io(format!("write {name}"), e))?;
            self.progress.bytes_done += n as u64;
            self.emit(false);
        }
        self.buf = buf;
        Ok(entry_total)
    }

    fn write_file(&mut self, rel: &Path, data: &mut dyn Read, e: &Entry) -> Result<()> {
        if let Some(sz) = e.size {
            if sz > self.budget.limits().max_entry_bytes {
                return Err(Error::LimitExceeded(format!("{} declares {sz} bytes", e.path)));
            }
        }
        if self.sandbox.is_none() {
            // dry run: decode + validate, write nothing
            let n = self.copy(data, &mut std::io::sink(), &e.path)?;
            self.files += 1;
            self.bytes += n;
            return Ok(());
        }
        let dest = match self.sandbox.as_ref() {
            Some(sb) => sb.prepare_file(rel, &mut self.created_dirs)?,
            None => return Err(Error::InvalidInput("no sandbox".into())),
        };
        let final_path = match std::fs::symlink_metadata(&dest) {
            Ok(_) => match self.opts.overwrite {
                OverwritePolicy::Skip => {
                    self.skip(&e.path, "already exists");
                    return Ok(());
                }
                OverwritePolicy::Rename => unique_path(&dest),
                OverwritePolicy::Overwrite => dest,
                OverwritePolicy::Error => {
                    return Err(Error::Io {
                        context: format!("{} already exists", dest.display()),
                        source: std::io::ErrorKind::AlreadyExists.into(),
                    })
                }
            },
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => dest,
            Err(err) => return Err(Error::io(format!("stat {}", dest.display()), err)),
        };
        let parent = final_path
            .parent()
            .ok_or_else(|| Error::InvalidInput("destination has no parent".into()))?;
        // Random, unpredictable name, O_EXCL, mode 0600, removed on drop (error/cancel).
        let mut tmp = tempfile::Builder::new()
            .prefix(".warchiver-")
            .suffix(".part")
            .tempfile_in(parent)
            .ctx(|| format!("create temp file in {}", parent.display()))?;
        let written = self.copy(data, tmp.as_file_mut(), &e.path)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // never setuid/setgid/sticky, never group/other-writable
            let mode = e.mode.map(|m| (m & 0o755) | 0o600).unwrap_or(0o644);
            let _ = tmp.as_file().set_permissions(std::fs::Permissions::from_mode(mode));
        }
        if self.opts.preserve_mtime {
            if let Some(ts) = e.modified.filter(|t| *t >= 0) {
                let _ = tmp.as_file().set_modified(UNIX_EPOCH + Duration::from_secs(ts as u64));
            }
        }
        let persisted = if self.opts.overwrite == OverwritePolicy::Overwrite {
            tmp.persist(&final_path).map(|_| ())
        } else {
            tmp.persist_noclobber(&final_path).map(|_| ())
        };
        persisted.map_err(|err| Error::io(format!("finalise {}", final_path.display()), err.error))?;
        self.created_files.push(final_path);
        self.files += 1;
        self.bytes += written;
        Ok(())
    }

    fn make_dir(&mut self, rel: &Path, mode: Option<u32>) -> Result<()> {
        let Some(sb) = self.sandbox.as_ref() else { return Ok(()) };
        let before = self.created_dirs.len();
        let _p = sb.ensure_dir(rel, &mut self.created_dirs)?;
        #[cfg(unix)]
        if self.created_dirs.len() > before {
            use std::os::unix::fs::PermissionsExt;
            if let Some(last) = self.created_dirs.last() {
                let m = mode.map(|m| (m & 0o755) | 0o700).unwrap_or(0o755);
                let _ = std::fs::set_permissions(last, std::fs::Permissions::from_mode(m));
            }
        }
        let _ = (before, mode);
        self.dirs += 1;
        Ok(())
    }

    fn make_symlink(&mut self, rel: &Path, raw: &str, target: &str) -> Result<()> {
        if self.sandbox.is_none() {
            return Ok(());
        }
        if self.opts.symlinks == SymlinkPolicy::Skip {
            self.skip(raw, "symlink skipped (policy)");
            return Ok(());
        }
        if !safety::symlink_target_is_safe(rel, target) {
            self.skip(raw, format!("symlink target {target:?} would escape the extraction root"));
            return Ok(());
        }
        let dest = match self.sandbox.as_ref() {
            Some(sb) => sb.prepare_file(rel, &mut self.created_dirs)?,
            None => return Ok(()),
        };
        let link = match std::fs::symlink_metadata(&dest) {
            Ok(_) => match self.opts.overwrite {
                OverwritePolicy::Skip => {
                    self.skip(raw, "already exists");
                    return Ok(());
                }
                OverwritePolicy::Rename => unique_path(&dest),
                OverwritePolicy::Overwrite => {
                    std::fs::remove_file(&dest).ctx(|| format!("replace {}", dest.display()))?;
                    dest
                }
                OverwritePolicy::Error => {
                    return Err(Error::Io {
                        context: format!("{} already exists", dest.display()),
                        source: std::io::ErrorKind::AlreadyExists.into(),
                    })
                }
            },
            Err(_) => dest,
        };
        create_symlink(target, &link).ctx(|| format!("symlink {}", link.display()))?;
        self.created_files.push(link);
        Ok(())
    }

    fn rollback(&mut self) {
        for f in self.created_files.drain(..).rev() {
            let _ = std::fs::remove_file(f);
        }
        for d in self.created_dirs.drain(..).rev() {
            let _ = std::fs::remove_dir(d); // only succeeds when empty
        }
    }
}

fn not_recognised(p: &Path) -> Error {
    Error::Unsupported(format!("{} is not a recognised archive", p.display()))
}

/// Extract `archive` (any volume of a multipart set) into `dest`.
pub fn extract(
    archive: &Path,
    dest: &Path,
    selection: &Selection,
    opts: &ExtractOptions,
    sink: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<ExtractSummary> {
    cancel.check()?;
    let mut src = open_source(archive)?;
    let fmt: ArchiveFormat =
        format::detect(&mut *src.reader, &src.primary)?.ok_or_else(|| not_recognised(archive))?;
    let pw = opts.password.as_deref();
    let volumes = src.set.as_ref().map(|s| s.parts.len());
    let stem = archive_stem(&src.primary.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());

    let dest_eff = match opts.subfolder {
        SubfolderMode::Never => dest.to_path_buf(),
        SubfolderMode::Always => dest.join(&stem),
        SubfolderMode::IfMultipleRoots => {
            let lo = ListOptions { password: opts.password.clone(), limits: opts.limits.clone() };
            let roots: BTreeSet<_> = list::list(archive, &lo, cancel)?
                .iter()
                .filter_map(|e| safety::sanitize_entry_path(&e.path, &opts.limits).ok())
                .filter_map(|p| p.components().next().map(|c| c.as_os_str().to_os_string()))
                .collect();
            if roots.len() > 1 { dest.join(&stem) } else { dest.to_path_buf() }
        }
    };

    // Totals for an accurate progress bar (central-directory formats only).
    let (mut total_bytes, mut total_files) = (None, None);
    if matches!(fmt, ArchiveFormat::Zip | ArchiveFormat::SevenZ) {
        let pre = open_source(archive)?;
        let cfg = WalkCfg { password: pw, need_data: false, input_counter: Arc::new(AtomicU64::new(0)) };
        let (mut b, mut f) = (0u64, 0u64);
        backends::walk(fmt, pre.reader, &pre.primary, &cfg, &mut |e, _| {
            if let Ok(rel) = safety::sanitize_entry_path(&e.path, &opts.limits) {
                if !rel.as_os_str().is_empty() && selection.matches(&rel) {
                    f += 1;
                    if e.kind == EntryKind::File {
                        b = b.saturating_add(e.size.unwrap_or(0));
                    }
                }
            }
            Ok(())
        })?;
        total_bytes = Some(b);
        total_files = Some(f);
    }

    let (sandbox, root_created) = if opts.dry_run {
        (None, false)
    } else {
        let (sb, created) = Sandbox::create(&dest_eff)?;
        (Some(sb), created)
    };
    let counter = Arc::new(AtomicU64::new(0));
    let mut ctx = Ctx {
        sandbox,
        opts,
        selection,
        budget: Budget::new(opts.limits.clone(), src.len),
        sink,
        cancel,
        progress: Progress {
            bytes_total: total_bytes,
            files_total: total_files,
            input_total: src.len,
            ..Progress::default()
        },
        counter: counter.clone(),
        start: Instant::now(),
        last_emit: Instant::now() - Duration::from_secs(1),
        created_files: Vec::new(),
        created_dirs: Vec::new(),
        skipped: Vec::new(),
        files: 0,
        dirs: 0,
        bytes: 0,
        buf: vec![0u8; 128 * 1024],
    };
    if root_created {
        ctx.created_dirs.insert(0, dest_eff.clone());
    }
    ctx.emit(true);
    let cfg = WalkCfg { password: pw, need_data: true, input_counter: counter };
    let res = backends::walk(fmt, src.reader, &src.primary, &cfg, &mut |e, d| ctx.handle(e, d));
    #[cfg(feature = "rar")]
    let res = res.and_then(|_| {
        if opts.dry_run && fmt == ArchiveFormat::Rar {
            crate::rar::check_crc(archive, cancel)?;
        }
        Ok(())
    });
    match res {
        Ok(()) => {
            ctx.emit(true);
            Ok(ExtractSummary {
                dest: dest_eff,
                files: ctx.files,
                dirs: ctx.dirs,
                bytes: ctx.bytes,
                skipped: std::mem::take(&mut ctx.skipped),
            })
        }
        Err(e) => {
            if opts.cleanup_on_error {
                ctx.rollback();
            }
            // A missing *last* volume cannot be seen from file names; it shows up as a truncated stream.
            Err(match (e, volumes) {
                (Error::Corrupt(m), Some(n)) => Error::Corrupt(format!(
                    "{m} (multipart set of {n} volumes – is the last volume missing or incomplete?)"
                )),
                (e, _) => e,
            })
        }
    }
}

/// "Test archive": decode and validate every member, write nothing.
pub fn verify(
    archive: &Path,
    password: Option<&str>,
    limits: &Limits,
    sink: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<ExtractSummary> {
    let opts = ExtractOptions {
        dry_run: true,
        subfolder: SubfolderMode::Never,
        password: password.map(str::to_owned),
        limits: limits.clone(),
        ..ExtractOptions::default()
    };
    extract(archive, Path::new("."), &Selection::All, &opts, sink, cancel)
}
