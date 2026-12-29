use super::*;
use std::io::Seek;

pub(super) fn publish(
    file: &mut File,
    output: &Path,
    dir: &Path,
    size: u64,
    cancel: &CancelToken,
) -> Result<u32> {
    let name = output
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| Error::InvalidInput("volume names must be UTF-8".into()))?;
    let prefix = format!("{name}.");
    if !crate::multipart::scan_numbered(dir, &prefix, "")?.is_empty() {
        return Err(Error::InvalidInput(format!(
            "numbered files already exist for {name}"
        )));
    }
    let len = file.metadata().ctx(|| "archive size".into())?.len();
    let count = len.div_ceil(size);
    if count > 100_000 {
        return Err(Error::LimitExceeded("more than 100000 volumes".into()));
    }
    file.rewind().ctx(|| "rewind archive".into())?;
    let mut parts = Vec::new();
    let mut buf = vec![0u8; 128 * 1024];
    for i in 1..=count {
        cancel.check()?;
        let path = dir.join(format!("{prefix}{i:03}"));
        let mut part = tempfile::NamedTempFile::new_in(dir).ctx(|| "create volume".into())?;
        let mut left = size.min(len - (i - 1) * size);
        while left > 0 {
            cancel.check()?;
            let n = left.min(buf.len() as u64) as usize;
            file.read_exact(&mut buf[..n])
                .ctx(|| "read compressed data".into())?;
            part.write_all(&buf[..n])
                .ctx(|| format!("write {}", path.display()))?;
            left -= n as u64;
        }
        parts.push((part.into_temp_path(), path));
    }
    // Publish the first volume last. Keep cleanup guards until every rename succeeds.
    let mut published = Vec::new();
    for (tmp, path) in parts.into_iter().rev() {
        cancel.check()?;
        tmp.persist_noclobber(&path)
            .map_err(|e| Error::io(path.display().to_string(), e.error))?;
        published.push(tempfile::TempPath::try_from_path(path).ctx(|| "track volume".into())?);
    }
    for path in published {
        path.keep().map_err(|e| Error::io("keep volume", e.error))?;
    }
    Ok(count as u32)
}
