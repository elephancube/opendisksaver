//! Recycle Bin / permanent-delete actions (spec 10.1-10.3): Tauri adapters over
//! `ods_core::pipeline`.
//!
//! - `action_preview` computes a preview of a selection on a stored scan and keeps it here
//!   (the WebView gets the summary and paged rows, never the full item list).
//! - `action_execute` checks the confirmations synchronously (bulk typed confirmation and the
//!   per-operation permanent-delete consent are enforced here, not only in the UI), then runs
//!   the pipeline on a dedicated thread, streaming [`ActionEvent`]s. A preview executes at most
//!   once. The effective dry run is re-read from the settings at execution time and ORed with
//!   the preview's; release builds always run dry ([`dry_run_forced`]).
//! - Removed nodes are recorded in the scan's `RemovedNodes`, so tree rows show them as removed.
//! - One file-changing run at a time: an execution holds the [`ExecutionGate`] (shared with
//!   undo) until its worker ends.
//! - A panic on the worker is caught: the execution is marked finished (so later executions
//!   are not refused as busy forever) and the UI gets a `failed` event. The journal is left as
//!   the panic left it: a batch whose intent was written without results stays outstanding,
//!   and the next launch's startup scan reports the operation as interrupted.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use ods_core::hardlink::{HardlinkStep, RecoveryState};
use ods_core::journal::{
    ActionKind, EndStatus, IntentItem, Journal, JournalError, OperationHandle, OperationId,
    Outcome, PendingBatch,
};
use ods_core::pipeline::{
    ActionJournal, Excluded, ExecProgress, ExecuteOptions, ExecutionReport, ExecutionSummary,
    FreeSpace, ItemResult, PermanentDeleteConsent, Platform, Preview, PreviewFilter,
    PreviewOptions, PreviewRow, PreviewSummary, ResultFilter, Revalidator, ScanContext, Selection,
    check_execute, execute, preview,
};
use ods_core::query::Page;
use ods_core::scan::CancelToken;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager};
use ts_rs::TS;

use crate::execution::ExecutionGate;
use crate::journal_service::{JournalService, JournalServiceError};
use crate::recycle_service::RecycleService;
use crate::scan_service::{ErrorPayload, ScanId, ScanResult, ScanService};
use crate::settings::{SettingsStore, dry_run_forced};

/// Previews kept per launch (older ones are dropped; executing them reports `actions.stale`).
const MAX_PREVIEWS: usize = 4;
/// Execution reports kept for result paging.
const MAX_REPORTS: usize = 4;

fn err(code: &str) -> ErrorPayload {
    ErrorPayload::new(code, serde_json::json!({}))
}

/// A preview as returned to the UI.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PreviewHandle {
    /// Id for the paging / execute commands.
    pub preview_id: u32,
    /// Aggregates.
    pub summary: PreviewSummary,
}

/// Events of one execution, in order: any number of `progress`, then exactly one of
/// `finished` / `failed`.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[ts(export)]
pub enum ActionEvent {
    /// After each batch.
    Progress {
        /// Counters.
        progress: ExecProgress,
    },
    /// Execution ended (completed, cancelled or aborted); item results are available with
    /// `action_result_items`.
    Finished {
        /// Aggregates.
        summary: ExecutionSummary,
    },
    /// Execution did not start (the journal could not record the operation); nothing ran.
    Failed {
        /// Error.
        error: ErrorPayload,
    },
}

struct StoredPreview {
    id: u32,
    scan_id: u64,
    preview: Arc<Preview>,
}

#[derive(Default)]
struct State {
    next_id: u32,
    previews: VecDeque<StoredPreview>,
    /// The running execution: preview id and its cancel token.
    running: Option<(u32, CancelToken)>,
    /// Finished executions by preview id.
    reports: VecDeque<(u32, Arc<ExecutionReport>)>,
}

/// Tauri-managed state of the action pipeline.
#[derive(Default)]
pub struct ActionService {
    state: Mutex<State>,
}

impl ActionService {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn store_preview(&self, scan_id: u64, preview: Preview) -> u32 {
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

    fn preview(&self, id: u32) -> Result<(u64, Arc<Preview>), ErrorPayload> {
        self.lock()
            .previews
            .iter()
            .find(|p| p.id == id)
            .map(|p| (p.scan_id, p.preview.clone()))
            .ok_or_else(|| err("actions.stale"))
    }

    /// Marks preview `id` as running: removes it (a preview executes at most once) and
    /// registers the cancel token. Fails if another execution is running.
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

/// The journal service as the pipeline's [`ActionJournal`]: every call takes the journal lock
/// briefly, so undo and other writers interleave between batches.
pub(crate) struct ServiceJournal<'a>(pub(crate) &'a JournalService);

impl ServiceJournal<'_> {
    fn with<T>(
        &self,
        f: impl FnOnce(&mut Journal) -> Result<T, JournalError>,
    ) -> Result<T, JournalError> {
        self.0.with(f).map_err(|e| match e {
            JournalServiceError::Journal(e) => e,
            JournalServiceError::Unavailable(m) => JournalError::Io(std::io::Error::other(m)),
        })
    }
}

impl ActionJournal for ServiceJournal<'_> {
    fn begin(&self, kind: ActionKind, dry_run: bool) -> Result<OperationHandle, JournalError> {
        self.with(|j| j.begin_operation(kind, dry_run))
    }

    fn write_intents(
        &self,
        op: &mut OperationHandle,
        items: Vec<IntentItem>,
    ) -> Result<PendingBatch, JournalError> {
        self.with(|j| j.write_intents(op, items))
    }

    fn write_results(
        &self,
        op: &mut OperationHandle,
        batch: PendingBatch,
        outcomes: Vec<Outcome>,
    ) -> Result<(), JournalError> {
        self.with(|j| j.write_results(op, batch, outcomes))
    }

    fn end(&self, op: OperationHandle, status: EndStatus) -> Result<(), JournalError> {
        self.with(|j| j.end_operation(op, status))
    }

    fn hardlink_step(
        &self,
        op: &OperationHandle,
        item: u32,
        step: HardlinkStep,
    ) -> Result<(), JournalError> {
        self.with(|j| j.record_hardlink_step(op, item, step))
    }

    fn hardlink_recovery(
        &self,
        op: &OperationId,
        item: u32,
        state: &RecoveryState,
    ) -> Result<(), JournalError> {
        self.with(|j| j.record_hardlink_recovery(op, item, state))
    }
}

/// Attribute-only re-validation and free-space measurement.
type PlatformFs = (Box<dyn Revalidator>, Box<dyn FreeSpace>);

/// Attribute-only re-validation and free-space measurement of this platform.
#[cfg(windows)]
fn platform_fs() -> Result<PlatformFs, ErrorPayload> {
    let fs = ods_win::revalidate::WinRevalidator;
    Ok((Box::new(fs), Box::new(fs)))
}

#[cfg(not(windows))]
fn platform_fs() -> Result<PlatformFs, ErrorPayload> {
    Err(err("actions.unsupported"))
}

/// The pipeline's view of a stored scan, or `actions.unavailable` without verdicts.
pub(crate) fn context(r: &ScanResult) -> Result<ScanContext<'_>, ErrorPayload> {
    let v = r
        .verdicts
        .as_ref()
        .ok_or_else(|| err("actions.unavailable"))?;
    Ok(ScanContext {
        tree: &r.tree,
        classification: &v.classification,
        root: &v.root,
        denylist: &v.denylist,
        sync_roots: &v.sync_roots,
        removed: &r.removed,
    })
}

pub(crate) fn scan_result(app: &AppHandle, scan_id: u64) -> Result<Arc<ScanResult>, ErrorPayload> {
    app.state::<ScanService>()
        .result(ScanId(scan_id))
        .ok_or_else(|| err("actions.stale"))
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

/// Computes and stores the preview of `selection` on scan `scan_id`.
pub(crate) fn make_preview(
    app: &AppHandle,
    scan_id: u64,
    selection: &Selection,
) -> Result<PreviewHandle, ErrorPayload> {
    let r = scan_result(app, scan_id)?;
    let ctx = context(&r)?;
    platform_fs()?;
    let bin = app
        .state::<RecycleService>()
        .get()
        .map_err(|_| err("actions.recycleUnavailable"))?;
    let settings = app.state::<SettingsStore>().get();
    let p = preview(
        &ctx,
        selection,
        bin.as_ref(),
        PreviewOptions {
            bulk: &settings.bulk,
            dry_run: effective_dry_run(app),
        },
    );
    let summary = p.summary.clone();
    let preview_id = app.state::<ActionService>().store_preview(scan_id, p);
    Ok(PreviewHandle {
        preview_id,
        summary,
    })
}

/// Computes the preview of `selection` on scan `scan_id`.
#[tauri::command]
pub async fn action_preview(
    app: AppHandle,
    scan_id: u64,
    selection: Selection,
) -> Result<PreviewHandle, ErrorPayload> {
    blocking(app, move |app| make_preview(app, scan_id, &selection)).await
}

/// A page of the accepted items of a preview.
#[tauri::command]
pub fn action_preview_items(
    service: tauri::State<'_, ActionService>,
    preview_id: u32,
    filter: PreviewFilter,
    offset: u32,
    limit: u32,
) -> Result<Page<PreviewRow>, ErrorPayload> {
    let (_, p) = service.preview(preview_id)?;
    Ok(p.rows(filter, offset, limit))
}

/// A page of the excluded selections of a preview.
#[tauri::command]
pub fn action_preview_excluded(
    service: tauri::State<'_, ActionService>,
    preview_id: u32,
    offset: u32,
    limit: u32,
) -> Result<Page<Excluded>, ErrorPayload> {
    let (_, p) = service.preview(preview_id)?;
    Ok(p.excluded_page(offset, limit))
}

/// Executes a preview. Returns once the confirmations are checked and the worker started;
/// progress and the result arrive on `on_event`.
#[tauri::command]
pub async fn action_execute(
    app: AppHandle,
    preview_id: u32,
    typed_confirmation: Option<String>,
    permanent_delete: bool,
    on_event: Channel<ActionEvent>,
) -> Result<(), ErrorPayload> {
    blocking(app, move |app| {
        let service = app.state::<ActionService>();
        let (scan_id, p) = service.preview(preview_id)?;
        let r = scan_result(app, scan_id)?;
        let ctx = context(&r)?;
        if !p.matches(&ctx) {
            return Err(err("actions.stalePreview"));
        }
        let opts = ExecuteOptions {
            dry_run: effective_dry_run(app),
            typed_confirmation,
            permanent_delete: permanent_delete
                .then(PermanentDeleteConsent::granted_for_this_operation),
        };
        check_execute(&p, &opts).map_err(|e| err(e.code()))?;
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
            .name("ods-action".into())
            .spawn(move || {
                let _permit = permit;
                let platform = Platform {
                    bin: bin.as_ref(),
                    fs: fs.as_ref(),
                    space: space.as_ref(),
                };
                let panicked = run_guarded(&app.state::<ActionService>(), preview_id, || {
                    run_execution(
                        &app, preview_id, &r, &p, &opts, platform, &cancel, &on_event,
                    );
                });
                if panicked {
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

/// Runs `f` (the worker of execution `preview_id`), catching a panic: the execution is then
/// marked finished so that it does not stay "running" (refusing every later execution as
/// busy). Returns whether `f` panicked.
fn run_guarded(service: &ActionService, preview_id: u32, f: impl FnOnce()) -> bool {
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).is_err();
    if panicked {
        tracing::error!("action worker panicked; execution ended");
        service.finish(preview_id, None);
    }
    panicked
}

/// The worker of one execution: runs the pipeline and reports the end on `on_event`.
#[allow(clippy::too_many_arguments)]
fn run_execution(
    app: &AppHandle,
    preview_id: u32,
    r: &ScanResult,
    p: &Preview,
    opts: &ExecuteOptions,
    platform: Platform<'_>,
    cancel: &CancelToken,
    on_event: &Channel<ActionEvent>,
) {
    let journal = app.state::<JournalService>();
    let ctx = match context(r) {
        Ok(c) => c,
        Err(e) => {
            app.state::<ActionService>().finish(preview_id, None);
            let _ = on_event.send(ActionEvent::Failed { error: e });
            return;
        }
    };
    let mut on_progress = |pr: &ExecProgress| {
        let _ = on_event.send(ActionEvent::Progress { progress: *pr });
    };
    let result = execute(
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
            r.removed.insert_all(report.removed.iter().copied());
            let summary = report.summary.clone();
            tracing::info!(
                operation = ?summary.operation,
                dry_run = summary.dry_run,
                status = ?summary.status,
                "action finished"
            );
            app.state::<ActionService>()
                .finish(preview_id, Some(Arc::new(report)));
            let _ = on_event.send(ActionEvent::Finished { summary });
        }
        Err(e) => {
            tracing::warn!(error = %e, "action did not start");
            app.state::<ActionService>().finish(preview_id, None);
            let _ = on_event.send(ActionEvent::Failed {
                error: err(e.code()),
            });
        }
    }
}

/// Requests cancellation of the running execution (takes effect between batches, or inside
/// the executor between items).
#[tauri::command]
pub fn action_cancel(service: tauri::State<'_, ActionService>) {
    service.cancel();
}

/// A page of the item results of a finished execution.
#[tauri::command]
pub fn action_result_items(
    service: tauri::State<'_, ActionService>,
    preview_id: u32,
    filter: ResultFilter,
    offset: u32,
    limit: u32,
) -> Result<Page<ItemResult>, ErrorPayload> {
    Ok(service.report(preview_id)?.rows(filter, offset, limit))
}

#[cfg(test)]
mod tests {
    use ods_core::pipeline::mock::TestScan;
    use ods_core::recycle::mock::MockRecycleBin;
    use ods_core::scan::mock::{dir, file};
    use ods_core::settings::BulkThresholds;

    use super::*;

    fn some_preview() -> Preview {
        let t = TestScan::new(dir("", [file("a.tmp", 1)]));
        preview(
            &t.ctx(),
            &Selection::default(),
            &MockRecycleBin::new(),
            PreviewOptions {
                bulk: &BulkThresholds::default(),
                dry_run: true,
            },
        )
    }

    #[test]
    fn a_preview_starts_at_most_once_and_one_execution_runs_at_a_time() {
        let s = ActionService::default();
        let a = s.store_preview(7, some_preview());
        let b = s.store_preview(7, some_preview());
        assert_eq!(s.preview(a).unwrap().0, 7);
        s.start(a, CancelToken::new()).unwrap();
        assert_eq!(s.preview(a).unwrap_err().code, "actions.stale");
        assert_eq!(
            s.start(b, CancelToken::new()).unwrap_err().code,
            "actions.busy"
        );
        s.finish(a, None);
        assert!(s.report(a).is_err());
        s.start(b, CancelToken::new()).unwrap();
        s.finish(b, None);
        assert_eq!(
            s.start(a, CancelToken::new()).unwrap_err().code,
            "actions.stale"
        );
    }

    #[test]
    fn old_previews_are_dropped() {
        let s = ActionService::default();
        let first = s.store_preview(1, some_preview());
        for _ in 0..MAX_PREVIEWS {
            s.store_preview(1, some_preview());
        }
        assert!(s.preview(first).is_err());
    }

    /// M5: a panicking worker does not leave the execution "running".
    #[test]
    fn a_panicking_worker_is_finished() {
        let s = ActionService::default();
        let a = s.store_preview(1, some_preview());
        let b = s.store_preview(1, some_preview());
        s.start(a, CancelToken::new()).unwrap();
        assert!(run_guarded(&s, a, || panic!("executor bug")));
        s.start(b, CancelToken::new()).unwrap();
        assert!(!run_guarded(&s, b, || {}));
    }

    #[test]
    fn cancel_reaches_the_running_token() {
        let s = ActionService::default();
        let id = s.store_preview(1, some_preview());
        let token = CancelToken::new();
        s.start(id, token.clone()).unwrap();
        s.cancel();
        assert!(token.is_cancelled());
    }
}
