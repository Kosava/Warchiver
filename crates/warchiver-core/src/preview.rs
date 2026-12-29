//! Read text directly from a member stream. Never open external programs.
use crate::{
    backends::{self, WalkCfg},
    format,
    io_util::open_source,
    CancelToken, EntryKind, Error, Limits, Result,
};
use std::{io::Read, path::Path};

const MAX: u64 = 256 * 1024;

pub fn preview(
    archive: &Path,
    member: &str,
    password: Option<&str>,
    cancel: &CancelToken,
) -> Result<String> {
    cancel.check()?;
    let mut src = open_source(archive)?;
    let fmt = format::detect(&mut *src.reader, &src.primary)?
        .ok_or_else(|| Error::Unsupported("unknown format".into()))?;
    let cfg = WalkCfg {
        password,
        need_data: true,
        input_counter: Default::default(),
    };
    let mut result = None;
    let mut count = 0;
    let limit = Limits::default().max_entries;
    let walk = backends::walk(fmt, src.reader, &src.primary, &cfg, &mut |entry, reader| {
        cancel.check()?;
        count += 1;
        if count > limit {
            return Err(Error::LimitExceeded("too many entries".into()));
        }
        if entry.kind != EntryKind::File
            || entry.path.replace('\\', "/").trim_matches('/') != member
        {
            return Ok(());
        }
        if entry.size.is_some_and(|size| size > MAX) {
            return Err(Error::LimitExceeded(
                "text preview supports files up to 256 KiB".into(),
            ));
        }
        let mut data = Vec::new();
        reader
            .take(MAX + 1)
            .read_to_end(&mut data)
            .map_err(|e| Error::io("preview", e))?;
        if data.len() as u64 > MAX {
            return Err(Error::LimitExceeded(
                "text preview supports files up to 256 KiB".into(),
            ));
        }
        let text = String::from_utf8(data)
            .map_err(|_| Error::Unsupported("preview requires UTF-8 text".into()))?;
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(Error::Unsupported("binary file".into()));
        }
        result = Some(text);
        // Stop the shared streaming walker before decoding any later members.
        Err(Error::Cancelled)
    });
    cancel.check()?;
    if let Some(text) = result {
        return Ok(text);
    }
    walk?;
    Err(Error::InvalidInput("file not found in archive".into()))
}

/// Keep the private directory alive for as long as the nested archive is open.
pub struct NestedArchive {
    _dir: tempfile::TempDir,
    pub path: std::path::PathBuf,
}

pub fn open_nested(
    archive: &Path,
    member: &str,
    password: Option<&str>,
    sink: &dyn crate::ProgressSink,
    cancel: &CancelToken,
) -> Result<NestedArchive> {
    use crate::{extract, ExtractOptions, OverwritePolicy, Selection, SubfolderMode};
    let limits = Limits {
        max_entry_bytes: 512 << 20,
        max_total_bytes: 512 << 20,
        ..Limits::default()
    };
    let rel = crate::safety::sanitize_entry_path(member, &limits)?;
    if rel.as_os_str().is_empty() {
        return Err(Error::InvalidInput("empty member name".into()));
    }
    let mut builder = tempfile::Builder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder
        .prefix("warchiver-")
        .tempdir()
        .map_err(|e| Error::io("private preview directory", e))?;
    let opts = ExtractOptions {
        subfolder: SubfolderMode::Never,
        overwrite: OverwritePolicy::Error,
        password: password.map(str::to_owned),
        limits,
        ..Default::default()
    };
    let summary = extract(
        archive,
        dir.path(),
        &Selection::paths([member]),
        &opts,
        sink,
        cancel,
    )?;
    let path = dir.path().join(rel);
    if summary.files != 1 || !path.is_file() {
        return Err(Error::InvalidInput(
            "expected a single regular archive member".into(),
        ));
    }
    Ok(NestedArchive { _dir: dir, path })
}
