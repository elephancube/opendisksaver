//! The process-wide Recycle Bin executor (spec 10.2), shared by the action pipeline and undo.
//!
//! `WinRecycleBin` owns an STA thread and must exist once per process, so every user of the
//! Recycle Bin goes through the Tauri-managed [`RecycleService`]. The executor is created on
//! first use: launches that never recycle or restore do not start the thread.

use std::sync::{Arc, OnceLock};

use ods_core::recycle::RecycleBin;

/// Tauri-managed owner of this process's [`RecycleBin`].
pub struct RecycleService {
    bin: OnceLock<Result<Arc<dyn RecycleBin>, String>>,
}

impl RecycleService {
    /// A service that creates the platform executor on first use.
    pub fn new() -> Self {
        Self {
            bin: OnceLock::new(),
        }
    }

    /// A service backed by `bin` (tests).
    #[cfg(test)]
    pub fn with_bin(bin: Arc<dyn RecycleBin>) -> Self {
        let s = Self::new();
        let _ = s.bin.set(Ok(bin));
        s
    }

    /// The executor, or why it is unavailable (startup failure, unsupported platform). The
    /// result of the first attempt is kept.
    pub fn get(&self) -> Result<Arc<dyn RecycleBin>, String> {
        self.bin.get_or_init(create).clone()
    }
}

impl Default for RecycleService {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
fn create() -> Result<Arc<dyn RecycleBin>, String> {
    ods_win::recycle::WinRecycleBin::new()
        .map(|b| Arc::new(b) as Arc<dyn RecycleBin>)
        .map_err(|e| {
            tracing::error!(error = %e, "Recycle Bin executor unavailable");
            e.to_string()
        })
}

#[cfg(not(windows))]
fn create() -> Result<Arc<dyn RecycleBin>, String> {
    Err("the Recycle Bin is not supported on this platform yet".into())
}
