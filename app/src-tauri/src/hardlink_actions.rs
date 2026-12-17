//! Hardlink replacement of duplicates (spec 8.3, M5-03): Tauri adapters over
//! `ods_core::pipeline::hardlink`.
//!
//! - `hardlink_preview` selects (keep, replace) pairs on a stored scan and keeps the preview
//!   here; the WebView gets the summary (with the §8.3 warnings) and paged rows.
//! - `hardlink_execute` checks the bulk confirmation synchronously, then runs the pipeline on
//!   a dedicated thread holding the [`ExecutionGate`], streaming [`ActionEvent`]s. A preview
//!   executes at most once. The effective dry run is re-read at execution time and ORed with
//!   the preview's; release builds always run dry ([`dry_run_forced`]).
//! - `history_hardlink_undo` turns replaced files back into independent files (the original
//!   file is restored from the Recycle Bin; refused, never copied, if it is no longer there).
//! - `hardlink_recover` resolves replacements and undos interrupted by a crash (also run
//!   automatically once at startup, [`recover_at_startup`]): every one is rolled back to the
//!   original file from what is found on disk.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ods_core::hardlink::HardlinkOps;
use ods_core::journal::{JournalIndex, OperationId};
use ods_core::pipeline::{
    ExecProgress, ExecuteOptions, ExecutionReport, FreeSpace, HardlinkExcluded, HardlinkPlatform,
    HardlinkPreview, HardlinkRecoveryResult, HardlinkRow, HardlinkSelection, HardlinkSummary,
    HardlinkUndoError, HardlinkUndoReport, ItemResult, ResultFilter, Revalidator, UndoGuards,
    check_execute_hardlink, execute_hardlink, preview_hardlink, recover_hardlinks, undo_hardlinks,
};
use ods_core::query::Page;
use ods_core::scan::CancelToken;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager};
use ts_rs::TS;

use crate::actions::{ActionEvent, ServiceJournal, context, scan_result};
use crate::execution::ExecutionGate;
use crate::history::RestoreGuards;
use crate::journal_service::JournalService;
use crate::recycle_service::RecycleService;
use crate::scan_service::{ErrorPayload, ScanResult};
use crate::settings::{SettingsStore, dry_run_forced};

/// Previews kept per launch.
const MAX_PREVIEWS: usize = 4;
/// Execution reports kept for result paging.
const MAX_REPORTS: usize = 4;

fn err(code: &str) -> ErrorPayload {
    ErrorPayload::new(code, serde_json::json!({}))
}

/// A hardlink preview as returned to the UI.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct HardlinkPreviewHandle {
    /// Id for the paging / execute commands.
    pub preview_id: u32,
    /// Aggregates and the warnings to show.
    pub summary: HardlinkSummary,
}

struct StoredPreview {
    id: u32,
    scan_id: u64,
    preview: Arc<HardlinkPreview>,
}

#[derive(Default)]
struct State {
    next_id: u32,
    previews: VecDeque<StoredPreview>,
    running: Option<(u32, CancelToken)>,
    reports: VecDeque<(u32, Arc<ExecutionReport>)>,
}

/// Tauri-managed state of hardlink replacement.
#[derive(Default)]
pub struct HardlinkActionService {
    state: Mutex<State>,
}

impl HardlinkActionService {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn store_preview(&self, scan_id: u64, preview: HardlinkPreview) -> u32 {
        let mut s = self.lock();
        s.next_id = s.next_id.wrapping_add(1);
        let id = s.next_id;
        s.previews.push_back(StoredPreview {
            id,
            scan_id,
            preview: Arc::new(preview),
        });
        while s.previews.len() > MAX_PREVIEWS {
            s.previews.pop_front();
        }
        id
    }

    fn preview(&self, id: u32) -> Result<(u64, Arc<HardlinkPreview>), ErrorPayload> {
        self.lock()
            .previews
            .iter()
            .find(|p| p.id == id)
            .map(|p| (p.scan_id, p.preview.clone()))
            .ok_or_else(|| err("actions.stale"))
    }

    fn start(&self, id: u32, cancel: CancelToken) -> Result<(), ErrorPayload> {
        let mut s = self.lock();
        if s.running.is_some() {
            return Err(err("actions.busy"));
        }
        let Some(pos) = s.previews.iter().position(|p| p.id == id) else {
            return Err(err("actions.stale"));
        };
        s.previews.remove(pos);
        s.running = Some((id, cancel));
        Ok(())
    }

    fn finish(&self, id: u32, report: Option<Arc<ExecutionReport>>) {
        let mut s = self.lock();
        if s.running.as_ref().is_some_and(|(r, _)| *r == id) {
            s.running = None;
        }
        if let Some(report) = report {
            s.reports.push_back((id, report));
            while s.reports.len() > MAX_REPORTS {
                s.reports.pop_front();
            }
        }
    }

    fn cancel(&self) {
        if let Some((_, token)) = &self.lock().running {
            token.cancel();
        }
    }

    fn report(&self, id: u32) -> Result<Arc<ExecutionReport>, ErrorPayload> {
        self.lock()
            .reports
            .iter()
            .find(|(r, _)| *r == id)
            .map(|(_, r)| r.clone())
            .ok_or_else(|| err("actions.stale"))
    }
}

/// The platform's hardlink operations.
#[cfg(windows)]
fn hardlink_ops() -> Result<Box<dyn HardlinkOps>, ErrorPayload> {
    Ok(Box::new(ods_win::hardlink::WinHardlinkOps::new()))
}

#[cfg(not(windows))]
fn hardlink_ops() -> Result<Box<dyn HardlinkOps>, ErrorPayload> {
    Err(err("actions.unsupported"))
}

/// Attribute-only re-validation and free-space measurement.
type PlatformFs = (Box<dyn Revalidator>, Box<dyn FreeSpace>);

#[cfg(windows)]
fn platform_fs() -> Result<PlatformFs, ErrorPayload> {
    let fs = ods_win::revalidate::WinRevalidator;
    Ok((Box::new(fs), Box::new(fs)))
}

#[cfg(not(windows))]
fn platform_fs() -> Result<PlatformFs, ErrorPayload> {
    Err(err("actions.unsupported"))
}

fn effective_dry_run(app: &AppHandle) -> bool {
    dry_run_forced() || app.state::<SettingsStore>().get().dry_run
}

async fn blocking<T: Send + 'static>(
    app: AppHandle,
    f: impl FnOnce(&AppHandle) -> Result<T, ErrorPayload> + Send + 'static,
) -> Result<T, ErrorPayload> {
    tauri::async_runtime::spawn_blocking(move || f(&app))
        .await
        .map_err(|_| err("actions.failed"))?
}

/// Computes and stores the hardlink preview of `selection` on scan `scan_id`.
pub(crate) fn make_preview(
    app: &AppHandle,
    scan_id: u64,
    selection: &HardlinkSelection,
) -> Result<HardlinkPreviewHandle, ErrorPayload> {
    let r = scan_result(app, scan_id)?;
    let ctx = context(&r)?;
    hardlink_ops()?;
    let bin = app
        .state::<RecycleService>()
        .get()
        .map_err(|_| err("actions.recycleUnavailable"))?;
    let settings = app.state::<SettingsStore>().get();
    let p = preview_hardlink(
        &ctx,
        selection,
        bin.as_ref(),
        &settings.bulk,
        effective_dry_run(app),
    );
    let summary = p.summary.clone();
    let preview_id = app
        .state::<HardlinkActionService>()
        .store_preview(scan_id, p);
    Ok(HardlinkPreviewHandle {
        preview_id,
        summary,
    })
}

/// Computes the hardlink preview of `selection` on scan `scan_id`.
#[tauri::command]
pub async fn hardlink_preview(
    app: AppHandle,
    scan_id: u64,
    selection: HardlinkSelection,
) -> Result<HardlinkPreviewHandle, ErrorPayload> {
    blocking(app, move |app| make_preview(app, scan_id, &selection)).await
}

/// A page of the pairs of a hardlink preview.
#[tauri::command]
pub fn hardlink_preview_items(
    service: tauri::State<'_, HardlinkActionService>,
    preview_id: u32,
    offset: u32,
    limit: u32,
) -> Result<Page<HardlinkRow>, ErrorPayload> {
    let (_, p) = service.preview(preview_id)?;
    Ok(p.rows(offset, limit))
}

/// A page of the excluded pairs of a hardlink preview.
#[tauri::command]
pub fn hardlink_preview_excluded(
    service: tauri::State<'_, HardlinkActionService>,
    preview_id: u32,
    offset: u32,
    limit: u32,
) -> Result<Page<HardlinkExcluded>, ErrorPayload> {
    let (_, p) = service.preview(preview_id)?;
    Ok(p.excluded_page(offset, limit))
}

/// Executes a hardlink preview. Returns once the confirmation is checked and the worker
/// started; progress and the result arrive on `on_event`.
#[tauri::command]
pub async fn hardlink_execute(
    app: AppHandle,
    preview_id: u32,
    typed_confirmation: Option<String>,
    on_event: Channel<ActionEvent>,
) -> Result<(), ErrorPayload> {
    blocking(app, move |app| {
        let service = app.state::<HardlinkActionService>();
        let (scan_id, p) = service.preview(preview_id)?;
        let r = scan_result(app, scan_id)?;
        let ctx = context(&r)?;
        if !p.matches(&ctx) {
            return Err(err("actions.stalePreview"));
        }
        let opts = ExecuteOptions {
            dry_run: effective_dry_run(app),
            typed_confirmation,
            permanent_delete: None,
        };
        check_execute_hardlink(&p, &opts).map_err(|e| err(e.code()))?;
        let ops = hardlink_ops()?;
        let (fs, space) = platform_fs()?;
        let bin = app
            .state::<RecycleService>()
            .get()
            .map_err(|_| err("actions.recycleUnavailable"))?;
        let permit = app
            .state::<ExecutionGate>()
            .try_acquire()
            .ok_or_else(|| err("actions.busy"))?;
        let cancel = CancelToken::new();
        service.start(preview_id, cancel.clone())?;

        let app = app.clone();
        let spawned = std::thread::Builder::new()
            .name("ods-hardlink".into())
            .spawn(move || {
                let _permit = permit;
                let platform = HardlinkPlatform {
                    ops: ops.as_ref(),
                    bin: bin.as_ref(),
                    fs: fs.as_ref(),
                    space: space.as_ref(),
                };
                let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    run_execution(
                        &app, preview_id, &r, &p, &opts, platform, &cancel, &on_event,
                    );
                }))
                .is_err();
                if panicked {
                    // The journal keeps the item's last step. Recover now, still holding the
                    // execution permit (nothing else can act meanwhile), so a half-done item
                    // is not left until the next start; what stays unresolved is retried then.
                    tracing::error!("hardlink worker panicked; execution ended");
                    recover_after_panic(&app.state::<JournalService>());
                    app.state::<HardlinkActionService>()
                        .finish(preview_id, None);
                    let _ = on_event.send(ActionEvent::Failed {
                        error: err("actions.failed"),
                    });
                }
            });
        if spawned.is_err() {
            service.finish(preview_id, None);
            return Err(err("actions.failed"));
        }
        Ok(())
    })
    .await
}

#[allow(clippy::too_many_arguments)]
fn run_execution(
    app: &AppHandle,
    preview_id: u32,
    r: &ScanResult,
    p: &HardlinkPreview,
    opts: &ExecuteOptions,
    platform: HardlinkPlatform<'_>,
    cancel: &CancelToken,
    on_event: &Channel<ActionEvent>,
) {
    let service = app.state::<HardlinkActionService>();
    let journal = app.state::<JournalService>();
    let ctx = match context(r) {
        Ok(c) => c,
        Err(e) => {
            service.finish(preview_id, None);
            let _ = on_event.send(ActionEvent::Failed { error: e });
            return;
        }
    };
    let mut on_progress = |pr: &ExecProgress| {
        let _ = on_event.send(ActionEvent::Progress { progress: *pr });
    };
    let result = execute_hardlink(
        &ctx,
        p,
        opts,
        platform,
        &ServiceJournal(&journal),
        cancel,
        &mut on_progress,
    );
    match result {
        Ok(report) => {
            let summary = report.summary.clone();
            tracing::info!(
                operation = ?summary.operation,
                dry_run = summary.dry_run,
                status = ?summary.status,
                "hardlink replacement finished"
            );
            service.finish(preview_id, Some(Arc::new(report)));
            let _ = on_event.send(ActionEvent::Finished { summary });
        }
        Err(e) => {
            tracing::warn!(error = %e, "hardlink replacement did not start");
            service.finish(preview_id, None);
            let _ = on_event.send(ActionEvent::Failed {
                error: err(e.code()),
            });
        }
    }
}

/// Requests cancellation of the running hardlink execution (between pairs; a pair in
/// progress is completed or rolled back).
#[tauri::command]
pub fn hardlink_cancel(service: tauri::State<'_, HardlinkActionService>) {
    service.cancel();
}

/// A page of the item results of a finished hardlink execution.
#[tauri::command]
pub fn hardlink_result_items(
    service: tauri::State<'_, HardlinkActionService>,
    preview_id: u32,
    filter: ResultFilter,
    offset: u32,
    limit: u32,
) -> Result<Page<ItemResult>, ErrorPayload> {
    Ok(service.report(preview_id)?.rows(filter, offset, limit))
}

fn load_index(journal: &JournalService) -> Result<JournalIndex, ErrorPayload> {
    let dir = journal.with(|j| Ok(j.dir().to_path_buf()))?;
    Ok(JournalIndex::load(&dir))
}

/// Undo of hardlink replacement: turns the replaced files of `op_id` back into independent
/// files (`item_ids` `null`: all undoable items). Respects the effective dry-run setting.
#[tauri::command]
pub async fn history_hardlink_undo(
    app: AppHandle,
    op_id: OperationId,
    item_ids: Option<Vec<u32>>,
) -> Result<HardlinkUndoReport, ErrorPayload> {
    blocking(app, move |app| {
        let _permit = app
            .state::<ExecutionGate>()
            .try_acquire()
            .ok_or_else(|| err("history.busy"))?;
        let dry_run = effective_dry_run(app);
        let (ops, bin) = if dry_run {
            (None, None)
        } else {
            (
                Some(hardlink_ops().map_err(|_| err("history.unsupported"))?),
                Some(
                    app.state::<RecycleService>()
                        .get()
                        .map_err(|_| err("history.recycleUnavailable"))?,
                ),
            )
        };
        let journal = app.state::<JournalService>();
        let index = load_index(&journal)?;
        let guards = RestoreGuards::platform();
        undo_hardlinks(
            &index,
            &ServiceJournal(&journal),
            ops.as_deref(),
            bin.as_deref(),
            &op_id,
            item_ids.as_deref(),
            dry_run,
            UndoGuards {
                denylist: &guards.denylist,
                sync_roots: &guards.sync_roots,
            },
        )
        .map_err(|e| match e {
            HardlinkUndoError::UnknownOperation => err("history.unknownOperation"),
            HardlinkUndoError::Unavailable => err("history.unsupported"),
            HardlinkUndoError::Journal(e) => {
                tracing::warn!(error = %e, "journal write failed");
                err("history.journalFailed")
            }
        })
    })
    .await
}

/// Resolves interrupted hardlink replacements and undos (see [`recover`]).
fn recover(journal: &JournalService) -> Result<Vec<HardlinkRecoveryResult>, ErrorPayload> {
    let index = load_index(journal)?;
    if index.hardlink_recovery_candidates().is_empty() {
        return Ok(Vec::new());
    }
    let ops = hardlink_ops()?;
    let results = recover_hardlinks(&index, &ServiceJournal(journal), ops.as_ref());
    for r in &results {
        tracing::info!(
            op = %r.op.0,
            item = r.index,
            state = ?r.state,
            journaled = r.journaled,
            "hardlink recovery"
        );
    }
    Ok(results)
}

/// Recovery right after a panicked hardlink worker (the caller holds the execution permit).
/// A panic in the recovery itself is caught and logged: the next start retries.
fn recover_after_panic(journal: &JournalService) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| recover(journal))) {
        Ok(Ok(results)) => {
            tracing::info!(
                items = results.len(),
                "hardlink recovery after a worker panic"
            );
        }
        Ok(Err(e)) => tracing::warn!(code = %e.code, "hardlink recovery after a panic failed"),
        Err(_) => tracing::error!("hardlink recovery after a panic panicked"),
    }
}

/// Startup: recovers interrupted hardlink items once, before any new action can start (the
/// caller holds no permit; this takes the [`ExecutionGate`] if it is free and otherwise leaves
/// the work to `hardlink_recover`).
pub fn recover_at_startup(app: &AppHandle) {
    let Some(_permit) = app.state::<ExecutionGate>().try_acquire() else {
        tracing::warn!("hardlink recovery skipped at startup: an action is running");
        return;
    };
    if let Err(e) = recover(&app.state::<JournalService>()) {
        tracing::warn!(code = %e.code, "hardlink recovery at startup failed");
    }
}

/// Resolves interrupted hardlink replacements and undos now; returns what was found and done
/// for each.
#[tauri::command]
pub async fn hardlink_recover(app: AppHandle) -> Result<Vec<HardlinkRecoveryResult>, ErrorPayload> {
    blocking(app, |app| {
        let _permit = app
            .state::<ExecutionGate>()
            .try_acquire()
            .ok_or_else(|| err("history.busy"))?;
        recover(&app.state::<JournalService>())
    })
    .await
}

#[cfg(test)]
mod tests {
    use ods_core::pipeline::mock::TestScan;
    use ods_core::recycle::mock::MockRecycleBin;
    use ods_core::scan::mock::{dir, file};
    use ods_core::settings::BulkThresholds;

    use super::*;

    fn some_preview() -> HardlinkPreview {
        let t = TestScan::new(dir("", [file("a.bin", 1)]));
        preview_hardlink(
            &t.ctx(),
            &HardlinkSelection::default(),
            &MockRecycleBin::new(),
            &BulkThresholds::default(),
            true,
        )
    }

    #[test]
    fn a_preview_starts_at_most_once_and_one_execution_runs_at_a_time() {
        let s = HardlinkActionService::default();
        let a = s.store_preview(7, some_preview());
        let b = s.store_preview(7, some_preview());
        s.start(a, CancelToken::new()).unwrap();
        assert_eq!(s.preview(a).unwrap_err().code, "actions.stale");
        assert_eq!(
            s.start(b, CancelToken::new()).unwrap_err().code,
            "actions.busy"
        );
        let token = s.lock().running.as_ref().unwrap().1.clone();
        s.cancel();
        assert!(token.is_cancelled());
        s.finish(a, None);
        s.start(b, CancelToken::new()).unwrap();
    }

    /// L6: the recovery that runs right after a worker panic puts back an item the panic left
    /// renamed (real files in a temp dir).
    #[cfg(windows)]
    #[test]
    fn recovery_after_a_panic_puts_the_original_back() {
        use ods_core::hardlink::HardlinkRecord;
        use ods_core::journal::{ActionKind, IntentItem, Journal};
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (tmp.path().join("a.bin"), tmp.path().join("b.bin"));
        std::fs::write(&a, b"same").unwrap();
        std::fs::write(&b, b"same").unwrap();
        let ops = ods_win::hardlink::WinHardlinkOps::new();
        let (oa, ob) = (
            ops.inspect(&a).unwrap().unwrap(),
            ops.inspect(&b).unwrap().unwrap(),
        );
        let t = tmp.path().join("b.bin.ods-hl-0000000000000001");
        let jdir = tmp.path().join("journal");
        {
            let mut j = Journal::open(&jdir).unwrap();
            let mut op = j
                .begin_operation(ActionKind::HardlinkReplace, false)
                .unwrap();
            let _pending = j
                .write_intents(
                    &mut op,
                    vec![IntentItem {
                        action: ActionKind::HardlinkReplace,
                        path: b.to_string_lossy().into_owned(),
                        canonical: None,
                        size: 4,
                        fs_id: ob.fs_id,
                        volume_serial: ob.volume_serial,
                        related: Some(a.to_string_lossy().into_owned()),
                        unpin: None,
                        hardlink: Some(HardlinkRecord {
                            keep_path: a.to_string_lossy().into_owned(),
                            keep_canonical: None,
                            keep_fs_id: oa.fs_id.unwrap(),
                            replace_fs_id: ob.fs_id.unwrap(),
                            volume_serial: ob.volume_serial.unwrap(),
                            temp_path: t.to_string_lossy().into_owned(),
                            temp_canonical: None,
                            size: 4,
                            replace_modified: ob.modified,
                            keep_modified: oa.modified,
                            content_hash: None,
                        }),
                    }],
                )
                .unwrap();
        }
        // The worker "panicked" right after renaming B to T.
        std::fs::rename(&b, &t).unwrap();
        let svc = JournalService::open(&jdir);
        recover_after_panic(&svc);
        assert_eq!(ops.inspect(&b).unwrap().unwrap().fs_id, ob.fs_id);
        assert!(!t.exists());
    }

    #[test]
    fn old_previews_are_dropped() {
        let s = HardlinkActionService::default();
        let first = s.store_preview(1, some_preview());
        for _ in 0..MAX_PREVIEWS {
            s.store_preview(1, some_preview());
        }
        assert!(s.preview(first).is_err());
    }
}
