//! Recycle Bin executor for Windows (§10.2): [`WinRecycleBin`] implements
//! [`ods_core::recycle::RecycleBin`].
//!
//! - **Recycle**: `IFileOperation` with `FOFX_RECYCLEONDELETE` on a dedicated STA thread, with
//!   an `IFileOperationProgressSink` that refuses anything the engine would delete permanently
//!   and records the Recycle Bin item of every success (module `fileop` documents the flags).
//! - **Assessment facts**: drive type, `BitBucket` registry settings, policies and current
//!   usage (module `bitbucket`).
//! - **Permanent delete** (per-operation consent only): handle-based deletes with the item's
//!   identity checked on the handle (module `permanent`).
//! - **Restore** (undo): rename of the `$R…` item back to its original path
//!   (module `restore`).
//!
//! Everything runs in the non-elevated UI process (§4.1), so items go to the current user's
//! Recycle Bin.

use std::path::{Path, PathBuf};

use ods_core::recycle::{
    BatchItem, BatchReport, PermanentDeleteConsent, RecycleBin, RestoreCheck, RestoreError,
    StopReason, VolumeBin,
};
use ods_core::scan::CancelToken;

mod bitbucket;
mod fileop;
mod inherit;
mod mapping;
pub(crate) mod path;
mod permanent;
mod restore;
mod sta;

pub use restore::{BinEntry, InfoFile, RECYCLE_BIN_DIR, list_bin, parse_info_file, purge_from_bin};

use sta::{StaError, StaThread};

/// The Windows [`RecycleBin`]. Create one per process and share it; it owns the STA thread.
pub struct WinRecycleBin {
    sta: StaThread,
}

impl std::fmt::Debug for WinRecycleBin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinRecycleBin").finish_non_exhaustive()
    }
}

impl WinRecycleBin {
    /// Starts the executor's STA thread.
    pub fn new() -> std::io::Result<Self> {
        Ok(Self {
            sta: StaThread::spawn("ods-recycle-sta")?,
        })
    }
}

fn sta_failure(n: usize, e: StaError) -> BatchReport {
    tracing::error!(?e, "recycle STA job failed");
    match e {
        // The job never ran: nothing was attempted.
        StaError::Unavailable(hr) => {
            BatchReport::not_run(n, StopReason::Failed { code: hr as u32 })
        }
        // The job panicked part-way: item states are unknown, so none may claim "not run".
        StaError::Panicked => {
            const E_UNEXPECTED: u32 = 0x8000_FFFF;
            BatchReport {
                outcomes: vec![
                    ods_core::journal::Outcome::Failed {
                        code: E_UNEXPECTED,
                        message: Some("executorPanicked".into()),
                    };
                    n
                ],
                stop: Some(StopReason::Failed { code: E_UNEXPECTED }),
            }
        }
    }
}

impl RecycleBin for WinRecycleBin {
    fn volume_bin(&self, volume: &str) -> VolumeBin {
        // SHQueryRecycleBinW is a shell call: run it on the STA as well.
        let v = volume.to_owned();
        self.sta
            .run(move || bitbucket::query_volume_bin(&v))
            .unwrap_or_else(|_| VolumeBin::unknown(volume))
    }

    fn recycle(&self, items: &[BatchItem], cancel: &CancelToken) -> BatchReport {
        let owned = items.to_vec();
        let cancel = cancel.clone();
        self.sta
            .run(move || fileop::recycle_batch(&owned, &cancel))
            .unwrap_or_else(|e| sta_failure(items.len(), e))
    }

    fn delete_permanently(
        &self,
        items: &[BatchItem],
        _consent: PermanentDeleteConsent,
        cancel: &CancelToken,
    ) -> BatchReport {
        permanent::delete_batch(items, cancel)
    }

    fn restore(
        &self,
        recycle_id: &str,
        original: &Path,
        check: &RestoreCheck<'_>,
    ) -> Result<PathBuf, RestoreError> {
        restore::restore(recycle_id, original, check)
    }
}
