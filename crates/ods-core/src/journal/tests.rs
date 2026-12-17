use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::*;
use crate::model::FsId;

fn item(path: &str, size: u64) -> IntentItem {
    IntentItem {
        action: ActionKind::Recycle,
        path: path.to_owned(),
        canonical: None,
        size,
        fs_id: Some(FsId(u128::from(size) + 1000)),
        volume_serial: Some(0x1234),
        related: None,
        unpin: None,
        hardlink: None,
    }
}

fn ok(rid: &str) -> Outcome {
    Outcome::succeeded(Some(rid.to_owned()))
}

fn journal(dir: &Path, ms: u64, pid: u32) -> Journal {
    Journal::open_with(
        dir.to_path_buf(),
        UNIX_EPOCH + Duration::from_millis(ms),
        pid,
    )
    .unwrap()
}

#[test]
fn journal_file_name_and_lazy_creation() {
    let tmp = tempfile::tempdir().unwrap();
    let mut j = journal(tmp.path(), 1_797_502_500_123, 4242);
    assert_eq!(j.file_name(), "journal-20261217T101500123Z-p4242.jsonl");
    assert!(!j.path().exists(), "created lazily");
    let op = j.begin_operation(ActionKind::Unpin, false).unwrap();
    assert_eq!(op.id().0, "20261217T101500123Z-p4242-1");
    assert!(j.path().exists());
    // Same launch stamp and pid: a distinct file.
    let j2 = journal(tmp.path(), 1_797_502_500_123, 4242);
    assert_eq!(j2.file_name(), "journal-20261217T101500123Z-p4242-1.jsonl");
    j.end_operation(op, EndStatus::Completed).unwrap();
}

#[test]
fn journal_protocol_roundtrip_and_history() {
    let tmp = tempfile::tempdir().unwrap();
    let mut j = Journal::open(tmp.path()).unwrap();
    let mut op = j.begin_operation(ActionKind::Recycle, false).unwrap();

    let b = j
        .write_intents(&mut op, vec![item(r"C:\a", 10), item(r"C:\b", 20)])
        .unwrap();
    assert_eq!(b.items().len(), 2);
    assert!(!b.dry_run());
    // Durable before execution: a fresh reader already sees both intents.
    let idx = JournalIndex::load(tmp.path());
    assert_eq!(idx.operations[0].pending().count(), 2);
    j.write_results(
        &mut op,
        b,
        vec![
            ok("$R1"),
            Outcome::Skipped {
                reason: "changedSinceScan".into(),
            },
        ],
    )
    .unwrap();

    let b = j
        .write_intents(&mut op, vec![item(r"C:\c", 30), item(r"C:\d", 40)])
        .unwrap();
    assert_eq!(b.index(), 1);
    j.write_results(
        &mut op,
        b,
        vec![
            Outcome::Failed {
                code: 0x8007_0020,
                message: None,
            },
            Outcome::NotRun {
                reason: NotRunReason::Cancelled,
            },
        ],
    )
    .unwrap();
    let id = op.id().clone();
    j.end_operation(op, EndStatus::Cancelled).unwrap();

    let idx = j.load();
    assert!(idx.warnings.is_empty(), "{:?}", idx.warnings);
    let page = idx.list_operations(0, 10);
    assert_eq!(page.total, 1);
    let s = &page.items[0];
    assert_eq!(s.id, id);
    assert_eq!(s.end_status, Some(EndStatus::Cancelled));
    assert_eq!(
        s.total,
        OutcomeTally {
            count: 4,
            bytes: 100
        }
    );
    assert_eq!(
        s.succeeded,
        OutcomeTally {
            count: 1,
            bytes: 10
        }
    );
    assert_eq!(
        s.skipped,
        OutcomeTally {
            count: 1,
            bytes: 20
        }
    );
    assert_eq!(
        s.failed,
        OutcomeTally {
            count: 1,
            bytes: 30
        }
    );
    assert_eq!(
        s.not_run,
        OutcomeTally {
            count: 1,
            bytes: 40
        }
    );
    assert_eq!(s.pending.count, 0);
    assert_eq!(s.restorable, 1);

    let items = idx.operation_items(&id, 1, 2).unwrap();
    assert_eq!(items.total, 4);
    assert_eq!(items.items.len(), 2);
    assert_eq!(items.items[0].path, r"C:\b");
    assert_eq!(items.items[1].batch, 1);
    let full = &idx.operation(&id).unwrap().items[0].intent;
    assert_eq!(full, &item(r"C:\a", 10));

    assert!(j.startup_scan().incomplete.is_empty());
    assert!(
        idx.operation_items(&OperationId("nope".into()), 0, 1)
            .is_none()
    );
}

#[test]
fn journal_protocol_is_enforced() {
    let tmp = tempfile::tempdir().unwrap();
    let mut j = Journal::open(tmp.path()).unwrap();
    let mut op = j.begin_operation(ActionKind::Recycle, false).unwrap();
    let mut other = j.begin_operation(ActionKind::Recycle, true).unwrap();

    assert!(matches!(
        j.write_intents(&mut op, vec![]),
        Err(JournalError::EmptyBatch)
    ));
    let b = j.write_intents(&mut op, vec![item("x", 1)]).unwrap();
    assert!(matches!(
        j.write_intents(&mut op, vec![item("y", 1)]),
        Err(JournalError::BatchOutstanding)
    ));
    // Wrong operation.
    assert!(matches!(
        j.write_results(&mut other, b, vec![Outcome::Simulated]),
        Err(JournalError::ForeignBatch)
    ));
    // The token was consumed; the batch stays incomplete and the operation blocked.
    assert!(matches!(
        j.end_operation(op, EndStatus::Completed),
        Err(JournalError::BatchOutstanding)
    ));

    let b = j.write_intents(&mut other, vec![item("z", 1)]).unwrap();
    assert!(b.dry_run());
    let b2 = clone_batch(&b);
    assert!(matches!(
        j.write_results(&mut other, b, vec![]),
        Err(JournalError::ResultCount {
            expected: 1,
            got: 0
        })
    ));
    assert!(matches!(
        j.write_results(&mut other, clone_batch(&b2), vec![ok("r")]),
        Err(JournalError::OutcomeMismatch(_))
    ));
    j.write_results(&mut other, b2, vec![Outcome::Simulated])
        .unwrap();
    j.end_operation(other, EndStatus::Completed).unwrap();

    let mut real = j.begin_operation(ActionKind::Recycle, false).unwrap();
    let b = j.write_intents(&mut real, vec![item("w", 1)]).unwrap();
    assert!(matches!(
        j.write_results(&mut real, b, vec![Outcome::Simulated]),
        Err(JournalError::OutcomeMismatch(_))
    ));
}

/// Test-only copy of a token (the public API cannot duplicate one).
fn clone_batch(b: &PendingBatch) -> PendingBatch {
    PendingBatch {
        op: b.operation().clone(),
        batch: b.index(),
        first_item: b.first_item,
        dry_run: b.dry_run(),
        items: b.items().to_vec(),
    }
}

#[test]
fn journal_torn_last_line_is_tolerated() {
    let tmp = tempfile::tempdir().unwrap();
    let mut j = Journal::open(tmp.path()).unwrap();
    let mut op = j.begin_operation(ActionKind::Recycle, false).unwrap();
    let b = j
        .write_intents(&mut op, vec![item("a", 1), item("b", 2)])
        .unwrap();
    let id = op.id().clone();
    drop(b);
    // Simulate a torn write of the first result line.
    let full = fs::read_to_string(j.path()).unwrap();
    let mut f = OpenOptions::new().append(true).open(j.path()).unwrap();
    f.write_all(br#"{"schemaVersion":1,"type":"result","op":"#)
        .unwrap();
    drop(f);

    let idx = JournalIndex::load(tmp.path());
    assert_eq!(idx.warnings.len(), 1);
    assert_eq!(idx.warnings[0].kind, WarningKind::TornTail);
    assert_eq!(idx.warnings[0].line, Some(full.lines().count() as u64 + 1));
    let op = idx.operation(&id).unwrap();
    assert_eq!(op.items.len(), 2);
    assert!(op.is_incomplete());
    let rep = idx.startup_report(None);
    assert_eq!(
        rep.warning_count, 0,
        "a torn tail is expected after a crash"
    );
    assert_eq!(rep.incomplete.len(), 1);
    assert_eq!(rep.incomplete[0].pending_items, 2);
    assert_eq!(rep.incomplete[0].pending_bytes, 3);
}

#[test]
fn journal_corrupt_input_never_panics() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let line = |s: &str| format!("{s}\n");
    let good_start =
        r#"{"schemaVersion":1,"type":"opStart","op":"o1","ts":5,"kind":"recycle","dryRun":false}"#;
    let good_intent = r#"{"schemaVersion":1,"type":"intent","op":"o1","batch":0,"item":0,"ts":6,"action":"recycle","path":"p","size":7,"fsId":"zz","futureField":[1]}"#;
    let mut content = String::new();
    content += &line(good_start);
    content += &line("not json at all");
    content += &line(r#"{"schemaVersion":1,"type":"intent","op":"o1"}"#); // missing fields
    content += &line(good_intent);
    content += &line(
        r#"{"schemaVersion":1,"type":"result","op":"ghost","batch":0,"item":0,"ts":1,"outcome":{"status":"simulated"}}"#,
    );
    content += &line(
        r#"{"schemaVersion":1,"type":"result","op":"o1","batch":0,"item":0,"ts":1,"outcome":{"status":"teleported"}}"#,
    );
    content += &line(r#"{"schemaVersion":7,"type":"hologram","op":"o1"}"#);
    content += "\r\n\n";
    fs::write(d.join("journal-20260101T000000000Z-p1.jsonl"), content).unwrap();
    // Binary garbage, invalid UTF-8, an empty file, and unrelated files.
    fs::write(
        d.join("journal-20260102T000000000Z-p1.jsonl"),
        [0xff, 0xfe, 0x00, b'\n', 0xc3, 0x28, b'\n'],
    )
    .unwrap();
    File::create(d.join("journal-20260103T000000000Z-p1.jsonl")).unwrap();
    fs::write(d.join("notes.txt"), "x").unwrap();
    fs::create_dir(d.join("journal-dir.jsonl")).unwrap();

    let idx = JournalIndex::load(d);
    assert_eq!(idx.operations.len(), 1);
    let op = &idx.operations[0];
    assert_eq!(op.items.len(), 1);
    assert_eq!(op.items[0].intent.fs_id, None, "bad hex degrades to None");
    assert_eq!(op.items[0].intent.size, 7);
    assert!(op.is_incomplete(), "unknown outcome counts as pending");
    let kinds: Vec<_> = idx.warnings.iter().map(|w| w.kind.clone()).collect();
    assert!(kinds.contains(&WarningKind::InvalidLine));
    assert!(kinds.contains(&WarningKind::Orphan));
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, WarningKind::Unreadable(_)))
    );
    assert!(idx.startup_report(None).warning_count >= 4);
    // A missing directory is simply empty.
    assert!(JournalIndex::load(&d.join("missing")).operations.is_empty());
}

#[test]
fn journal_startup_scan_and_acknowledge() {
    let tmp = tempfile::tempdir().unwrap();
    // Launch 1 dies mid-batch.
    let mut old = journal(tmp.path(), 1_000_000, 1);
    let mut op = old.begin_operation(ActionKind::Recycle, false).unwrap();
    let b = old
        .write_intents(&mut op, vec![item("a", 5), item("b", 6)])
        .unwrap();
    old.write_results(&mut op, b, vec![ok("r1"), ok("r2")])
        .unwrap();
    let _b = old.write_intents(&mut op, vec![item("c", 7)]).unwrap();
    let dead = op.id().clone();
    drop(old);

    // Launch 2 sees it; its own running operation is not reported.
    let mut cur = journal(tmp.path(), 2_000_000, 2);
    let mut mine = cur.begin_operation(ActionKind::Recycle, false).unwrap();
    let _pending = cur.write_intents(&mut mine, vec![item("d", 1)]).unwrap();
    let rep = cur.startup_scan();
    assert_eq!(rep.incomplete.len(), 1);
    let inc = &rep.incomplete[0];
    assert_eq!(inc.id, dead);
    assert_eq!(
        (inc.total_items, inc.pending_items, inc.pending_bytes),
        (3, 1, 7)
    );

    cur.acknowledge(std::slice::from_ref(&inc.id)).unwrap();
    assert!(cur.startup_scan().incomplete.is_empty());
    // History still shows it, with the unknown item as pending.
    let idx = cur.load();
    let s = idx.summary(&dead).unwrap();
    assert_eq!(s.pending.count, 1);
    assert_eq!(s.end_status, None);
    assert!(idx.operation(&dead).unwrap().acknowledged);
}

#[test]
fn journal_retention() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let now = SystemTime::now();
    let age = |name: &str, days: u64| {
        let f = OpenOptions::new().append(true).open(d.join(name)).unwrap();
        f.set_modified(now - Duration::from_secs(days * 86_400))
            .unwrap();
    };

    // Old, complete -> deleted.
    let mut a = journal(d, 1_000, 1);
    let op = a.begin_operation(ActionKind::Unpin, false).unwrap();
    a.end_operation(op, EndStatus::Completed).unwrap();
    // Old, incomplete and unacknowledged -> kept.
    let mut b = journal(d, 2_000, 2);
    let mut op = b.begin_operation(ActionKind::Recycle, false).unwrap();
    let _p = b.write_intents(&mut op, vec![item("x", 1)]).unwrap();
    // Recent -> kept.
    let mut c = journal(d, 3_000, 3);
    let op = c.begin_operation(ActionKind::Unpin, false).unwrap();
    c.end_operation(op, EndStatus::Completed).unwrap();
    // Current launch, artificially old -> never deleted.
    let mut cur = journal(d, 4_000, 4);
    let op = cur.begin_operation(ActionKind::Unpin, false).unwrap();
    cur.end_operation(op, EndStatus::Completed).unwrap();
    fs::write(d.join("other.txt"), "x").unwrap();

    age(a.file_name(), 91);
    age(b.file_name(), 120);
    age(c.file_name(), 89);
    age(cur.file_name(), 400);
    let f = File::open(d.join("other.txt")).unwrap();
    drop(f);

    let rep = cur.prune(DEFAULT_RETENTION);
    assert_eq!(
        rep,
        PruneReport {
            deleted: 1,
            kept_unacknowledged: 1,
            kept_hardlink: 0,
            errors: 0
        }
    );
    assert!(!a.path().exists());
    assert!(b.path().exists() && c.path().exists() && cur.path().exists());
    assert!(d.join("other.txt").exists());

    // Once acknowledged, the old incomplete file goes too.
    let rep = cur.startup_scan();
    cur.acknowledge(
        &rep.incomplete
            .iter()
            .map(|i| i.id.clone())
            .collect::<Vec<_>>(),
    )
    .unwrap();
    age(cur.file_name(), 400);
    assert_eq!(cur.prune(DEFAULT_RETENTION).deleted, 1);
    assert!(!b.path().exists() && cur.path().exists());
    // Configurable retention.
    assert_eq!(cur.prune(Duration::from_secs(30 * 86_400)).deleted, 1);
    assert!(!c.path().exists());
}

#[test]
fn journal_csv_export() {
    let tmp = tempfile::tempdir().unwrap();
    let mut j = Journal::open(tmp.path()).unwrap();
    let mut op = j.begin_operation(ActionKind::Recycle, false).unwrap();
    let mut special = item(r#"C:\Users\a\見積,v2 "final".xlsx"#, 9);
    special.canonical = Some(r#"\\?\Volume{x}\users\a\見積,v2 "final".xlsx"#.into());
    let b = j
        .write_intents(&mut op, vec![special, item(r"C:\=x", 1)])
        .unwrap();
    j.write_results(
        &mut op,
        b,
        vec![
            ok("$RAB.xlsx"),
            Outcome::Failed {
                code: 5,
                message: Some("access denied".into()),
            },
        ],
    )
    .unwrap();
    let id = op.id().clone();
    j.end_operation(op, EndStatus::Completed).unwrap();
    let mut other = j.begin_operation(ActionKind::Unpin, true).unwrap();
    let _p = j.write_intents(&mut other, vec![item("q", 1)]).unwrap();

    let idx = j.load();
    let mut buf = Vec::new();
    idx.write_csv(Some(&id), &mut buf).unwrap();
    let text = String::from_utf8(buf).unwrap();
    assert!(text.starts_with('\u{feff}'));
    let rows: Vec<&str> = text.trim_start_matches('\u{feff}').split("\r\n").collect();
    assert_eq!(rows.len(), 4, "header + 2 rows + trailing empty");
    assert!(rows[0].starts_with("operation_id,operation_kind,dry_run,"));
    assert!(rows[1].contains(r#","C:\Users\a\見積,v2 ""final"".xlsx","#));
    assert!(rows[1].contains(",succeeded,,$RAB.xlsx"));
    assert!(rows[1].contains(",recycle,false,"));
    assert!(rows[1].contains(",completed,0,0,recycle,"));
    assert!(rows[2].contains(r",C:\=x,"));
    assert!(rows[2].contains(",failed,0x00000005 access denied,"));

    let mut all = Vec::new();
    idx.write_csv(None, &mut all).unwrap();
    let all = String::from_utf8(all).unwrap();
    assert_eq!(all.split("\r\n").count(), 5);
    assert!(all.contains(",pending,,"));
    assert!(all.contains(",unfinished,"));
}

#[test]
fn journal_restore_candidates() {
    let tmp = tempfile::tempdir().unwrap();
    let mut j = Journal::open(tmp.path()).unwrap();
    let mut op = j.begin_operation(ActionKind::Recycle, false).unwrap();
    let mut perm = item("p", 3);
    perm.action = ActionKind::PermanentDelete;
    let b = j
        .write_intents(&mut op, vec![item("a", 1), item("b", 2), perm])
        .unwrap();
    j.write_results(
        &mut op,
        b,
        vec![ok("$R-a"), ok("$R-b"), Outcome::succeeded(None)],
    )
    .unwrap();
    let id = op.id().clone();
    j.end_operation(op, EndStatus::Completed).unwrap();

    let c = j.load().restore_candidates(&id);
    assert_eq!(c.len(), 2);
    assert_eq!(c[0].recycle_id, "$R-a");
    assert_eq!(c[0].path, "a");

    // Restore "a".
    let mut r = j.begin_operation(ActionKind::Restore, false).unwrap();
    let mut it = item("a", 1);
    it.action = ActionKind::Restore;
    it.related = Some("$R-a".into());
    let b = j.write_intents(&mut r, vec![it]).unwrap();
    j.write_results(&mut r, b, vec![Outcome::succeeded(None)])
        .unwrap();
    j.end_operation(r, EndStatus::Completed).unwrap();

    let idx = j.load();
    let c = idx.restore_candidates(&id);
    assert_eq!(c.len(), 1);
    assert_eq!(c[0].recycle_id, "$R-b");
    assert_eq!(idx.summary(&id).unwrap().restorable, 1);
    // Newest first.
    assert_eq!(idx.list_operations(0, 1).items[0].kind, ActionKind::Restore);
}

fn hardlink_item(path: &str) -> IntentItem {
    IntentItem {
        action: ActionKind::HardlinkReplace,
        hardlink: Some(crate::hardlink::HardlinkRecord {
            keep_path: r"C:\d\a.bin".into(),
            keep_canonical: None,
            keep_fs_id: FsId(1),
            replace_fs_id: FsId(2),
            volume_serial: 7,
            temp_path: format!("{path}.ods-hl-0000000000000001"),
            temp_canonical: None,
            size: 4,
            replace_modified: 5,
            keep_modified: 6,
            content_hash: None,
        }),
        ..item(path, 4)
    }
}

#[test]
fn retention_keeps_unresolved_hardlink_items() {
    use crate::hardlink::{RecoveryState, failure};
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let now = SystemTime::now();
    let age = |name: &str, days: u64| {
        let f = OpenOptions::new().append(true).open(d.join(name)).unwrap();
        f.set_modified(now - Duration::from_secs(days * 86_400))
            .unwrap();
    };
    // Old, complete and acknowledged, but its rollback failed: the journal is the only
    // record of the temporary file.
    let mut a = journal(d, 1_000, 1);
    let mut op = a
        .begin_operation(ActionKind::HardlinkReplace, false)
        .unwrap();
    let id = op.id().clone();
    let b = a
        .write_intents(&mut op, vec![hardlink_item(r"C:\d\b.bin")])
        .unwrap();
    a.write_results(
        &mut op,
        b,
        vec![Outcome::Failed {
            code: 5,
            message: Some(failure::ROLLBACK.into()),
        }],
    )
    .unwrap();
    a.end_operation(op, EndStatus::Completed).unwrap();
    a.acknowledge(std::slice::from_ref(&id)).unwrap();
    let mut cur = journal(d, 4_000, 4);
    age(a.file_name(), 120);

    let rep = cur.prune(DEFAULT_RETENTION);
    assert_eq!((rep.deleted, rep.kept_hardlink), (0, 1));
    assert!(a.path().exists());
    // The history shows where the original data is.
    let idx = cur.load();
    let it = &idx.operation_items(&id, 0, 10).unwrap().items[0];
    assert_eq!(
        it.hardlink_temp.as_deref(),
        Some(r"C:\d\b.bin.ods-hl-0000000000000001")
    );

    // A transient unresolved recovery keeps it too (and it stays a recovery candidate).
    cur.record_hardlink_recovery(
        &id,
        0,
        &RecoveryState::Unresolved {
            reason: "renameFailed".into(),
        },
    )
    .unwrap();
    assert_eq!(cur.load().hardlink_recovery_candidates().len(), 1);
    assert_eq!(cur.prune(DEFAULT_RETENTION).kept_hardlink, 1);
    // A final unresolved state: kept, no longer a candidate.
    cur.record_hardlink_recovery(
        &id,
        0,
        &RecoveryState::Unresolved {
            reason: "replaceChanged".into(),
        },
    )
    .unwrap();
    assert!(cur.load().hardlink_recovery_candidates().is_empty());
    assert_eq!(cur.prune(DEFAULT_RETENTION).kept_hardlink, 1);
    // Resolved: the file may go.
    cur.record_hardlink_recovery(&id, 0, &RecoveryState::RolledBack)
        .unwrap();
    let idx = cur.load();
    assert_eq!(
        idx.operation_items(&id, 0, 10).unwrap().items[0].hardlink_temp,
        None
    );
    assert_eq!(cur.prune(DEFAULT_RETENTION).deleted, 1);
    assert!(!a.path().exists());
}

#[test]
fn hardlink_journal_lines_tolerate_other_versions() {
    use crate::hardlink::{HardlinkRecord, RecoveryState};
    // A state written by a newer version.
    let s: RecoveryState = serde_json::from_str(r#"{"kind":"rebuiltSomehow","detail":1}"#).unwrap();
    assert_eq!(s, RecoveryState::Unknown);
    assert!(s.is_resolved() && !s.is_retryable());
    let s: RecoveryState =
        serde_json::from_str(r#"{"kind":"unresolved","reason":"volumeUnavailable"}"#).unwrap();
    assert!(s.is_retryable());
    // A record without the optional fields and with fields of a newer version.
    let r: HardlinkRecord = serde_json::from_str(
        r#"{"keepPath":"C:\\a","keepFsId":"1","replaceFsId":"2","volumeSerial":7,
            "tempPath":"C:\\b.ods-hl-1","size":4,"replaceModified":5,"keepModified":6,
            "someFutureField":{"x":1}}"#,
    )
    .unwrap();
    assert_eq!(r.keep_canonical, None);
    assert_eq!(r.temp_path, r"C:\b.ods-hl-1");
}
