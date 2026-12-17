//! Action pipeline (§10.1) for Recycle Bin and permanent-delete actions: select → preview →
//! re-validate → batched execute → journal → re-measure.
//!
//! Everything here is OS-independent. The platform supplies three hooks: the
//! [`RecycleBin`](crate::recycle::RecycleBin) executor, a [`Revalidator`] (attribute-only looks
//! at the file system right before each batch) and [`FreeSpace`] (re-measuring). The journal is
//! reached through [`ActionJournal`]. [`mock`] has scriptable implementations of all of them.
//!
//! # 1. Selection ([`Selection`])
//!
//! The user picks node ids of one scan (files or folders), or asks for "every `SafeToDelete`
//! file of rule X" ([`Selection::rules`]). Per item, the first matching gate excludes it, with
//! the reason ([`ExcludeReason`]):
//!
//! - not a node of the scan, the scan root itself, or already acted on (itself or a folder
//!   above it, see [`RemovedNodes`]);
//! - synthetic folder-only rows; verdict `Keep` (denylist, sync folders, cloud placeholders,
//!   with the classification's reason); `OnlineOnlyCandidate` (that action is M4);
//! - `Review` / `Unclassified` reached only through a rule selection (§10.3: those need a
//!   manual pick; picks in [`Selection::nodes`] are manual);
//! - cloud markers, links and not-followed reparse points (never acted on in v1.0: a junction
//!   or volume mount point is not "a folder of files");
//! - defensive re-checks independent of the classification: the denylist over **all** names of
//!   the node known in the tree (hardlinks) and the sync roots;
//! - a path that is not valid Unicode (the journal records display paths; such a path could not
//!   be restored from it).
//!
//! **Folders are one item** (the Recycle Bin moves the whole subtree) and are accepted only if
//! **every** node below them passes the same gates (no `Keep`, no denied name, no sync folder,
//! no cloud marker, no link, nothing already removed). Otherwise the folder is rejected with
//! [`ExcludeReason::FolderNotActionable`] and the first blocking node ([`Blocker`]); the UI then
//! lets the user pick files inside instead. We deliberately do **not** expand a rejected folder
//! into its actionable files on our own: the user asked for "this folder", and silently
//! removing a part of it would leave a half-emptied folder that looks like the action failed,
//! and would act on files the user never looked at individually.
//!
//! Overlaps are merged: a node below an accepted folder is covered by it (counted in
//! [`PreviewSummary::merged`]), and a node picked twice is one item. Two hardlink names of one
//! file are two directory entries and stay two items; their bytes are never counted twice (see
//! freed bytes below).
//!
//! # 2. Preview ([`preview`], [`Preview`])
//!
//! Counts, logical and allocated bytes, and **bytes freed when the Recycle Bin is emptied**:
//! the allocated size of every file with a single name. A file with several hardlink names
//! frees nothing when one name is removed, so such files count 0 and are flagged
//! ([`PreviewWarning::Hardlinks`]); in Walk scans link counts are unknown until re-validation
//! ([`PreviewWarning::LinkCountsUnknown`]). Each item is assessed for the Recycle Bin
//! ([`assess`](crate::recycle::assess), with the folder path-length check fed from the tree);
//! non-recyclable items (including overflow) are excluded at execution unless the user gives
//! [`PermanentDeleteConsent`] for this one operation, which the preview offers only when such
//! items exist. Operations above the bulk thresholds (§10.3; file count over the threshold or
//! logical bytes over the threshold) need a typed confirmation: the file count
//! ([`BulkConfirmation::expected`]). The full item list stays here; the UI pages it
//! ([`Preview::rows`], [`Preview::excluded_page`]).
//!
//! # 3. Re-validation ([`Revalidator`], right before each batch)
//!
//! Per item, through attribute-only opens (never reading data, never recalling a placeholder):
//! still the same type, no new reparse point (a folder replaced by a junction is rejected), no
//! cloud marker, the same volume serial, the same `fs_id` on volumes with stable ids, the same
//! size and last-write time (files), the final path of the opened handle equal to the expected
//! canonical path (an intermediate folder swapped for a junction changes it) and not denied or in
//! a sync root, and for files with two or more links every name from the OS
//! (`FindFirstFileNameW`) checked against the denylist and the sync roots. Folders are compared
//! with the scan **recursively**: the same entries (nothing added, removed or renamed since the
//! scan), every entry passing the same checks. The folder's own last-write time is not
//! compared (directory-entry copies of it are maintained lazily by NTFS); its contents are.
//! Failures skip the item with a [`SkipCode`]; a vanished volume stops the operation. Then the
//! batch's recyclability is assessed again (the bin may have filled up).
//!
//! # 4. Execution ([`execute`])
//!
//! Batches of at most [`BATCH_MAX_ITEMS`] items and [`BATCH_MAX_FILES`] files (folders count
//! their files): large enough to amortize the per-batch journal flushes and the
//! `IFileOperation` call, small enough that re-validation happens shortly before the batch
//! runs and that cancelling takes effect within seconds. Per batch: cancel check →
//! re-validation → journal intents (flushed; a failure aborts before anything runs) → execute
//! only the items of the returned [`PendingBatch`](crate::journal::PendingBatch) that passed →
//! journal results (flushed; a failure stops the operation). Dry runs never call the executor
//! and journal [`Outcome::Simulated`](crate::journal::Outcome::Simulated). Recycle batches run
//! first, then permanent deletes. A vanished volume, a refusal or an executor failure stops the
//! remaining batches.
//!
//! # 5. Re-measure
//!
//! Free space of the scanned volume before and after ([`FreeSpace`]); recycling frees space
//! only when the Recycle Bin is emptied, which the report says
//! ([`ExecutionSummary::recycled_needs_emptying`]).
//!
//! # Removed nodes
//!
//! Scan trees are immutable. Succeeded nodes are reported ([`ExecutionReport::removed`]) and
//! the caller records them in the scan's [`RemovedNodes`]: queries flag a node as removed when
//! it or a folder above it is in the set (the UI strikes it through), and the pipeline refuses
//! to select them again. Totals and verdict aggregates are **not** recomputed (they describe
//! the scan; rescanning refreshes them). This costs one hash lookup per ancestor per row.

mod execute;
pub mod mock;
mod preview;
mod removed;
mod revalidate;
mod select;
#[cfg(test)]
mod tests;

use std::sync::Mutex;

use crate::aggregate::AggregatedTree;
use crate::canon::CanonicalPath;
use crate::cloud::SyncRoots;
use crate::denylist::Denylist;
use crate::journal::{
    ActionKind, EndStatus, IntentItem, Journal, JournalError, OperationHandle, Outcome,
    PendingBatch,
};
use crate::verdict::Classification;

pub use crate::recycle::PermanentDeleteConsent;
pub use execute::{
    ExecProgress, ExecStatus, ExecuteError, ExecuteOptions, ExecutionReport, ExecutionSummary,
    ItemResult, Platform, ResultFilter, SkipCount, SpaceChange, StopCause, Tally, check_execute,
    execute,
};
pub use preview::{
    BulkConfirmation, ExcludeCount, NotRecyclableCount, PlannedItem, Preview, PreviewFilter,
    PreviewOptions, PreviewRow, PreviewSummary, PreviewWarning, normalize_confirmation, preview,
};
pub use removed::RemovedNodes;
pub use revalidate::{
    FreeSpace, ObserveError, Observed, RevalidationFailure, Revalidator, SkipCode, check_observed,
    revalidate_item,
};
pub use select::{
    ActionItem, Blocker, ExcludeReason, Excluded, Expected, Selection, SelectionOutcome, select,
};

/// Most items in one batch.
pub const BATCH_MAX_ITEMS: usize = 1000;
/// Most files in one batch (a folder item counts the files below it, at least 1).
pub const BATCH_MAX_FILES: u64 = 10_000;

/// Everything the pipeline needs to know about one scan.
#[derive(Clone, Copy)]
pub struct ScanContext<'a> {
    /// The aggregated scan tree. Its root node's name is the mount path (`C:\`), so display
    /// paths ([`query::path_of`](crate::query::path_of)) are OS paths.
    pub tree: &'a AggregatedTree,
    /// Verdicts of the tree.
    pub classification: &'a Classification,
    /// Canonical path of the scan root (as used for the classification).
    pub root: &'a CanonicalPath,
    /// The system denylist used for the classification.
    pub denylist: &'a Denylist,
    /// The detected sync folders.
    pub sync_roots: &'a SyncRoots,
    /// Nodes already acted on in this scan.
    pub removed: &'a RemovedNodes,
}

/// The journal as the pipeline uses it: the write-ahead protocol of
/// [`Journal`](crate::journal::Journal) behind `&self`, so a shared, locked journal can be
/// used (the app's journal service, [`Mutex<Journal>`], or [`mock::FaultyJournal`]).
pub trait ActionJournal {
    /// [`Journal::begin_operation`].
    fn begin(&self, kind: ActionKind, dry_run: bool) -> Result<OperationHandle, JournalError>;
    /// [`Journal::write_intents`].
    fn write_intents(
        &self,
        op: &mut OperationHandle,
        items: Vec<IntentItem>,
    ) -> Result<PendingBatch, JournalError>;
    /// [`Journal::write_results`].
    fn write_results(
        &self,
        op: &mut OperationHandle,
        batch: PendingBatch,
        outcomes: Vec<Outcome>,
    ) -> Result<(), JournalError>;
    /// [`Journal::end_operation`].
    fn end(&self, op: OperationHandle, status: EndStatus) -> Result<(), JournalError>;
}

fn lock(m: &Mutex<Journal>) -> Result<std::sync::MutexGuard<'_, Journal>, JournalError> {
    m.lock()
        .map_err(|_| JournalError::Io(std::io::Error::other("journal lock poisoned")))
}

impl ActionJournal for Mutex<Journal> {
    fn begin(&self, kind: ActionKind, dry_run: bool) -> Result<OperationHandle, JournalError> {
        lock(self)?.begin_operation(kind, dry_run)
    }

    fn write_intents(
        &self,
        op: &mut OperationHandle,
        items: Vec<IntentItem>,
    ) -> Result<PendingBatch, JournalError> {
        lock(self)?.write_intents(op, items)
    }

    fn write_results(
        &self,
        op: &mut OperationHandle,
        batch: PendingBatch,
        outcomes: Vec<Outcome>,
    ) -> Result<(), JournalError> {
        lock(self)?.write_results(op, batch, outcomes)
    }

    fn end(&self, op: OperationHandle, status: EndStatus) -> Result<(), JournalError> {
        lock(self)?.end_operation(op, status)
    }
}
