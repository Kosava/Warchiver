use crate::error::{Error, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Default)]
pub struct Progress {
    pub current: String,
    /// Uncompressed bytes written so far.
    pub bytes_done: u64,
    /// Total uncompressed bytes, when the format tells us up front (zip, 7z).
    pub bytes_total: Option<u64>,
    /// Compressed input consumed / total (used for streaming formats like tar.*).
    pub input_done: u64,
    pub input_total: u64,
    pub files_done: u64,
    pub files_total: Option<u64>,
    pub bytes_per_sec: f64,
}

impl Progress {
    /// 0.0..=1.0, or `None` when unknown (UI shows an indeterminate bar).
    pub fn fraction(&self) -> Option<f32> {
        match self.bytes_total {
            Some(t) if t > 0 => Some((self.bytes_done as f64 / t as f64).min(1.0) as f32),
            _ if self.input_total > 0 && self.input_done > 0 => {
                Some((self.input_done as f64 / self.input_total as f64).min(1.0) as f32)
            }
            _ => None,
        }
    }
}

/// Receives throttled progress snapshots (called from the worker thread).
pub trait ProgressSink: Send + Sync {
    fn report(&self, p: &Progress);
}
impl<F: Fn(&Progress) + Send + Sync> ProgressSink for F {
    fn report(&self, p: &Progress) {
        self(p)
    }
}
pub struct NullSink;
impl ProgressSink for NullSink {
    fn report(&self, _: &Progress) {}
}

/// Cooperative cancellation, cheap to clone and share with the UI thread.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);
impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() { Err(Error::Cancelled) } else { Ok(()) }
    }
}
