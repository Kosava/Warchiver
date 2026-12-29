//! Rewrite a plain ZIP next to the original and verify before replacing it.
use super::*;
use crate::{extract::verify, multipart, safety::sanitize_entry_path, Limits};

fn unchanged(before: &std::fs::Metadata, after: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if before.dev() != after.dev()
            || before.ino() != after.ino()
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
        {
            return false;
        }
    }
    before.len() == after.len() && before.modified().ok() == after.modified().ok()
}

/// Add top-level files or directories and remove exact paths (including descendants).
pub fn edit_zip(
    path: &Path,
    add: &[PathBuf],
    remove: &[String],
    sink: &dyn ProgressSink,
    cancel: &CancelToken,
) -> Result<()> {
    cancel.check()?;
    if add.is_empty() && remove.is_empty() {
        return Err(Error::InvalidInput("empty edit".into()));
    }
    let before = std::fs::symlink_metadata(path).ctx(|| path.display().to_string())?;
    if !before.is_file() || multipart::detect(path)?.is_some() {
        return Err(Error::Unsupported("edit a single, regular ZIP file".into()));
    }
    let original = path.canonicalize().ctx(|| "resolve archive".into())?;
    let dir = original
        .parent()
        .ok_or_else(|| Error::InvalidInput("missing parent".into()))?;
    let limits = Limits::default();
    let mut zip = zip::ZipArchive::new(File::open(path).ctx(|| path.display().to_string())?)?;
    if zip.offset() != 0 || zip.len() as u64 > limits.max_entries {
        return Err(Error::Unsupported("embedded or oversized ZIP".into()));
    }
    let mut deleted = HashSet::new();
    for target in remove {
        let key = sanitize_entry_path(target, &limits)?;
        if key.as_os_str().is_empty() {
            return Err(Error::InvalidInput("empty selection".into()));
        }
        deleted.insert(key);
    }
    let mut found = HashSet::new();
    let mut roots = HashSet::new();
    let mut retained = Vec::new();
    for i in 0..zip.len() {
        cancel.check()?;
        let f = zip.by_index_raw(i)?;
        if f.encrypted() {
            return Err(Error::Unsupported("encrypted ZIP editing".into()));
        }
        let name = f.name()?;
        let key = sanitize_entry_path(&name, &limits)?;
        if key.as_os_str().is_empty() || key.to_string_lossy() != name.trim_end_matches('/') {
            return Err(Error::Unsupported("ambiguous ZIP entry path".into()));
        }
        let mut keep = true;
        for part in key.ancestors().filter(|p| deleted.contains(*p)) {
            found.insert(part.to_owned());
            keep = false;
        }
        if keep {
            roots.insert(name.split('/').next().unwrap_or_default().to_owned());
            retained.push(i);
        }
    }
    if found != deleted {
        return Err(Error::InvalidInput("selection no longer exists".into()));
    }
    let mut items = Vec::new();
    let opts = CreateOptions {
        format: crate::ArchiveFormat::Zip,
        ..Default::default()
    };
    for input in add {
        cancel.check()?;
        let name = input
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| Error::InvalidInput("invalid input name".into()))?;
        if !roots.insert(name.to_owned()) {
            return Err(Error::InvalidInput(format!("already exists: {name}")));
        }
        let source = input.canonicalize().ctx(|| input.display().to_string())?;
        if original.starts_with(&source) {
            return Err(Error::InvalidInput(
                "cannot add the archive or its parent".into(),
            ));
        }
        let n = items.len();
        collect(input, name.into(), &opts, &original, &mut items, 0)?;
        if items.len() == n {
            return Err(Error::InvalidInput(format!("nothing to add: {name}")));
        }
    }
    for item in &items {
        if sanitize_entry_path(&item.rel, &limits)?.to_string_lossy() != item.rel {
            return Err(Error::InvalidInput(item.rel.clone()));
        }
    }
    let mut tmp = tempfile::Builder::new()
        .suffix(".zip")
        .tempfile_in(dir)
        .ctx(|| "temporary ZIP".into())?;
    let mut writer = zip::ZipWriter::new(tmp.as_file_mut());
    writer.set_raw_comment(zip.comment().into())?;
    for &i in &retained {
        cancel.check()?;
        writer.raw_copy_file(zip.by_index_raw(i)?)?;
    }
    let mut state = State {
        sink,
        cancel,
        progress: Progress::default(),
        start: Instant::now(),
        last: Instant::now(),
    };
    append_zip(&mut writer, &items, None, None, &mut state)?;
    writer.finish()?;
    let expected = retained.len() + items.len();
    if zip::ZipArchive::new(tmp.reopen().ctx(|| "reopen ZIP".into())?)?.len() != expected {
        return Err(Error::Corrupt("ZIP entry count changed".into()));
    }
    verify(tmp.path(), None, &limits, sink, cancel)?;
    let mut permissions = before.permissions();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        permissions.set_mode(permissions.mode() & 0o777);
    }
    tmp.as_file()
        .set_permissions(permissions)
        .ctx(|| "preserve ZIP permissions".into())?;
    tmp.as_file().sync_all().ctx(|| "sync ZIP".into())?;
    cancel.check()?;
    if !unchanged(
        &before,
        &std::fs::symlink_metadata(path).ctx(|| "check ZIP".into())?,
    ) {
        return Err(Error::InvalidInput("archive changed while editing".into()));
    }
    tmp.persist(path)
        .map_err(|e| Error::io("replace ZIP", e.error))?;
    Ok(())
}
