use crate::backends::{self, WalkCfg};
use crate::entry::Entry;
use crate::error::{Error, Result};
use crate::format::{self, ArchiveFormat};
use crate::io_util::open_source;
use crate::progress::CancelToken;
use crate::safety::Limits;
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub struct ListOptions {
    pub password: Option<String>,
    pub limits: Limits,
}

/// Format of an archive (multipart sets are resolved transparently).
pub fn detect_format(archive: &Path) -> Result<ArchiveFormat> {
    let mut src = open_source(archive)?;
    format::detect(&mut *src.reader, &src.primary)?
        .ok_or_else(|| Error::Unsupported(format!("{} is not a recognised archive", archive.display())))
}

/// List members. zip/7z read only the central directory; tar.* must stream.
pub fn list(archive: &Path, opts: &ListOptions, cancel: &CancelToken) -> Result<Vec<Entry>> {
    let mut src = open_source(archive)?;
    let fmt = format::detect(&mut *src.reader, &src.primary)?
        .ok_or_else(|| Error::Unsupported(format!("{} is not a recognised archive", archive.display())))?;
    let cfg = WalkCfg {
        password: opts.password.as_deref(),
        need_data: false,
        input_counter: Arc::new(AtomicU64::new(0)),
    };
    let mut out = Vec::new();
    backends::walk(fmt, src.reader, &src.primary, &cfg, &mut |e, _| {
        cancel.check()?;
        if out.len() as u64 >= opts.limits.max_entries {
            return Err(Error::LimitExceeded(format!("more than {} entries", opts.limits.max_entries)));
        }
        out.push(e.clone());
        Ok(())
    })?;
    Ok(out)
}
