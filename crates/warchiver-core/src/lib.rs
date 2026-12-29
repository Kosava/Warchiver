//! Warchiver core: a UI-agnostic, hostile-input-safe archive engine.
//!
//! Everything that touches untrusted archive bytes lives here, so the Slint UI,
//! the CLI and a future file-manager plugin all share one audited code path.

pub mod backends;
pub mod batch;
pub mod create;
pub mod entry;
pub mod error;
pub mod extract;
pub mod format;
pub mod io_util;
pub mod list;
pub mod multipart;
pub mod progress;
pub mod preview;
#[cfg(feature = "rar")]
mod rar;
pub mod safety;
pub mod tree;
pub mod util;

pub use entry::{Entry, EntryKind};
pub use error::{Error, Result};
pub use extract::{
    extract, ExtractOptions, ExtractSummary, OverwritePolicy, Selection, SubfolderMode,
    SymlinkPolicy,
};
pub use format::ArchiveFormat;
pub use list::{list, ListOptions};
pub use progress::{CancelToken, NullSink, Progress, ProgressSink};
pub use safety::Limits;
