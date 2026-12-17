use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ods_core::journal::OperationId;
use ods_core::online_only::mock::{MockOnlineOnly, checks};
use ods_core::online_only::{DehydrationStatus, PinState, PollConfig, UnpinExpect, UnpinPolicy};
use ods_core::pipeline::{FollowUp, FollowUpItem, FreeSpace};

use super::*;

/// Free space that grows by `step` per measurement.
struct Growing(Mutex<u64>, u64);

impl FreeSpace for Growing {
    fn free_bytes(&self, _: &Path) -> Option<u64> {
        let mut g = self.0.lock().unwrap();
        *g += self.1;
        Some(*g)
    }
}

/// Two unpinned files `a` and `b` in a mock, followed from `origin`.
fn setup(cfg: PollConfig, origin: Instant) -> (MockOnlineOnly, Mutex<FollowUp>) {
    let ops = MockOnlineOnly::new();
    let mut items = Vec::new();
    for (k, name) in ["a", "b"].iter().enumerate() {
        let path = format!(r"C:\Sync\{name}");
        ops.add(path.as_str(), checks::local_in_sync(100, 10 + k as u128));
        let u = ops
            .unpin_file(Path::new(&path), UnpinPolicy::default(), &UnpinExpect::NONE)
            .unwrap();
        items.push(FollowUpItem {
            index: k as u32,
            node: k as u32,
            path,
            record: u.record,
            logical: 100,
            allocated: 100,
        });
    }
    let fu = FollowUp::new(
        OperationId("op".into()),
        items,
        cfg,
        origin.elapsed(),
        Some(1000),
    );
    (ops, Mutex::new(fu))
}

fn quick(total_ms: u64) -> PollConfig {
    PollConfig {
        first_delay: Duration::ZERO,
        interval: Duration::from_secs(1),
        total: Duration::from_millis(total_ms),
    }
}

#[test]
fn follow_up_ends_when_every_file_is_final_and_reports_free_space() {
    let origin = Instant::now();
    let (ops, fu) = setup(quick(30_000), origin);
    assert!(ops.provider_dehydrate(Path::new(r"C:\Sync\a")));
    ops.set_pin(Path::new(r"C:\Sync\b"), PinState::Pinned);
    let mut events = Vec::new();
    drive_follow_up(
        &fu,
        &ops,
        &Growing(Mutex::new(1000), 100),
        Path::new(r"C:\"),
        origin,
        &CancelToken::new(),
        &mut |p| events.push(p),
    );
    let last = events.last().unwrap();
    assert!(last.finished && !last.stopped);
    assert_eq!(last.freed.items, 1);
    assert_eq!(last.failed.items, 1);
    assert_eq!((last.free_before, last.free_now), (Some(1000), Some(1100)));
    // Final states are what the journal gets.
    let st = fu.lock().unwrap().final_statuses();
    assert_eq!(st[0], (0, DehydrationStatus::Freed));
    assert!(matches!(st[1].1, DehydrationStatus::Failed(_)));
}

#[test]
fn follow_up_stops_after_the_configured_time_with_pending_files() {
    let origin = Instant::now();
    let (ops, fu) = setup(quick(1_200), origin);
    let mut events = Vec::new();
    let started = Instant::now();
    drive_follow_up(
        &fu,
        &ops,
        &Growing(Mutex::new(1000), 0),
        Path::new(r"C:\"),
        origin,
        &CancelToken::new(),
        &mut |p| events.push(p),
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    let last = events.last().unwrap();
    assert!(last.finished);
    assert_eq!(last.pending.items, 2);
    assert_eq!(last.awaiting_provider, 2);
    assert!(last.rounds >= 2, "polled at 0 s and 1 s");
    // Rounds before the last are reported as they happen.
    assert!(events.len() >= 2);
    assert!(!events[0].finished);
}

#[test]
fn follow_up_cancel_stops_promptly() {
    let origin = Instant::now();
    let cfg = PollConfig {
        first_delay: Duration::from_secs(60),
        interval: Duration::from_secs(60),
        total: Duration::from_secs(600),
    };
    let (ops, fu) = setup(cfg, origin);
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        c2.cancel();
    });
    let mut events = Vec::new();
    let started = Instant::now();
    drive_follow_up(
        &fu,
        &ops,
        &Growing(Mutex::new(0), 0),
        Path::new(r"C:\"),
        origin,
        &cancel,
        &mut |p| events.push(p),
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(events.len(), 1);
    assert!(events[0].stopped && events[0].finished);
    assert_eq!(events[0].rounds, 0);
    // Nothing polled: no file was probed, and the states stay "pending".
    assert_eq!(events[0].pending.items, 2);
}

#[test]
fn shutdown_cancels_follow_ups_and_refuses_new_executions() {
    let s = OnlineActionService::default();
    let token = CancelToken::new();
    s.finish(
        1,
        Some(Tracked {
            id: 1,
            report: Arc::new(ExecutionReport {
                summary: empty_summary(),
                items: Vec::new(),
                removed: Vec::new(),
            }),
            follow_up: None,
            cancel: token.clone(),
        }),
    );
    let t2 = token.clone();
    s.add_thread(std::thread::spawn(move || {
        while !t2.is_cancelled() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }));
    s.shutdown();
    assert!(token.is_cancelled());
    assert!(s.lock().threads.is_empty());
    assert_eq!(
        s.start(1, CancelToken::new()).unwrap_err().code,
        "actions.failed"
    );
}

fn empty_summary() -> ExecutionSummary {
    // An empty online-only execution.
    {
        let t = ods_core::pipeline::mock::TestScan::new(ods_core::scan::mock::dir("", []));
        let p = preview_online_only(
            &t.ctx(),
            &Selection::default(),
            OnlineOnlyOptions::default(),
            &ods_core::settings::BulkThresholds::default(),
            true,
        );
        let ops = MockOnlineOnly::new();
        let dir = tempfile::tempdir().unwrap();
        let j = JournalService::open(dir.path());
        execute_online_only(
            &t.ctx(),
            &p,
            &ExecuteOptions {
                dry_run: true,
                typed_confirmation: None,
                permanent_delete: None,
            },
            OnlinePlatform {
                ops: &ops,
                space: &Growing(Mutex::new(0), 0),
            },
            &ServiceJournal(&j),
            &CancelToken::new(),
            &mut |_| {},
        )
        .unwrap()
        .report
        .summary
    }
}

#[test]
fn previews_execute_at_most_once() {
    let s = OnlineActionService::default();
    let t = ods_core::pipeline::mock::TestScan::new(ods_core::scan::mock::dir("", []));
    let p = || {
        preview_online_only(
            &t.ctx(),
            &Selection::default(),
            OnlineOnlyOptions::default(),
            &ods_core::settings::BulkThresholds::default(),
            true,
        )
    };
    let a = s.store_preview(3, p());
    let b = s.store_preview(3, p());
    s.start(a, CancelToken::new()).unwrap();
    assert_eq!(s.preview(a).unwrap_err().code, "actions.stale");
    assert_eq!(
        s.start(b, CancelToken::new()).unwrap_err().code,
        "actions.busy"
    );
    s.finish(a, None);
    s.start(b, CancelToken::new()).unwrap();
}

/// App exit cancels the running execution and waits for its thread (so the batch's results
/// are journaled), but only for a bounded time.
#[test]
fn shutdown_cancels_and_joins_the_execution_thread() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let svc = OnlineActionService::default();
    let cancel = CancelToken::new();
    svc.lock().running = Some((7, cancel.clone()));
    let journaled = Arc::new(AtomicBool::new(false));
    let (c, j) = (cancel.clone(), journaled.clone());
    svc.set_worker(std::thread::spawn(move || {
        while !c.is_cancelled() {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Finishing the current file and writing the results.
        std::thread::sleep(Duration::from_millis(150));
        j.store(true, Ordering::SeqCst);
    }));
    svc.shutdown_with(Duration::from_secs(10), Duration::from_millis(10));
    assert!(cancel.is_cancelled());
    assert!(
        journaled.load(Ordering::SeqCst),
        "shutdown returned before the worker"
    );
    assert!(
        svc.start(8, CancelToken::new()).is_err(),
        "no new execution after exit"
    );

    // Bounded: a worker that does not end does not hold up the exit.
    let svc = OnlineActionService::default();
    svc.set_worker(std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(3))
    }));
    let t0 = Instant::now();
    svc.shutdown_with(Duration::from_millis(100), Duration::from_millis(10));
    assert!(t0.elapsed() < Duration::from_secs(2));
}
