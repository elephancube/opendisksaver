//! Scan service (plan M1-08): runs one scan at a time on a background thread, throttles
//! progress events, and keeps the latest completed result keyed by a monotonic [`ScanId`].
//! The scanner is injected by the caller (`commands` picks `WalkScanner` / `StdWalkScanner`).
//! Finished scans are aggregated (`ods_core::aggregate`) and classified (verdicts, see
//! [`crate::verdicts`]) before they are stored.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ods_core::aggregate::{AggregatedTree, aggregate};
use ods_core::model::{OptionalColumns, VolumeInfo};
use ods_core::scan::{
    BuildLimits, CancelToken, DirBatch, ProgressSnapshot, RawEntry, ScanError, ScanOutcome,
    ScanProgress, ScanRoot, ScanSink, Scanner, SkipReason, run_scan_with,
};
use ods_core::settings::ReviewCondition;
use ods_core::verdict::ClassifyError;
use serde::Serialize;
use ts_rs::TS;

use crate::verdicts::{ClassifyEnv, VerdictData};

/// Environment variable overriding the folder-only switch-over point (node count); for tests
/// and diagnostics.
pub const MAX_NODES_ENV: &str = "ODS_MAX_NODES";

/// Builder limits: the default unless [`MAX_NODES_ENV`] holds a valid number.
fn build_limits() -> BuildLimits {
    std::env::var(MAX_NODES_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or_else(BuildLimits::default, |max_nodes| BuildLimits { max_nodes })
}

/// Interval between progress events.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Identifier of one scan; increases monotonically within a process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, TS)]
#[ts(export)]
pub struct ScanId(pub u64);

/// How the volume was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum ScanMethod {
    /// Directory walk (no elevation needed).
    Walk,
    /// MFT read via the elevated helper.
    Mft,
}

/// A completed scan: the tree plus metadata.
#[derive(Debug)]
pub struct ScanResult {
    pub scan_id: ScanId,
    /// Aggregated tree (hardlinks merged, directory totals, sorted children).
    pub tree: AggregatedTree,
    /// Whether the process was elevated when the scan ran.
    pub elevated: bool,
    pub method: ScanMethod,
    /// Why the requested fast scan was replaced by the walk scan (`uacDeclined`, ...).
    pub fallback_reason: Option<String>,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    pub duration_ms: u64,
    /// Final counters of the scan.
    pub totals: ProgressSnapshot,
    /// Verdicts; `None` only if classification failed (logged).
    pub verdicts: Option<VerdictData>,
    /// Nodes removed by actions since the scan (see `ods_core::pipeline::RemovedNodes`).
    pub removed: ods_core::pipeline::RemovedNodes,
}

impl ScanResult {
    /// The serializable summary sent to the UI.
    pub fn summary(&self) -> ScanSummary {
        ScanSummary {
            elevated: self.elevated,
            method: self.method,
            fallback_reason: self.fallback_reason.clone(),
            started_at_ms: self.started_at_ms,
            finished_at_ms: self.finished_at_ms,
            duration_ms: self.duration_ms,
            totals: self.totals,
            skipped: self.tree.outcome().skipped_total(),
            skipped_by_reason: self
                .tree
                .outcome()
                .skipped
                .iter()
                .map(|s| SkipReasonCount {
                    reason: skip_code(s.reason).into(),
                    count: s.count,
                })
                .collect(),
            not_followed_links: self.tree.outcome().not_followed_links,
            unexpanded_dirs: self.tree.outcome().unexpanded_dirs,
            unknown_reparse: self.tree.outcome().unknown_reparse,
            orphaned: self.tree.outcome().orphaned,
            folder_only: self.tree.is_folder_only(),
            volume_label: self.tree.volume().label.clone(),
        }
    }
}

/// Serializable summary of a completed scan.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ScanSummary {
    pub elevated: bool,
    pub method: ScanMethod,
    /// Set when the fast scan was requested but the walk scan ran instead; the reason code
    /// (`uacDeclined`, `helperMissing`, `helperUnsafeLocation`, `helperFailed`, `unsupportedVolume`).
    pub fallback_reason: Option<String>,
    pub started_at_ms: u64,
    pub finished_at_ms: u64,
    pub duration_ms: u64,
    pub totals: ProgressSnapshot,
    pub skipped: u64,
    pub skipped_by_reason: Vec<SkipReasonCount>,
    /// Links (junctions, symlinks, ...) not followed.
    pub not_followed_links: u64,
    /// Cloud folders not enumerated.
    pub unexpanded_dirs: u64,
    /// Directories with an unknown reparse tag, not followed.
    pub unknown_reparse: u64,
    /// Entries dropped because they could not be placed under the scan root (MFT scans).
    pub orphaned: u64,
    /// Degraded mode (spec §5.2): the scan was too large for per-file nodes, so only folder
    /// totals are kept. File-level features are unavailable for this scan.
    pub folder_only: bool,
    pub volume_label: String,
}

/// Skips for one reason; `reason` is a camelCase code (`accessDenied`, `sharingViolation`,
/// `notFound`, `pathTooLong`, `other`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SkipReasonCount {
    pub reason: String,
    pub count: u64,
}

fn skip_code(r: SkipReason) -> &'static str {
    match r {
        SkipReason::AccessDenied => "accessDenied",
        SkipReason::SharingViolation => "sharingViolation",
        SkipReason::NotFound => "notFound",
        SkipReason::PathTooLong => "pathTooLong",
        SkipReason::Other(_) => "other",
    }
}

/// Error as `{code, params}`; the UI maps `code` to a localized message.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[ts(export)]
pub struct ErrorPayload {
    pub code: String,
    #[ts(type = "Record<string, string | number>")]
    pub params: serde_json::Value,
}

impl ErrorPayload {
    pub(crate) fn new(code: &str, params: serde_json::Value) -> Self {
        Self {
            code: code.into(),
            params,
        }
    }
}

impl From<&ScanError> for ErrorPayload {
    fn from(e: &ScanError) -> Self {
        use serde_json::json;
        match e {
            ScanError::Cancelled => Self::new("scan.cancelled", json!({})),
            ScanError::VolumeLocked => Self::new("scan.volumeLocked", json!({})),
            ScanError::RootInaccessible(r) => Self::new(
                "scan.rootInaccessible",
                json!({ "reason": format!("{r:?}") }),
            ),
            other => Self::new("scan.failed", json!({ "message": other.to_string() })),
        }
    }
}

/// Events delivered to the `on_progress` callback.
#[derive(Debug, Clone, PartialEq, Serialize, TS)]
#[serde(tag = "kind", rename_all = "camelCase")]
#[ts(export)]
pub enum ProgressEvent {
    #[serde(rename_all = "camelCase")]
    Progress {
        scan_id: ScanId,
        snapshot: ProgressSnapshot,
    },
    /// The requested fast scan failed before producing a result; the walk scan now runs
    /// under the same scan id (counters restart from zero).
    #[serde(rename_all = "camelCase")]
    Fallback { scan_id: ScanId, reason: String },
    /// The scan finished; verdicts are being computed (the final event follows).
    #[serde(rename_all = "camelCase")]
    Classifying { scan_id: ScanId },
    #[serde(rename_all = "camelCase")]
    Completed {
        scan_id: ScanId,
        summary: ScanSummary,
    },
    #[serde(rename_all = "camelCase")]
    Cancelled { scan_id: ScanId },
    #[serde(rename_all = "camelCase")]
    Failed {
        scan_id: ScanId,
        error: ErrorPayload,
    },
}

/// Errors of the service itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    /// A scan is already running.
    #[error("a scan is already running")]
    Busy,
    /// The scan thread could not be started (OS resource exhaustion).
    #[error("failed to start the scan thread")]
    Spawn,
}

impl ServiceError {
    /// `{code, params}` form.
    pub fn payload(&self) -> ErrorPayload {
        match self {
            Self::Busy => ErrorPayload::new("scan.busy", serde_json::json!({})),
            Self::Spawn => ErrorPayload::new("scan.failed", serde_json::json!({})),
        }
    }
}

struct Running {
    #[allow(dead_code)] // read by `running()` (tests); kept for diagnostics
    id: ScanId,
    cancel: CancelToken,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    running: Option<Running>,
    latest: Option<Arc<ScanResult>>,
}

/// Runs scans one at a time and stores the latest result.
#[derive(Clone)]
pub struct ScanService {
    inner: Arc<Mutex<Inner>>,
    env: Arc<dyn ClassifyEnv>,
}

fn lock(m: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl ScanService {
    /// A service with no scan and no result; `env` provides the classification inputs.
    pub fn new(env: Arc<dyn ClassifyEnv>) -> Self {
        Self {
            inner: Arc::default(),
            env,
        }
    }

    /// Starts scanning `root` on a background thread. `on_progress` is called from background
    /// threads: `Progress` about every [`PROGRESS_INTERVAL`], then exactly one final event.
    #[cfg(test)]
    pub fn start(
        &self,
        scanner: Arc<dyn Scanner>,
        method: ScanMethod,
        root: impl Into<PathBuf>,
        on_progress: impl Fn(ProgressEvent) + Send + 'static,
    ) -> Result<ScanId, ServiceError> {
        self.start_with_fallback(
            scanner,
            method,
            None,
            root,
            ReviewCondition::default(),
            on_progress,
        )
    }

    /// Like [`Self::start`]; if `scanner` fails in a way `fallback.reason_of` recognizes, a
    /// [`ProgressEvent::Fallback`] is emitted and `fallback.scanner` (a walk scan) runs instead.
    /// User cancellation never falls back. `review` is the review condition for the verdicts.
    pub fn start_with_fallback(
        &self,
        scanner: Arc<dyn Scanner>,
        method: ScanMethod,
        fallback: Option<Fallback>,
        root: impl Into<PathBuf>,
        review: ReviewCondition,
        on_progress: impl Fn(ProgressEvent) + Send + 'static,
    ) -> Result<ScanId, ServiceError> {
        let cancel = CancelToken::new();
        let id = {
            let mut g = lock(&self.inner);
            if g.running.is_some() {
                return Err(ServiceError::Busy);
            }
            g.next_id += 1;
            let id = ScanId(g.next_id);
            g.running = Some(Running {
                id,
                cancel: cancel.clone(),
            });
            id
        };
        let inner = Arc::clone(&self.inner);
        let env = Arc::clone(&self.env);
        let root = root.into();
        let spawned = std::thread::Builder::new()
            .name("ods-scan".into())
            .spawn(move || {
                worker(
                    inner,
                    id,
                    scanner,
                    method,
                    fallback,
                    root,
                    Classify { env, review },
                    cancel,
                    on_progress,
                )
            });
        if let Err(e) = spawned {
            lock(&self.inner).running = None;
            tracing::error!("failed to spawn scan thread: {e}");
            return Err(ServiceError::Spawn);
        }
        Ok(id)
    }

    /// Requests cancellation of the running scan (no-op when idle).
    pub fn cancel(&self) {
        if let Some(r) = &lock(&self.inner).running {
            r.cancel.cancel();
        }
    }

    /// Id of the running scan, if any.
    #[allow(dead_code)] // used by tests
    pub fn running(&self) -> Option<ScanId> {
        lock(&self.inner).running.as_ref().map(|r| r.id)
    }

    /// The result of `id`, only while it is the latest completed scan.
    pub fn result(&self, id: ScanId) -> Option<Arc<ScanResult>> {
        lock(&self.inner)
            .latest
            .as_ref()
            .filter(|r| r.scan_id == id)
            .cloned()
    }
}

/// Scanner decorator that reports the scan root under a fixed name (the mount path, e.g.
/// `C:\`). The walk scanners report an empty root name; without this, paths built from the
/// tree would lack the drive prefix. Everything else is delegated unchanged.
struct RootNamed {
    inner: Arc<dyn Scanner>,
    name: String,
}

struct RootNamedSink<'a> {
    inner: &'a dyn ScanSink,
    name: &'a str,
}

impl ScanSink for RootNamedSink<'_> {
    fn root(&self, _name: &[u8], entry: RawEntry) -> Result<(), ScanError> {
        self.inner.root(self.name.as_bytes(), entry)
    }

    fn batch(&self, batch: DirBatch) -> Result<(), ScanError> {
        self.inner.batch(batch)
    }
}

impl Scanner for RootNamed {
    fn volume(&self) -> &VolumeInfo {
        self.inner.volume()
    }

    fn columns(&self) -> OptionalColumns {
        self.inner.columns()
    }

    fn scan(
        &self,
        root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError> {
        let sink = RootNamedSink {
            inner: sink,
            name: &self.name,
        };
        self.inner.scan(root, &sink, progress, cancel)
    }
}

/// The scan to run when the primary (fast) scanner cannot be used.
pub struct Fallback {
    /// The walk scanner.
    pub scanner: Arc<dyn Scanner>,
    /// Maps a primary scanner error to a reason code, or `None` if the error is final.
    pub reason_of: fn(&ScanError) -> Option<&'static str>,
}

/// What the worker needs to classify the finished tree.
struct Classify {
    env: Arc<dyn ClassifyEnv>,
    review: ReviewCondition,
}

#[allow(clippy::too_many_arguments)]
fn worker(
    inner: Arc<Mutex<Inner>>,
    id: ScanId,
    scanner: Arc<dyn Scanner>,
    method: ScanMethod,
    fallback: Option<Fallback>,
    root: PathBuf,
    classify: Classify,
    cancel: CancelToken,
    on_progress: impl Fn(ProgressEvent) + Send + 'static,
) {
    let on_progress = Arc::new(Mutex::new(on_progress));
    let emit = {
        let f = Arc::clone(&on_progress);
        move |ev: ProgressEvent| (f.lock().unwrap_or_else(PoisonError::into_inner))(ev)
    };
    // The ticker reads whichever attempt is current; a fallback starts with fresh counters.
    let progress = Arc::new(Mutex::new(Arc::new(ScanProgress::new())));
    let started_at_ms = now_ms();
    let clock = Instant::now();

    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let ticker = {
        let progress = Arc::clone(&progress);
        let emit = emit.clone();
        std::thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stop_rx.recv_timeout(PROGRESS_INTERVAL) {
                let current = Arc::clone(&progress.lock().unwrap_or_else(PoisonError::into_inner));
                emit(ProgressEvent::Progress {
                    scan_id: id,
                    snapshot: current.snapshot(),
                });
            }
        })
    };

    // Name the root node after the mount path so `query::path_of` yields full paths.
    let root_name = root.to_string_lossy().into_owned();
    let scan_root = ScanRoot::new(root.clone());
    let attempt = |scanner: Arc<dyn Scanner>| {
        let fresh = Arc::new(ScanProgress::new());
        *progress.lock().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&fresh);
        let scanner = RootNamed {
            inner: scanner,
            name: root_name.clone(),
        };
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            run_scan_with(&scanner, &scan_root, &fresh, &cancel, build_limits())
        }));
        (outcome, fresh)
    };
    let (mut outcome, mut final_progress) = attempt(scanner);
    let mut method = method;
    let mut fallback_reason: Option<String> = None;
    if let (Ok(Err(e)), Some(fb)) = (&outcome, fallback)
        && let Some(reason) = (fb.reason_of)(e)
    {
        tracing::warn!("fast scan {id:?} unavailable ({reason}): {e}; using the walk scan");
        emit(ProgressEvent::Fallback {
            scan_id: id,
            reason: reason.to_owned(),
        });
        fallback_reason = Some(reason.to_owned());
        method = ScanMethod::Walk;
        (outcome, final_progress) = attempt(fb.scanner);
    }
    drop(stop_tx);
    let _ = ticker.join();

    let event = match outcome {
        Ok(Ok(tree)) => 'done: {
            let tree = aggregate(tree);
            emit(ProgressEvent::Classifying { scan_id: id });
            let verdicts = catch_unwind(AssertUnwindSafe(|| {
                crate::verdicts::run(
                    classify.env.as_ref(),
                    &tree,
                    &root,
                    classify.review,
                    &cancel,
                )
            }));
            let verdicts = match verdicts {
                Ok(Ok(v)) => Some(v),
                Ok(Err(ClassifyError::Cancelled)) => {
                    break 'done ProgressEvent::Cancelled { scan_id: id };
                }
                Ok(Err(e)) => {
                    tracing::error!("classification of scan {id:?} failed: {e}");
                    None
                }
                Err(_) => {
                    tracing::error!("classification of scan {id:?} panicked");
                    None
                }
            };
            let result = Arc::new(ScanResult {
                scan_id: id,
                tree,
                elevated: crate::platform::is_elevated(),
                method,
                fallback_reason,
                started_at_ms,
                finished_at_ms: now_ms(),
                duration_ms: clock.elapsed().as_millis() as u64,
                totals: final_progress.snapshot(),
                verdicts,
                removed: ods_core::pipeline::RemovedNodes::new(),
            });
            let summary = result.summary();
            lock(&inner).latest = Some(result);
            ProgressEvent::Completed {
                scan_id: id,
                summary,
            }
        }
        Ok(Err(ScanError::Cancelled)) => ProgressEvent::Cancelled { scan_id: id },
        Ok(Err(e)) => {
            tracing::warn!("scan {id:?} failed: {e}");
            ProgressEvent::Failed {
                scan_id: id,
                error: (&e).into(),
            }
        }
        Err(_) => ProgressEvent::Failed {
            scan_id: id,
            error: ErrorPayload::new("scan.failed", serde_json::json!({ "message": "panic" })),
        },
    };
    lock(&inner).running = None;
    emit(event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ods_core::model::VolumeInfo;
    use ods_core::scan::mock::{MockScanner, dir, file, mock_volume};
    use ods_core::scan::{ScanOutcome, ScanSink};
    use std::sync::mpsc::{Receiver, Sender, channel};

    const WAIT: Duration = Duration::from_secs(20);

    fn mock(cancel_after: Option<usize>) -> MockScanner {
        let tree = dir("root", [dir("a", [file("x", 10)]), file("y", 5)]);
        let m = MockScanner::new(mock_volume(true), tree);
        match cancel_after {
            Some(n) => m.cancel_after_dirs(n),
            None => m,
        }
    }

    /// Blocks in `scan` until released, then delegates to the inner mock.
    struct Gated {
        inner: MockScanner,
        gate: Mutex<Receiver<()>>,
    }

    impl Scanner for Gated {
        fn volume(&self) -> &VolumeInfo {
            self.inner.volume()
        }
        fn scan(
            &self,
            root: &ScanRoot,
            sink: &dyn ScanSink,
            progress: &ScanProgress,
            cancel: &CancelToken,
        ) -> Result<ScanOutcome, ScanError> {
            let _ = self.gate.lock().unwrap().recv_timeout(WAIT);
            self.inner.scan(root, sink, progress, cancel)
        }
    }

    fn gated() -> (Arc<Gated>, Sender<()>) {
        let (tx, rx) = channel();
        let g = Gated {
            inner: mock(None),
            gate: Mutex::new(rx),
        };
        (Arc::new(g), tx)
    }

    fn collector() -> (
        impl Fn(ProgressEvent) + Send + 'static,
        Receiver<ProgressEvent>,
    ) {
        let (tx, rx) = channel();
        (move |e| drop(tx.send(e)), rx)
    }

    fn is_final(e: &ProgressEvent) -> bool {
        !matches!(
            e,
            ProgressEvent::Progress { .. } | ProgressEvent::Classifying { .. }
        )
    }

    fn final_event(rx: &Receiver<ProgressEvent>) -> (usize, ProgressEvent) {
        let mut progress = 0;
        loop {
            let e = rx.recv_timeout(WAIT).expect("final event");
            if is_final(&e) {
                return (progress, e);
            }
            progress += 1;
        }
    }

    #[test]
    fn completes_with_progress_and_result() {
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let (g, release) = gated();
        let (cb, rx) = collector();
        let id = svc.start(g, ScanMethod::Walk, "C:\\", cb).unwrap();
        // Wait for a throttled progress event while the scanner is blocked.
        let first = rx.recv_timeout(WAIT).unwrap();
        assert!(matches!(first, ProgressEvent::Progress { scan_id, .. } if scan_id == id));
        release.send(()).unwrap();
        let (_, ev) = final_event(&rx);
        let ProgressEvent::Completed { scan_id, summary } = ev else {
            panic!("expected Completed, got {ev:?}");
        };
        assert_eq!(scan_id, id);
        assert_eq!(summary.method, ScanMethod::Walk);
        assert_eq!(summary.elevated, crate::platform::is_elevated());
        assert_eq!(summary.totals.files, 2);
        let r = svc.result(id).expect("result stored");
        assert_eq!(r.scan_id, id);
        assert_eq!(svc.running(), None);
        let json = serde_json::to_value(ProgressEvent::Cancelled { scan_id: id }).unwrap();
        assert_eq!(json["kind"], "cancelled");
        assert_eq!(json["scanId"], id.0);
    }

    #[test]
    fn completed_scans_are_classified() {
        use ods_core::verdict::Verdict;
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let tree = dir(
            "root",
            [
                dir("node_modules", [file("x.js", 10)]),
                dir("Windows", [file("k.dll", 5)]),
                dir("data", [file("y", 5)]),
            ],
        );
        let (cb, rx) = collector();
        let id = svc
            .start(
                Arc::new(MockScanner::new(mock_volume(true), tree)),
                ScanMethod::Walk,
                "C:\\",
                cb,
            )
            .unwrap();
        let mut saw_classifying = false;
        let ev = loop {
            match rx.recv_timeout(WAIT).unwrap() {
                ProgressEvent::Progress { .. } => {}
                ProgressEvent::Classifying { scan_id } => {
                    assert_eq!(scan_id, id);
                    saw_classifying = true;
                }
                other => break other,
            }
        };
        assert!(saw_classifying);
        assert!(matches!(ev, ProgressEvent::Completed { .. }), "{ev:?}");
        let r = svc.result(id).unwrap();
        let v = r.verdicts.as_ref().expect("classified");
        let get = |verdict| {
            v.summary
                .totals
                .iter()
                .find(|t| t.verdict == verdict)
                .unwrap()
                .tally
                .files
        };
        assert_eq!(get(Verdict::SafeToDelete), 1);
        assert_eq!(get(Verdict::Keep), 1);
        assert_eq!(get(Verdict::Unclassified), 1);
        assert_eq!(v.groups.groups().len(), 1);
    }

    #[test]
    fn cancel_yields_cancelled_and_no_result() {
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let (g, release) = gated();
        let (cb, rx) = collector();
        let id = svc.start(g, ScanMethod::Walk, "C:\\", cb).unwrap();
        svc.cancel();
        release.send(()).unwrap();
        let (_, ev) = final_event(&rx);
        assert_eq!(ev, ProgressEvent::Cancelled { scan_id: id });
        assert!(svc.result(id).is_none());
        assert_eq!(svc.running(), None);
    }

    #[test]
    fn mock_cancel_after_dirs_is_cancelled() {
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let (cb, rx) = collector();
        let id = svc
            .start(Arc::new(mock(Some(1))), ScanMethod::Walk, "C:\\", cb)
            .unwrap();
        let (_, ev) = final_event(&rx);
        assert_eq!(ev, ProgressEvent::Cancelled { scan_id: id });
    }

    #[test]
    fn second_start_is_busy() {
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let (g, release) = gated();
        let (cb, rx) = collector();
        svc.start(g, ScanMethod::Walk, "C:\\", cb).unwrap();
        let (cb2, _rx2) = collector();
        let err = svc
            .start(Arc::new(mock(None)), ScanMethod::Walk, "C:\\", cb2)
            .unwrap_err();
        assert_eq!(err, ServiceError::Busy);
        assert_eq!(err.payload().code, "scan.busy");
        release.send(()).unwrap();
        final_event(&rx);
        // Idle again: a new scan can start.
        let (cb3, rx3) = collector();
        svc.start(Arc::new(mock(None)), ScanMethod::Walk, "C:\\", cb3)
            .unwrap();
        final_event(&rx3);
    }

    #[test]
    fn stale_scan_id_is_rejected() {
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let (cb, rx) = collector();
        let first = svc
            .start(Arc::new(mock(None)), ScanMethod::Walk, "C:\\", cb)
            .unwrap();
        final_event(&rx);
        assert!(svc.result(first).is_some());
        let (cb, rx) = collector();
        let second = svc
            .start(Arc::new(mock(None)), ScanMethod::Mft, "C:\\", cb)
            .unwrap();
        assert!(second > first);
        final_event(&rx);
        assert!(svc.result(first).is_none());
        assert_eq!(svc.result(second).unwrap().method, ScanMethod::Mft);
    }

    /// Always fails with an I/O error, like an MFT scanner whose helper cannot start.
    struct Failing(VolumeInfo);

    impl Scanner for Failing {
        fn volume(&self) -> &VolumeInfo {
            &self.0
        }
        fn scan(
            &self,
            _root: &ScanRoot,
            _sink: &dyn ScanSink,
            _progress: &ScanProgress,
            _cancel: &CancelToken,
        ) -> Result<ScanOutcome, ScanError> {
            Err(ScanError::Io(std::io::Error::other("helper unavailable")))
        }
    }

    fn io_reason(e: &ScanError) -> Option<&'static str> {
        matches!(e, ScanError::Io(_)).then_some("helperFailed")
    }

    fn failing_with_fallback(svc: &ScanService, cb: impl Fn(ProgressEvent) + Send + 'static) {
        svc.start_with_fallback(
            Arc::new(Failing(mock_volume(true))),
            ScanMethod::Mft,
            Some(Fallback {
                scanner: Arc::new(mock(None)),
                reason_of: io_reason,
            }),
            "C:\\",
            ReviewCondition::default(),
            cb,
        )
        .unwrap();
    }

    #[test]
    fn failed_fast_scan_falls_back_to_walk() {
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let (cb, rx) = collector();
        failing_with_fallback(&svc, cb);
        let mut saw_fallback = false;
        let ev = loop {
            let e = rx.recv_timeout(WAIT).unwrap();
            match e {
                ProgressEvent::Fallback { ref reason, .. } => {
                    assert_eq!(reason, "helperFailed");
                    saw_fallback = true;
                }
                ProgressEvent::Progress { .. } | ProgressEvent::Classifying { .. } => {}
                other => break other,
            }
        };
        assert!(saw_fallback, "Fallback must precede the final event");
        let ProgressEvent::Completed { summary, scan_id } = ev else {
            panic!("expected Completed, got {ev:?}");
        };
        assert_eq!(summary.method, ScanMethod::Walk);
        assert_eq!(summary.fallback_reason.as_deref(), Some("helperFailed"));
        assert_eq!(
            summary.totals.files, 2,
            "counters restart for the walk scan"
        );
        assert_eq!(svc.result(scan_id).unwrap().method, ScanMethod::Walk);
    }

    #[test]
    fn unrecognized_or_final_errors_do_not_fall_back() {
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let (cb, rx) = collector();
        svc.start_with_fallback(
            Arc::new(Failing(mock_volume(true))),
            ScanMethod::Mft,
            Some(Fallback {
                scanner: Arc::new(mock(None)),
                reason_of: |_| None,
            }),
            "C:\\",
            ReviewCondition::default(),
            cb,
        )
        .unwrap();
        let (_, ev) = final_event(&rx);
        assert!(matches!(ev, ProgressEvent::Failed { .. }), "{ev:?}");
    }

    #[test]
    fn cancelling_does_not_fall_back() {
        let svc = ScanService::new(Arc::new(crate::verdicts::test_env::MockEnv));
        let (cb, rx) = collector();
        let (g, release) = gated();
        svc.start_with_fallback(
            g,
            ScanMethod::Mft,
            Some(Fallback {
                scanner: Arc::new(mock(None)),
                reason_of: io_reason,
            }),
            "C:\\",
            ReviewCondition::default(),
            cb,
        )
        .unwrap();
        svc.cancel();
        release.send(()).unwrap();
        let (_, ev) = final_event(&rx);
        assert!(matches!(ev, ProgressEvent::Cancelled { .. }), "{ev:?}");
    }

    #[test]
    fn error_payload_codes() {
        let p = ErrorPayload::from(&ScanError::VolumeLocked);
        assert_eq!(p.code, "scan.volumeLocked");
        let p = ErrorPayload::from(&ScanError::Cancelled);
        assert_eq!(p.code, "scan.cancelled");
    }
}
