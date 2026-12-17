//! Kill test (§14, §15): a process killed mid-batch leaves every intent line on disk, and the
//! next startup scan reports the operation as incomplete.
//!
//! The parent test re-executes this test binary, running only `journal_kill_child` with an
//! environment variable naming a work directory. The child writes one complete batch and the
//! intents of a second one into `<work>/journal`, creates `<work>/ready` holding the operation
//! id (a file, because libtest may capture stdout), then "executes" forever until it is
//! killed.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ods_core::journal::{
    ActionKind, IntentItem, Journal, JournalIndex, Outcome, SCHEMA_VERSION, WarningKind,
};

const DIR_ENV: &str = "ODS_JOURNAL_KILL_CHILD_DIR";
const BATCH: usize = 2000;

fn item(n: usize) -> IntentItem {
    IntentItem {
        action: ActionKind::Recycle,
        path: format!(r"C:\Users\test\ファイル {n}.tmp"),
        canonical: None,
        size: n as u64,
        fs_id: None,
        volume_serial: Some(0xDEAD_BEEF),
        related: None,
        unpin: None,
        hardlink: None,
    }
}

/// Child side. Does nothing unless started by `journal_kill_parent`.
#[test]
fn journal_kill_child() {
    let Some(work) = std::env::var_os(DIR_ENV) else {
        return;
    };
    let work = Path::new(&work);
    let mut j = Journal::open(work.join("journal")).unwrap();
    let mut op = j.begin_operation(ActionKind::Recycle, false).unwrap();
    let b = j
        .write_intents(&mut op, (0..BATCH).map(item).collect())
        .unwrap();
    let results = b
        .items()
        .iter()
        .map(|_| Outcome::succeeded(Some("$R".into())))
        .collect();
    j.write_results(&mut op, b, results).unwrap();
    let pending = j
        .write_intents(&mut op, (BATCH..2 * BATCH).map(item).collect())
        .unwrap();
    let tmp = work.join("ready.tmp");
    std::fs::write(&tmp, op.id().0.as_bytes()).unwrap();
    std::fs::rename(&tmp, work.join("ready")).unwrap();
    // "Executing" the pending batch when the kill arrives.
    loop {
        std::hint::black_box(pending.items());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn journal_kill_parent() {
    if std::env::var_os(DIR_ENV).is_some() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "journal_kill_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(DIR_ENV, tmp.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let ready = tmp.path().join("ready");
    let deadline = Instant::now() + Duration::from_secs(60);
    let op_id = loop {
        if let Ok(id) = std::fs::read_to_string(&ready) {
            break id;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("child exited before writing intents: {status}");
        }
        if Instant::now() > deadline {
            child.kill().unwrap();
            panic!("child did not get ready in time");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success(), "child must be killed, not finish");

    // Every line on disk parses and carries the schema version.
    let journal_dir = tmp.path().join("journal");
    let files: Vec<_> = std::fs::read_dir(&journal_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1);
    let text = std::fs::read_to_string(&files[0]).unwrap();
    let mut intents = 0;
    let mut results = 0;
    for l in text.lines() {
        let v: serde_json::Value = serde_json::from_str(l).expect("every line parses");
        assert_eq!(v["schemaVersion"], SCHEMA_VERSION);
        match v["type"].as_str() {
            Some("intent") => intents += 1,
            Some("result") => results += 1,
            _ => {}
        }
    }
    assert_eq!(
        intents,
        2 * BATCH,
        "all intents of both batches are present"
    );
    assert_eq!(results, BATCH);

    // The next launch's startup scan reports the interrupted operation.
    let index = JournalIndex::load(&journal_dir);
    assert!(
        index
            .warnings
            .iter()
            .all(|w| w.kind == WarningKind::TornTail),
        "{:?}",
        index.warnings
    );
    let next = Journal::open(&journal_dir).unwrap();
    let report = next.startup_scan();
    assert_eq!(report.incomplete.len(), 1);
    let inc = &report.incomplete[0];
    assert_eq!(inc.id.0, op_id);
    assert_eq!(inc.total_items as usize, 2 * BATCH);
    assert_eq!(inc.pending_items as usize, BATCH);
    assert_eq!(
        inc.pending_bytes,
        (BATCH..2 * BATCH).map(|n| n as u64).sum::<u64>()
    );
    let op = index.operation(&inc.id).unwrap();
    assert!(
        op.pending()
            .all(|i| i.index as usize >= BATCH && i.intent == item(i.index as usize))
    );
}
