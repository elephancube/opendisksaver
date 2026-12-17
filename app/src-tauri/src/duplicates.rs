//! Duplicate detection (spec 8.1, plan M5-01): Tauri adapters over
//! `ods_core::duplicates::find_duplicates`.
//!
//! - `duplicates_start` checks the scan, then runs the detection on a dedicated thread
//!   (reads only; it does not take the execution gate). Events arrive on the channel: any
//!   number of `progress` (about every [`PROGRESS_INTERVAL`]), then exactly one of
//!   `finished` / `cancelled` / `failed`. One detection runs at a time.
//! - The report stays in Rust; the WebView pages it with `duplicates_groups` and
//!   `duplicates_group_files`. Only the latest finished report is kept, for the scan it was
//!   computed on (`duplicates.stale` otherwise).
//! - Keep policy (M5-02): `duplicates_plan` turns group ids + a policy (+ manual picks) into
//!   `(keep, remove[])` pairs. `duplicates_recycle_preview` / `duplicates_hardlink_preview` take
//!   such pairs, re-validate them against the report (a batch that would leave a group without
//!   a kept copy is rejected here, whatever the UI sent) and then run the ordinary Recycle Bin /
//!   hardlink preview, so every gate and the execute-time re-validation still apply.
//! - The minimum size is the `duplicate_min_size_bytes` setting; the number of files read at
//!   once follows the storage under the scanned volume (1 on hard disks).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ods_core::duplicates::{
    ContentReader, DuplicateError, DuplicateFileRow, DuplicateGroupRow, DuplicateOptions,
    DuplicateProgress, DuplicateProgressSnapshot, DuplicateReport, DuplicateSummary, GroupPick,
    KeepPlan, KeepRequest, ValidPick, find_duplicates, plan_keep, validate_picks,
};
use ods_core::model::NodeId;
use ods_core::pipeline::{HardlinkGroup, HardlinkSelection, Selection};
use ods_core::query::{Page, path_of};
use ods_core::scan::CancelToken;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager};
use ts_rs::TS;

use crate::actions::{PreviewHandle, context, scan_result};
use crate::hardlink_actions::HardlinkPreviewHandle;
use crate::scan_service::{ErrorPayload, ScanResult};
use crate::settings::SettingsStore;

/// How often progress is reported.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

fn err(code: &str) -> ErrorPayload {
    ErrorPayload::new(code, serde_json::json!({}))
}

/// Events of one detection, in order: any number of `progress`, then exactly one of
/// `finished` / `cancelled` / `failed`.
#[derive(Debug, Clone, Serialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[ts(export)]
pub enum DuplicateEvent {
    /// Counters of the current stage.
    Progress {
        /// Snapshot.
        progress: DuplicateProgressSnapshot,
    },
    /// Done; groups are available with `duplicates_groups`.
    Finished {
        /// Totals.
        summary: DuplicateSummary,
    },
    /// Cancelled with `duplicates_cancel`; no report.
    Cancelled,
    /// Failed; no report.
    Failed {
        /// Error.
        error: ErrorPayload,
    },
}

struct Stored {
    scan_id: u64,
    report: Arc<DuplicateReport>,
}

#[derive(Default)]
struct State {
    running: Option<CancelToken>,
    latest: Option<Stored>,
}

/// Tauri-managed state of duplicate detection.
#[derive(Default)]
pub struct DuplicateService {
    state: Mutex<State>,
}

impl DuplicateService {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Marks a detection as running.
    fn begin(&self, cancel: CancelToken) -> Result<(), ErrorPayload> {
        let mut s = self.lock();
        if s.running.is_some() {
            return Err(err("duplicates.busy"));
        }
        s.running = Some(cancel);
        Ok(())
    }

    /// Ends the running detection, storing its report if any.
    fn end(&self, done: Option<Stored>) {
        let mut s = self.lock();
        s.running = None;
        if let Some(d) = done {
            s.latest = Some(d);
        }
    }

    /// Requests cancellation of the running detection (no-op when idle).
    pub fn cancel(&self) {
        if let Some(c) = &self.lock().running {
            c.cancel();
        }
    }

    fn report(&self, scan_id: u64) -> Result<Arc<DuplicateReport>, ErrorPayload> {
        self.lock()
            .latest
            .as_ref()
            .filter(|s| s.scan_id == scan_id)
            .map(|s| s.report.clone())
            .ok_or_else(|| err("duplicates.stale"))
    }
}

/// The platform reader and the read concurrency for files under `mount`.
#[cfg(windows)]
fn platform(mount: &std::path::Path) -> Result<(Box<dyn ContentReader>, usize), ErrorPayload> {
    let cpus = std::thread::available_parallelism().map_or(2, usize::from);
    let kind = ods_win::duplicates::storage_kind(mount);
    tracing::info!(?kind, "duplicate detection storage");
    Ok((
        Box::new(ods_win::duplicates::WinContentReader),
        kind.read_concurrency(cpus),
    ))
}

#[cfg(not(windows))]
fn platform(_mount: &std::path::Path) -> Result<(Box<dyn ContentReader>, usize), ErrorPayload> {
    // TODO(macOS): a reader that refuses dataless (iCloud) files.
    Err(err("duplicates.unsupported"))
}

/// Runs one detection on the calling thread, reporting progress through `emit` from a helper
/// thread. Returns the final event and the report.
fn run(
    r: &ScanResult,
    reader: &dyn ContentReader,
    options: DuplicateOptions,
    cancel: &CancelToken,
    emit: &(dyn Fn(DuplicateEvent) + Sync),
) -> (DuplicateEvent, Option<DuplicateReport>) {
    let ctx = match context(r) {
        Ok(c) => c,
        Err(_) => {
            return (
                DuplicateEvent::Failed {
                    error: err("duplicates.unavailable"),
                },
                None,
            );
        }
    };
    let progress = DuplicateProgress::new();
    let done = AtomicBool::new(false);
    let result = std::thread::scope(|s| {
        s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                std::thread::sleep(PROGRESS_INTERVAL);
                if done.load(Ordering::Relaxed) {
                    break;
                }
                emit(DuplicateEvent::Progress {
                    progress: progress.snapshot(),
                });
            }
        });
        let out = find_duplicates(&ctx, reader, options, &progress, cancel);
        done.store(true, Ordering::Relaxed);
        out
    });
    match result {
        Ok(report) => (
            DuplicateEvent::Finished {
                summary: report.summary().clone(),
            },
            Some(report),
        ),
        Err(DuplicateError::Cancelled) => (DuplicateEvent::Cancelled, None),
        Err(DuplicateError::FolderOnly) => (
            DuplicateEvent::Failed {
                error: err("duplicates.folderOnly"),
            },
            None,
        ),
    }
}

/// Starts duplicate detection on scan `scan_id`. Returns once the worker started; progress
/// and the result arrive on `on_event`.
#[tauri::command]
pub async fn duplicates_start(
    app: AppHandle,
    scan_id: u64,
    on_event: Channel<DuplicateEvent>,
) -> Result<(), ErrorPayload> {
    tauri::async_runtime::spawn_blocking(move || start(&app, scan_id, on_event))
        .await
        .map_err(|_| err("duplicates.failed"))?
}

fn start(
    app: &AppHandle,
    scan_id: u64,
    on_event: Channel<DuplicateEvent>,
) -> Result<(), ErrorPayload> {
    let r = scan_result(app, scan_id).map_err(|_| err("duplicates.stale"))?;
    if r.tree.is_folder_only() {
        return Err(err("duplicates.folderOnly"));
    }
    context(&r).map_err(|_| err("duplicates.unavailable"))?;
    let mount = PathBuf::from(path_of(&r.tree, r.tree.root()).unwrap_or_default());
    let (reader, concurrency) = platform(&mount)?;
    let options = DuplicateOptions {
        min_size: app.state::<SettingsStore>().get().duplicate_min_size_bytes,
        concurrency,
    };
    let service = app.state::<DuplicateService>();
    let cancel = CancelToken::new();
    service.begin(cancel.clone())?;
    let app2 = app.clone();
    let spawned = std::thread::Builder::new()
        .name("ods-duplicates".into())
        .spawn(move || {
            let svc = app2.state::<DuplicateService>();
            let emit = |e: DuplicateEvent| {
                let _ = on_event.send(e);
            };
            let started = std::time::Instant::now();
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run(&r, reader.as_ref(), options, &cancel, &emit)
            }));
            let (event, report) = outcome.unwrap_or_else(|_| {
                tracing::error!("duplicate detection panicked");
                (
                    DuplicateEvent::Failed {
                        error: err("duplicates.failed"),
                    },
                    None,
                )
            });
            if let Some(rep) = &report {
                let s = rep.summary();
                tracing::info!(
                    groups = s.groups,
                    files = s.files,
                    candidates = s.candidates,
                    bytes_read = s.bytes_read,
                    concurrency = options.concurrency,
                    ms = started.elapsed().as_millis(),
                    "duplicate detection finished"
                );
            }
            svc.end(report.map(|report| Stored {
                scan_id,
                report: Arc::new(report),
            }));
            emit(event);
        });
    if spawned.is_err() {
        service.end(None);
        return Err(err("duplicates.failed"));
    }
    Ok(())
}

/// Cancels the running detection (no-op when idle).
#[tauri::command]
pub fn duplicates_cancel(service: tauri::State<'_, DuplicateService>) {
    service.cancel();
}

/// Totals of the latest detection on scan `scan_id`.
#[tauri::command]
pub fn duplicates_summary(
    service: tauri::State<'_, DuplicateService>,
    scan_id: u64,
) -> Result<DuplicateSummary, ErrorPayload> {
    Ok(service.report(scan_id)?.summary().clone())
}

/// A page of duplicate groups (largest reclaimable first).
#[tauri::command]
pub fn duplicates_groups(
    service: tauri::State<'_, DuplicateService>,
    scan_id: u64,
    offset: u32,
    limit: u32,
) -> Result<Page<DuplicateGroupRow>, ErrorPayload> {
    Ok(service.report(scan_id)?.group_rows(offset, limit))
}

/// A page of the files of group `group` (sorted by path).
#[tauri::command]
pub fn duplicates_group_files(
    service: tauri::State<'_, DuplicateService>,
    scan_id: u64,
    group: u32,
    offset: u32,
    limit: u32,
) -> Result<Page<DuplicateFileRow>, ErrorPayload> {
    service
        .report(scan_id)?
        .file_rows(group, offset, limit)
        .ok_or_else(|| err("duplicates.invalidGroup"))
}

/// Picks nodes the scan's earlier actions removed.
fn removed_predicate(r: &ScanResult) -> impl Fn(NodeId) -> bool + '_ {
    move |id| r.removed.is_removed(r.tree.table(), id)
}

fn pick_error(e: ods_core::duplicates::PickError) -> ErrorPayload {
    tracing::warn!(error = %e, "duplicate picks rejected");
    err(e.code())
}

/// Validates `picks` against the latest report of scan `scan_id` (and the nodes removed since).
pub(crate) fn checked_picks(
    app: &AppHandle,
    scan_id: u64,
    picks: &[GroupPick],
) -> Result<Vec<ValidPick>, ErrorPayload> {
    let r = scan_result(app, scan_id).map_err(|_| err("duplicates.stale"))?;
    let report = app.state::<DuplicateService>().report(scan_id)?;
    validate_picks(&report, picks, &removed_predicate(&r)).map_err(pick_error)
}

/// The `(keep, remove[])` pairs `request` yields for the groups of the latest detection.
#[tauri::command]
pub fn duplicates_plan(
    app: AppHandle,
    scan_id: u64,
    request: KeepRequest,
) -> Result<KeepPlan, ErrorPayload> {
    let r = scan_result(&app, scan_id).map_err(|_| err("duplicates.stale"))?;
    let report = app.state::<DuplicateService>().report(scan_id)?;
    Ok(plan_keep(&report, &request, &removed_predicate(&r)))
}

/// Recycle Bin preview of the files to remove in `picks` (the kept files are never selected).
#[tauri::command]
pub async fn duplicates_recycle_preview(
    app: AppHandle,
    scan_id: u64,
    picks: Vec<GroupPick>,
) -> Result<PreviewHandle, ErrorPayload> {
    tauri::async_runtime::spawn_blocking(move || {
        let valid = checked_picks(&app, scan_id, &picks)?;
        let selection = Selection {
            nodes: valid
                .iter()
                .flat_map(|p| p.recycle.iter().map(|n| n.0))
                .collect(),
            rules: Vec::new(),
        };
        crate::actions::make_preview(&app, scan_id, &selection)
    })
    .await
    .map_err(|_| err("duplicates.failed"))?
}

/// Hardlink replacement preview of `picks`.
#[tauri::command]
pub async fn duplicates_hardlink_preview(
    app: AppHandle,
    scan_id: u64,
    picks: Vec<GroupPick>,
) -> Result<HardlinkPreviewHandle, ErrorPayload> {
    tauri::async_runtime::spawn_blocking(move || {
        let valid = checked_picks(&app, scan_id, &picks)?;
        let selection = HardlinkSelection {
            groups: valid
                .into_iter()
                .map(|p| HardlinkGroup {
                    keep: p.keep.0,
                    replace: p.replace.iter().map(|n| n.0).collect(),
                    content_hash: Some(p.content_hash),
                })
                .collect(),
        };
        crate::hardlink_actions::make_preview(&app, scan_id, &selection)
    })
    .await
    .map_err(|_| err("duplicates.failed"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_detection_at_a_time_and_reports_are_per_scan() {
        let svc = DuplicateService::default();
        let c = CancelToken::new();
        svc.begin(c.clone()).unwrap();
        assert_eq!(
            svc.begin(CancelToken::new()).unwrap_err().code,
            "duplicates.busy"
        );
        svc.cancel();
        assert!(c.is_cancelled());
        assert_eq!(svc.report(1).unwrap_err().code, "duplicates.stale");
        svc.end(Some(Stored {
            scan_id: 1,
            report: Arc::new(DuplicateReport::default()),
        }));
        assert!(svc.report(1).is_ok());
        assert_eq!(svc.report(2).unwrap_err().code, "duplicates.stale");
        // A cancelled run keeps the previous report.
        svc.begin(CancelToken::new()).unwrap();
        svc.end(None);
        assert!(svc.report(1).is_ok());
    }

    #[test]
    fn rejected_picks_map_to_error_codes() {
        use ods_core::duplicates::PickError;
        assert_eq!(
            pick_error(PickError::AllCopies(0)).code,
            "duplicates.allCopies"
        );
        assert_eq!(pick_error(PickError::NoKeep(1)).code, "duplicates.noKeep");
        assert_eq!(
            pick_error(PickError::UnknownGroup(2)).code,
            "duplicates.invalidGroup"
        );
    }

    #[test]
    fn events_serialize_with_a_kind_tag() {
        let e = serde_json::to_value(DuplicateEvent::Cancelled).unwrap();
        assert_eq!(e["kind"], "cancelled");
        let e = serde_json::to_value(DuplicateEvent::Finished {
            summary: DuplicateSummary::default(),
        })
        .unwrap();
        assert_eq!(e["kind"], "finished");
        assert_eq!(e["summary"]["groups"], 0);
    }
}
