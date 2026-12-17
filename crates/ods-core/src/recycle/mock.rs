//! Scriptable in-memory [`RecycleBin`] for pipeline and UI tests. Touches no files.
//!
//! ```
//! use std::path::PathBuf;
//! use ods_core::recycle::{RecycleBin, mock::{MockAction, MockRecycleBin}};
//! use ods_core::scan::CancelToken;
//!
//! let bin = MockRecycleBin::new();
//! bin.script("C:/in-use.txt", MockAction::Fail(0x8007_0020));
//! let r = bin.recycle(&[PathBuf::from("C:/a.txt"), PathBuf::from("C:/in-use.txt")], &CancelToken::new());
//! assert!(r.stop.is_none());
//! assert_eq!(bin.recycled().len(), 1);
//! ```

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::{
    BatchReport, PermanentDeleteConsent, RecycleBin, RestoreError, SKIP_NOT_RECYCLABLE, StopReason,
    VolumeBin,
};
use crate::journal::Outcome;
use crate::scan::CancelToken;

/// What the mock does with one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockAction {
    /// Succeeds (the default for unscripted paths).
    Succeed,
    /// Fails with this code; the batch continues.
    Fail(u32),
    /// The OS would delete it permanently: refused, the rest of the batch is not run.
    Refuse,
    /// The volume disappears at this item: it fails, the rest is not run.
    VolumeGone,
    /// Requests cancellation through the given token right before this item (simulates the
    /// user pressing Cancel mid-batch).
    CancelBefore,
}

/// Win32 `ERROR_NOT_READY` as an `HRESULT`, used for [`MockAction::VolumeGone`].
pub const HRESULT_NOT_READY: u32 = 0x8007_0015;

/// One call made to the mock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockCall {
    /// [`RecycleBin::volume_bin`].
    VolumeBin(String),
    /// [`RecycleBin::recycle`] with these items.
    Recycle(Vec<PathBuf>),
    /// [`RecycleBin::delete_permanently`] with these items.
    DeletePermanently(Vec<PathBuf>),
    /// [`RecycleBin::restore`] of this id.
    Restore(String),
}

#[derive(Debug, Default)]
struct State {
    bins: HashMap<String, VolumeBin>,
    script: HashMap<PathBuf, MockAction>,
    /// Recycle id → original path.
    in_bin: HashMap<String, PathBuf>,
    recycled: Vec<PathBuf>,
    deleted: Vec<PathBuf>,
    occupied: HashSet<PathBuf>,
    calls: Vec<MockCall>,
    next_id: u64,
}

/// In-memory [`RecycleBin`].
#[derive(Debug, Default)]
pub struct MockRecycleBin {
    state: Mutex<State>,
}

impl MockRecycleBin {
    /// An empty mock: every volume is [`VolumeBin::unknown`] until set with
    /// [`MockRecycleBin::set_bin`]; every path succeeds until scripted.
    pub fn new() -> Self {
        Self::default()
    }

    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sets the facts returned for `bin.volume`.
    pub fn set_bin(&self, bin: VolumeBin) {
        self.st().bins.insert(bin.volume.clone(), bin);
    }

    /// Scripts what happens to `path`.
    pub fn script(&self, path: impl Into<PathBuf>, action: MockAction) {
        self.st().script.insert(path.into(), action);
    }

    /// Marks `path` as existing (a restore to it conflicts).
    pub fn occupy(&self, path: impl Into<PathBuf>) {
        self.st().occupied.insert(path.into());
    }

    /// Simulates the user emptying the Recycle Bin.
    pub fn empty_bin(&self) {
        self.st().in_bin.clear();
    }

    /// Paths successfully recycled, in order.
    pub fn recycled(&self) -> Vec<PathBuf> {
        self.st().recycled.clone()
    }

    /// Paths permanently deleted, in order.
    pub fn deleted(&self) -> Vec<PathBuf> {
        self.st().deleted.clone()
    }

    /// Recycle ids currently "in the bin".
    pub fn bin_ids(&self) -> Vec<String> {
        let mut v: Vec<_> = self.st().in_bin.keys().cloned().collect();
        v.sort();
        v
    }

    /// All calls so far.
    pub fn calls(&self) -> Vec<MockCall> {
        self.st().calls.clone()
    }

    fn run(&self, items: &[PathBuf], cancel: &CancelToken, recycle: bool) -> BatchReport {
        let mut st = self.st();
        let mut outcomes = Vec::with_capacity(items.len());
        let mut stop = None;
        for p in items {
            if let Some(s) = stop {
                outcomes.push(Outcome::NotRun {
                    reason: StopReason::not_run_reason(s),
                });
                continue;
            }
            let action = st.script.get(p).copied().unwrap_or(MockAction::Succeed);
            if action == MockAction::CancelBefore {
                cancel.cancel();
            }
            if cancel.is_cancelled() {
                stop = Some(StopReason::Cancelled);
                outcomes.push(Outcome::NotRun {
                    reason: StopReason::Cancelled.not_run_reason(),
                });
                continue;
            }
            let o = match action {
                MockAction::Succeed | MockAction::CancelBefore => {
                    if recycle {
                        st.next_id += 1;
                        let id = format!("mock-bin:{}", st.next_id);
                        st.in_bin.insert(id.clone(), p.clone());
                        st.recycled.push(p.clone());
                        Outcome::Succeeded {
                            recycle_id: Some(id),
                        }
                    } else {
                        st.deleted.push(p.clone());
                        Outcome::Succeeded { recycle_id: None }
                    }
                }
                MockAction::Fail(code) => Outcome::Failed {
                    code,
                    message: None,
                },
                MockAction::Refuse if recycle => {
                    stop = Some(StopReason::Refused);
                    Outcome::Skipped {
                        reason: SKIP_NOT_RECYCLABLE.into(),
                    }
                }
                MockAction::Refuse => {
                    st.deleted.push(p.clone());
                    Outcome::Succeeded { recycle_id: None }
                }
                MockAction::VolumeGone => {
                    stop = Some(StopReason::VolumeGone);
                    Outcome::Failed {
                        code: HRESULT_NOT_READY,
                        message: None,
                    }
                }
            };
            outcomes.push(o);
        }
        BatchReport { outcomes, stop }
    }
}

impl RecycleBin for MockRecycleBin {
    fn volume_bin(&self, volume: &str) -> VolumeBin {
        let mut st = self.st();
        st.calls.push(MockCall::VolumeBin(volume.to_owned()));
        st.bins
            .get(volume)
            .cloned()
            .unwrap_or_else(|| VolumeBin::unknown(volume))
    }

    fn recycle(&self, items: &[PathBuf], cancel: &CancelToken) -> BatchReport {
        self.st().calls.push(MockCall::Recycle(items.to_vec()));
        self.run(items, cancel, true)
    }

    fn delete_permanently(
        &self,
        items: &[PathBuf],
        _consent: PermanentDeleteConsent,
        cancel: &CancelToken,
    ) -> BatchReport {
        self.st()
            .calls
            .push(MockCall::DeletePermanently(items.to_vec()));
        self.run(items, cancel, false)
    }

    fn restore(&self, recycle_id: &str, original: &Path) -> Result<PathBuf, RestoreError> {
        let mut st = self.st();
        st.calls.push(MockCall::Restore(recycle_id.to_owned()));
        let Some(orig) = st.in_bin.get(recycle_id).cloned() else {
            return Err(RestoreError::NotInRecycleBin);
        };
        if orig != original {
            return Err(RestoreError::Mismatch);
        }
        if st.occupied.contains(&orig) {
            return Err(RestoreError::Conflict);
        }
        st.in_bin.remove(recycle_id);
        st.occupied.insert(orig.clone());
        Ok(orig)
    }
}
