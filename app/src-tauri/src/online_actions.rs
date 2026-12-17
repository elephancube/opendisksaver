//! "Make online-only" (spec 9.2, 9.3, 10.1): Tauri adapters over `ods_core::pipeline::online`
//! and the dehydration follow-up service (M4-04).
//!
//! - `unpin_preview` computes the preview of a selection (only `OnlineOnlyCandidate` files and
//!   folders inside registered sync roots of supported services; pinned files only with the
//!   explicit opt-in). The full file list stays here; the WebView gets the summary and pages.
//! - `unpin_execute` checks the confirmations synchronously, then runs the pipeline on a
//!   dedicated thread holding the [`ExecutionGate`] shared with recycle/delete and undo,
//!   streaming [`UnpinEvent`]s. A preview executes at most once. The effective dry run is
//!   re-read from the settings and ORed with the preview's; release builds always run dry
//!   ([`dry_run_forced`]).
//! - **Follow-up**: after a real execution, the unpinned files are polled on a background
//!   thread (attribute-only probes via `OnlineOnlyOps::poll`; never on the UI thread) until
//!   every file is final or the configured time (`online_only_follow_up_minutes`) is over.
//!   Each round emits a `followUp` event with the freed / pending / failed counts and the
//!   measured free space. The follow-up does not hold the execution gate (it changes nothing).
//!   It ends early on `unpin_follow_up_cancel` or app exit ([`OnlineActionService::shutdown`]);
//!   the last seen states are then recorded in the journal (`followUp` lines), so history
//!   shows them.
//! - **App exit** cancels a running execution and waits (bounded, [`EXEC_EXIT_WAIT`]) for its
//!   thread to finish the current file and write that batch's results, so an unpinned file is
//!   journaled with its undo record. If the wait runs out (or the result write fails), the
//!   batch's intents still carry each file's undo record, which history falls back to.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ods_core::journal::{ActionKind, JournalError, OperationId};
use ods_core::journal::{EndStatus, IntentItem, Journal, OperationHandle, Outcome, PendingBatch};
use ods_core::online_only::OnlineOnlyOps;
use ods_core::pipeline::{
    ActionJournal, Excluded, ExecProgress, ExecuteOptions, ExecutionReport, ExecutionSummary,
    FollowUp, FollowUpFilter, FollowUpProgress, FollowUpRow, FreeSpace, ItemResult,
    OnlineOnlyOptions, OnlineOnlyPreview, OnlineOnlyRow, OnlineOnlySummary, OnlinePlatform,
    ResultFilter, Selection, check_execute_online, execute_online_only, preview_online_only,
};
use ods_core::query::Page;
use ods_core::scan::CancelToken;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager};
use ts_rs::TS;

use crate::actions::{context, scan_result};
use crate::execution::ExecutionGate;
use crate::journal_service::{JournalService, JournalServiceError};
use crate::scan_service::{ErrorPayload, ScanResult};
use crate::settings::{SettingsStore, dry_run_forced};

/// Previews kept per launch (older ones are dropped; executing them reports `actions.stale`).
const MAX_PREVIEWS: usize = 4;
/// Execution reports (and follow-ups) kept for paging.
const MAX_REPORTS: usize = 4;
/// Longest sleep of the follow-up thread between checks of its cancel token.
const SLICE: Duration = Duration::from_millis(200);
/// How long app exit waits for follow-up threads to record their states.
const EXIT_WAIT: Duration = Duration::from_secs(2);
/// How long app exit waits for a cancelled execution to finish its current file and journal
/// the batch's results.
const EXEC_EXIT_WAIT: Duration = Duration::from_secs(5);

fn err(code: &str) -> ErrorPayload {
    ErrorPayload::new(code, serde_json::json!({}))
}

/// A "make online-only" preview as returned to the UI.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UnpinPreviewHandle {
    /// Id for the paging / execute commands.
    pub preview_id: u32,
    /// Aggregates.
    pub summary: OnlineOnlySummary,
}

/// Events of one "make online-only" execution, in order: any number of `progress`, then
/// exactly one of `finished` / `failed`; after `finished` of a real (not dry) run with
/// unpinned files, `followUp` events until one has `progress.finished`.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[ts(export)]
pub enum UnpinEvent {
    /// After each batch.
    Progress {
        /// Counters.
        progress: ExecProgress,
    },
    /// Execution ended; item results are available with `unpin_result_items`.
    Finished {
        /// Aggregates.
        summary: ExecutionSummary,
        /// Unpinned files are being followed (`followUp` events follow).
        followed: bool,
    },
    /// Execution did not start; nothing ran.
    Failed {
        /// Error.
        error: ErrorPayload,
    },
    /// A follow-up round (the last one has `progress.finished`).
    FollowUp {
        /// Snapshot.
        progress: FollowUpProgress,
    },
}

struct StoredPreview {
    id: u32,
    scan_id: u64,
    preview: Arc<OnlineOnlyPreview>,
}

/// A follow-up being run (or finished) for one execution.
struct Tracked {
    id: u32,
    report: Arc<ExecutionReport>,
    follow_up: Option<Arc<Mutex<FollowUp>>>,
    cancel: CancelToken,
}

#[derive(Default)]
struct State {
    next_id: u32,
    previews: VecDeque<StoredPreview>,
    running: Option<(u32, CancelToken)>,
    /// The execution thread (joined on app exit).
    worker: Option<std::thread::JoinHandle<()>>,
    done: VecDeque<Tracked>,
    threads: Vec<std::thread::JoinHandle<()>>,
    shut_down: bool,
}

/// Tauri-managed state of "make online-only".
#[derive(Default)]
pub struct OnlineActionService {
    state: Mutex<State>,
}

impl OnlineActionService {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn store_preview(&self, scan_id: u64, preview: OnlineOnlyPreview) -> u32 {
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

    fn preview(&self, id: u32) -> Result<(u64, Arc<OnlineOnlyPreview>), ErrorPayload> {
        self.lock()
            .previews
            .iter()
            .find(|p| p.id == id)
            .map(|p| (p.scan_id, p.preview.clone()))
            .ok_or_else(|| err("actions.stale"))
    }

    /// Marks preview `id` as running (it executes at most once).
    fn start(&self, id: u32, cancel: CancelToken) -> Result<(), ErrorPayload> {
        let mut s = self.lock();
        if s.shut_down {
            return Err(err("actions.failed"));
        }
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

    /// Ends execution `id`; keeps its report and follow-up (oldest ones are dropped and
    /// their follow-ups stopped).
    fn finish(&self, id: u32, done: Option<Tracked>) {
        let mut s = self.lock();
        if s.running.as_ref().is_some_and(|(r, _)| *r == id) {
            s.running = None;
        }
        if let Some(t) = done {
            if s.shut_down {
                // The app is exiting: do not start following.
                t.cancel.cancel();
            }
            s.done.push_back(t);
            while s.done.len() > MAX_REPORTS {
                if let Some(old) = s.done.pop_front() {
                    old.cancel.cancel();
                }
            }
        }
    }

    /// Operations whose follow-up is still running (the history leaves them to it).
    pub fn following(&self) -> Vec<OperationId> {
        self.lock()
            .done
            .iter()
            .filter_map(|t| t.follow_up.as_ref())
            .filter_map(|f| {
                let g = f.lock().unwrap_or_else(|e| e.into_inner());
                (!g.is_finished()).then(|| g.operation().clone())
            })
            .collect()
    }

    fn cancel(&self) {
        if let Some((_, token)) = &self.lock().running {
            token.cancel();
        }
    }

    fn with_done<T>(&self, id: u32, f: impl FnOnce(&Tracked) -> T) -> Result<T, ErrorPayload> {
        self.lock()
            .done
            .iter()
            .find(|t| t.id == id)
            .map(f)
            .ok_or_else(|| err("actions.stale"))
    }

    fn add_thread(&self, h: std::thread::JoinHandle<()>) {
        let mut s = self.lock();
        s.threads.retain(|t| !t.is_finished());
        s.threads.push(h);
    }

    /// Keeps the execution thread's handle for [`Self::shutdown`].
    fn set_worker(&self, h: std::thread::JoinHandle<()>) {
        let mut s = self.lock();
        if let Some(old) = s.worker.take()
            && !old.is_finished()
        {
            // Cannot happen (one execution at a time); keep waiting for the older one.
            s.threads.push(old);
        }
        s.worker = Some(h);
    }

    /// App exit: cancels the running execution and waits (at most [`EXEC_EXIT_WAIT`]) for its
    /// thread, so the current batch's results are journaled; then stops every follow-up
    /// (including one the execution just started) and waits briefly ([`EXIT_WAIT`]) for the
    /// follow-up threads to record their states in the journal.
    pub fn shutdown(&self) {
        self.shutdown_with(EXEC_EXIT_WAIT, EXIT_WAIT);
    }

    fn shutdown_with(&self, exec_wait: Duration, follow_wait: Duration) {
        let worker = {
            let mut s = self.lock();
            s.shut_down = true;
            if let Some((_, t)) = &s.running {
                t.cancel();
            }
            s.worker.take()
        };
        if let Some(w) = worker
            && !join_until(w, Instant::now() + exec_wait)
        {
            tracing::warn!(
                "the cancelled execution did not end in time; its intents hold the undo records"
            );
        }
        let threads = {
            let mut s = self.lock();
            for t in &s.done {
                t.cancel.cancel();
            }
            std::mem::take(&mut s.threads)
        };
        let deadline = Instant::now() + follow_wait;
        for t in threads {
            join_until(t, deadline);
        }
    }
}

/// Joins `t` if it ends before `deadline`; returns whether it did.
fn join_until(t: std::thread::JoinHandle<()>, deadline: Instant) -> bool {
    while !t.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    if t.is_finished() {
        let _ = t.join();
        true
    } else {
        false
    }
}

/// The journal service as the pipeline's [`ActionJournal`].
struct ServiceJournal<'a>(&'a JournalService);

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
}

/// Cloud Files primitives and free-space measurement of this platform.
pub type OnlinePlatformImpl = (Arc<dyn OnlineOnlyOps>, Arc<dyn FreeSpace>);

/// Cloud Files primitives and free-space measurement of this platform.
#[cfg(windows)]
pub fn online_platform() -> Result<OnlinePlatformImpl, ErrorPayload> {
    Ok((
        Arc::new(ods_win::cloudfiles::WinOnlineOnly::new()),
        Arc::new(ods_win::revalidate::WinRevalidator),
    ))
}

/// Cloud Files primitives and free-space measurement of this platform.
#[cfg(not(windows))]
pub fn online_platform() -> Result<OnlinePlatformImpl, ErrorPayload> {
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

/// Computes the "make online-only" preview of `selection` on scan `scan_id`. Pinned files
/// are included only with `allow_pinned`; with `min_age_days` only files not used (write or
/// access time) for that many days.
#[tauri::command]
pub async fn unpin_preview(
    app: AppHandle,
    scan_id: u64,
    selection: Selection,
    allow_pinned: bool,
    min_age_days: Option<u32>,
) -> Result<UnpinPreviewHandle, ErrorPayload> {
    blocking(app, move |app| {
        let r = scan_result(app, scan_id)?;
        let ctx = context(&r)?;
        online_platform()?;
        let settings = app.state::<SettingsStore>().get();
        let p = preview_online_only(
            &ctx,
            &selection,
            OnlineOnlyOptions {
                allow_pinned,
                min_age_days,
            },
            &settings.bulk,
            effective_dry_run(app),
        );
        let summary = p.summary.clone();
        let preview_id = app.state::<OnlineActionService>().store_preview(scan_id, p);
        Ok(UnpinPreviewHandle {
            preview_id,
            summary,
        })
    })
    .await
}

/// A page of the files of a "make online-only" preview.
#[tauri::command]
pub fn unpin_preview_items(
    service: tauri::State<'_, OnlineActionService>,
    preview_id: u32,
    offset: u32,
    limit: u32,
) -> Result<Page<OnlineOnlyRow>, ErrorPayload> {
    let (_, p) = service.preview(preview_id)?;
    Ok(p.rows(offset, limit))
}

/// A page of the excluded selections of a "make online-only" preview.
#[tauri::command]
pub fn unpin_preview_excluded(
    service: tauri::State<'_, OnlineActionService>,
    preview_id: u32,
    offset: u32,
    limit: u32,
) -> Result<Page<Excluded>, ErrorPayload> {
    let (_, p) = service.preview(preview_id)?;
    Ok(p.excluded_page(offset, limit))
}

/// Executes a "make online-only" preview. Returns once the confirmations are checked and the
/// worker started; progress, the result and the follow-up arrive on `on_event`.
#[tauri::command]
pub async fn unpin_execute(
    app: AppHandle,
    preview_id: u32,
    typed_confirmation: Option<String>,
    on_event: Channel<UnpinEvent>,
) -> Result<(), ErrorPayload> {
    blocking(app, move |app| {
        let service = app.state::<OnlineActionService>();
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
        check_execute_online(&p, &opts).map_err(|e| err(e.code()))?;
        let (ops, space) = online_platform()?;
        let permit = app
            .state::<ExecutionGate>()
            .try_acquire()
            .ok_or_else(|| err("actions.busy"))?;
        let cancel = CancelToken::new();
        service.start(preview_id, cancel.clone())?;

        let app2 = app.clone();
        let spawned = std::thread::Builder::new()
            .name("ods-unpin".into())
            .spawn(move || {
                let app = app2;
                let svc = app.state::<OnlineActionService>();
                let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _permit = permit;
                    run_execution(
                        &app, preview_id, &r, &p, &opts, &ops, &space, &cancel, &on_event,
                    )
                }));
                match run {
                    Ok(Some(follow)) => {
                        let thread_app = app.clone();
                        let h = std::thread::Builder::new()
                            .name("ods-unpin-follow-up".into())
                            .spawn(move || {
                                follow_up_thread(
                                    &thread_app,
                                    follow,
                                    ops.as_ref(),
                                    space.as_ref(),
                                    &on_event,
                                );
                            });
                        match h {
                            Ok(h) => svc.add_thread(h),
                            Err(e) => tracing::warn!(error = %e, "could not start the follow-up"),
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        tracing::error!("unpin worker panicked; execution ended");
                        svc.finish(preview_id, None);
                        let _ = on_event.send(UnpinEvent::Failed {
                            error: err("actions.failed"),
                        });
                    }
                }
            });
        match spawned {
            Ok(h) => service.set_worker(h),
            Err(_) => {
                service.finish(preview_id, None);
                return Err(err("actions.failed"));
            }
        }
        Ok(())
    })
    .await
}

/// What the follow-up thread needs.
struct FollowStart {
    follow_up: Arc<Mutex<FollowUp>>,
    /// Where free space is measured (the scan root).
    mount: PathBuf,
    /// The follow-up clock's origin (`FollowUp` times are durations since it).
    origin: Instant,
    cancel: CancelToken,
}

/// The execution worker. Returns the follow-up to run, if any.
#[allow(clippy::too_many_arguments)]
fn run_execution(
    app: &AppHandle,
    preview_id: u32,
    r: &ScanResult,
    p: &OnlineOnlyPreview,
    opts: &ExecuteOptions,
    ops: &Arc<dyn OnlineOnlyOps>,
    space: &Arc<dyn FreeSpace>,
    cancel: &CancelToken,
    on_event: &Channel<UnpinEvent>,
) -> Option<FollowStart> {
    let service = app.state::<OnlineActionService>();
    let journal = app.state::<JournalService>();
    let ctx = match context(r) {
        Ok(c) => c,
        Err(e) => {
            service.finish(preview_id, None);
            let _ = on_event.send(UnpinEvent::Failed { error: e });
            return None;
        }
    };
    let mut on_progress = |pr: &ExecProgress| {
        let _ = on_event.send(UnpinEvent::Progress { progress: *pr });
    };
    let platform = OnlinePlatform {
        ops: ops.as_ref(),
        space: space.as_ref(),
    };
    let origin = Instant::now();
    let exec = match execute_online_only(
        &ctx,
        p,
        opts,
        platform,
        &ServiceJournal(&journal),
        cancel,
        &mut on_progress,
    ) {
        Ok(exec) => exec,
        Err(e) => {
            tracing::warn!(error = %e, "make online-only did not start");
            service.finish(preview_id, None);
            let _ = on_event.send(UnpinEvent::Failed {
                error: err(e.code()),
            });
            return None;
        }
    };
    let summary = exec.report.summary.clone();
    tracing::info!(
        operation = ?summary.operation,
        dry_run = summary.dry_run,
        status = ?summary.status,
        unpinned = exec.follow_up.len(),
        "make online-only finished"
    );
    let measured = summary.space.first();
    let free_before = measured.and_then(|s| s.before);
    let mount = measured
        .and_then(|s| s.mount_path.clone())
        .map(PathBuf::from)
        .unwrap_or_default();
    let follow_up = match &summary.operation {
        Some(op) if !summary.dry_run && !exec.follow_up.is_empty() => {
            let cfg = app.state::<SettingsStore>().get().follow_up_config();
            Some(Arc::new(Mutex::new(FollowUp::new(
                op.clone(),
                exec.follow_up,
                cfg,
                origin.elapsed(),
                free_before,
            ))))
        }
        _ => None,
    };
    let follow_cancel = CancelToken::new();
    service.finish(
        preview_id,
        Some(Tracked {
            id: preview_id,
            report: Arc::new(exec.report),
            follow_up: follow_up.clone(),
            cancel: follow_cancel.clone(),
        }),
    );
    let _ = on_event.send(UnpinEvent::Finished {
        summary,
        followed: follow_up.is_some(),
    });
    follow_up.map(|follow_up| FollowStart {
        follow_up,
        mount,
        origin,
        cancel: follow_cancel,
    })
}

/// Drives `fu` until it is finished or `cancel` fires: sleeps (in slices, checking `cancel`)
/// until the next poll is due, polls, measures free space at `mount` and calls `emit` after
/// every round and once at the end (with `finished` set). Time is measured from `origin`.
pub fn drive_follow_up(
    fu: &Mutex<FollowUp>,
    ops: &dyn OnlineOnlyOps,
    space: &dyn FreeSpace,
    mount: &Path,
    origin: Instant,
    cancel: &CancelToken,
    emit: &mut dyn FnMut(FollowUpProgress),
) {
    let lock = || fu.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if cancel.is_cancelled() {
            lock().stop();
            break;
        }
        let Some(due) = lock().next_due() else {
            break;
        };
        let now = origin.elapsed();
        if now < due {
            std::thread::sleep((due - now).min(SLICE));
            continue;
        }
        // Probing runs outside the state lock (paging commands read the state meanwhile).
        let mut snapshot = lock().clone();
        let ran = snapshot.poll_due(origin.elapsed(), ops);
        if ran {
            snapshot.set_free_now(space.free_bytes(mount));
        }
        let progress = {
            // Only this thread changes the state, so the snapshot is current.
            let mut g = lock();
            *g = snapshot;
            g.progress()
        };
        if ran && !progress.finished {
            emit(progress);
        } else if !ran {
            // Not due after all (clock granularity): do not spin.
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    emit(lock().progress());
}

/// The follow-up thread of one execution: drives the follow-up, then records the final
/// states in the journal.
fn follow_up_thread(
    app: &AppHandle,
    start: FollowStart,
    ops: &dyn OnlineOnlyOps,
    space: &dyn FreeSpace,
    on_event: &Channel<UnpinEvent>,
) {
    let mut emit = |progress: FollowUpProgress| {
        let _ = on_event.send(UnpinEvent::FollowUp { progress });
    };
    let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        drive_follow_up(
            &start.follow_up,
            ops,
            space,
            &start.mount,
            start.origin,
            &start.cancel,
            &mut emit,
        );
    }));
    if run.is_err() {
        tracing::error!("follow-up panicked; recording the states seen so far");
        start
            .follow_up
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stop();
    }
    record_follow_up(&app.state::<JournalService>(), &start.follow_up);
}

/// Writes the follow-up's states to the journal.
fn record_follow_up(journal: &JournalService, fu: &Mutex<FollowUp>) {
    let (op, statuses, progress) = {
        let g = fu.lock().unwrap_or_else(|e| e.into_inner());
        (g.operation().clone(), g.final_statuses(), g.progress())
    };
    match journal.with(|j| j.record_follow_up(&op, &statuses)) {
        Ok(()) => tracing::info!(
            operation = %op.0,
            freed = progress.freed.items,
            pending = progress.pending.items,
            failed = progress.failed.items,
            stopped = progress.stopped,
            "follow-up recorded"
        ),
        Err(e) => tracing::warn!(error = %e, "follow-up not recorded"),
    }
}

/// Requests cancellation of the running "make online-only" execution.
#[tauri::command]
pub fn unpin_cancel(service: tauri::State<'_, OnlineActionService>) {
    service.cancel();
}

/// A page of the item results of a finished "make online-only" execution.
#[tauri::command]
pub fn unpin_result_items(
    service: tauri::State<'_, OnlineActionService>,
    preview_id: u32,
    filter: ResultFilter,
    offset: u32,
    limit: u32,
) -> Result<Page<ItemResult>, ErrorPayload> {
    service.with_done(preview_id, |t| t.report.rows(filter, offset, limit))
}

/// A page of the followed files with their current state.
#[tauri::command]
pub fn unpin_follow_up_items(
    service: tauri::State<'_, OnlineActionService>,
    preview_id: u32,
    filter: FollowUpFilter,
    offset: u32,
    limit: u32,
) -> Result<Page<FollowUpRow>, ErrorPayload> {
    service
        .with_done(preview_id, |t| t.follow_up.clone())?
        .map(|f| {
            f.lock()
                .unwrap_or_else(|e| e.into_inner())
                .rows(filter, offset, limit)
        })
        .ok_or_else(|| err("actions.stale"))
}

/// Stops following an execution's files (the states seen so far are recorded).
#[tauri::command]
pub fn unpin_follow_up_cancel(service: tauri::State<'_, OnlineActionService>, preview_id: u32) {
    let _ = service.with_done(preview_id, |t| t.cancel.cancel());
}

#[cfg(test)]
mod tests;
