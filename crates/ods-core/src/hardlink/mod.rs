//! Replacing a duplicate file with a hardlink to the kept copy (§8.3), its crash recovery and
//! its undo. OS-independent: the platform supplies [`HardlinkOps`] (Windows:
//! `ods_win::hardlink`); [`mock::MockLinkFs`] is an in-memory implementation for tests. The
//! pipeline integration (selection, preview, batches, journal) is
//! [`pipeline::hardlink`](crate::pipeline::hardlink).
//!
//! Terms: **A** is the file to keep, **B** the duplicate to replace, **T** B's temporary name
//! (same folder, `<B's name>.ods-hl-<16 hex digits>`, see [`temp_name`]).
//!
//! # Safeguards (all mandatory, §8.3)
//!
//! Selection excludes what the scan already shows; re-validation (attribute-only opens of A and
//! B, all their names against the denylist and the sync folders) and [`check_pair`] — run on
//! the facts read from the **held handles** — refuse the rest, each with its own reason
//! ([`HardlinkRefusal`]):
//!
//! - same NTFS volume as the scan (volume serial, file system name `NTFS`, stable file ids);
//! - no sync folder (registered or not) and no cloud markers, the denylist on **every** name of
//!   both files;
//! - B has exactly one link (otherwise nothing is freed); A has fewer than [`MAX_LINKS`], and
//!   no more names than re-validation saw (plus the links this operation added): a name A
//!   gained after its names were checked against the denylist and the sync folders is refused
//!   (`keepChanged`);
//! - neither file encrypted (EFS), `OFFLINE`, a reparse point, or carrying alternate data
//!   streams or extended attributes (EAs);
//! - same owner, same DACL and same mandatory integrity label (see [`SecurityInfo`] for the
//!   comparison);
//! - both files unchanged since the scan (file id, size, last write time, final path), and
//!   A and B not already the same file;
//! - names Win32 would alter are refused at selection;
//! - **byte-by-byte comparison** of A and B through the held handles right before the relink
//!   (hashes from duplicate detection are never trusted for this).
//!
//! # Step sequence and journal points
//!
//! Per batch the pipeline writes the intents first (flushed): B's path, identity and size,
//! `related` = A's path, and the [`HardlinkRecord`] with A's identity and **T's full path**,
//! chosen before anything runs. Then per item ([`replace_one`]):
//!
//! 1. Open A (`READ_DATA | READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE`, share READ only) and
//!    B (same plus `DELETE`, share READ only) — nobody can write, rename or delete either file
//!    from here on ([`HardlinkOps::open_pair`]). A file opened for writing by someone else
//!    fails here: skipped as `inUse`.
//! 2. [`check_pair`] on the handles' facts, then compare every byte through the handles.
//! 3. Journal step [`HardlinkStep::Rename`] (flushed) → rename B to T **through B's handle**
//!    (`FileRenameInfo`, never replacing).
//! 4. Journal step [`HardlinkStep::Link`] (flushed) → create the name B as a link to A
//!    through A's handle, in the folder held open since step 1 (Windows: `FileLinkInformation`
//!    relative to that folder's handle, so a junction retargeted meanwhile cannot redirect
//!    it), then verify that B now names A's file (file id, volume, final path, link count ≥
//!    2). On failure: roll back (below).
//! 5. Journal step [`HardlinkStep::Recycle`] (flushed) → close both handles → send T to the
//!    Recycle Bin through the platform's [`RecycleBin`] with T's identity checked right before
//!    the move (B's file id, size and last write time, T's final path). Never deleted
//!    permanently. If T cannot be recycled: roll back.
//! 6. The result line records the Recycle Bin id of T (undo needs it).
//!
//! **Rollback** ([`HardlinkStep::Rollback`] journaled first): if the name B exists and names
//! A's file, that name is removed ([`HardlinkOps::remove_link`]: only a name of a file with at
//! least two links whose size and last write time are still A's, checked on the deleting
//! handle, so no data and no edit can be lost); then T is renamed back to B (through the held
//! handle, or [`HardlinkOps::rename_file`] which checks T's file id on its handle). After the
//! handles were closed (a failed recycle), T is inspected **first**: only if T still is B's
//! file is anything touched; if T is gone while B names A's file, the Recycle Bin moved T
//! despite reporting a failure — the replacement is left as it is
//! ([`failure::RECYCLE_UNCONFIRMED`]); anything else is left alone for recovery. If the
//! rollback itself fails, the item is journaled as failed with `rollbackFailed` and left to
//! recovery; T keeps B's data in any case.
//!
//! # Recovery of interrupted items ([`recover`])
//!
//! A crash (or kill) can stop an item between any two steps. Recovery does not rely on which
//! step lines made it to disk: it inspects the file system (attribute-only) and compares file
//! ids with the record (B's original file id is also T's, since a rename keeps the id):
//!
//! | name B           | name T              | state                        | recovery |
//! | ---------------- | ------------------- | ---------------------------- | -------- |
//! | B's file         | absent / not B's    | not started or rolled back   | nothing ([`RecoveryState::Untouched`]) |
//! | absent           | B's file            | renamed, not linked          | rename T → B ([`RecoveryState::RenamedBack`]) |
//! | A's file         | B's file            | linked, T not recycled       | remove the name B (A's file keeps its other names) if A's file is unchanged, rename T → B ([`RecoveryState::RolledBack`]; edited since: `linkedFileChanged`) |
//! | A's file         | absent / not B's    | replacement done             | nothing ([`RecoveryState::Completed`]) |
//! | absent           | absent / not B's    | unknown (user deleted B?)    | nothing ([`RecoveryState::Unresolved`]) |
//! | another file     | any                 | B replaced by someone        | nothing ([`RecoveryState::Unresolved`]) |
//!
//! So an interrupted replacement is always **rolled back** to the state before it (never
//! completed forward): the user sees the original file again and can repeat the operation. The
//! same table completes an interrupted **undo** (its end state is the same "B is B's file").
//! The candidates are the hardlink items of real runs whose intent has no result or whose
//! result is a failure, and that have no recovery line yet — or whose last recovery line is
//! an unresolved state with a **transient** cause ([`RecoveryState::is_retryable`]: the volume
//! was unavailable, a check, rename or unlink failed), which is retried at every start and on
//! request
//! ([`JournalIndex::hardlink_recovery_candidates`](crate::journal::JournalIndex::hardlink_recovery_candidates)).
//! Definitive states (`missing`, `replaceChanged`, `linkedFileChanged`, `lastLink`,
//! `recordInvalid`) are final: the history shows T's path so the user can restore it by
//! hand, and retention keeps the journal file. Each attempt is journaled (`hardlinkRecovery`
//! line; the last one counts). Running it again is harmless (every decision is taken from the
//! current state).
//!
//! Residual window: a crash after T was recycled but before the result line was written
//! leaves a "completed" item without its Recycle Bin id, so it cannot be undone from history
//! (T, named `<B>.ods-hl-…`, can still be restored by hand from the Recycle Bin).
//!
//! # Undo ([`undo_one`])
//!
//! Restores B as an **independent file with its content from before the replacement**. Only
//! when everything still is as the replacement left it:
//!
//! 1. the name B names A's file, which has at least two links (another name keeps the data)
//!    and whose size and last write time are those recorded at replacement — if the shared
//!    file was edited since, undo is refused (`linkedFileChanged`): B would silently lose those
//!    edits (they stay visible at A's name, but the user may have made them through B);
//! 2. T's name is free (or holds B's file already, e.g. restored by hand);
//! 3. journal [`HardlinkStep::UndoRestore`] → restore T from the Recycle Bin to its own (temp)
//!    location, never overwriting; verify T is B's file with the recorded size and time;
//! 4. journal [`HardlinkStep::UndoUnlink`] → remove the name B (same check as rollback);
//! 5. journal [`HardlinkStep::UndoRename`] → rename T → B.
//!
//! If T is no longer in the Recycle Bin, undo is refused (`notInRecycleBin`): it never copies
//! A's content into a new file on its own (that would need new space and silently change the
//! file's identity, times and security; the user can copy the file by hand). An interrupted
//! undo is completed by recovery (same table).
//!
//! # Security comparison
//!
//! After the replacement B's name shows A's security descriptor (one file, one descriptor).
//! [`SecurityInfo`] holds the owner SID, the DACL's ACEs exactly as stored (type, flags —
//! including `INHERITED_ACE` —, mask, SID) and whether the DACL is protected from inheritance.
//! The pair is accepted only if these are byte-identical. Consequences, deliberately
//! conservative: two files in different folders whose inherited ACEs have the same content
//! compare equal (the ACEs are identical bytes); an explicit ACE never equals an inherited one
//! with the same rights; a null DACL equals only a null DACL; ACE order matters. The mandatory
//! integrity label ACEs (from the SACL, readable with `READ_CONTROL`) must be identical too (a
//! low-integrity process may write one file but not the other). The group SID and the rest
//! of the SACL (auditing) are not compared (they do not grant access). Residual risk: later
//! permission changes propagated from **either** parent folder now apply to the shared file.
//!
//! B's own attributes (read-only, hidden …), timestamps and any other per-file metadata are
//! A's after the replacement; the preview says so ([`HardlinkWarning::AttributesReplaced`](crate::pipeline::HardlinkWarning::AttributesReplaced)).

pub mod mock;
mod recovery;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::attrs::FileAttrs;
use crate::canon::CanonicalPath;
use crate::journal::Outcome;
use crate::model::{FileTime, FsId};
use crate::pipeline::{Expected, ObserveError, Observed, SkipCode, check_observed_with};
use crate::recycle::{BatchItem, ItemIdentity, RecycleBin, RestoreCheck, RestoreError, StopReason};
use crate::scan::CancelToken;

pub use recovery::{RETRYABLE_REASONS, RecoveryState, recover};

/// Most links `CreateHardLinkW` allows per file on NTFS: A must have fewer before a link is
/// added.
pub const MAX_LINKS: u32 = 1023;

/// Marker in temporary names: `<B's name>.ods-hl-<16 hex digits>`.
pub const TEMP_TAG: &str = ".ods-hl-";

/// Longest file name (UTF-16 units) on NTFS.
const MAX_NAME: usize = 255;

/// The temporary name of a file called `name` (same folder): `<name>.ods-hl-<suffix as 16 hex
/// digits>`, or `ods-hl-<suffix>` when the long form would exceed the 255-unit name limit.
/// Recognizable in the Recycle Bin, never altered by Win32 path parsing (it ends in a hex
/// digit), and practically unique (a collision only fails the rename: it never replaces).
pub fn temp_name(name: &str, suffix: u64) -> String {
    let long = format!("{name}{TEMP_TAG}{suffix:016x}");
    if long.encode_utf16().count() <= MAX_NAME {
        long
    } else {
        format!("{}{suffix:016x}", &TEMP_TAG[1..])
    }
}

/// A random suffix for [`temp_name`] (not cryptographic: uniqueness only).
pub fn random_suffix() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    h.write_u32(std::process::id());
    if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        h.write_u128(d.as_nanos());
    }
    h.finish()
}

// ---------------------------------------------------------------------------------------------
// Journal vocabulary
// ---------------------------------------------------------------------------------------------

/// What the journal keeps about one replacement (in the intent of `hardlinkReplace` items and,
/// copied, of `hardlinkUndo` items): enough to recover an interrupted item from the file
/// system state alone and to undo it (§8.3, §10.4).
///
/// Compatibility: journals outlive versions (recovery reads records of earlier launches).
/// Unknown fields are ignored when reading, and **every field added after the first release
/// must be optional** (`Option` with `#[serde(default, skip_serializing_if =
/// "Option::is_none")]`, or `#[serde(default)]`), so that older lines still parse and
/// remain recoverable. The fields below without a default are the original set and must
/// never be removed or renamed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkRecord {
    /// A: the kept file's display path.
    pub keep_path: String,
    /// A's canonical path (journal form), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_canonical: Option<String>,
    /// A's file id.
    pub keep_fs_id: FsId,
    /// B's file id before the replacement (afterwards T's: a rename keeps the id).
    pub replace_fs_id: FsId,
    /// Volume serial of both files.
    pub volume_serial: u64,
    /// T: B's temporary name (full display path, same folder).
    pub temp_path: String,
    /// T's canonical path (journal form), if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temp_canonical: Option<String>,
    /// Size of both files at scan time.
    pub size: u64,
    /// B's last write time at scan time (T keeps it).
    pub replace_modified: FileTime,
    /// A's last write time at scan time (B's name shows it after the replacement).
    pub keep_modified: FileTime,
    /// Content hash from duplicate detection, if given (informational: never trusted for the
    /// replacement itself, which compares bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
}

/// A step a hardlink item is about to take; journaled (flushed) before the step runs.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HardlinkStep {
    /// Rename B to T through B's handle.
    Rename,
    /// Create the name B as a link to A.
    Link,
    /// Send T to the Recycle Bin.
    Recycle,
    /// Undo what was done of this item (remove the new link B, rename T back to B).
    Rollback,
    /// Undo: restore T from the Recycle Bin.
    UndoRestore,
    /// Undo: remove the name B (a link to A).
    UndoUnlink,
    /// Undo: rename T back to B.
    UndoRename,
    /// A step written by a newer version.
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------------------------
// Facts and refusals
// ---------------------------------------------------------------------------------------------

/// Owner and DACL of a file, normalized for comparison (see the
/// [module docs](self#security-comparison)).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecurityInfo {
    /// Owner SID (binary).
    pub owner: Vec<u8>,
    /// The DACL's ACEs in order, each exactly as stored (`None`: no DACL, i.e. a null DACL
    /// granting everyone full access).
    pub dacl: Option<Vec<Vec<u8>>>,
    /// The DACL is protected from inheritance (`SE_DACL_PROTECTED`).
    pub dacl_protected: bool,
    /// The mandatory integrity label ACEs of the SACL, each exactly as stored (empty: no
    /// label, i.e. the default medium level).
    pub label: Vec<Vec<u8>>,
}

/// What the platform read about one file through the handle it holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldFile {
    /// Attributes, reparse tag, size, last write time, file id, volume serial, link count and
    /// final path of the handle.
    pub observed: Observed,
    /// File system name of the volume (`NTFS`).
    pub fs_name: String,
    /// Named (alternate) data streams; `None` if they could not be listed.
    pub alternate_streams: Option<u32>,
    /// Size of the extended attributes in bytes (0: none); `None` if it could not be read.
    pub extended_attributes: Option<u32>,
    /// Owner and DACL; `None` if they could not be read.
    pub security: Option<SecurityInfo>,
}

/// Why a pair is not replaced. [`HardlinkRefusal::code`] is the journal's skip reason (the UI
/// translates `hardlink.refusal.<code>`).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HardlinkRefusal {
    /// Not on NTFS.
    NotNtfs,
    /// The two files are on different volumes (or another volume than the scan's).
    DifferentVolume,
    /// A and B already are the same file.
    AlreadyLinked,
    /// B has two or more names: replacing one name frees nothing.
    ReplaceHasLinks,
    /// A already has the most links NTFS allows.
    LinkLimit,
    /// The link count could not be read.
    LinkCountUnknown,
    /// Encrypted (EFS).
    Encrypted,
    /// A reparse point.
    ReparsePoint,
    /// Alternate data streams.
    AlternateStreams,
    /// The data streams could not be listed.
    StreamsUnknown,
    /// Different owners.
    OwnerDiffers,
    /// Different access rights (DACL).
    DaclDiffers,
    /// Owner or DACL could not be read.
    SecurityUnreadable,
    /// The files differ in size.
    SizeDiffers,
    /// The contents differ (byte comparison).
    ContentDiffers,
    /// A file is open for writing (or deleting) by someone else.
    InUse,
    /// The file to keep changed since the scan (identity, size, time, location).
    KeepChanged,
    /// The file to keep no longer exists.
    KeepMissing,
    /// Extended attributes (EAs).
    ExtendedAttributes,
    /// The extended attributes could not be checked.
    ExtendedAttributesUnknown,
    /// Different mandatory integrity labels.
    LabelDiffers,
}

impl HardlinkRefusal {
    /// The stable code written to the journal.
    pub fn code(self) -> &'static str {
        match self {
            Self::NotNtfs => "notNtfs",
            Self::DifferentVolume => "differentVolume",
            Self::AlreadyLinked => "alreadyLinked",
            Self::ReplaceHasLinks => "replaceHasLinks",
            Self::LinkLimit => "linkLimit",
            Self::LinkCountUnknown => "linkCountUnknown",
            Self::Encrypted => "encrypted",
            Self::ReparsePoint => "reparsePoint",
            Self::AlternateStreams => "alternateStreams",
            Self::StreamsUnknown => "streamsUnknown",
            Self::OwnerDiffers => "ownerDiffers",
            Self::DaclDiffers => "daclDiffers",
            Self::SecurityUnreadable => "securityUnreadable",
            Self::SizeDiffers => "sizeDiffers",
            Self::ContentDiffers => "contentDiffers",
            Self::InUse => "inUse",
            Self::KeepChanged => "keepChanged",
            Self::KeepMissing => "keepMissing",
            Self::ExtendedAttributes => "extendedAttributes",
            Self::ExtendedAttributesUnknown => "extendedAttributesUnknown",
            Self::LabelDiffers => "labelDiffers",
        }
    }
}

/// Which file of a pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// A, the file to keep.
    Keep,
    /// B, the file to replace.
    Replace,
}

/// A platform operation, for failure reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HardlinkOp {
    /// Opening a file.
    Open,
    /// Reading facts (attributes, streams, security) from a handle.
    Query,
    /// Reading contents.
    Read,
    /// Renaming.
    Rename,
    /// Creating the link.
    Link,
    /// Removing a name.
    Unlink,
}

/// Errors of [`HardlinkOps`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HardlinkError {
    /// Opening or observing one file of the pair failed.
    #[error("{which:?}: {error:?}")]
    Observe {
        /// Which file.
        which: Which,
        /// What happened.
        error: ObserveError,
    },
    /// A safeguard refused, checked on a handle.
    #[error("refused: {0:?}")]
    Refused(HardlinkRefusal),
    /// The file found is not the expected one (file id, volume, link count or location).
    #[error("not the expected file: {0:?}")]
    Mismatch(SkipCode),
    /// The operation was cancelled.
    #[error("cancelled")]
    Cancelled,
    /// An OS call failed.
    #[error("{op:?} failed with OS error {code:#x}")]
    Os {
        /// Win32 error code / `HRESULT`.
        code: u32,
        /// What was being done.
        op: HardlinkOp,
    },
}

impl HardlinkError {
    fn is_volume_gone(&self) -> bool {
        matches!(
            self,
            Self::Observe {
                error: ObserveError::VolumeGone,
                ..
            }
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Platform interface
// ---------------------------------------------------------------------------------------------

/// The state a shared file (A's) must still have before one of its names is removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkedState {
    /// Size.
    pub size: u64,
    /// Last write time (0: unknown, not compared).
    pub modified: FileTime,
}

impl LinkedState {
    /// A's state as recorded at replacement.
    pub fn of(rec: &HardlinkRecord) -> Self {
        Self {
            size: rec.size,
            modified: rec.keep_modified,
        }
    }

    /// The mismatch code if `o` (size, last write time) differs from this state.
    pub fn check(&self, size: u64, modified: FileTime) -> Result<(), SkipCode> {
        if size != self.size {
            return Err(SkipCode::SizeChanged);
        }
        if self.modified != 0 && modified != self.modified {
            return Err(SkipCode::ModifiedChanged);
        }
        Ok(())
    }
}

/// `true` for the mismatches [`HardlinkOps::remove_link`] reports when the shared file was
/// edited.
pub(crate) fn is_edit_mismatch(e: &HardlinkError) -> bool {
    matches!(
        e,
        HardlinkError::Mismatch(SkipCode::SizeChanged | SkipCode::ModifiedChanged)
    )
}

/// Platform primitives of the hardlink replacement. Implementations must never read file data
/// except in [`HeldPair::contents_equal`], never follow a reparse point in the last component,
/// and never delete data: the only removal is [`HardlinkOps::remove_link`], of a **name** of a
/// file that keeps at least one other name.
pub trait HardlinkOps: Send + Sync {
    /// Opens A (`keep`) and B (`replace`) with write and delete denied to everyone else for as
    /// long as the returned pair lives (Windows: `FILE_SHARE_READ` only; B also with `DELETE`
    /// access, for the rename), without following reparse points, and reads their facts on
    /// those handles. A file someone else has open for writing or deleting fails with
    /// [`HardlinkError::Refused`]`(`[`HardlinkRefusal::InUse`]`)`.
    fn open_pair(
        &self,
        keep: &Path,
        replace: &Path,
    ) -> Result<Box<dyn HeldPair + '_>, HardlinkError>;

    /// Attribute-only look at `path` (never reading data, never following the last
    /// component): `Ok(None)` if nothing has that name.
    fn inspect(&self, path: &Path) -> Result<Option<Observed>, HardlinkError>;

    /// Removes the name `path` if — checked on the handle used to delete it, which denies
    /// writing and deleting to others — it names file `expect` on volume `volume_serial`,
    /// that file has at least two links (so its data stays reachable through another name)
    /// and, if `unchanged` is given, still has that size and last write time (so an edit made
    /// through the name is never silently reverted: [`SkipCode::SizeChanged`] /
    /// [`SkipCode::ModifiedChanged`]). Otherwise [`HardlinkError::Mismatch`] and nothing
    /// changes.
    fn remove_link(
        &self,
        path: &Path,
        expect: FsId,
        volume_serial: u64,
        unchanged: Option<LinkedState>,
    ) -> Result<(), HardlinkError>;

    /// Renames `from` to `to` (never replacing an existing `to`) if — checked on the handle
    /// the rename goes through — `from` names file `expect` on volume `volume_serial`.
    fn rename_file(
        &self,
        from: &Path,
        to: &Path,
        expect: FsId,
        volume_serial: u64,
    ) -> Result<(), HardlinkError>;
}

/// A and B held open by [`HardlinkOps::open_pair`]. Dropping it closes both handles.
pub trait HeldPair {
    /// Facts of A read on its handle at open time.
    fn keep(&self) -> &HeldFile;
    /// Facts of B read on its handle at open time.
    fn replace(&self) -> &HeldFile;
    /// Compares every byte of A and B through the held handles (from offset 0 to the end of
    /// both). `Ok(false)` at the first difference, or if the lengths differ.
    fn contents_equal(&mut self, cancel: &CancelToken) -> Result<bool, HardlinkError>;
    /// Renames B to `temp` through B's handle (never replacing an existing `temp`).
    fn rename_replace(&mut self, temp: &Path) -> Result<(), HardlinkError>;
    /// Creates the name B (the path given to [`HardlinkOps::open_pair`]) as a new link to A.
    fn link(&mut self) -> Result<(), HardlinkError>;
    /// Renames B's file (now at `temp`) back to its original name through B's handle (never
    /// replacing).
    fn rename_back(&mut self) -> Result<(), HardlinkError>;
    /// Closes A's handle early (removing a name of A's file needs `DELETE` access, which A's
    /// share mode denies while it is open).
    fn release_keep(&mut self);
}

// ---------------------------------------------------------------------------------------------
// Checks
// ---------------------------------------------------------------------------------------------

/// What one file of a pair must still be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileExpect {
    /// Display path.
    pub path: String,
    /// Canonical path the handle must resolve to.
    pub canonical: CanonicalPath,
    /// Scan-time state (file id required).
    pub expected: Expected,
}

/// What a pair must still be at execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairExpect {
    /// A.
    pub keep: FileExpect,
    /// B.
    pub replace: FileExpect,
    /// The scan's volume serial.
    pub volume_serial: u64,
    /// Most names A may have: its link count when re-validation checked every name, plus the
    /// links this operation added to it since (`None`: not known, not compared).
    pub keep_links: Option<u32>,
}

fn file_matches(e: &FileExpect, o: &Observed, serial: u64) -> Result<(), SkipCode> {
    if e.expected.fs_id.is_none() {
        return Err(SkipCode::IdentityUnknown);
    }
    check_observed_with(&e.expected, o, serial, true)?;
    match &o.final_path {
        None => Err(SkipCode::PathUnverified),
        Some(p) if p.folded() != e.canonical.folded() => Err(SkipCode::PathChanged),
        Some(_) => Ok(()),
    }
}

/// The reason a pair is refused, from the facts read on the held handles (pure). The order is
/// the module docs' list; the first failing check decides.
pub fn check_pair(e: &PairExpect, keep: &HeldFile, replace: &HeldFile) -> Result<(), String> {
    let refuse = |r: HardlinkRefusal| Err(r.code().to_owned());
    if !keep.fs_name.eq_ignore_ascii_case("NTFS") || !replace.fs_name.eq_ignore_ascii_case("NTFS") {
        return refuse(HardlinkRefusal::NotNtfs);
    }
    let (ko, ro) = (&keep.observed, &replace.observed);
    if ko.volume_serial != ro.volume_serial || ro.volume_serial != Some(e.volume_serial) {
        return refuse(HardlinkRefusal::DifferentVolume);
    }
    for f in [keep, replace] {
        if f.observed.attrs.contains(FileAttrs::ENCRYPTED) {
            return refuse(HardlinkRefusal::Encrypted);
        }
        if f.observed.attrs.contains(FileAttrs::REPARSE_POINT) || f.observed.reparse_tag.is_some() {
            return refuse(HardlinkRefusal::ReparsePoint);
        }
        // Offline (HSM / remote storage): its data may not be local; never read or linked.
        if f.observed.attrs.contains(FileAttrs::OFFLINE) {
            return Err(SkipCode::CloudPlaceholder.code().to_owned());
        }
    }
    file_matches(&e.replace, ro, e.volume_serial).map_err(|c| c.code().to_owned())?;
    if file_matches(&e.keep, ko, e.volume_serial).is_err() {
        return refuse(HardlinkRefusal::KeepChanged);
    }
    if ko.fs_id == ro.fs_id {
        return refuse(HardlinkRefusal::AlreadyLinked);
    }
    match (ro.link_count, ko.link_count) {
        (None, _) | (_, None) => return refuse(HardlinkRefusal::LinkCountUnknown),
        (Some(n), _) if n != 1 => return refuse(HardlinkRefusal::ReplaceHasLinks),
        (_, Some(n)) if n >= MAX_LINKS => return refuse(HardlinkRefusal::LinkLimit),
        // A gained a name after re-validation checked all of its names.
        (_, Some(n)) if e.keep_links.is_some_and(|max| n > max) => {
            return refuse(HardlinkRefusal::KeepChanged);
        }
        _ => {}
    }
    match (keep.alternate_streams, replace.alternate_streams) {
        (Some(0), Some(0)) => {}
        (None, _) | (_, None) => return refuse(HardlinkRefusal::StreamsUnknown),
        _ => return refuse(HardlinkRefusal::AlternateStreams),
    }
    match (keep.extended_attributes, replace.extended_attributes) {
        (Some(0), Some(0)) => {}
        (None, _) | (_, None) => return refuse(HardlinkRefusal::ExtendedAttributesUnknown),
        _ => return refuse(HardlinkRefusal::ExtendedAttributes),
    }
    match (&keep.security, &replace.security) {
        (Some(a), Some(b)) => {
            if a.owner != b.owner {
                return refuse(HardlinkRefusal::OwnerDiffers);
            }
            if a.dacl != b.dacl || a.dacl_protected != b.dacl_protected {
                return refuse(HardlinkRefusal::DaclDiffers);
            }
            if a.label != b.label {
                return refuse(HardlinkRefusal::LabelDiffers);
            }
        }
        _ => return refuse(HardlinkRefusal::SecurityUnreadable),
    }
    if ko.size != ro.size {
        return refuse(HardlinkRefusal::SizeDiffers);
    }
    Ok(())
}

/// `true` if `o` is file `id` on volume `serial`.
pub(crate) fn is_file(o: &Observed, id: FsId, serial: u64) -> bool {
    o.fs_id == Some(id) && o.volume_serial == Some(serial)
}

// ---------------------------------------------------------------------------------------------
// Replacement of one pair
// ---------------------------------------------------------------------------------------------

/// One pair to replace, as journaled.
#[derive(Debug, Clone)]
pub struct ReplaceJob<'a> {
    /// What A and B must still be.
    pub expect: &'a PairExpect,
    /// The journaled record (paths of A and T, identities).
    pub record: &'a HardlinkRecord,
    /// T's canonical path (T must resolve there when it is recycled).
    pub temp_canonical: CanonicalPath,
}

impl ReplaceJob<'_> {
    fn keep_path(&self) -> PathBuf {
        PathBuf::from(&self.expect.keep.path)
    }
    fn replace_path(&self) -> PathBuf {
        PathBuf::from(&self.expect.replace.path)
    }
    fn temp_path(&self) -> PathBuf {
        PathBuf::from(&self.record.temp_path)
    }
}

/// What [`replace_one`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replaced {
    /// The journal outcome of the item.
    pub outcome: Outcome,
    /// Stop the operation after this item.
    pub stop: Option<ReplaceStop>,
}

/// Why the operation must stop after an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceStop {
    /// Writing a step line failed: nothing more may run.
    Journal,
    /// The volume disappeared.
    VolumeGone,
    /// The Recycle Bin refused to recycle (it would have deleted permanently).
    Refused,
    /// The Recycle Bin executor failed.
    Executor(u32),
}

/// Failure message keys (path-free, translated by the UI as `failure.<key>`).
pub mod failure {
    /// Renaming B to its temporary name failed; nothing changed.
    pub const RENAME: &str = "hardlinkRenameFailed";
    /// Creating the link failed; rolled back.
    pub const LINK: &str = "hardlinkLinkFailed";
    /// The new link did not name the kept file; rolled back.
    pub const VERIFY: &str = "hardlinkVerifyFailed";
    /// The temporary file could not be recycled; rolled back.
    pub const RECYCLE: &str = "hardlinkRecycleFailed";
    /// A rollback failed: left to the recovery (the temporary file keeps B's data).
    pub const ROLLBACK: &str = "hardlinkRollbackFailed";
    /// The Recycle Bin reported a failure, but the temporary file is gone and B names the
    /// kept file: the replacement was left as it is (the temporary file is most likely in the
    /// Recycle Bin, without a recorded id, so it cannot be undone from history).
    pub const RECYCLE_UNCONFIRMED: &str = "hardlinkRecycleUnconfirmed";
    /// Reading the contents failed.
    pub const READ: &str = "hardlinkReadFailed";
}

fn skipped(code: &str) -> Outcome {
    Outcome::Skipped {
        reason: code.to_owned(),
    }
}

fn failed(code: u32, key: &str) -> Outcome {
    Outcome::Failed {
        code,
        message: Some(key.to_owned()),
    }
}

fn os_code(e: &HardlinkError) -> u32 {
    match e {
        HardlinkError::Os { code, .. } => *code,
        HardlinkError::Observe {
            error: ObserveError::Other(c),
            ..
        } => *c,
        // E_FAIL
        _ => 0x8000_4005,
    }
}

fn open_refusal(e: &HardlinkError) -> Option<String> {
    Some(match e {
        HardlinkError::Refused(r) => r.code().to_owned(),
        HardlinkError::Mismatch(c) => c.code().to_owned(),
        HardlinkError::Observe {
            which: Which::Keep,
            error,
        } => match error {
            ObserveError::NotFound => HardlinkRefusal::KeepMissing.code().to_owned(),
            ObserveError::AccessDenied => SkipCode::AccessDenied.code().to_owned(),
            ObserveError::VolumeGone => return None,
            ObserveError::Other(_) => SkipCode::ObserveFailed.code().to_owned(),
        },
        HardlinkError::Observe {
            which: Which::Replace,
            error,
        } => match error {
            ObserveError::NotFound => SkipCode::Missing.code().to_owned(),
            ObserveError::AccessDenied => SkipCode::AccessDenied.code().to_owned(),
            ObserveError::VolumeGone => return None,
            ObserveError::Other(_) => SkipCode::ObserveFailed.code().to_owned(),
        },
        HardlinkError::Cancelled | HardlinkError::Os { .. } => return None,
    })
}

/// How a rollback ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RollbackEnd {
    /// B is its original file again.
    Restored,
    /// T is gone and B names A's file: the replacement had in fact completed. Left as is.
    LeftLinked,
}

/// Undoes a partly done replacement: removes the name B if it names A's file, then renames T
/// back to B (through the held handle when there is one). Without the held pair (after a
/// failed recycle) T is inspected first and nothing is touched unless T still is B's file.
fn rollback(
    ops: &dyn HardlinkOps,
    pair: Option<&mut Box<dyn HeldPair + '_>>,
    job: &ReplaceJob<'_>,
) -> Result<RollbackEnd, HardlinkError> {
    let rec = job.record;
    let b = job.replace_path();
    let Some(p) = pair else {
        return rollback_unheld(ops, job);
    };
    // B's handle is held, so T still is B's file.
    match ops.inspect(&b)? {
        None => {}
        Some(o) if is_file(&o, rec.keep_fs_id, rec.volume_serial) => {
            // Removing a name of A's file needs A's handle closed (it denies delete sharing).
            p.release_keep();
            ops.remove_link(
                &b,
                rec.keep_fs_id,
                rec.volume_serial,
                Some(LinkedState::of(rec)),
            )?;
        }
        // Something else took the name B: never touch it; T keeps B's data.
        Some(_) => return Err(HardlinkError::Mismatch(SkipCode::IdentityChanged)),
    }
    p.rename_back()?;
    Ok(RollbackEnd::Restored)
}

/// [`rollback`] with no handle held: T first, then B.
fn rollback_unheld(
    ops: &dyn HardlinkOps,
    job: &ReplaceJob<'_>,
) -> Result<RollbackEnd, HardlinkError> {
    let rec = job.record;
    let (b, t) = (job.replace_path(), job.temp_path());
    let t_obs = ops.inspect(&t)?;
    let b_obs = ops.inspect(&b)?;
    let b_is_a = b_obs
        .as_ref()
        .is_some_and(|o| is_file(o, rec.keep_fs_id, rec.volume_serial));
    match t_obs {
        Some(o) if is_file(&o, rec.replace_fs_id, rec.volume_serial) => {
            match b_obs {
                None => {}
                Some(_) if b_is_a => ops.remove_link(
                    &b,
                    rec.keep_fs_id,
                    rec.volume_serial,
                    Some(LinkedState::of(rec)),
                )?,
                // Something else took the name B: never touch it; T keeps B's data.
                Some(_) => return Err(HardlinkError::Mismatch(SkipCode::IdentityChanged)),
            }
            ops.rename_file(&t, &b, rec.replace_fs_id, rec.volume_serial)?;
            Ok(RollbackEnd::Restored)
        }
        // T was moved after all (the Recycle Bin reported a failure, e.g. it ended without a
        // completion notice): B is a whole file, leave it linked.
        None if b_is_a => Ok(RollbackEnd::LeftLinked),
        // Unknown state: touch nothing, recovery decides later.
        _ => Err(HardlinkError::Mismatch(SkipCode::IdentityChanged)),
    }
}

/// Replaces one pair (see the [module docs](self#step-sequence-and-journal-points)).
/// `step` journals a step line and returns `false` if that failed (the step then does not run
/// and the operation stops). `bin` recycles T; it is never asked to delete permanently.
pub fn replace_one(
    ops: &dyn HardlinkOps,
    bin: &dyn RecycleBin,
    job: &ReplaceJob<'_>,
    step: &mut dyn FnMut(HardlinkStep) -> bool,
    cancel: &CancelToken,
) -> Replaced {
    let done = |outcome: Outcome| Replaced {
        outcome,
        stop: None,
    };
    let rec = job.record;
    if cancel.is_cancelled() {
        return done(Outcome::NotRun {
            reason: crate::journal::NotRunReason::Cancelled,
        });
    }

    // 1. Hold both files.
    let mut pair = match ops.open_pair(&job.keep_path(), &job.replace_path()) {
        Ok(p) => p,
        Err(e) if e.is_volume_gone() => {
            return Replaced {
                outcome: skipped(SkipCode::Missing.code()),
                stop: Some(ReplaceStop::VolumeGone),
            };
        }
        Err(e) => {
            return done(match open_refusal(&e) {
                Some(code) => skipped(&code),
                None => failed(os_code(&e), failure::READ),
            });
        }
    };

    // 2. Safeguards on the handles, then the bytes.
    if let Err(code) = check_pair(job.expect, pair.keep(), pair.replace()) {
        return done(skipped(&code));
    }
    match pair.contents_equal(cancel) {
        Ok(true) => {}
        Ok(false) => return done(skipped(HardlinkRefusal::ContentDiffers.code())),
        Err(HardlinkError::Cancelled) => {
            return done(Outcome::NotRun {
                reason: crate::journal::NotRunReason::Cancelled,
            });
        }
        Err(e) => return done(failed(os_code(&e), failure::READ)),
    }

    // 3. Rename B to T through B's handle.
    if !step(HardlinkStep::Rename) {
        return Replaced {
            outcome: Outcome::NotRun {
                reason: crate::journal::NotRunReason::Aborted,
            },
            stop: Some(ReplaceStop::Journal),
        };
    }
    if let Err(e) = pair.rename_replace(&job.temp_path()) {
        return done(failed(os_code(&e), failure::RENAME));
    }

    // 4. Link B to A, then verify what the name B is now.
    if !step(HardlinkStep::Link) {
        // Journal broken before linking: put B back (nothing else happened to the item).
        let mut r = roll_back(ops, Some(&mut pair), job, step, 0x8000_4005, failure::LINK);
        r.stop = Some(ReplaceStop::Journal);
        if matches!(&r.outcome, Outcome::Failed { message, .. } if message.as_deref() == Some(failure::LINK))
        {
            r.outcome = Outcome::NotRun {
                reason: crate::journal::NotRunReason::Aborted,
            };
        }
        return r;
    }
    if let Err(e) = pair.link() {
        return roll_back(ops, Some(&mut pair), job, step, os_code(&e), failure::LINK);
    }
    let linked = match ops.inspect(&job.replace_path()) {
        Ok(Some(o)) => {
            is_file(&o, rec.keep_fs_id, rec.volume_serial)
                && o.link_count.is_some_and(|n| n >= 2)
                && o.final_path
                    .as_ref()
                    .is_some_and(|p| p.folded() == job.expect.replace.canonical.folded())
        }
        _ => false,
    };
    if !linked {
        return roll_back(
            ops,
            Some(&mut pair),
            job,
            step,
            0x8000_4005,
            failure::VERIFY,
        );
    }

    // 5. Recycle T (handles closed first: the shell must open T for deleting).
    if !step(HardlinkStep::Recycle) {
        let mut r = roll_back(
            ops,
            Some(&mut pair),
            job,
            step,
            0x8000_4005,
            failure::RECYCLE,
        );
        r.stop = Some(ReplaceStop::Journal);
        return r;
    }
    drop(pair);
    let item = BatchItem {
        path: job.temp_path(),
        identity: Some(ItemIdentity {
            expected: job.expect.replace.expected,
            volume_serial: rec.volume_serial,
            fs_id_stable: true,
            canonical: job.temp_canonical.clone(),
        }),
    };
    // A fresh token: once linked, the item is finished (or rolled back), never left half-way
    // by a cancel.
    let report = bin.recycle(std::slice::from_ref(&item), &CancelToken::new());
    let stop = match report.stop {
        None | Some(StopReason::Cancelled) => None,
        Some(StopReason::Refused) => Some(ReplaceStop::Refused),
        Some(StopReason::VolumeGone) => Some(ReplaceStop::VolumeGone),
        Some(StopReason::Failed { code }) => Some(ReplaceStop::Executor(code)),
    };
    match report.outcomes.into_iter().next() {
        Some(o @ Outcome::Succeeded { .. }) => Replaced { outcome: o, stop },
        other => {
            // Not recycled: put B back.
            let (code, skip) = match other {
                Some(Outcome::Skipped { reason }) => (0, Some(reason)),
                Some(Outcome::Failed { code, .. }) => (code, None),
                _ => (0x8000_4005, None),
            };
            let mut r = roll_back(ops, None, job, step, code, failure::RECYCLE);
            if let (Some(reason), Outcome::Failed { message, .. }) = (skip, &r.outcome)
                && message.as_deref() == Some(failure::RECYCLE)
            {
                r.outcome = Outcome::Skipped { reason };
            }
            r.stop = r.stop.or(stop);
            r
        }
    }
}

/// Journals [`HardlinkStep::Rollback`] and rolls back. The outcome is a failure with `key`
/// if the rollback succeeded, with [`failure::ROLLBACK`] if it did not.
fn roll_back(
    ops: &dyn HardlinkOps,
    pair: Option<&mut Box<dyn HeldPair + '_>>,
    job: &ReplaceJob<'_>,
    step: &mut dyn FnMut(HardlinkStep) -> bool,
    code: u32,
    key: &str,
) -> Replaced {
    // The rollback runs even if its step line could not be written: leaving B missing would be
    // worse, and the intent already names T for recovery.
    let journaled = step(HardlinkStep::Rollback);
    let stop = (!journaled).then_some(ReplaceStop::Journal);
    match rollback(ops, pair, job) {
        Ok(RollbackEnd::Restored) => Replaced {
            outcome: failed(code, key),
            stop,
        },
        Ok(RollbackEnd::LeftLinked) => Replaced {
            outcome: failed(code, failure::RECYCLE_UNCONFIRMED),
            stop,
        },
        Err(_) => Replaced {
            outcome: failed(code, failure::ROLLBACK),
            stop,
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Undo of one replacement
// ---------------------------------------------------------------------------------------------

/// Skip reasons of [`undo_one`] (besides [`SkipCode`]s and Recycle Bin reasons).
pub mod undo_skip {
    /// The name B no longer names the kept file.
    pub const REPLACE_CHANGED: &str = "replaceChanged";
    /// The shared file was changed after the replacement.
    pub const LINKED_FILE_CHANGED: &str = "linkedFileChanged";
    /// The name B is the last name of the file (removing it would lose data).
    pub const LAST_LINK: &str = "lastLink";
    /// The temporary name is taken by another file.
    pub const TEMP_OCCUPIED: &str = "tempOccupied";
    /// The restored temporary file is not the recycled copy (or changed).
    pub const TEMP_CHANGED: &str = "tempChanged";
}

/// Maps a [`RestoreError`] to a skip reason / failure.
fn restore_outcome(e: RestoreError) -> Outcome {
    let s = |r: &str| skipped(r);
    match e {
        RestoreError::NotInRecycleBin => s(crate::journal::SKIP_NOT_IN_RECYCLE_BIN),
        RestoreError::Conflict => s(undo_skip::TEMP_OCCUPIED),
        RestoreError::Mismatch => s("mismatch"),
        RestoreError::InvalidId => s("invalidId"),
        RestoreError::VolumeUnavailable => s("volumeUnavailable"),
        RestoreError::PathChanged => s(SkipCode::PathChanged.code()),
        RestoreError::Protected => s("protected"),
        RestoreError::Os { code } => Outcome::Failed {
            code,
            message: crate::journal::failure_key(code).map(str::to_owned),
        },
    }
}

/// Undoes one replacement (see the [module docs](self#undo-undo_one)): `replace_path` is B's
/// display path, `recycle_id` T's Recycle Bin id, `check` where T may be restored to. `step`
/// journals a step line (returns `false` if that failed: nothing more runs).
pub fn undo_one(
    ops: &dyn HardlinkOps,
    bin: &dyn RecycleBin,
    record: &HardlinkRecord,
    replace_path: &Path,
    recycle_id: &str,
    check: &RestoreCheck<'_>,
    step: &mut dyn FnMut(HardlinkStep) -> bool,
) -> Outcome {
    let (keep, orig, serial) = (
        record.keep_fs_id,
        record.replace_fs_id,
        record.volume_serial,
    );
    let temp = PathBuf::from(&record.temp_path);
    let fail = |e: &HardlinkError| match e {
        HardlinkError::Mismatch(c) => skipped(c.code()),
        HardlinkError::Refused(r) => skipped(r.code()),
        HardlinkError::Observe { error, .. } => skipped(match error {
            ObserveError::NotFound => SkipCode::Missing.code(),
            ObserveError::AccessDenied => SkipCode::AccessDenied.code(),
            ObserveError::VolumeGone => "volumeUnavailable",
            ObserveError::Other(_) => SkipCode::ObserveFailed.code(),
        }),
        other => Outcome::Failed {
            code: os_code(other),
            message: None,
        },
    };

    // 1. B must still be the shared file, unchanged, with another name.
    match ops.inspect(replace_path) {
        Err(e) => return fail(&e),
        Ok(None) => return skipped(SkipCode::Missing.code()),
        Ok(Some(o)) if !is_file(&o, keep, serial) => {
            return skipped(undo_skip::REPLACE_CHANGED);
        }
        Ok(Some(o)) => {
            if o.link_count.is_none_or(|n| n < 2) {
                return skipped(undo_skip::LAST_LINK);
            }
            if o.size != record.size || o.modified != record.keep_modified {
                return skipped(undo_skip::LINKED_FILE_CHANGED);
            }
        }
    }

    // 2.–3. T back from the Recycle Bin (unless it is already there).
    let restored_already = match ops.inspect(&temp) {
        Err(e) => return fail(&e),
        Ok(None) => false,
        Ok(Some(o)) if is_file(&o, orig, serial) => true,
        Ok(Some(_)) => return skipped(undo_skip::TEMP_OCCUPIED),
    };
    if !restored_already {
        if !step(HardlinkStep::UndoRestore) {
            return Outcome::NotRun {
                reason: crate::journal::NotRunReason::Aborted,
            };
        }
        if let Err(e) = bin.restore(recycle_id, &temp, check) {
            return restore_outcome(e);
        }
    }
    match ops.inspect(&temp) {
        Ok(Some(o))
            if is_file(&o, orig, serial)
                && o.size == record.size
                && (record.replace_modified == 0 || o.modified == record.replace_modified) => {}
        // Left where it was restored to: nothing is lost, B is unchanged.
        Ok(_) => return skipped(undo_skip::TEMP_CHANGED),
        Err(e) => return fail(&e),
    }

    // 4. Remove the name B (A's file keeps its other names).
    if !step(HardlinkStep::UndoUnlink) {
        return Outcome::NotRun {
            reason: crate::journal::NotRunReason::Aborted,
        };
    }
    if let Err(e) = ops.remove_link(replace_path, keep, serial, Some(LinkedState::of(record))) {
        // Edited between the check above and the handle: B keeps the edit; T stays restored
        // (B is unchanged, recovery finds "linked, T present" and refuses for the same reason).
        if is_edit_mismatch(&e) {
            return skipped(undo_skip::LINKED_FILE_CHANGED);
        }
        return fail(&e);
    }

    // 5. T → B.
    if !step(HardlinkStep::UndoRename) {
        // Left to recovery (T present, B missing → renamed back).
        return Outcome::Failed {
            code: 0x8000_4005,
            message: Some(failure::ROLLBACK.to_owned()),
        };
    }
    match ops.rename_file(&temp, replace_path, orig, serial) {
        Ok(()) => Outcome::succeeded(None),
        Err(e) => Outcome::Failed {
            code: os_code(&e),
            message: Some(failure::ROLLBACK.to_owned()),
        },
    }
}
