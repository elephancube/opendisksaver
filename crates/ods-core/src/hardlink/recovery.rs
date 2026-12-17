//! Recovery of interrupted hardlink items; see the
//! [module docs](super#recovery-of-interrupted-items-recover).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{HardlinkError, HardlinkOps, HardlinkRecord, LinkedState, is_edit_mismatch, is_file};
use crate::pipeline::{ObserveError, SkipCode};

/// Unresolved reasons with a transient cause: the item stays a recovery candidate and is
/// tried again (at the next start or on request).
pub const RETRYABLE_REASONS: &[&str] = &[
    "volumeUnavailable",
    "observeFailed",
    "renameFailed",
    "unlinkFailed",
];

/// What the recovery found (and left) for one interrupted item.
///
/// Journals outlive versions: a state written by a newer version reads as
/// [`RecoveryState::Unknown`] (treated as final: this version does not act on it).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RecoveryState {
    /// B is still (or again) its original file; the temporary name is not used. Nothing done.
    Untouched,
    /// B was renamed to its temporary name and not linked yet: renamed back.
    RenamedBack,
    /// B was linked to A while its original file still had the temporary name: the link was
    /// removed and the original renamed back (an interrupted undo ends here too).
    RolledBack,
    /// B is linked to A and the temporary file is gone (recycled): the replacement had
    /// finished. Nothing done.
    Completed,
    /// Left as found: `reason` says why. Transient reasons ([`RETRYABLE_REASONS`]) are tried
    /// again; the others are final and need the user (the temporary file, if any, keeps B's
    /// original data).
    Unresolved {
        /// Reason code (`missing`, `replaceChanged`, `linkedFileChanged`, `lastLink`,
        /// `recordInvalid`; transient: `observeFailed`, `volumeUnavailable`, `renameFailed`,
        /// `unlinkFailed`).
        reason: String,
    },
    /// A state written by a newer version.
    #[serde(other)]
    Unknown,
}

impl RecoveryState {
    fn unresolved(reason: &str) -> Self {
        Self::Unresolved {
            reason: reason.to_owned(),
        }
    }

    /// `true` if the file system now is in a consistent end state (B is a whole file).
    pub fn is_resolved(&self) -> bool {
        !matches!(self, Self::Unresolved { .. })
    }

    /// `true` for an unresolved state with a transient cause: the item is recovered again.
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Unresolved { reason } if RETRYABLE_REASONS.contains(&reason.as_str()))
    }
}

fn observe_reason(e: &HardlinkError) -> &'static str {
    match e {
        HardlinkError::Observe {
            error: ObserveError::VolumeGone,
            ..
        } => "volumeUnavailable",
        _ => "observeFailed",
    }
}

/// The unresolved reason of a failed [`HardlinkOps::remove_link`].
fn unlink_reason(e: &HardlinkError) -> &'static str {
    if is_edit_mismatch(e) {
        // The shared file was edited (through B or A): removing B would hide the edit at B.
        "linkedFileChanged"
    } else if matches!(e, HardlinkError::Mismatch(SkipCode::LinkCountUnknown)) {
        // B is the last name of A's file: removing it would lose that data.
        "lastLink"
    } else {
        "unlinkFailed"
    }
}

/// Recovers one interrupted item from the file system state (see the table in the
/// [module docs](super#recovery-of-interrupted-items-recover)). `replace_path` is B's display
/// path (the item's journal path). Never deletes data: the only removal is the name B when it
/// is a second name of A's file, unchanged since the replacement.
pub fn recover(ops: &dyn HardlinkOps, rec: &HardlinkRecord, replace_path: &Path) -> RecoveryState {
    let serial = rec.volume_serial;
    if rec.temp_path.is_empty() || rec.keep_fs_id == rec.replace_fs_id {
        return RecoveryState::unresolved("recordInvalid");
    }
    let temp = PathBuf::from(&rec.temp_path);
    let b = match ops.inspect(replace_path) {
        Ok(b) => b,
        Err(e) => return RecoveryState::unresolved(observe_reason(&e)),
    };
    let t = match ops.inspect(&temp) {
        Ok(t) => t,
        Err(e) => return RecoveryState::unresolved(observe_reason(&e)),
    };
    let t_is_b = t
        .as_ref()
        .is_some_and(|o| is_file(o, rec.replace_fs_id, serial));
    let b_is_a = b
        .as_ref()
        .is_some_and(|o| is_file(o, rec.keep_fs_id, serial));
    let b_is_b = b
        .as_ref()
        .is_some_and(|o| is_file(o, rec.replace_fs_id, serial));
    match (b.is_some(), b_is_a, b_is_b, t_is_b) {
        // B is its original file: nothing happened (or it was already rolled back).
        (true, false, true, _) => RecoveryState::Untouched,
        // Renamed, not linked.
        (false, _, _, true) => {
            match ops.rename_file(&temp, replace_path, rec.replace_fs_id, serial) {
                Ok(()) => RecoveryState::RenamedBack,
                Err(_) => RecoveryState::unresolved("renameFailed"),
            }
        }
        // Linked, T not recycled: remove the extra name (only if A's file is unchanged),
        // rename T back.
        (true, true, _, true) => {
            if let Err(e) = ops.remove_link(
                replace_path,
                rec.keep_fs_id,
                serial,
                Some(LinkedState::of(rec)),
            ) {
                return RecoveryState::unresolved(unlink_reason(&e));
            }
            match ops.rename_file(&temp, replace_path, rec.replace_fs_id, serial) {
                Ok(()) => RecoveryState::RolledBack,
                Err(_) => RecoveryState::unresolved("renameFailed"),
            }
        }
        // Linked and T gone: the replacement had finished.
        (true, true, _, false) => RecoveryState::Completed,
        (false, _, _, false) => RecoveryState::unresolved("missing"),
        // Another file has the name B: never touched (T, if present, keeps B's data).
        (true, false, false, _) => RecoveryState::unresolved("replaceChanged"),
    }
}
