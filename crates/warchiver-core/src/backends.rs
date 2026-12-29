//! Format drivers. Each one *walks* an archive and hands every member to a
//! visitor – listing, extraction and testing all share this single code path.

use crate::entry::{Entry, EntryKind};
use crate::error::{Error, IoContext, Result};
use crate::format::ArchiveFormat;
use crate::io_util::{CountingReader, ReadSeek};
use crate::multipart::archive_stem;
use crate::util::civil_to_unix;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

/// `xz` dictionaries can demand gigabytes; refuse above this (decompression-memory bomb).
const XZ_MEMLIMIT: u64 = 1 << 30;

pub type Visit<'a> = &'a mut dyn FnMut(&Entry, &mut dyn Read) -> Result<()>;

pub struct WalkCfg<'a> {
    pub password: Option<&'a str>,
    /// `false` = metadata only (zip/7z never decode data; tar still streams through).
    pub need_data: bool,
    /// Incremented with compressed bytes consumed (streaming-format progress).
    pub input_counter: Arc<AtomicU64>,
}

pub fn walk(
    fmt: ArchiveFormat,
    reader: Box<dyn ReadSeek>,
    name: &Path,
    cfg: &WalkCfg,
    visit: Visit,
) -> Result<()> {
    use ArchiveFormat as F;
    match fmt {
        F::Zip => walk_zip(reader, cfg, visit),
        F::SevenZ => walk_7z(reader, cfg, visit),
        F::Tar | F::TarGz | F::TarBz2 | F::TarXz | F::TarZst => walk_tar(fmt, reader, cfg, visit),
        F::Gz | F::Bz2 | F::Xz | F::Zst => walk_single(fmt, reader, name, cfg, visit),
        #[cfg(feature = "rar")]
        F::Rar => crate::rar::walk(reader, cfg, visit),
        #[cfg(not(feature = "rar"))]
        F::Rar => Err(Error::Unsupported("built without RAR support".into())),
    }
}

fn decoder(fmt: ArchiveFormat, r: Box<dyn Read>) -> Result<Box<dyn Read>> {
    use ArchiveFormat as F;
    Ok(match fmt {
        F::Tar => r,
        F::Gz | F::TarGz => Box::new(flate2::read::MultiGzDecoder::new(r)),
        F::Bz2 | F::TarBz2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        F::Xz | F::TarXz => {
            let stream = xz2::stream::Stream::new_stream_decoder(XZ_MEMLIMIT, xz2::stream::CONCATENATED)
                .map_err(|e| Error::Corrupt(format!("xz: {e}")))?;
            Box::new(xz2::read::XzDecoder::new_stream(r, stream))
        }
        // zstd's decoder already caps the window at 128 MiB unless told otherwise.
        F::Zst | F::TarZst => Box::new(zstd::stream::read::Decoder::new(r).ctx(|| "zstd".into())?),
        F::Zip | F::SevenZ | F::Rar => return Err(Error::Unsupported("not a stream format".into())),
    })
}

// ---------------------------------------------------------------- zip
fn zip_entry<R: Read + ?Sized>(f: &zip::read::ZipFile<'_, R>) -> Entry {
    let path = match f.name() {
        Ok(n) => n.into_owned(),
        Err(_) => String::from_utf8_lossy(f.name_raw()).into_owned(),
    };
    let kind = if f.is_symlink() {
        EntryKind::Symlink
    } else if f.is_dir() {
        EntryKind::Dir
    } else {
        EntryKind::File
    };
    let mut e = Entry::new(path, kind);
    e.size = Some(f.size());
    e.compressed_size = Some(f.compressed_size());
    e.mode = f.unix_mode();
    e.encrypted = f.encrypted();
    e.modified = f.last_modified().map(|d| {
        civil_to_unix(d.year() as i64, d.month() as i64, d.day() as i64, d.hour() as i64, d.minute() as i64, d.second() as i64)
    });
    e
}

fn walk_zip(reader: Box<dyn ReadSeek>, cfg: &WalkCfg, visit: Visit) -> Result<()> {
    let mut zip = zip::ZipArchive::new(reader)?;
    for i in 0..zip.len() {
        if !cfg.need_data {
            let f = zip.by_index_raw(i)?;
            let e = zip_entry(&f);
            drop(f);
            visit(&e, &mut io::empty())?;
        } else {
            let mut f = match cfg.password {
                Some(p) => zip.by_index_decrypt(i, p.as_bytes())?,
                None => zip.by_index(i)?,
            };
            let e = zip_entry(&f);
            visit(&e, &mut f)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- tar
fn walk_tar(fmt: ArchiveFormat, reader: Box<dyn ReadSeek>, cfg: &WalkCfg, visit: Visit) -> Result<()> {
    let counted = CountingReader::new(reader, cfg.input_counter.clone());
    let dec = decoder(fmt, Box::new(counted))?;
    let mut ar = tar::Archive::new(dec);
    let entries = ar.entries().ctx(|| "read tar".into())?;
    for ent in entries {
        let mut ent = ent.map_err(|e| Error::io("read tar entry", e))?;
        use tar::EntryType as T;
        let ty = ent.header().entry_type();
        let kind = match ty {
            T::Regular | T::Continuous => EntryKind::File,
            T::Directory => EntryKind::Dir,
            T::Symlink => EntryKind::Symlink,
            T::Link => EntryKind::Hardlink,
            T::XGlobalHeader | T::XHeader | T::GNULongName | T::GNULongLink => continue,
            _ => EntryKind::Other, // devices, fifos, sparse files: never materialised
        };
        let path = String::from_utf8_lossy(&ent.path_bytes()).into_owned();
        let mut e = Entry::new(path, kind);
        e.size = Some(ent.size());
        e.mode = ent.header().mode().ok();
        e.modified = ent.header().mtime().ok().map(|t| t as i64);
        e.link_target = ent.link_name_bytes().map(|b| String::from_utf8_lossy(&b).into_owned());
        visit(&e, &mut ent)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- gz/bz2/xz/zst
fn walk_single(fmt: ArchiveFormat, reader: Box<dyn ReadSeek>, name: &Path, cfg: &WalkCfg, visit: Visit) -> Result<()> {
    let counted = CountingReader::new(reader, cfg.input_counter.clone());
    let mut dec = decoder(fmt, Box::new(counted))?;
    let fname = name.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut out = archive_stem(&fname);
    if out == fname {
        out.push_str(".out"); // never collide with the archive itself
    }
    let mut e = Entry::new(out, EntryKind::File);
    e.size = None; // gzip's ISIZE trailer is mod 2^32 and attacker-controlled: not trusted
    if cfg.need_data {
        visit(&e, &mut dec)
    } else {
        visit(&e, &mut io::empty())
    }
}

// ---------------------------------------------------------------- 7z
fn sz_entry(e: &sevenz_rust2::ArchiveEntry) -> Entry {
    let attrs = if e.has_windows_attributes { e.windows_attributes() } else { 0 };
    let unix_mode = if attrs & 0x8000 != 0 { Some(attrs >> 16) } else { None };
    let kind = if e.is_anti_item() {
        EntryKind::Other
    } else if e.is_directory() {
        EntryKind::Dir
    } else if let Some(m) = unix_mode {
        match m & 0o170000 {
            0o120000 => EntryKind::Symlink,
            0o040000 => EntryKind::Dir,
            0o100000 | 0 => EntryKind::File,
            _ => EntryKind::Other,
        }
    } else if attrs & 0x400 != 0 {
        EntryKind::Other // NTFS reparse point
    } else {
        EntryKind::File
    };
    let mut out = Entry::new(e.name().to_string(), kind);
    out.size = Some(e.size());
    out.mode = unix_mode;
    if e.has_last_modified_date {
        let t: u64 = e.last_modified_date().into();
        out.modified = Some((t / 10_000_000) as i64 - 11_644_473_600);
    }
    out
}

fn walk_7z(reader: Box<dyn ReadSeek>, cfg: &WalkCfg, visit: Visit) -> Result<()> {
    let pw = match cfg.password {
        Some(p) => sevenz_rust2::Password::from(p),
        None => sevenz_rust2::Password::empty(),
    };
    let mut rd = sevenz_rust2::ArchiveReader::new(reader, pw)?;
    if !cfg.need_data {
        for f in &rd.archive().files {
            visit(&sz_entry(f), &mut io::empty())?;
        }
        return Ok(());
    }
    let mut failure: Option<Error> = None;
    let res = rd.for_each_entries(|ent, data| {
        let e = sz_entry(ent);
        let r = if ent.has_stream() { visit(&e, data) } else { visit(&e, &mut io::empty()) };
        match r {
            Ok(()) => Ok(true),
            Err(err) => {
                failure = Some(err);
                Err(sevenz_rust2::Error::Other("aborted by visitor".into()))
            }
        }
    });
    if let Some(err) = failure {
        return Err(err);
    }
    res.map_err(Error::from)
}
