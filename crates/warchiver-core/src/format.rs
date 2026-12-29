use crate::error::{IoContext, Result};
use crate::io_util::ReadSeek;
use std::io::{Read, SeekFrom};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    TarBz2,
    TarXz,
    TarZst,
    SevenZ,
    Rar,
    Gz,
    Bz2,
    Xz,
    Zst,
}

impl ArchiveFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::TarBz2 => "TAR.BZ2",
            Self::TarXz => "TAR.XZ",
            Self::TarZst => "TAR.ZST",
            Self::SevenZ => "7z",
            Self::Rar => "RAR",
            Self::Gz => "GZ",
            Self::Bz2 => "BZ2",
            Self::Xz => "XZ",
            Self::Zst => "ZST",
        }
    }
    pub fn extension(self) -> &'static str {
        match self {
            Self::Zip => "zip",
            Self::Tar => "tar",
            Self::TarGz => "tar.gz",
            Self::TarBz2 => "tar.bz2",
            Self::TarXz => "tar.xz",
            Self::TarZst => "tar.zst",
            Self::SevenZ => "7z",
            Self::Rar => "rar",
            Self::Gz => "gz",
            Self::Bz2 => "bz2",
            Self::Xz => "xz",
            Self::Zst => "zst",
        }
    }
    pub fn is_tar(self) -> bool {
        matches!(self, Self::Tar | Self::TarGz | Self::TarBz2 | Self::TarXz | Self::TarZst)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Wrapper {
    Gz,
    Bz2,
    Xz,
    Zst,
}

/// Is there a tar header (`ustar` magic at offset 257) inside this compressed stream?
fn tar_inside(r: &mut dyn ReadSeek, w: Wrapper) -> bool {
    if r.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let mut head = Vec::with_capacity(512);
    let res = {
        let src: &mut dyn Read = &mut *r;
        match w {
            Wrapper::Gz => flate2::read::GzDecoder::new(src).take(512).read_to_end(&mut head),
            Wrapper::Bz2 => bzip2::read::BzDecoder::new(src).take(512).read_to_end(&mut head),
            Wrapper::Xz => xz2::read::XzDecoder::new(src).take(512).read_to_end(&mut head),
            Wrapper::Zst => match zstd::stream::read::Decoder::new(src) {
                Ok(d) => d.take(512).read_to_end(&mut head),
                Err(e) => Err(e),
            },
        }
    };
    let _ = r.seek(SeekFrom::Start(0));
    res.is_ok() && head.len() >= 262 && &head[257..262] == b"ustar"
}

/// Identify the format from magic bytes (the extension is only a tie-breaker for
/// header-less legacy tars). Leaves the reader rewound to 0.
pub fn detect(r: &mut dyn ReadSeek, name_hint: &Path) -> Result<Option<ArchiveFormat>> {
    r.seek(SeekFrom::Start(0)).ctx(|| "seek".into())?;
    let mut magic = [0u8; 8];
    let mut n = 0;
    while n < magic.len() {
        let k = r.read(&mut magic[n..]).ctx(|| "read header".into())?;
        if k == 0 {
            break;
        }
        n += k;
    }
    let m = &magic[..n];
    r.seek(SeekFrom::Start(0)).ctx(|| "seek".into())?;
    use ArchiveFormat as F;
    let fmt = if m.starts_with(b"PK\x03\x04") || m.starts_with(b"PK\x05\x06") || m.starts_with(b"PK\x07\x08") {
        Some(F::Zip)
    } else if m.starts_with(b"7z\xBC\xAF\x27\x1C") {
        Some(F::SevenZ)
    } else if m.starts_with(b"Rar!\x1A\x07") {
        Some(F::Rar)
    } else if m.starts_with(&[0x1f, 0x8b]) {
        Some(if tar_inside(r, Wrapper::Gz) { F::TarGz } else { F::Gz })
    } else if m.starts_with(b"BZh") {
        Some(if tar_inside(r, Wrapper::Bz2) { F::TarBz2 } else { F::Bz2 })
    } else if m.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
        Some(if tar_inside(r, Wrapper::Xz) { F::TarXz } else { F::Xz })
    } else if m.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        Some(if tar_inside(r, Wrapper::Zst) { F::TarZst } else { F::Zst })
    } else {
        // plain tar: `ustar` at 257, or legacy header-less tar by extension
        let mut blk = [0u8; 512];
        let mut got = 0;
        while got < 512 {
            let k = r.read(&mut blk[got..]).ctx(|| "read header".into())?;
            if k == 0 {
                break;
            }
            got += k;
        }
        r.seek(SeekFrom::Start(0)).ctx(|| "seek".into())?;
        let by_ext = name_hint
            .file_name()
            .map(|n| n.to_string_lossy().to_ascii_lowercase().ends_with(".tar"))
            .unwrap_or(false);
        if (got >= 262 && &blk[257..262] == b"ustar") || (by_ext && got >= 512) {
            Some(F::Tar)
        } else {
            None
        }
    };
    Ok(fmt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    #[test]
    fn detects_magic_not_extension() {
        let mut z = Cursor::new(b"PK\x03\x04rest".to_vec());
        assert_eq!(detect(&mut z, Path::new("x.dat")).unwrap(), Some(ArchiveFormat::Zip));
        let mut junk = Cursor::new(vec![7u8; 100]);
        assert_eq!(detect(&mut junk, Path::new("x.zip")).unwrap(), None);
    }
}
