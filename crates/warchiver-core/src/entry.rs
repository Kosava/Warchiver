/// What an archive member is. Only `File`, `Dir` and (policy permitting)
/// `Symlink` are ever materialised on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Hardlink,
    /// devices, fifos, sockets, pax headers, ...
    Other,
}

/// One archive member, as reported by the archive (i.e. **untrusted** text).
#[derive(Debug, Clone)]
pub struct Entry {
    /// Raw path from the archive. Never join this to a filesystem path
    /// directly – go through [`crate::safety::sanitize_entry_path`].
    pub path: String,
    pub kind: EntryKind,
    pub size: Option<u64>,
    pub compressed_size: Option<u64>,
    /// Unix seconds (UTC).
    pub modified: Option<i64>,
    pub mode: Option<u32>,
    pub encrypted: bool,
    pub link_target: Option<String>,
}

impl Entry {
    pub fn new(path: impl Into<String>, kind: EntryKind) -> Self {
        Entry {
            path: path.into(),
            kind,
            size: None,
            compressed_size: None,
            modified: None,
            mode: None,
            encrypted: false,
            link_target: None,
        }
    }
}
