use crate::error::{Error, IoContext, Result};
use crate::multipart::{self, PartSet};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub trait ReadSeek: Read + Seek + Send {}
impl<T: Read + Seek + Send> ReadSeek for T {}

/// Several files presented as one seekable byte stream (`.7z.001`, `.part01`, …).
pub struct MultiReader {
    parts: Vec<(PathBuf, u64)>,
    total: u64,
    pos: u64,
    cur: Option<(usize, File)>,
}

impl MultiReader {
    pub fn open(paths: &[PathBuf]) -> Result<Self> {
        let mut parts = Vec::with_capacity(paths.len());
        let mut total = 0u64;
        for p in paths {
            let len = std::fs::metadata(p).ctx(|| format!("stat {}", p.display()))?.len();
            total += len;
            parts.push((p.clone(), len));
        }
        Ok(MultiReader { parts, total, pos: 0, cur: None })
    }
    pub fn len(&self) -> u64 {
        self.total
    }
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }
}

impl Read for MultiReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.pos >= self.total {
            return Ok(0);
        }
        let (mut idx, mut start) = (0usize, 0u64);
        for (i, (_, len)) in self.parts.iter().enumerate() {
            if self.pos < start + len {
                idx = i;
                break;
            }
            start += len;
        }
        let (path, len) = &self.parts[idx];
        let local = self.pos - start;
        if self.cur.as_ref().map(|(i, _)| *i) != Some(idx) {
            self.cur = Some((idx, File::open(path)?));
        }
        let file = &mut self.cur.as_mut().ok_or_else(|| io::Error::other("no part"))?.1;
        file.seek(SeekFrom::Start(local))?;
        let want = buf.len().min((len - local) as usize);
        let n = file.read(&mut buf[..want])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for MultiReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let new = match from {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::End(d) => self.total as i128 + d as i128,
            SeekFrom::Current(d) => self.pos as i128 + d as i128,
        };
        if new < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = new as u64;
        Ok(self.pos)
    }
}

/// Counts bytes read from the *compressed* input, for progress of streaming formats.
pub struct CountingReader<R> {
    inner: R,
    counter: Arc<AtomicU64>,
}
impl<R> CountingReader<R> {
    pub fn new(inner: R, counter: Arc<AtomicU64>) -> Self {
        CountingReader { inner, counter }
    }
}
impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.counter.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// An opened archive (single file or a validated multipart set).
pub struct Source {
    pub reader: Box<dyn ReadSeek>,
    pub len: u64,
    pub set: Option<PartSet>,
    /// File name used to derive output names (first part for sets).
    pub primary: PathBuf,
}

pub fn open_source(path: &Path) -> Result<Source> {
    if let Some(set) = multipart::detect(path)? {
        if !set.is_complete() {
            return Err(Error::MissingPart(set.missing.join(", ")));
        }
        if !set.concatenable() {
            return Err(Error::Unsupported(format!(
                "{:?} multi-volume archives ({} volumes) are detected and validated, but not \
                 extractable by the built-in engine yet. Spanned zip: `zip -s 0 in.zip --out \
                 joined.zip`; RAR needs the optional external backend.",
                set.scheme,
                set.parts.len()
            )));
        }
        let mr = MultiReader::open(&set.parts)?;
        let primary = set.parts[0].clone();
        return Ok(Source { len: mr.len(), reader: Box::new(mr), set: Some(set), primary });
    }
    let f = File::open(path).ctx(|| format!("open {}", path.display()))?;
    let len = f.metadata().ctx(|| format!("stat {}", path.display()))?.len();
    Ok(Source { reader: Box::new(f), len, set: None, primary: path.to_path_buf() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn multireader_reads_across_parts_and_seeks() {
        let d = tempfile::tempdir().unwrap();
        let mut paths = vec![];
        for (i, chunk) in [&b"hello "[..], b"multi", b"part world"].iter().enumerate() {
            let p = d.path().join(format!("f.{:03}", i + 1));
            File::create(&p).unwrap().write_all(chunk).unwrap();
            paths.push(p);
        }
        let mut mr = MultiReader::open(&paths).unwrap();
        let mut s = String::new();
        mr.read_to_string(&mut s).unwrap();
        assert_eq!(s, "hello multipart world");
        mr.seek(SeekFrom::Start(4)).unwrap();
        let mut b = [0u8; 6];
        mr.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"o mult");
        assert_eq!(mr.seek(SeekFrom::End(-5)).unwrap(), 16);
    }
}
