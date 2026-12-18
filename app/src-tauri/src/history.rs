//! History screen and undo (spec 10.4, 12 item 6).
//!
//! - **Startup**: once per launch (background thread at startup, or the first UI request,
//!   whichever comes first) old journal files are pruned by the retention setting and the
//!   startup scan looks for operations interrupted by an abnormal termination. The report is
//!   kept here until the UI acknowledges it ([`HistoryService::acknowledge`]), which writes ack
//!   lines so the next launch does not report the same operations again.
//! - **Queries**: operation list, item pages and CSV export read the journal directory
//!   without holding the journal lock (the reader tolerates a torn last line).
//! - **Undo**: [`restore`] puts recycled items back from the Recycle Bin with the same
//!   write-ahead protocol as every other action: a `restore` operation, one intent per item
//!   (`related` = Recycle Bin id) flushed before anything is moved, then the results. Dry runs
//!   journal `simulated` and move nothing. Hardlink replacements are undone separately
//!   (`hardlink_actions::history_hardlink_undo`).
//!   Where an item would land is checked first ([`RestoreCheck`]): it must resolve to the
//!   canonical path recorded in the journal and must not be inside the system denylist or a
//!   sync folder. Undo holds the [`ExecutionGate`] shared with action executions, so it never
//!   runs while files are being recycled or deleted.
//!
//! - **Undo of "make online-only"**: [`repin`] pins unpinned files again with the state they
//!   had before (journaled `PinRecord`), using the same write-ahead protocol (a `repin`
//!   operation, `related` = `<operation>#<item>`). The platform re-checks on the handle it
//!   acts on that it is the same file (id + volume serial) and still `UNPINNED`; otherwise the
//!   item is refused and nothing changes. Restoring `PINNED` makes the provider download the
//!   file again (the UI warns before). Dry runs journal `simulated` and change nothing.
//!
//! - **Late follow-up states**: a "make online-only" follow-up that ended before the provider
//!   freed every file (time up, app closed) leaves "pending" states. Loading the history list
//!   (first page) or an operation's items re-checks those files read-only
//!   ([`refresh_follow_ups`]: attributes and placeholder state only, never file data) and
//!   records the ones that are now final, so the history catches up. Bounded per load
//!   ([`RECHECK_MAX_ITEMS`]); operations whose follow-up is still running are left to it.
//!
//! CSV export writes into the user's Downloads folder under a new, unique name and returns the
//! path. This needs no save-dialog plugin (no new dependency, permission or capability), and
//! the app never overwrites an existing file.

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ods_core::cloud::SyncRoots;
use ods_core::denylist::Denylist;
use ods_core::journal::{
    ActionKind, EndStatus, HistoryItem, IntentItem, JournalIndex, OperationId, OperationSummary,
    Outcome, RepinCandidate, RestoreCandidate, SKIP_NOT_IN_RECYCLE_BIN, StartupReport, repin_ref,
    utc_stamp,
};
use ods_core::online_only::{DehydrationStatus, OnlineOnlyError, OnlineOnlyOps, PinState};
use ods_core::pipeline::{RECHECK_MAX_ITEMS, recheck_stale};
use ods_core::query::{MAX_PAGE, Page};
use ods_core::recycle::{RecycleBin, RestoreCheck, RestoreError};
use serde::Serialize;
use tauri::{AppHandle, Manager};
use ts_rs::TS;

use crate::execution::ExecutionGate;
use crate::journal_service::{JournalService, JournalServiceError};
use crate::recycle_service::RecycleService;
use crate::scan_service::ErrorPayload;
use crate::settings::{SettingsStore, dry_run_forced};

/// Items per journal batch when restoring.
const RESTORE_BATCH: usize = 1000;

/// Journal skip reasons of restore items (besides [`SKIP_NOT_IN_RECYCLE_BIN`]).
const SKIP_CONFLICT: &str = "conflict";
const SKIP_MISMATCH: &str = "mismatch";
const SKIP_INVALID_ID: &str = "invalidId";
const SKIP_VOLUME_UNAVAILABLE: &str = "volumeUnavailable";
const SKIP_PATH_CHANGED: &str = "pathChanged";
const SKIP_PROTECTED: &str = "protected";

fn err(code: &str) -> ErrorPayload {
    ErrorPayload::new(code, serde_json::json!({}))
}

impl From<JournalServiceError> for ErrorPayload {
    fn from(e: JournalServiceError) -> Self {
        match e {
            JournalServiceError::Unavailable(_) => err("history.journalUnavailable"),
            JournalServiceError::Journal(e) => {
                tracing::warn!(error = %e, "journal write failed");
                err("history.journalFailed")
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Types sent to the UI
// ---------------------------------------------------------------------------------------------

/// One row of an operation's item list, with what undo can do for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HistoryItemRow {
    /// Index within the operation.
    pub index: u32,
    /// Action.
    pub action: ActionKind,
    /// Display path.
    pub path: String,
    /// Size at scan time.
    pub size: u64,
    /// Result (`None`: intent without result, state unknown).
    pub outcome: Option<Outcome>,
    /// The item is in the Recycle Bin (unless the bin was emptied) and can be restored.
    pub restorable: bool,
    /// The item is in the Recycle Bin but undo for its action is not available.
    pub undo_unsupported: bool,
    /// `hardlinkReplace` item that can be turned back into an independent file
    /// (`history_hardlink_undo`).
    pub hardlink_undoable: bool,
    /// `unpin` item that can be pinned again ("pin again").
    pub repinnable: bool,
    /// The state undo would restore (`unpin` items): `pinned` downloads the file again.
    pub previous_pin: Option<PinState>,
    /// `unpin` items: the state the dehydration follow-up found, if recorded.
    pub follow_up: Option<DehydrationStatus>,
    /// `hardlinkReplace` items whose replacement is unresolved: the temporary
    /// name that still holds the original data.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub hardlink_temp: Option<String>,
}

/// Result of restoring one item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[ts(export)]
pub enum RestoreStatus {
    /// Put back at its original location.
    Restored,
    /// Dry run: would have been restored (nothing was moved).
    Simulated,
    /// Something exists at the original location; nothing was overwritten.
    Conflict,
    /// No longer in the Recycle Bin (emptied or purged).
    NotInRecycleBin,
    /// The Recycle Bin item now belongs to another original location.
    Mismatch,
    /// The recorded Recycle Bin id is not valid for this user.
    InvalidId,
    /// The original volume is not available.
    VolumeUnavailable,
    /// The original location now resolves elsewhere (a parent folder was replaced by a
    /// junction, or the volume is mounted elsewhere); nothing was moved.
    PathChanged,
    /// The original location is now inside a protected system location or a sync folder;
    /// nothing was moved.
    Protected,
    /// The OS call failed.
    Failed {
        /// `HRESULT` / Win32 error code.
        code: u32,
    },
    /// Undo is not available for this action yet (hardlink replacement).
    NotSupported,
    /// The item is not in the Recycle Bin according to the journal (not recycled, failed,
    /// already restored).
    NotRestorable,
    /// Not attempted: recording in the journal failed before it.
    NotRun,
}

/// Per-item result of an undo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestoreItemResult {
    /// Index of the item in the original operation.
    pub index: u32,
    /// Original path.
    pub path: String,
    /// Size at scan time.
    pub size: u64,
    /// What happened.
    pub status: RestoreStatus,
}

/// Result of [`restore`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestoreReport {
    /// The `restore` operation written to the journal (`None` if nothing was attempted).
    pub restore_operation: Option<OperationId>,
    /// Dry run: nothing was moved.
    pub dry_run: bool,
    /// One entry per requested item, in item order.
    pub items: Vec<RestoreItemResult>,
    /// Writing the journal failed part-way; later items were not attempted.
    pub journal_error: bool,
}

// ---------------------------------------------------------------------------------------------
// Service
// ---------------------------------------------------------------------------------------------

/// Tauri-managed state of the history screen.
#[derive(Default)]
pub struct HistoryService {
    /// The startup report, computed once per launch; acknowledged operations are removed.
    startup: OnceLock<Mutex<StartupReport>>,
}

impl HistoryService {
    /// Runs the startup work once (prune + startup scan) and returns the unacknowledged
    /// report.
    pub fn startup_report(&self, journal: &JournalService, retention_days: u32) -> StartupReport {
        self.startup
            .get_or_init(|| Mutex::new(run_startup(journal, retention_days)))
            .lock()
            .map(|r| r.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Records that the user has seen the interrupted operations `ids`. Only operations of the
    /// startup report are acknowledged; unknown ids are ignored.
    pub fn acknowledge(
        &self,
        journal: &JournalService,
        ids: &[OperationId],
    ) -> Result<(), ErrorPayload> {
        let Some(report) = self.startup.get() else {
            return Ok(());
        };
        let mut report = report.lock().unwrap_or_else(|e| e.into_inner());
        let known: Vec<OperationId> = report
            .incomplete
            .iter()
            .filter(|o| ids.contains(&o.id))
            .map(|o| o.id.clone())
            .collect();
        if known.is_empty() {
            return Ok(());
        }
        journal.with(|j| j.acknowledge(&known))?;
        report.incomplete.retain(|o| !known.contains(&o.id));
        Ok(())
    }
}

/// Prunes journal files older than the retention and scans for interrupted operations.
fn run_startup(journal: &JournalService, retention_days: u32) -> StartupReport {
    let retention = Duration::from_secs(u64::from(retention_days.max(1)) * 24 * 60 * 60);
    match journal.with(|j| {
        let pruned = j.prune(retention);
        Ok((pruned, j.startup_scan()))
    }) {
        Ok((pruned, report)) => {
            tracing::info!(
                deleted = pruned.deleted,
                kept_unacknowledged = pruned.kept_unacknowledged,
                kept_hardlink = pruned.kept_hardlink,
                errors = pruned.errors,
                incomplete = report.incomplete.len(),
                warnings = report.warning_count,
                "journal startup scan"
            );
            report
        }
        Err(e) => {
            tracing::warn!(error = %e, "journal startup scan skipped");
            StartupReport {
                incomplete: Vec::new(),
                warning_count: 0,
            }
        }
    }
}

/// Startup hook: runs the startup work in the background so the first UI request finds it
/// done.
pub fn spawn_startup(app: &AppHandle) {
    let app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("ods-journal-startup".into())
        .spawn(move || {
            let days = app.state::<SettingsStore>().get().journal_retention_days;
            app.state::<HistoryService>()
                .startup_report(&app.state::<JournalService>(), days);
            // Interrupted hardlink replacements are rolled back before anything else runs.
            crate::hardlink_actions::recover_at_startup(&app);
        });
    if let Err(e) = spawned {
        // The first UI request runs the same work instead.
        tracing::warn!(error = %e, "could not start the journal startup thread");
    }
}

// ---------------------------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------------------------

fn load_index(journal: &JournalService) -> Result<JournalIndex, ErrorPayload> {
    let dir = journal.with(|j| Ok(j.dir().to_path_buf()))?;
    Ok(JournalIndex::load(&dir))
}

/// What [`refresh_follow_ups`] needs: the platform probe and the operations whose follow-up
/// is still running in this process (left to it).
#[derive(Clone, Copy)]
pub struct FollowUpRecheck<'a> {
    /// Read-only Cloud Files probe.
    pub ops: &'a dyn OnlineOnlyOps,
    /// Operations with a live follow-up.
    pub active: &'a [OperationId],
}

/// Re-checks unpinned files whose recorded follow-up state is still pending (of `only`, or of
/// every operation) and records the states that are now final. Returns `true` if anything was
/// recorded. Failures are logged and ignored: the history still shows what was recorded.
pub fn refresh_follow_ups(
    journal: &JournalService,
    index: &JournalIndex,
    recheck: FollowUpRecheck<'_>,
    only: Option<&OperationId>,
) -> bool {
    let stale = index.stale_follow_ups(
        |op| only.is_none_or(|o| *o == op.id) && !recheck.active.contains(&op.id),
        RECHECK_MAX_ITEMS,
    );
    if stale.is_empty() {
        return false;
    }
    let found = recheck_stale(&stale, recheck.ops);
    let mut recorded = false;
    for (op, statuses) in &found {
        match journal.with(|j| j.record_follow_up(op, statuses)) {
            Ok(()) => {
                recorded = true;
                tracing::info!(operation = %op.0, items = statuses.len(), "late follow-up recorded");
            }
            Err(e) => {
                tracing::warn!(error = %e, "late follow-up not recorded");
                break;
            }
        }
    }
    recorded
}

/// Loads the index, first catching up on stale follow-ups when `recheck` is given.
fn load_index_rechecked(
    journal: &JournalService,
    recheck: Option<FollowUpRecheck<'_>>,
    only: Option<&OperationId>,
) -> Result<JournalIndex, ErrorPayload> {
    let index = load_index(journal)?;
    match recheck {
        Some(r) if refresh_follow_ups(journal, &index, r, only) => load_index(journal),
        _ => Ok(index),
    }
}

/// Operations, newest first. With `recheck`, the first page first catches up on stale
/// follow-up states ([`refresh_follow_ups`]).
pub fn list(
    journal: &JournalService,
    offset: u32,
    limit: u32,
    recheck: Option<FollowUpRecheck<'_>>,
) -> Result<Page<OperationSummary>, ErrorPayload> {
    let recheck = recheck.filter(|_| offset == 0);
    Ok(load_index_rechecked(journal, recheck, None)?.list_operations(offset, limit.min(MAX_PAGE)))
}

/// A page of one operation's items.
///
/// With `recheck`, the operation's stale follow-up states are caught up on first.
pub fn items(
    journal: &JournalService,
    op: &OperationId,
    offset: u32,
    limit: u32,
    recheck: Option<FollowUpRecheck<'_>>,
) -> Result<Page<HistoryItemRow>, ErrorPayload> {
    let index = load_index_rechecked(journal, recheck, Some(op))?;
    let page = index
        .operation_items(op, offset, limit.min(MAX_PAGE))
        .ok_or_else(|| err("history.unknownOperation"))?;
    let candidates: Vec<RestoreCandidate> = index.restore_candidates(op);
    let repins: Vec<RepinCandidate> = index.repin_candidates(op);
    let hardlinks: Vec<u32> = index
        .hardlink_undo_candidates(op)
        .into_iter()
        .map(|c| c.index)
        .collect();
    let items = page
        .items
        .into_iter()
        .map(|i: HistoryItem| {
            let c = candidates.iter().find(|c| c.index == i.index);
            let supported = c.is_some_and(|c| undo_supported(c.action));
            let previous_pin = i
                .outcome
                .as_ref()
                .and_then(Outcome::pin_record)
                .map(|r| r.previous);
            HistoryItemRow {
                index: i.index,
                action: i.action,
                path: i.path,
                size: i.size,
                outcome: i.outcome,
                restorable: supported,
                undo_unsupported: c.is_some() && !supported,
                hardlink_undoable: hardlinks.contains(&i.index),
                repinnable: repins.iter().any(|r| r.index == i.index),
                previous_pin,
                follow_up: i.follow_up,
                hardlink_temp: i.hardlink_temp,
            }
        })
        .collect();
    Ok(Page {
        items,
        total: page.total,
        offset: page.offset,
    })
}

fn undo_supported(action: ActionKind) -> bool {
    action == ActionKind::Recycle
}

/// Writes one operation (`Some`) or the whole history as CSV into `dir` under a new name
/// and returns its path.
pub fn export_csv(
    journal: &JournalService,
    op: Option<&OperationId>,
    dir: &Path,
) -> Result<PathBuf, ErrorPayload> {
    let index = load_index(journal)?;
    if let Some(id) = op
        && index.operation(id).is_none()
    {
        return Err(err("history.unknownOperation"));
    }
    let failed = |e: std::io::Error| {
        tracing::warn!(kind = ?e.kind(), "history CSV export failed");
        err("history.exportFailed")
    };
    std::fs::create_dir_all(dir).map_err(failed)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    // Second resolution is enough for a name; drop the milliseconds.
    let stamp = utc_stamp(now);
    let stamp = format!("{}Z", &stamp[..stamp.len().saturating_sub(4)]);
    let mut n = 0u32;
    let (path, file) = loop {
        let name = if n == 0 {
            format!("OpenDiskSaver-history-{stamp}.csv")
        } else {
            format!("OpenDiskSaver-history-{stamp}-{n}.csv")
        };
        let path = dir.join(name);
        // `create_new`: never overwrite an existing file.
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(f) => break (path, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
            Err(e) => return Err(failed(e)),
        }
    };
    let result = (|| {
        let mut w = BufWriter::new(file);
        index.write_csv(op, &mut w)?;
        w.flush()?;
        w.into_inner().map_err(|e| e.into_error())?.sync_all()
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&path);
        return Err(failed(e));
    }
    Ok(path)
}

/// The user's Downloads folder (CSV export target).
fn downloads_dir() -> Result<PathBuf, ErrorPayload> {
    #[cfg(windows)]
    if let Some(p) = ods_win::canon::downloads_folder() {
        return Ok(p);
    }
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .ok_or_else(|| err("history.exportFailed"))?;
    Ok(PathBuf::from(home).join("Downloads"))
}

// ---------------------------------------------------------------------------------------------
// Undo
// ---------------------------------------------------------------------------------------------

/// What restoring may not do: land in a protected location or a sync folder.
pub struct RestoreGuards {
    /// The system denylist.
    pub denylist: Denylist,
    /// Detected sync folders.
    pub sync_roots: SyncRoots,
}

impl RestoreGuards {
    /// This machine's denylist and sync folders.
    pub fn platform() -> Self {
        #[cfg(windows)]
        {
            use ods_core::cloud::CloudState;
            let discovery = ods_win::cloud::WinCloudState.discover_sync_roots();
            Self {
                denylist: Denylist::new(&ods_win::canon::system_locations()),
                sync_roots: SyncRoots::new(discovery.roots),
            }
        }
        #[cfg(not(windows))]
        Self {
            denylist: Denylist::new(&ods_core::denylist::SystemLocations::default()),
            sync_roots: SyncRoots::default(),
        }
    }
}

/// What a restore of one item did: the journal outcome and the UI status.
fn restore_one(
    bin: &dyn RecycleBin,
    item: &IntentItem,
    guards: &RestoreGuards,
) -> (Outcome, RestoreStatus) {
    let skipped = |reason: &str, status| {
        (
            Outcome::Skipped {
                reason: reason.into(),
            },
            status,
        )
    };
    let Some(id) = item.related.as_deref() else {
        return skipped(SKIP_INVALID_ID, RestoreStatus::InvalidId);
    };
    let check = RestoreCheck {
        canonical: item.canonical.as_deref(),
        denylist: &guards.denylist,
        sync_roots: &guards.sync_roots,
    };
    match bin.restore(id, Path::new(&item.path), &check) {
        Ok(_) => (Outcome::succeeded(None), RestoreStatus::Restored),
        Err(RestoreError::NotInRecycleBin) => {
            skipped(SKIP_NOT_IN_RECYCLE_BIN, RestoreStatus::NotInRecycleBin)
        }
        Err(RestoreError::Conflict) => skipped(SKIP_CONFLICT, RestoreStatus::Conflict),
        Err(RestoreError::Mismatch) => skipped(SKIP_MISMATCH, RestoreStatus::Mismatch),
        Err(RestoreError::InvalidId) => skipped(SKIP_INVALID_ID, RestoreStatus::InvalidId),
        Err(RestoreError::VolumeUnavailable) => {
            skipped(SKIP_VOLUME_UNAVAILABLE, RestoreStatus::VolumeUnavailable)
        }
        Err(RestoreError::PathChanged) => skipped(SKIP_PATH_CHANGED, RestoreStatus::PathChanged),
        Err(RestoreError::Protected) => skipped(SKIP_PROTECTED, RestoreStatus::Protected),
        Err(RestoreError::Os { code }) => (
            Outcome::Failed {
                code,
                message: None,
            },
            RestoreStatus::Failed { code },
        ),
    }
}

/// Restores items of operation `op` from the Recycle Bin: `selection` lists item indices
/// (`None`: every restorable item). `bin` may be `None` only for a dry run. `guards` say where
/// items may not land.
///
/// Write-ahead per batch: intents (flushed) → restore → results (flushed). Nothing is moved
/// unless its intent is durable; in a dry run nothing is moved at all.
pub fn restore(
    journal: &JournalService,
    bin: Option<&dyn RecycleBin>,
    op: &OperationId,
    selection: Option<&[u32]>,
    dry_run: bool,
    guards: &RestoreGuards,
) -> Result<RestoreReport, ErrorPayload> {
    let index = load_index(journal)?;
    let entry = index
        .operation(op)
        .ok_or_else(|| err("history.unknownOperation"))?;
    let candidates = index.restore_candidates(op);

    // Requested items in item order; unknown indices are ignored.
    let wanted: BTreeSet<u32> = match selection {
        Some(ids) => ids.iter().copied().collect(),
        None => candidates.iter().map(|c| c.index).collect(),
    };
    let mut results: Vec<RestoreItemResult> = Vec::new();
    let mut runnable: Vec<&RestoreCandidate> = Vec::new();
    for idx in wanted {
        match candidates.iter().find(|c| c.index == idx) {
            Some(c) if undo_supported(c.action) => runnable.push(c),
            Some(c) => results.push(RestoreItemResult {
                index: c.index,
                path: c.path.clone(),
                size: c.size,
                status: RestoreStatus::NotSupported,
            }),
            None => {
                if let Some(i) = entry.items.iter().find(|i| i.index == idx) {
                    results.push(RestoreItemResult {
                        index: idx,
                        path: i.intent.path.clone(),
                        size: i.intent.size,
                        status: RestoreStatus::NotRestorable,
                    });
                }
            }
        }
    }

    let mut report = RestoreReport {
        restore_operation: None,
        dry_run,
        items: Vec::new(),
        journal_error: false,
    };
    if !runnable.is_empty() {
        if !dry_run && bin.is_none() {
            return Err(err("history.recycleUnavailable"));
        }
        let mut handle = journal.with(|j| j.begin_operation(ActionKind::Restore, dry_run))?;
        report.restore_operation = Some(handle.id().clone());
        let mut stopped = false;
        for chunk in runnable.chunks(RESTORE_BATCH) {
            let not_run = |c: &&RestoreCandidate| RestoreItemResult {
                index: c.index,
                path: c.path.clone(),
                size: c.size,
                status: RestoreStatus::NotRun,
            };
            if stopped {
                results.extend(chunk.iter().map(not_run));
                continue;
            }
            let intents: Vec<IntentItem> = chunk
                .iter()
                .map(|c| IntentItem {
                    action: ActionKind::Restore,
                    path: c.path.clone(),
                    canonical: c.canonical.clone(),
                    size: c.size,
                    fs_id: None,
                    volume_serial: None,
                    related: Some(c.recycle_id.clone()),
                    unpin: None,
                    hardlink: None,
                })
                .collect();
            let batch = match journal.with(|j| j.write_intents(&mut handle, intents)) {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!(error = %e, "restore intent not recorded; stopping");
                    stopped = true;
                    report.journal_error = true;
                    results.extend(chunk.iter().map(not_run));
                    continue;
                }
            };
            // Execute exactly the durable intents.
            let (outcomes, statuses): (Vec<Outcome>, Vec<RestoreStatus>) = batch
                .items()
                .iter()
                .map(|it| match (dry_run, bin) {
                    (false, Some(bin)) => restore_one(bin, it, guards),
                    _ => (Outcome::Simulated, RestoreStatus::Simulated),
                })
                .unzip();
            for (c, status) in chunk.iter().zip(statuses) {
                results.push(RestoreItemResult {
                    index: c.index,
                    path: c.path.clone(),
                    size: c.size,
                    status,
                });
            }
            if let Err(e) = journal.with(|j| j.write_results(&mut handle, batch, outcomes)) {
                // The items ran; the next launch reports them as incomplete.
                tracing::warn!(error = %e, "restore results not recorded; stopping");
                stopped = true;
                report.journal_error = true;
            }
        }
        let status = if stopped {
            EndStatus::Aborted
        } else {
            EndStatus::Completed
        };
        // Fails (writes nothing) if a batch still lacks results; the startup scan covers it.
        if journal.with(|j| j.end_operation(handle, status)).is_err() {
            report.journal_error = true;
        }
    }
    results.sort_by_key(|r| r.index);
    report.items = results;
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// Undo of "make online-only" (pin again)
// ---------------------------------------------------------------------------------------------

/// Items per journal batch when pinning again.
const REPIN_BATCH: usize = 1000;

/// Result of pinning one item again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[ts(export)]
pub enum RepinStatus {
    /// The previous pin state was restored.
    Repinned,
    /// Dry run: would have been pinned again (nothing changed).
    Simulated,
    /// Left unchanged: another file has the path, the pin state changed since, the file is
    /// gone, … (`reason` is the journal skip code).
    Refused {
        /// Skip code (`identityChanged`, `pinChanged`, `missing`, …).
        reason: String,
    },
    /// The OS call failed.
    Failed {
        /// OS error code.
        code: u32,
    },
    /// The item was not unpinned by this operation, or is already pinned again.
    NotRepinnable,
    /// Not attempted: recording in the journal failed before it.
    NotRun,
}

/// Per-item result of [`repin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepinItemResult {
    /// Index of the item in the original operation.
    pub index: u32,
    /// Path.
    pub path: String,
    /// Size at scan time.
    pub size: u64,
    /// The restored state was `pinned`: the provider downloads the file again.
    pub downloads: bool,
    /// What happened.
    pub status: RepinStatus,
}

/// Result of [`repin`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RepinReport {
    /// The `repin` operation written to the journal (`None` if nothing was attempted).
    pub repin_operation: Option<OperationId>,
    /// Dry run: nothing was changed.
    pub dry_run: bool,
    /// One entry per requested item, in item order.
    pub items: Vec<RepinItemResult>,
    /// Writing the journal failed part-way; later items were not attempted.
    pub journal_error: bool,
}

/// What pinning one item again did: the journal outcome and the UI status.
fn repin_one(ops: &dyn OnlineOnlyOps, c: &RepinCandidate, path: &str) -> (Outcome, RepinStatus) {
    match ops.repin(Path::new(path), &c.record) {
        Ok(()) => (Outcome::succeeded(None), RepinStatus::Repinned),
        Err(OnlineOnlyError::Os { code, .. }) => (
            Outcome::Failed {
                code,
                message: None,
            },
            RepinStatus::Failed { code },
        ),
        Err(e) => (
            Outcome::Skipped {
                reason: e.code().into(),
            },
            RepinStatus::Refused {
                reason: e.code().into(),
            },
        ),
    }
}

/// Undo of "make online-only": pins items of `op` again with their recorded previous state
/// (`selection`: item indices; `None`: every repinnable item). `ops` may be `None` only for a
/// dry run.
///
/// Restoring "always keep on this device" makes the provider download the file again, so if
/// any selected item would be restored to `pinned`, `confirm_downloads` must be `true` (the
/// UI sets it after the user confirmed that); otherwise nothing runs
/// (`history.confirmDownloads`).
///
/// Write-ahead per batch: intents (flushed) → repin → results (flushed). The platform refuses
/// an item whose file id / volume serial differ from the journaled record or whose pin state
/// is no longer `UNPINNED`.
pub fn repin(
    journal: &JournalService,
    ops: Option<&dyn OnlineOnlyOps>,
    op: &OperationId,
    selection: Option<&[u32]>,
    dry_run: bool,
    confirm_downloads: bool,
) -> Result<RepinReport, ErrorPayload> {
    let index = load_index(journal)?;
    let entry = index
        .operation(op)
        .ok_or_else(|| err("history.unknownOperation"))?;
    let candidates = index.repin_candidates(op);
    let wanted: BTreeSet<u32> = match selection {
        Some(ids) => ids.iter().copied().collect(),
        None => candidates.iter().map(|c| c.index).collect(),
    };
    let mut results: Vec<RepinItemResult> = Vec::new();
    let mut runnable: Vec<&RepinCandidate> = Vec::new();
    for idx in wanted {
        if let Some(c) = candidates.iter().find(|c| c.index == idx) {
            runnable.push(c);
        } else if let Some(i) = entry.items.iter().find(|i| i.index == idx) {
            results.push(RepinItemResult {
                index: idx,
                path: i.intent.path.clone(),
                size: i.intent.size,
                downloads: false,
                status: RepinStatus::NotRepinnable,
            });
        }
    }
    let mut report = RepinReport {
        repin_operation: None,
        dry_run,
        items: Vec::new(),
        journal_error: false,
    };
    if runnable.iter().any(|c| c.downloads()) && !confirm_downloads {
        return Err(err("history.confirmDownloads"));
    }
    if !runnable.is_empty() {
        if !dry_run && ops.is_none() {
            return Err(err("history.unsupported"));
        }
        let mut handle = journal.with(|j| j.begin_operation(ActionKind::Repin, dry_run))?;
        report.repin_operation = Some(handle.id().clone());
        let mut stopped = false;
        for chunk in runnable.chunks(REPIN_BATCH) {
            let row = |c: &RepinCandidate, status| RepinItemResult {
                index: c.index,
                path: c.path.clone(),
                size: c.size,
                downloads: c.downloads(),
                status,
            };
            if stopped {
                results.extend(chunk.iter().map(|c| row(c, RepinStatus::NotRun)));
                continue;
            }
            let intents: Vec<IntentItem> = chunk
                .iter()
                .map(|c| IntentItem {
                    action: ActionKind::Repin,
                    path: c.path.clone(),
                    canonical: c.canonical.clone(),
                    size: c.size,
                    fs_id: c.record.fs_id,
                    volume_serial: c.record.volume_serial,
                    related: Some(repin_ref(&c.op, c.index)),
                    unpin: None,
                    hardlink: None,
                })
                .collect();
            let batch = match journal.with(|j| j.write_intents(&mut handle, intents)) {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!(error = %e, "repin intent not recorded; stopping");
                    stopped = true;
                    report.journal_error = true;
                    results.extend(chunk.iter().map(|c| row(c, RepinStatus::NotRun)));
                    continue;
                }
            };
            // Execute exactly the durable intents.
            let (outcomes, statuses): (Vec<Outcome>, Vec<RepinStatus>) = chunk
                .iter()
                .zip(batch.items())
                .map(|(c, it)| match (dry_run, ops) {
                    (false, Some(ops)) => repin_one(ops, c, &it.path),
                    _ => (Outcome::Simulated, RepinStatus::Simulated),
                })
                .unzip();
            for (c, status) in chunk.iter().zip(statuses) {
                results.push(row(c, status));
            }
            if let Err(e) = journal.with(|j| j.write_results(&mut handle, batch, outcomes)) {
                tracing::warn!(error = %e, "repin results not recorded; stopping");
                stopped = true;
                report.journal_error = true;
            }
        }
        let status = if stopped {
            EndStatus::Aborted
        } else {
            EndStatus::Completed
        };
        if journal.with(|j| j.end_operation(handle, status)).is_err() {
            report.journal_error = true;
        }
    }
    results.sort_by_key(|r| r.index);
    report.items = results;
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

/// Runs `f` on a blocking thread (journal files and the Recycle Bin are disk I/O).
async fn blocking<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(&AppHandle) -> Result<T, ErrorPayload> + Send + 'static,
) -> Result<T, ErrorPayload> {
    tauri::async_runtime::spawn_blocking(move || f(&app))
        .await
        .map_err(|_| err("history.failed"))?
}

/// Unacknowledged operations interrupted by an abnormal termination of an earlier launch.
#[tauri::command]
pub async fn history_startup_report(app: AppHandle) -> Result<StartupReport, ErrorPayload> {
    blocking(app, |app| {
        let days = app.state::<SettingsStore>().get().journal_retention_days;
        Ok(app
            .state::<HistoryService>()
            .startup_report(&app.state::<JournalService>(), days))
    })
    .await
}

/// The user has seen the interrupted operations `ids` (notice dismissed or history opened).
#[tauri::command]
pub async fn history_acknowledge(
    app: AppHandle,
    ids: Vec<OperationId>,
) -> Result<(), ErrorPayload> {
    blocking(app, move |app| {
        app.state::<HistoryService>()
            .acknowledge(&app.state::<JournalService>(), &ids)
    })
    .await
}

/// Operations, newest first.
#[tauri::command]
pub async fn history_list(
    app: AppHandle,
    offset: u32,
    limit: u32,
) -> Result<Page<OperationSummary>, ErrorPayload> {
    blocking(app, move |app| {
        with_recheck(app, |r| {
            list(&app.state::<JournalService>(), offset, limit, r)
        })
    })
    .await
}

/// Runs `f` with the follow-up re-check of this platform (`None` where Cloud Files is not
/// available).
fn with_recheck<T>(app: &AppHandle, f: impl FnOnce(Option<FollowUpRecheck<'_>>) -> T) -> T {
    let active = app
        .state::<crate::online_actions::OnlineActionService>()
        .following();
    match crate::online_actions::online_platform() {
        Ok((ops, _)) => f(Some(FollowUpRecheck {
            ops: ops.as_ref(),
            active: &active,
        })),
        Err(_) => f(None),
    }
}

/// A page of an operation's items.
#[tauri::command]
pub async fn history_items(
    app: AppHandle,
    op_id: OperationId,
    offset: u32,
    limit: u32,
) -> Result<Page<HistoryItemRow>, ErrorPayload> {
    blocking(app, move |app| {
        with_recheck(app, |r| {
            items(&app.state::<JournalService>(), &op_id, offset, limit, r)
        })
    })
    .await
}

/// The journal path of one item of an operation.
fn item_path(
    journal: &JournalService,
    op: &OperationId,
    index: u32,
) -> Result<String, ErrorPayload> {
    let idx = load_index(journal)?;
    let mut offset = 0;
    loop {
        let page = idx
            .operation_items(op, offset, MAX_PAGE)
            .ok_or_else(|| err("history.unknownOperation"))?;
        if let Some(i) = page.items.iter().find(|i| i.index == index) {
            return Ok(i.path.clone());
        }
        offset += MAX_PAGE;
        if offset >= page.total {
            return Err(ErrorPayload::new("reveal.notFound", serde_json::json!({})));
        }
    }
}

/// Shows a history item in Explorer. The path comes from the journal on this side (the
/// WebView sends only the operation id and item index); a path that no longer exists falls
/// back to its nearest existing parent folder. Only attributes are read.
#[tauri::command]
pub async fn history_reveal(
    app: AppHandle,
    op_id: OperationId,
    index: u32,
) -> Result<(), ErrorPayload> {
    use crate::commands::{launch_explorer, reveal_error};
    use crate::reveal;
    blocking(app, move |app| {
        let path = item_path(&app.state::<JournalService>(), &op_id, index)?;
        let (target, ancestors) = reveal::plan_path(&path).map_err(reveal_error)?;
        let target = reveal::resolve_existing(target, ancestors, reveal::exists_on_disk)
            .map_err(reveal_error)?;
        launch_explorer(&reveal::explorer_arg(&target))
    })
    .await
}

/// Exports one operation (or all with `null`) as CSV into the Downloads folder; returns the
/// file path.
#[tauri::command]
pub async fn history_export_csv(
    app: AppHandle,
    op_id: Option<OperationId>,
) -> Result<String, ErrorPayload> {
    blocking(app, move |app| {
        let dir = downloads_dir()?;
        export_csv(&app.state::<JournalService>(), op_id.as_ref(), &dir)
            .map(|p| p.to_string_lossy().into_owned())
    })
    .await
}

/// Undo: restores items of `op_id` from the Recycle Bin (`item_ids` `null`: all of them).
/// Respects the effective dry-run setting.
#[tauri::command]
pub async fn history_restore(
    app: AppHandle,
    op_id: OperationId,
    item_ids: Option<Vec<u32>>,
) -> Result<RestoreReport, ErrorPayload> {
    blocking(app, move |app| {
        // One file-changing run at a time (shared with action executions).
        let _permit = app
            .state::<ExecutionGate>()
            .try_acquire()
            .ok_or_else(|| err("history.busy"))?;
        let dry_run = dry_run_forced() || app.state::<SettingsStore>().get().dry_run;
        let bin = if dry_run {
            None
        } else {
            Some(
                app.state::<RecycleService>()
                    .get()
                    .map_err(|_| err("history.recycleUnavailable"))?,
            )
        };
        restore(
            &app.state::<JournalService>(),
            bin.as_deref(),
            &op_id,
            item_ids.as_deref(),
            dry_run,
            &RestoreGuards::platform(),
        )
    })
    .await
}

/// Undo of "make online-only": pins items of `op_id` again (`item_ids` `null`: all of them).
/// Respects the effective dry-run setting. Restoring `pinned` downloads the file again: the UI
/// asks before and passes `confirm_downloads`; without it such a request is refused.
#[tauri::command]
pub async fn history_repin(
    app: AppHandle,
    op_id: OperationId,
    item_ids: Option<Vec<u32>>,
    confirm_downloads: bool,
) -> Result<RepinReport, ErrorPayload> {
    blocking(app, move |app| {
        let _permit = app
            .state::<ExecutionGate>()
            .try_acquire()
            .ok_or_else(|| err("history.busy"))?;
        let dry_run = dry_run_forced() || app.state::<SettingsStore>().get().dry_run;
        let ops = if dry_run {
            None
        } else {
            Some(
                crate::online_actions::online_platform()
                    .map_err(|_| err("history.unsupported"))?
                    .0,
            )
        };
        repin(
            &app.state::<JournalService>(),
            ops.as_deref(),
            &op_id,
            item_ids.as_deref(),
            dry_run,
            confirm_downloads,
        )
    })
    .await
}

#[cfg(test)]
mod tests;
