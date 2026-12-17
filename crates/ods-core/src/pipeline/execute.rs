//! Batched execution with re-validation, journaling and re-measuring (§10.1 steps 3–6); see
//! the [module docs](super#4-execution-execute).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::preview::{Preview, normalize_confirmation};
use super::revalidate::{FreeSpace, RevalidationFailure, Revalidator, SkipCode, revalidate_item};
use super::{ActionJournal, BATCH_MAX_FILES, BATCH_MAX_ITEMS, ScanContext};
use crate::canon::CanonicalPath;
use crate::journal::{
    ActionKind, EndStatus, IntentItem, JournalError, NotRunReason, OperationId, Outcome,
    failure_key,
};
use crate::model::NodeId;
use crate::query::{MAX_PAGE, Page, path_of};
use crate::recycle::{
    BatchItem, ItemIdentity, PermanentDeleteConsent, RecycleBin, RecycleCandidate, StopReason,
    assess,
};
use crate::scan::CancelToken;

/// `E_UNEXPECTED`: the executor returned a malformed report.
const E_UNEXPECTED: u32 = 0x8000_FFFF;

/// The platform hooks used by [`execute`].
#[derive(Clone, Copy)]
pub struct Platform<'a> {
    /// Recycle Bin / permanent delete executor (also used to re-assess recyclability).
    pub bin: &'a dyn RecycleBin,
    /// Attribute-only re-validation.
    pub fs: &'a dyn Revalidator,
    /// Free-space measurement.
    pub space: &'a dyn FreeSpace,
}

/// Execution options chosen in the preview dialog.
#[derive(Debug, Clone, Default)]
pub struct ExecuteOptions {
    /// Effective dry-run now (ORed with the preview's: a dry-run preview never executes).
    pub dry_run: bool,
    /// What the user typed for the bulk confirmation.
    pub typed_confirmation: Option<String>,
    /// Consent to delete the non-recyclable items permanently, for this operation only.
    pub permanent_delete: Option<PermanentDeleteConsent>,
}

/// Why execution did not start.
#[derive(Debug, thiserror::Error)]
pub enum ExecuteError {
    /// The preview belongs to another scan.
    #[error("the preview does not belong to this scan")]
    StalePreview,
    /// The bulk confirmation was not typed.
    #[error("typed confirmation required")]
    ConfirmationRequired,
    /// The typed confirmation does not match.
    #[error("typed confirmation does not match")]
    ConfirmationMismatch,
    /// Permanent deletion was requested but the preview did not offer it.
    #[error("permanent deletion was not offered")]
    PermanentDeleteNotOffered,
    /// Sync-folder discovery was incomplete (some sources could not be read), so items in an
    /// undetected sync folder could be among the selection: only dry runs may run (§9.5).
    #[error("sync-folder discovery was incomplete")]
    SyncDiscoveryIncomplete,
    /// The operation could not be started in the journal: nothing was executed.
    #[error("journal: {0}")]
    Journal(#[from] JournalError),
}

impl ExecuteError {
    /// Stable error code for the UI.
    pub fn code(&self) -> &'static str {
        match self {
            Self::StalePreview => "actions.stalePreview",
            Self::ConfirmationRequired => "actions.confirmationRequired",
            Self::ConfirmationMismatch => "actions.confirmationMismatch",
            Self::PermanentDeleteNotOffered => "actions.permanentNotOffered",
            Self::SyncDiscoveryIncomplete => "actions.syncDiscoveryIncomplete",
            Self::Journal(_) => "actions.journalUnavailable",
        }
    }
}

/// The typed bulk confirmation, if one is required.
pub(super) fn check_bulk(
    bulk: Option<&super::preview::BulkConfirmation>,
    typed: Option<&str>,
) -> Result<(), ExecuteError> {
    if let Some(bulk) = bulk {
        let Some(typed) = typed else {
            return Err(ExecuteError::ConfirmationRequired);
        };
        let typed = normalize_confirmation(typed);
        if typed.is_empty() {
            return Err(ExecuteError::ConfirmationRequired);
        }
        if typed != bulk.expected {
            return Err(ExecuteError::ConfirmationMismatch);
        }
    }
    Ok(())
}

/// Checks the confirmations without doing anything (also enforced by [`execute`]).
pub fn check_execute(preview: &Preview, opts: &ExecuteOptions) -> Result<(), ExecuteError> {
    check_bulk(
        preview.summary.bulk.as_ref(),
        opts.typed_confirmation.as_deref(),
    )?;
    if opts.permanent_delete.is_some() && !preview.summary.permanent_delete_offered {
        return Err(ExecuteError::PermanentDeleteNotOffered);
    }
    if preview.summary.sync_discovery_incomplete && !(opts.dry_run || preview.summary.dry_run) {
        return Err(ExecuteError::SyncDiscoveryIncomplete);
    }
    Ok(())
}

/// Progress after each batch.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecProgress {
    /// Batches finished.
    pub batch: u32,
    /// Batches planned.
    pub batches: u32,
    /// Items with a result so far.
    pub done: u32,
    /// Items planned.
    pub total: u32,
    /// Succeeded so far.
    pub succeeded: u32,
    /// Simulated so far (dry run).
    pub simulated: u32,
    /// Skipped so far.
    pub skipped: u32,
    /// Failed so far.
    pub failed: u32,
}

/// How the operation ended.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ExecStatus {
    /// Every batch ran.
    Completed,
    /// The user cancelled.
    Cancelled,
    /// Stopped by a safety stop or an error.
    Aborted,
    /// Nothing was left to execute (no journal operation).
    NothingToDo,
}

/// Why the remaining batches did not run.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum StopCause {
    /// Cancelled by the user.
    Cancelled,
    /// The volume disappeared.
    VolumeGone,
    /// The OS was about to delete an item permanently instead of recycling it.
    Refused,
    /// The executor failed.
    ExecutorFailed {
        /// `HRESULT` / OS code.
        code: u32,
    },
    /// Writing the journal failed.
    JournalFailed,
}

impl StopCause {
    pub(super) fn not_run(self) -> NotRunReason {
        match self {
            Self::Cancelled => NotRunReason::Cancelled,
            _ => NotRunReason::Aborted,
        }
    }

    pub(super) fn end_status(self) -> EndStatus {
        match self {
            Self::Cancelled => EndStatus::Cancelled,
            _ => EndStatus::Aborted,
        }
    }
}

/// Items and bytes.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tally {
    /// Items.
    pub items: u32,
    /// Logical bytes.
    pub logical: u64,
    /// Bytes freed once the Recycle Bin is emptied (allocated, hardlink-aware).
    pub freed: u64,
}

impl Tally {
    fn add(&mut self, r: &ItemResult) {
        self.items += 1;
        self.logical = self.logical.saturating_add(r.logical);
        self.freed = self.freed.saturating_add(r.freed);
    }
}

/// Skipped items for one reason code.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SkipCount {
    /// Reason code ([`SkipCode::code`]).
    pub reason: String,
    /// Items.
    pub items: u32,
    /// Logical bytes.
    pub logical: u64,
}

/// Free space of a volume before and after.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpaceChange {
    /// Volume key.
    pub volume: String,
    /// Where the volume is mounted (the scan root, e.g. `C:\`), for display.
    pub mount_path: Option<String>,
    /// Free bytes before the operation.
    pub before: Option<u64>,
    /// Free bytes after.
    pub after: Option<u64>,
}

/// Result aggregates of an operation.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionSummary {
    /// The operation's kind: `recycle` (possibly with permanent deletes), `permanentDelete`
    /// or `unpin` (make online-only).
    pub action: ActionKind,
    /// Journal operation id (none when nothing was executed).
    pub operation: Option<OperationId>,
    /// Dry run.
    pub dry_run: bool,
    /// How it ended.
    pub status: ExecStatus,
    /// Why it stopped early.
    pub stop: Option<StopCause>,
    /// Done (recycled or deleted).
    pub succeeded: Tally,
    /// Of those, deleted permanently (permanent-delete items and recycle items the OS
    /// deleted without putting them in the Recycle Bin).
    pub deleted_permanently: Tally,
    /// Of those, recycle items the OS deleted without putting them in the Recycle Bin: they
    /// cannot be restored (the UI warns).
    pub deleted_not_recycled: Tally,
    /// Dry run: would have been done.
    pub simulated: Tally,
    /// Skipped (changed since the scan, not recyclable, …).
    pub skipped: Tally,
    /// Attempted and failed.
    pub failed: Tally,
    /// Not attempted because the operation stopped.
    pub not_run: Tally,
    /// Skipped items by reason.
    pub skipped_by_reason: Vec<SkipCount>,
    /// Free space before and after.
    pub space: Vec<SpaceChange>,
    /// Items went (or would go) to the Recycle Bin: space is freed only when it is emptied.
    pub recycled_needs_emptying: bool,
    /// Every batch's intents have results and the operation end was recorded.
    pub journal_complete: bool,
}

/// The result of one item.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemResult {
    /// Node id.
    pub node: u32,
    /// Display path.
    pub path: String,
    /// Folder item.
    pub is_dir: bool,
    /// Planned action.
    pub action: ActionKind,
    /// Outcome.
    pub outcome: Outcome,
    /// Recorded in the journal (items of batches that never started, or whose journal write
    /// failed, are not).
    pub journaled: bool,
    /// Logical bytes.
    pub logical: u64,
    /// Bytes freed once the bin is emptied.
    pub freed: u64,
}

/// Which results to page.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResultFilter {
    /// All items.
    All,
    /// Succeeded.
    Succeeded,
    /// Simulated.
    Simulated,
    /// Skipped.
    Skipped,
    /// Failed.
    Failed,
    /// Not run.
    NotRun,
}

/// Full result of [`execute`].
#[derive(Debug, Clone)]
pub struct ExecutionReport {
    /// Aggregates.
    pub summary: ExecutionSummary,
    /// Per item, in preview order.
    pub items: Vec<ItemResult>,
    /// Nodes that were removed (record them in the scan's
    /// [`RemovedNodes`](super::RemovedNodes)).
    pub removed: Vec<NodeId>,
}

impl ExecutionReport {
    /// A page of item results (`limit` clamped to [`MAX_PAGE`]).
    pub fn rows(&self, filter: ResultFilter, offset: u32, limit: u32) -> Page<ItemResult> {
        let all: Vec<&ItemResult> = self
            .items
            .iter()
            .filter(|r| {
                matches!(
                    (filter, &r.outcome),
                    (ResultFilter::All, _)
                        | (ResultFilter::Succeeded, Outcome::Succeeded { .. })
                        | (ResultFilter::Simulated, Outcome::Simulated)
                        | (ResultFilter::Skipped, Outcome::Skipped { .. })
                        | (ResultFilter::Failed, Outcome::Failed { .. })
                        | (ResultFilter::NotRun, Outcome::NotRun { .. })
                )
            })
            .collect();
        let total = all.len();
        let start = (offset as usize).min(total);
        let end = start
            .saturating_add(limit.min(MAX_PAGE) as usize)
            .min(total);
        Page {
            items: all[start..end].iter().map(|r| (*r).clone()).collect(),
            total: u32::try_from(total).unwrap_or(u32::MAX),
            offset,
        }
    }
}

/// The journal's text form of a canonical path ([`CanonicalPath::journal_form`]).
pub(crate) fn canonical_string(c: &CanonicalPath) -> String {
    c.journal_form()
}

/// Splits item indices into batches of at most [`BATCH_MAX_ITEMS`] items and
/// [`BATCH_MAX_FILES`] files.
fn batches(preview: &Preview, idx: &[usize]) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut cur: Vec<usize> = Vec::new();
    let mut files = 0u64;
    for &i in idx {
        let f = u64::from(preview.items[i].item.files.max(1));
        if !cur.is_empty() && (cur.len() >= BATCH_MAX_ITEMS || files + f > BATCH_MAX_FILES) {
            out.push(std::mem::take(&mut cur));
            files = 0;
        }
        cur.push(i);
        files += f;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

struct Run<'a> {
    preview: &'a Preview,
    results: Vec<Option<ItemResult>>,
    progress: ExecProgress,
}

impl Run<'_> {
    fn set(&mut self, i: usize, action: ActionKind, outcome: Outcome, journaled: bool) {
        let it = &self.preview.items[i].item;
        match &outcome {
            Outcome::Succeeded { .. } => self.progress.succeeded += 1,
            Outcome::Simulated => self.progress.simulated += 1,
            Outcome::Skipped { .. } => self.progress.skipped += 1,
            Outcome::Failed { .. } => self.progress.failed += 1,
            Outcome::NotRun { .. } => {}
        }
        self.progress.done += 1;
        self.results[i] = Some(ItemResult {
            node: it.node.0,
            path: it.path.clone(),
            is_dir: it.is_dir,
            action,
            outcome,
            journaled,
            logical: it.logical,
            freed: it.freed,
        });
    }

    fn not_run(&mut self, idx: &[usize], action: ActionKind, reason: NotRunReason) {
        for &i in idx {
            self.set(i, action, Outcome::NotRun { reason }, false);
        }
    }
}

/// Executes a preview (see the [module docs](super#4-execution-execute)).
///
/// Returns `Err` only if nothing was executed (confirmations, stale preview, or the journal
/// could not record the operation start). Everything else, including journal failures after
/// the start, is reported in the [`ExecutionReport`]. `progress` is called before the first
/// and after every batch.
pub fn execute(
    ctx: &ScanContext<'_>,
    preview: &Preview,
    opts: &ExecuteOptions,
    platform: Platform<'_>,
    journal: &dyn ActionJournal,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(&ExecProgress),
) -> Result<ExecutionReport, ExecuteError> {
    if !preview.matches(ctx) {
        return Err(ExecuteError::StalePreview);
    }
    check_execute(preview, opts)?;
    let dry_run = opts.dry_run || preview.summary.dry_run;
    // Independent of the preview's flag: the scan's own discovery result.
    if !dry_run && !ctx.classification.discovery_warnings().is_empty() {
        return Err(ExecuteError::SyncDiscoveryIncomplete);
    }
    let volume = ctx.tree.volume();
    let serial = volume.serial;

    let mut run = Run {
        preview,
        results: vec![None; preview.items.len()],
        progress: ExecProgress {
            batch: 0,
            batches: 0,
            done: 0,
            total: u32::try_from(preview.items.len()).unwrap_or(u32::MAX),
            succeeded: 0,
            simulated: 0,
            skipped: 0,
            failed: 0,
        },
    };

    // Non-recyclable items run only with consent, and only as permanent deletes; without
    // consent they are journaled as skipped (a complete audit trail, §10.4).
    let mut recycle = Vec::new();
    let mut permanent = Vec::new();
    let mut not_recyclable = Vec::new();
    for (i, p) in preview.items.iter().enumerate() {
        if p.recyclability.is_recyclable() {
            recycle.push(i);
        } else if opts.permanent_delete.is_some() {
            permanent.push(i);
        } else {
            not_recyclable.push(i);
        }
    }
    let plan: Vec<(Step, Vec<usize>)> = batches(preview, &not_recyclable)
        .into_iter()
        .map(|b| (Step::SkipNotRecyclable, b))
        .chain(
            batches(preview, &recycle)
                .into_iter()
                .map(|b| (Step::Run(ActionKind::Recycle), b)),
        )
        .chain(
            batches(preview, &permanent)
                .into_iter()
                .map(|b| (Step::Run(ActionKind::PermanentDelete), b)),
        )
        .collect();
    run.progress.batches = u32::try_from(plan.len()).unwrap_or(u32::MAX);
    if plan.is_empty() {
        return Ok(finish(
            run,
            ActionKind::Recycle,
            None,
            dry_run,
            None,
            true,
            ExecStatus::NothingToDo,
            Vec::new(),
        ));
    }

    let root_path = path_of(ctx.tree, ctx.tree.root()).unwrap_or_default();
    let before = platform.space.free_bytes(Path::new(&root_path));
    // A permanent-delete-only operation is recorded as such; an operation that recycles
    // anything is a `recycle` operation (which may carry `permanentDelete` items, §10.2).
    let kind = if recycle.is_empty() && !permanent.is_empty() {
        ActionKind::PermanentDelete
    } else {
        ActionKind::Recycle
    };
    let mut op = journal.begin(kind, dry_run)?;
    progress(&run.progress);

    let mut stop: Option<StopCause> = None;
    let mut outstanding = false;
    for (step, idx) in &plan {
        let action = match *step {
            Step::Run(a) => a,
            Step::SkipNotRecyclable => ActionKind::Recycle,
        };
        let intents = |idx: &[usize]| -> Vec<IntentItem> {
            idx.iter()
                .map(|&i| {
                    let it = &preview.items[i].item;
                    IntentItem {
                        action,
                        path: it.path.clone(),
                        canonical: Some(canonical_string(&it.canonical)),
                        size: it.logical,
                        fs_id: it.expected.fs_id,
                        volume_serial: Some(serial),
                        related: None,
                        unpin: None,
                        hardlink: None,
                    }
                })
                .collect()
        };

        if *step == Step::SkipNotRecyclable {
            // A decision, not an action: recorded even after a cancel; only a broken journal
            // keeps it out.
            let skipped = || Outcome::Skipped {
                reason: SkipCode::NotRecyclable.code().into(),
            };
            let journaled = stop != Some(StopCause::JournalFailed)
                && match journal.write_intents(&mut op, intents(idx)) {
                    Ok(pending) => {
                        let outcomes = vec![skipped(); idx.len()];
                        match journal.write_results(&mut op, pending, outcomes) {
                            Ok(()) => true,
                            Err(_) => {
                                outstanding = true;
                                stop = Some(StopCause::JournalFailed);
                                false
                            }
                        }
                    }
                    Err(_) => {
                        stop = Some(StopCause::JournalFailed);
                        false
                    }
                };
            for &i in idx {
                run.set(i, action, skipped(), journaled);
            }
            run.progress.batch += 1;
            progress(&run.progress);
            continue;
        }

        if stop.is_none() && cancel.is_cancelled() {
            stop = Some(StopCause::Cancelled);
        }
        if let Some(s) = stop {
            run.not_run(idx, action, s.not_run());
            continue;
        }

        // 1. Re-validation, right before the batch.
        let mut checks: Vec<Result<(), SkipCode>> = Vec::with_capacity(idx.len());
        for &i in idx {
            match revalidate_item(ctx, &preview.items[i].item, platform.fs, cancel) {
                Ok(()) => checks.push(Ok(())),
                Err(RevalidationFailure::Skip(c)) => checks.push(Err(c)),
                Err(RevalidationFailure::VolumeGone) => {
                    stop = Some(StopCause::VolumeGone);
                    break;
                }
                Err(RevalidationFailure::Cancelled) => {
                    stop = Some(StopCause::Cancelled);
                    break;
                }
            }
            if cancel.is_cancelled() {
                stop = Some(StopCause::Cancelled);
                break;
            }
        }
        if let Some(s) = stop {
            run.not_run(idx, action, s.not_run());
            continue;
        }
        if action == ActionKind::Recycle {
            // The bin may have filled up since the preview (or since the last batch).
            let pass: Vec<usize> = (0..idx.len()).filter(|&k| checks[k].is_ok()).collect();
            let cands: Vec<RecycleCandidate> = pass
                .iter()
                .map(|&k| candidate(&preview.items[idx[k]].item))
                .collect();
            if !cands.is_empty() {
                let a = assess(platform.bin, &cands);
                for (&k, r) in pass.iter().zip(a.items) {
                    if !r.is_recyclable() {
                        checks[k] = Err(SkipCode::NotRecyclable);
                    }
                }
            }
        }

        // 2. Write-ahead intents. Nothing of the batch runs if they are not durable.
        let pending = match journal.write_intents(&mut op, intents(idx)) {
            Ok(p) => p,
            Err(_) => {
                stop = Some(StopCause::JournalFailed);
                run.not_run(idx, action, NotRunReason::Aborted);
                continue;
            }
        };

        // 3. Execute only what passed, taking the paths from the durable intent. Each item
        //    carries its scan-time identity, which the executor checks once more immediately
        //    before acting on it.
        let mut outcomes: Vec<Outcome> = checks
            .iter()
            .map(|c| match c {
                Ok(()) => Outcome::Simulated,
                Err(code) => Outcome::Skipped {
                    reason: code.code().into(),
                },
            })
            .collect();
        let pass: Vec<usize> = (0..idx.len()).filter(|&k| checks[k].is_ok()).collect();
        if !dry_run && !pass.is_empty() {
            let items: Vec<BatchItem> = pass
                .iter()
                .map(|&k| {
                    let it = &preview.items[idx[k]].item;
                    BatchItem {
                        path: PathBuf::from(&pending.items()[k].path),
                        identity: Some(ItemIdentity {
                            expected: it.expected,
                            volume_serial: serial,
                            fs_id_stable: volume.fs_id_stable,
                            canonical: it.canonical.clone(),
                        }),
                    }
                })
                .collect();
            let report = match (action, opts.permanent_delete) {
                (ActionKind::PermanentDelete, Some(consent)) => {
                    platform.bin.delete_permanently(&items, consent, cancel)
                }
                _ => platform.bin.recycle(&items, cancel),
            };
            if report.outcomes.len() == pass.len() {
                for (&k, o) in pass.iter().zip(report.outcomes) {
                    outcomes[k] = with_failure_message(o);
                }
                stop = match report.stop {
                    None => None,
                    Some(StopReason::Cancelled) => Some(StopCause::Cancelled),
                    Some(StopReason::VolumeGone) => Some(StopCause::VolumeGone),
                    Some(StopReason::Refused) => Some(StopCause::Refused),
                    Some(StopReason::Failed { code }) => Some(StopCause::ExecutorFailed { code }),
                };
            } else {
                // Item states are unknown: never claim "not run".
                for &k in &pass {
                    outcomes[k] = Outcome::Failed {
                        code: E_UNEXPECTED,
                        message: Some("executorMismatch".into()),
                    };
                }
                stop = Some(StopCause::ExecutorFailed { code: E_UNEXPECTED });
            }
        }

        // 4. Results. A failure leaves the batch incomplete (reported at the next launch).
        let journaled = match journal.write_results(&mut op, pending, outcomes.clone()) {
            Ok(()) => true,
            Err(_) => {
                outstanding = true;
                stop = Some(StopCause::JournalFailed);
                false
            }
        };
        for (&i, o) in idx.iter().zip(outcomes) {
            run.set(i, action, o, journaled);
        }
        run.progress.batch += 1;
        progress(&run.progress);
    }

    let status = stop.map_or(ExecStatus::Completed, |s| match s {
        StopCause::Cancelled => ExecStatus::Cancelled,
        _ => ExecStatus::Aborted,
    });
    let id = op.id().clone();
    let journal_complete = if outstanding {
        drop(op);
        false
    } else {
        journal
            .end(op, stop.map_or(EndStatus::Completed, StopCause::end_status))
            .is_ok()
    };
    let after = platform.space.free_bytes(Path::new(&root_path));
    let space = vec![SpaceChange {
        volume: ctx.root.volume().to_owned(),
        mount_path: (!root_path.is_empty()).then_some(root_path),
        before,
        after,
    }];
    Ok(finish(
        run,
        kind,
        Some(id),
        dry_run,
        stop,
        journal_complete,
        status,
        space,
    ))
}

/// One planned batch: non-recyclable items journaled as skipped (no consent), or an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    SkipNotRecyclable,
    Run(ActionKind),
}

/// The Recycle Bin assessment input of an item (logical and allocated sizes, file count).
pub(crate) fn candidate(it: &super::select::ActionItem) -> RecycleCandidate {
    RecycleCandidate {
        volume: it.canonical.volume().to_owned(),
        size: it.logical,
        allocated: it.allocated,
        files: it.files.max(1),
        subtree_rel_len: it.subtree_rel_len,
    }
}

/// Adds a short, path-free reason key ([`failure_key`]) to a failure without a message.
pub(super) fn with_failure_message(o: Outcome) -> Outcome {
    match o {
        Outcome::Failed {
            code,
            message: None,
        } => Outcome::Failed {
            code,
            message: failure_key(code).map(str::to_owned),
        },
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
fn finish(
    run: Run<'_>,
    action: ActionKind,
    operation: Option<OperationId>,
    dry_run: bool,
    stop: Option<StopCause>,
    journal_complete: bool,
    status: ExecStatus,
    space: Vec<SpaceChange>,
) -> ExecutionReport {
    // Every index gets a result by construction (planned, skipped or not run).
    let items: Vec<ItemResult> = run.results.into_iter().flatten().collect();
    finish_items(
        items,
        action,
        operation,
        dry_run,
        stop,
        journal_complete,
        status,
        space,
    )
}

/// Builds the report from the item results. Only recycled / deleted items are reported as
/// removed nodes (an unpinned file stays where it is).
#[allow(clippy::too_many_arguments)]
pub(super) fn finish_items(
    items: Vec<ItemResult>,
    action: ActionKind,
    operation: Option<OperationId>,
    dry_run: bool,
    stop: Option<StopCause>,
    journal_complete: bool,
    status: ExecStatus,
    space: Vec<SpaceChange>,
) -> ExecutionReport {
    let mut s = ExecutionSummary {
        action,
        operation,
        dry_run,
        status,
        stop,
        succeeded: Tally::default(),
        deleted_permanently: Tally::default(),
        deleted_not_recycled: Tally::default(),
        simulated: Tally::default(),
        skipped: Tally::default(),
        failed: Tally::default(),
        not_run: Tally::default(),
        skipped_by_reason: Vec::new(),
        space,
        recycled_needs_emptying: false,
        journal_complete,
    };
    let mut by_reason: BTreeMap<String, (u32, u64)> = BTreeMap::new();
    let mut removed = Vec::new();
    for r in &items {
        match &r.outcome {
            Outcome::Succeeded { .. } => {
                s.succeeded.add(r);
                if r.action == ActionKind::Unpin {
                    continue;
                }
                if r.action == ActionKind::HardlinkReplace {
                    // The name stays (now a link): not a removed node. The temporary copy is
                    // in the Recycle Bin unless the OS deleted it outright.
                    if r.outcome.is_deleted_not_recycled() {
                        s.deleted_permanently.add(r);
                        s.deleted_not_recycled.add(r);
                    } else {
                        s.recycled_needs_emptying = true;
                    }
                    continue;
                }
                if r.outcome.is_deleted_not_recycled() {
                    s.deleted_permanently.add(r);
                    s.deleted_not_recycled.add(r);
                } else if r.action == ActionKind::PermanentDelete {
                    s.deleted_permanently.add(r);
                } else {
                    s.recycled_needs_emptying = true;
                }
                removed.push(NodeId(r.node));
            }
            Outcome::Simulated => {
                s.simulated.add(r);
                if matches!(r.action, ActionKind::Recycle | ActionKind::HardlinkReplace) {
                    s.recycled_needs_emptying = true;
                }
            }
            Outcome::Skipped { reason } => {
                s.skipped.add(r);
                let e = by_reason.entry(reason.clone()).or_default();
                e.0 += 1;
                e.1 = e.1.saturating_add(r.logical);
            }
            Outcome::Failed { .. } => s.failed.add(r),
            Outcome::NotRun { .. } => s.not_run.add(r),
        }
    }
    s.skipped_by_reason = by_reason
        .into_iter()
        .map(|(reason, (items, logical))| SkipCount {
            reason,
            items,
            logical,
        })
        .collect();
    ExecutionReport {
        summary: s,
        items,
        removed,
    }
}
