//! Archive creation: 7z, zip and tar.{none,gz,bz2,xz,zst}. Written to a random temp
//! file next to the target and renamed into place only on success (atomic).

mod edit;
mod split;
pub use edit::edit_zip;
use crate::entry::EntryKind;
use crate::error::{Error, IoContext, Result};
use crate::format::ArchiveFormat;
use crate::progress::{CancelToken, Progress, ProgressSink};
use crate::util::civil_from_days;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct CreateOptions {
    pub format: ArchiveFormat,
    /// Compression level; clamped to what the codec supports.
    pub level: Option<u32>,
    pub include_hidden: bool,
    /// `true`: store symlinks as symlinks (never followed). `false`: leave them out.
    pub store_symlinks: bool,
    pub overwrite: bool,
    /// Maximum bytes per numbered volume. Never overwrite an existing set.
    pub volume_size: Option<u64>,
    pub password: Option<String>,
}

impl Default for CreateOptions {
    fn default() -> Self {
        CreateOptions {
            format: ArchiveFormat::TarZst,
            level: None,
            include_hidden: true,
            store_symlinks: true,
            overwrite: false,
            volume_size: None,
            password: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CreateSummary {
    pub files: u64,
    pub volumes: Option<u32>,
    pub bytes: u64,
}

struct Item {
    abs: PathBuf,
    rel: String,
    kind: EntryKind,
    size: u64,
    mode: u32,
    mtime: i64,
    target: Option<String>,
}

fn collect(abs: &Path, rel: String, opts: &CreateOptions, skip: &Path, out: &mut Vec<Item>, depth: usize) -> Result<()> {
    if depth > 256 {
        return Err(Error::LimitExceeded("directory nesting deeper than 256".into()));
    }
    let md = std::fs::symlink_metadata(abs).ctx(|| format!("stat {}", abs.display()))?;
    let mtime = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        md.permissions().mode() & 0o777
    };
    #[cfg(not(unix))]
    let mode = if md.is_dir() { 0o755 } else { 0o644 };
    let ft = md.file_type();
    if ft.is_symlink() {
        if opts.store_symlinks {
            let t = std::fs::read_link(abs).ctx(|| format!("readlink {}", abs.display()))?;
            out.push(Item { abs: abs.into(), rel, kind: EntryKind::Symlink, size: 0, mode, mtime, target: Some(t.to_string_lossy().into_owned()) });
        }
    } else if ft.is_dir() {
        out.push(Item { abs: abs.into(), rel: rel.clone(), kind: EntryKind::Dir, size: 0, mode, mtime, target: None });
        let mut names: Vec<_> = std::fs::read_dir(abs)
            .ctx(|| format!("read directory {}", abs.display()))?
            .flatten()
            .map(|e| e.file_name())
            .collect();
        names.sort();
        for n in names {
            let s = n.to_string_lossy().into_owned();
            if !opts.include_hidden && s.starts_with('.') {
                continue;
            }
            collect(&abs.join(&n), format!("{rel}/{s}"), opts, skip, out, depth + 1)?;
        }
    } else if ft.is_file() {
        if abs.canonicalize().map(|c| c == skip).unwrap_or(false) {
            return Ok(()); // never archive the output itself
        }
        out.push(Item { abs: abs.into(), rel, kind: EntryKind::File, size: md.len(), mode, mtime, target: None });
    } // sockets, fifos, devices: ignored
    Ok(())
}

struct State<'a> {
    sink: &'a dyn ProgressSink,
    cancel: &'a CancelToken,
    progress: Progress,
    start: Instant,
    last: Instant,
}

impl State<'_> {
    fn emit(&mut self, force: bool) {
        if !force && self.last.elapsed() < Duration::from_millis(80) {
            return;
        }
        self.last = Instant::now();
        let s = self.start.elapsed().as_secs_f64();
        self.progress.bytes_per_sec = if s > 0.05 { self.progress.bytes_done as f64 / s } else { 0.0 };
        self.sink.report(&self.progress);
    }
}

struct ProgressRead<'a, 'b> {
    inner: File,
    st: &'a mut State<'b>,
}
impl Read for ProgressRead<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.st.cancel.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        let n = self.inner.read(buf)?;
        self.st.progress.bytes_done += n as u64;
        self.st.emit(false);
        Ok(n)
    }
}

fn fix(cancel: &CancelToken, ctx: &str, e: io::Error) -> Error {
    if cancel.is_cancelled() { Error::Cancelled } else { Error::io(ctx.to_string(), e) }
}

fn write_tar<W: Write>(w: W, items: &[Item], st: &mut State) -> Result<W> {
    let mut b = tar::Builder::new(w);
    for it in items {
        st.cancel.check()?;
        st.progress.current = it.rel.clone();
        let mut h = tar::Header::new_gnu();
        h.set_mode(it.mode);
        h.set_mtime(it.mtime.max(0) as u64);
        match it.kind {
            EntryKind::Dir => {
                h.set_entry_type(tar::EntryType::Directory);
                h.set_size(0);
                b.append_data(&mut h, format!("{}/", it.rel), io::empty()).map_err(|e| fix(st.cancel, &it.rel, e))?;
            }
            EntryKind::Symlink => {
                h.set_entry_type(tar::EntryType::Symlink);
                h.set_size(0);
                let t = it.target.clone().unwrap_or_default();
                b.append_link(&mut h, &it.rel, t).map_err(|e| fix(st.cancel, &it.rel, e))?;
            }
            _ => {
                h.set_entry_type(tar::EntryType::Regular);
                h.set_size(it.size);
                let f = File::open(&it.abs).ctx(|| format!("open {}", it.abs.display()))?;
                let reader = ProgressRead { inner: f, st: &mut *st };
                b.append_data(&mut h, &it.rel, reader).map_err(|e| fix(st.cancel, &it.rel, e))?;
            }
        }
        st.progress.files_done += 1;
        st.emit(false);
    }
    b.into_inner().map_err(|e| Error::io("finish tar", e))
}

fn write_7z(file: &mut File, items: &[Item], level: Option<u32>, password: Option<&str>, st: &mut State) -> Result<()> {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, encoder_options::Lzma2Options};

    if let Some(link) = items.iter().find(|it| matches!(it.kind, EntryKind::Symlink)) {
        return Err(Error::Unsupported(format!("7z cannot store symlink {} here. Use TAR or ZIP.", link.rel)));
    }
    let mut writer = ArchiveWriter::new(file)?;
    let methods = || {
        let mut methods = Vec::new();
        if let Some(pw) = password {
            use sevenz_rust2::{Password, encoder_options::AesEncoderOptions};
            methods.push(AesEncoderOptions::new(Password::from(pw)).into());
        }
        methods.push(Lzma2Options::from_level(level.unwrap_or(6).min(9)).into());
        methods
    };
    writer.set_encrypt_header(password.is_some());
    for it in items {
        st.cancel.check()?;
        st.progress.current = it.rel.clone();
        let mut entry = ArchiveEntry::from_path(&it.abs, it.rel.clone());
        // 7z stores POSIX type and mode in the high word, marked by FILE_ATTRIBUTE_UNIX_EXTENSION.
        let (kind, attrs) = if entry.is_directory { (0o040000, 0x10) } else { (0o100000, 0x20) };
        entry.has_windows_attributes = true;
        entry.windows_attributes = ((kind | it.mode) << 16) | 0x8000 | attrs;
        let reader = if matches!(it.kind, EntryKind::Dir) {
            None
        } else {
            let inner = File::open(&it.abs).ctx(|| format!("open {}", it.abs.display()))?;
            Some(ProgressRead { inner, st: &mut *st })
        };
        // Generate independent salt and IV for each stream and the header.
        if reader.is_some() {
            writer.set_content_methods(methods());
        }
        let result = writer.push_archive_entry(entry, reader);
        st.cancel.check()?;
        result?;
        st.progress.files_done += 1;
        st.emit(false);
    }
    writer.set_content_methods(methods());
    writer.finish().ctx(|| "finish 7z".into())?;
    Ok(())
}

fn write_zip(file: &mut File, items: &[Item], level: Option<u32>, password: Option<&str>, st: &mut State) -> Result<()> {
    let mut zw = zip::ZipWriter::new(file);
    append_zip(&mut zw, items, level, password, st)?;
    zw.finish()?;
    Ok(())
}

fn append_zip(zw: &mut zip::ZipWriter<&mut File>, items: &[Item], level: Option<u32>, password: Option<&str>, st: &mut State) -> Result<()> {
    use zip::write::SimpleFileOptions;
    for it in items {
        st.cancel.check()?;
        st.progress.current = it.rel.clone();
        let (y, mo, d) = civil_from_days(it.mtime.div_euclid(86_400));
        let secs = it.mtime.rem_euclid(86_400);
        let mut o = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .compression_level(Some(level.unwrap_or(6).min(9) as i64))
            .unix_permissions(it.mode)
            .large_file(it.size >= 0xF000_0000);
        if let Ok(dt) = zip::DateTime::from_date_and_time(y as u16, mo as u8, d as u8, (secs / 3600) as u8, (secs % 3600 / 60) as u8, (secs % 60) as u8) {
            o = o.last_modified_time(dt);
        }
        if it.kind != EntryKind::Dir {
            if let Some(pw) = password {
                o = o.with_aes_encryption(zip::AesMode::Aes256, pw);
            }
        }
        match it.kind {
            EntryKind::Dir => zw.add_directory(format!("{}/", it.rel), o)?,
            EntryKind::Symlink => zw.add_symlink(&it.rel, it.target.clone().unwrap_or_default(), o)?,
            _ => {
                zw.start_file(&it.rel, o)?;
                let f = File::open(&it.abs).ctx(|| format!("open {}", it.abs.display()))?;
                let mut r = ProgressRead { inner: f, st: &mut *st };
                io::copy(&mut r, zw).map_err(|e| fix(st.cancel, &it.rel, e))?;
            }
        }
        st.progress.files_done += 1;
        st.emit(false);
    }
    Ok(())
}

pub fn create(
    output: &Path,
    inputs: &[PathBuf],
    opts: &CreateOptions,
    sink: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<CreateSummary> {
    use ArchiveFormat as F;
    if !matches!(opts.format, F::SevenZ | F::Zip | F::Tar | F::TarGz | F::TarBz2 | F::TarXz | F::TarZst) {
        return Err(Error::Unsupported(format!("creating {} archives is not implemented yet", opts.format.label())));
    }
    if let Some(pw) = &opts.password {
        if pw.is_empty() {
            return Err(Error::InvalidInput("password cannot be empty".into()));
        }
        if !matches!(opts.format, F::Zip | F::SevenZ) {
            return Err(Error::Unsupported("encryption requires ZIP or 7z".into()));
        }
    }
    if opts.volume_size == Some(0) || (opts.volume_size.is_some() && opts.overwrite) {
        return Err(Error::InvalidInput("split output needs a positive size and a new name".into()));
    }
    if inputs.is_empty() {
        return Err(Error::InvalidInput("nothing to add".into()));
    }
    if output.exists() && !opts.overwrite {
        return Err(Error::Io { context: format!("{} already exists", output.display()), source: io::ErrorKind::AlreadyExists.into() });
    }
    let out_parent = match output.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let out_name = output.file_name().ok_or_else(|| Error::InvalidInput("output has no file name".into()))?;
    let skip = out_parent.canonicalize().ctx(|| format!("resolve {}", out_parent.display()))?.join(out_name);

    let mut items = Vec::new();
    let mut tops = HashSet::new();
    for inp in inputs {
        let name = inp
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| Error::InvalidInput(format!("{} has no file name", inp.display())))?;
        if !tops.insert(name.clone()) {
            return Err(Error::InvalidInput(format!("two inputs are both named {name:?}; rename one")));
        }
        collect(inp, name, opts, &skip, &mut items, 0)?;
    }
    if opts.password.is_some() && !items.iter().any(|i| i.kind == EntryKind::File) {
        return Err(Error::InvalidInput("encryption requires at least one regular file".into()));
    }
    let total: u64 = items.iter().filter(|i| i.kind == EntryKind::File).map(|i| i.size).sum();
    let mut st = State {
        sink,
        cancel,
        progress: Progress { bytes_total: Some(total), files_total: Some(items.len() as u64), ..Progress::default() },
        start: Instant::now(),
        last: Instant::now() - Duration::from_secs(1),
    };
    st.emit(true);

    let mut tmp = tempfile::Builder::new()
        .prefix(".warchiver-")
        .suffix(".part")
        .tempfile_in(&out_parent)
        .ctx(|| format!("create temp file in {}", out_parent.display()))?;
    let lvl = opts.level;
    {
        let f = tmp.as_file_mut();
        match opts.format {
            F::SevenZ => write_7z(f, &items, lvl, opts.password.as_deref(), &mut st)?,
            F::Zip => write_zip(f, &items, lvl, opts.password.as_deref(), &mut st)?,
            F::Tar => {
                write_tar(&mut *f, &items, &mut st)?;
            }
            F::TarGz => {
                let e = flate2::write::GzEncoder::new(&mut *f, flate2::Compression::new(lvl.unwrap_or(6).min(9)));
                write_tar(e, &items, &mut st)?.finish().ctx(|| "finish gzip".into())?;
            }
            F::TarBz2 => {
                let e = bzip2::write::BzEncoder::new(&mut *f, bzip2::Compression::new(lvl.unwrap_or(6).clamp(1, 9)));
                write_tar(e, &items, &mut st)?.finish().ctx(|| "finish bzip2".into())?;
            }
            F::TarXz => {
                let e = xz2::write::XzEncoder::new(&mut *f, lvl.unwrap_or(6).min(9));
                write_tar(e, &items, &mut st)?.finish().ctx(|| "finish xz".into())?;
            }
            F::TarZst => {
                let e = zstd::stream::write::Encoder::new(&mut *f, lvl.unwrap_or(3).clamp(1, 22) as i32).ctx(|| "zstd".into())?;
                write_tar(e, &items, &mut st)?.finish().ctx(|| "finish zstd".into())?;
            }
            _ => unreachable_format()?,
        }
        f.flush().ctx(|| "flush".into())?;
    }
    cancel.check()?;
    let volumes = if let Some(size) = opts.volume_size {
        Some(split::publish(tmp.as_file_mut(), output, &out_parent, size, cancel)?)
    } else {
        let done = if opts.overwrite { tmp.persist(output).map(|_| ()) } else { tmp.persist_noclobber(output).map(|_| ()) };
        done.map_err(|e| Error::io(format!("finalise {}", output.display()), e.error))?;
        None
    };
    st.emit(true);
    Ok(CreateSummary { volumes, files: items.iter().filter(|i| i.kind == EntryKind::File).count() as u64, bytes: total })
}

fn unreachable_format() -> Result<()> {
    Err(Error::Unsupported("format not creatable".into()))
}
