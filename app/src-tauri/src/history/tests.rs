use std::path::PathBuf;
use std::sync::Arc;

use ods_core::cloud::{SyncRoot, SyncRootSource};
use ods_core::journal::{IncompleteOperation, Journal, JournalIndex};
use ods_core::pipeline::mock::TestScan;
use ods_core::recycle::mock::{MockAction, MockCall, MockRecycleBin};
use ods_core::recycle::{BatchItem, BatchReport, PermanentDeleteConsent, VolumeBin};
use ods_core::scan::CancelToken;

use super::*;

/// The test system locations ([`TestScan::locations`]), no sync folders.
fn guards() -> RestoreGuards {
    RestoreGuards {
        denylist: Denylist::new(&TestScan::locations()),
        sync_roots: SyncRoots::default(),
    }
}

fn intent(action: ActionKind, path: &str) -> IntentItem {
    IntentItem {
        action,
        path: path.into(),
        canonical: None,
        size: 10,
        fs_id: None,
        volume_serial: None,
        related: None,
        unpin: None,
        hardlink: None,
    }
}

/// Journals a completed recycle operation of `paths` executed by `bin`.
fn recycle_op(js: &JournalService, bin: &dyn RecycleBin, paths: &[&str]) -> OperationId {
    recycle_op_with(js, bin, paths, |_| None)
}

/// [`recycle_op`] with the journal's canonical path of each item.
fn recycle_op_with(
    js: &JournalService,
    bin: &dyn RecycleBin,
    paths: &[&str],
    canonical: impl Fn(&str) -> Option<String>,
) -> OperationId {
    js.with(|j| {
        let mut op = j.begin_operation(ActionKind::Recycle, false)?;
        let items = paths
            .iter()
            .map(|p| IntentItem {
                canonical: canonical(p),
                ..intent(ActionKind::Recycle, p)
            })
            .collect();
        let batch = j.write_intents(&mut op, items)?;
        let targets: Vec<BatchItem> = batch
            .items()
            .iter()
            .map(|i| BatchItem::unchecked(PathBuf::from(&i.path)))
            .collect();
        let r = bin.recycle(&targets, &CancelToken::new());
        j.write_results(&mut op, batch, r.outcomes)?;
        let id = op.id().clone();
        j.end_operation(op, EndStatus::Completed)?;
        Ok(id)
    })
    .unwrap()
}

fn statuses(r: &RestoreReport) -> Vec<(u32, RestoreStatus)> {
    r.items
        .iter()
        .map(|i| (i.index, i.status.clone()))
        .collect()
}

fn summary(js: &JournalService, op: &OperationId) -> OperationSummary {
    load_index(js).unwrap().summary(op).unwrap()
}

fn restore_calls(bin: &MockRecycleBin) -> usize {
    bin.calls()
        .iter()
        .filter(|c| matches!(c, MockCall::Restore(_)))
        .count()
}

/// Delegates to a mock and checks, at every restore, that the journal already holds the
/// restore intent for that id without a result.
struct CheckingBin {
    inner: MockRecycleBin,
    dir: PathBuf,
}

impl RecycleBin for CheckingBin {
    fn volume_bin(&self, volume: &str) -> VolumeBin {
        self.inner.volume_bin(volume)
    }
    fn recycle(&self, items: &[BatchItem], cancel: &CancelToken) -> BatchReport {
        self.inner.recycle(items, cancel)
    }
    fn delete_permanently(
        &self,
        items: &[BatchItem],
        consent: PermanentDeleteConsent,
        cancel: &CancelToken,
    ) -> BatchReport {
        self.inner.delete_permanently(items, consent, cancel)
    }
    fn restore(
        &self,
        recycle_id: &str,
        original: &Path,
        check: &RestoreCheck<'_>,
    ) -> Result<PathBuf, RestoreError> {
        let index = JournalIndex::load(&self.dir);
        let pending = index
            .operations
            .iter()
            .filter(|o| o.kind == ActionKind::Restore)
            .flat_map(|o| o.items.iter())
            .any(|i| i.intent.related.as_deref() == Some(recycle_id) && i.outcome.is_none());
        assert!(pending, "restore ran before its intent was durable");
        self.inner.restore(recycle_id, original, check)
    }
}

#[test]
fn restore_writes_intents_first_and_records_results() {
    let dir = tempfile::tempdir().unwrap();
    let js = JournalService::open(dir.path());
    let bin = CheckingBin {
        inner: MockRecycleBin::new(),
        dir: dir.path().to_path_buf(),
    };
    let op = recycle_op(&js, &bin, &["C:/a.txt", "C:/b.txt"]);
    assert_eq!(summary(&js, &op).restorable, 2);

    let r = restore(&js, Some(&bin), &op, None, false, &guards()).unwrap();
    assert!(!r.dry_run && !r.journal_error);
    assert_eq!(
        statuses(&r),
        vec![(0, RestoreStatus::Restored), (1, RestoreStatus::Restored)]
    );
    assert_eq!(bin.inner.bin_ids(), Vec::<String>::new());

    let index = load_index(&js).unwrap();
    let rop = index
        .operation(r.restore_operation.as_ref().unwrap())
        .unwrap();
    assert_eq!(rop.kind, ActionKind::Restore);
    assert!(!rop.dry_run);
    assert_eq!(rop.end.map(|e| e.1), Some(EndStatus::Completed));
    assert_eq!(rop.items.len(), 2);
    assert!(
        rop.items
            .iter()
            .all(|i| i.intent.action == ActionKind::Restore
                && i.intent.related.is_some()
                && matches!(i.outcome, Some(Outcome::Succeeded { .. })))
    );
    // Restored items are no longer offered.
    assert_eq!(index.summary(&op).unwrap().restorable, 0);
    let again = restore(&js, Some(&bin), &op, None, false, &guards()).unwrap();
    assert!(again.items.is_empty() && again.restore_operation.is_none());
}

#[test]
fn dry_run_journals_simulated_and_moves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let js = JournalService::open(dir.path());
    let bin = MockRecycleBin::new();
    let op = recycle_op(&js, &bin, &["C:/a.txt"]);

    let r = restore(&js, Some(&bin), &op, None, true, &guards()).unwrap();
    assert!(r.dry_run);
    assert_eq!(statuses(&r), vec![(0, RestoreStatus::Simulated)]);
    assert_eq!(restore_calls(&bin), 0);
    assert_eq!(bin.bin_ids().len(), 1);

    let index = load_index(&js).unwrap();
    let rop = index
        .operation(r.restore_operation.as_ref().unwrap())
        .unwrap();
    assert!(rop.dry_run);
    assert_eq!(rop.items[0].outcome, Some(Outcome::Simulated));
    // Still restorable for real.
    assert_eq!(index.summary(&op).unwrap().restorable, 1);

    // Without an executor a dry run still works; a real run does not.
    assert!(restore(&js, None, &op, None, true, &guards()).is_ok());
    assert_eq!(
        restore(&js, None, &op, None, false, &guards())
            .unwrap_err()
            .code,
        "history.recycleUnavailable"
    );
}

#[test]
fn conflict_and_emptied_bin_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let js = JournalService::open(dir.path());
    let bin = MockRecycleBin::new();
    let op = recycle_op(&js, &bin, &["C:/a.txt", "C:/b.txt"]);
    bin.occupy("C:/a.txt");

    let r = restore(&js, Some(&bin), &op, Some(&[0]), false, &guards()).unwrap();
    assert_eq!(statuses(&r), vec![(0, RestoreStatus::Conflict)]);
    // A conflict can be retried once the path is free.
    assert_eq!(summary(&js, &op).restorable, 2);

    bin.empty_bin();
    let r = restore(&js, Some(&bin), &op, None, false, &guards()).unwrap();
    assert_eq!(
        statuses(&r),
        vec![
            (0, RestoreStatus::NotInRecycleBin),
            (1, RestoreStatus::NotInRecycleBin)
        ]
    );
    let index = load_index(&js).unwrap();
    let rop = index
        .operation(r.restore_operation.as_ref().unwrap())
        .unwrap();
    assert_eq!(
        rop.items[0].outcome,
        Some(Outcome::Skipped {
            reason: SKIP_NOT_IN_RECYCLE_BIN.into()
        })
    );
    // Gone from the bin: no longer offered.
    assert_eq!(index.summary(&op).unwrap().restorable, 0);
}

#[test]
fn mismatch_and_os_errors_map() {
    struct Failing;
    impl RecycleBin for Failing {
        fn volume_bin(&self, v: &str) -> VolumeBin {
            VolumeBin::unknown(v)
        }
        fn recycle(&self, items: &[BatchItem], _: &CancelToken) -> BatchReport {
            BatchReport {
                outcomes: (0..items.len())
                    .map(|n| Outcome::succeeded(Some(format!("id{n}"))))
                    .collect(),
                stop: None,
            }
        }
        fn delete_permanently(
            &self,
            items: &[BatchItem],
            _: PermanentDeleteConsent,
            _: &CancelToken,
        ) -> BatchReport {
            BatchReport::not_run(items.len(), ods_core::recycle::StopReason::Cancelled)
        }
        fn restore(
            &self,
            id: &str,
            _: &Path,
            _: &RestoreCheck<'_>,
        ) -> Result<PathBuf, RestoreError> {
            Err(match id {
                "id0" => RestoreError::Mismatch,
                "id1" => RestoreError::VolumeUnavailable,
                "id2" => RestoreError::InvalidId,
                "id3" => RestoreError::PathChanged,
                "id4" => RestoreError::Protected,
                _ => RestoreError::Os { code: 5 },
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let js = JournalService::open(dir.path());
    let op = recycle_op(&js, &Failing, &["a", "b", "c", "e", "f", "d"]);
    let r = restore(&js, Some(&Failing), &op, None, false, &guards()).unwrap();
    assert_eq!(
        statuses(&r),
        vec![
            (0, RestoreStatus::Mismatch),
            (1, RestoreStatus::VolumeUnavailable),
            (2, RestoreStatus::InvalidId),
            (3, RestoreStatus::PathChanged),
            (4, RestoreStatus::Protected),
            (5, RestoreStatus::Failed { code: 5 }),
        ]
    );
    let s = summary(&js, r.restore_operation.as_ref().unwrap());
    assert_eq!((s.skipped.count, s.failed.count), (5, 1));
}

/// L2: the journal's canonical path reaches the bin's check: a location that now resolves
/// elsewhere, or into a sync folder, is not restored.
#[test]
fn restore_checks_where_items_would_land() {
    let dir = tempfile::tempdir().unwrap();
    let js = JournalService::open(dir.path());
    let bin = MockRecycleBin::new();
    let canon = |p: &str| Some(TestScan::path(&p.replace("C:/d", "Users/Me")).journal_form());
    let op = recycle_op_with(
        &js,
        &bin,
        &["C:/d/a.txt", "C:/d/s/b.txt", "C:/d/c.txt"],
        canon,
    );
    // a: its parent now resolves elsewhere; b: inside a sync folder; c: unchanged.
    bin.resolve_as("C:/d/a.txt", TestScan::path("Users/Me/elsewhere/a.txt"));
    bin.resolve_as("C:/d/s/b.txt", TestScan::path("Users/Me/s/b.txt"));
    bin.resolve_as("C:/d/c.txt", TestScan::path("Users/Me/c.txt"));
    let g = RestoreGuards {
        sync_roots: SyncRoots::new([SyncRoot {
            path: TestScan::path("Users/Me/s"),
            display_path: String::new(),
            provider: "Test".into(),
            display_name: "Test".into(),
            registered: true,
            source: SyncRootSource::CloudFiles,
        }]),
        ..guards()
    };
    let r = restore(&js, Some(&bin), &op, None, false, &g).unwrap();
    assert_eq!(
        statuses(&r),
        vec![
            (0, RestoreStatus::PathChanged),
            (1, RestoreStatus::Protected),
            (2, RestoreStatus::Restored),
        ]
    );
    // Not moved: still in the bin, still restorable.
    assert_eq!(summary(&js, &op).restorable, 2);
}

#[test]
fn selection_reports_unsupported_and_unrestorable_items() {
    let dir = tempfile::tempdir().unwrap();
    let js = JournalService::open(dir.path());
    let bin = MockRecycleBin::new();
    bin.script("C:/locked.txt", MockAction::Fail(32));
    let op = recycle_op(&js, &bin, &["C:/a.txt", "C:/locked.txt"]);
    // A hardlink replacement whose temp file went to the bin: undone only through
    // `history_hardlink_undo` (and only with its journaled record), never by a plain restore.
    let hl = js
        .with(|j| {
            let mut op = j.begin_operation(ActionKind::HardlinkReplace, false)?;
            let b = j.write_intents(&mut op, vec![intent(ActionKind::HardlinkReplace, "C:/d")])?;
            j.write_results(&mut op, b, vec![Outcome::succeeded(Some("hl-id".into()))])?;
            let id = op.id().clone();
            j.end_operation(op, EndStatus::Completed)?;
            Ok(id)
        })
        .unwrap();

    let r = restore(&js, Some(&bin), &op, Some(&[1, 0, 1, 99]), false, &guards()).unwrap();
    assert_eq!(
        statuses(&r),
        vec![
            (0, RestoreStatus::Restored),
            (1, RestoreStatus::NotRestorable)
        ]
    );
    let r = restore(&js, Some(&bin), &hl, None, false, &guards()).unwrap();
    assert!(statuses(&r).is_empty());
    assert!(r.restore_operation.is_none(), "nothing journaled");
    assert_eq!(restore_calls(&bin), 1);

    let rows = items(&js, &hl, 0, 10, None).unwrap();
    let row = &rows.items[0];
    assert!(!row.restorable && !row.undo_unsupported && !row.hardlink_undoable);
    assert_eq!(
        restore(
            &js,
            Some(&bin),
            &OperationId("nope".into()),
            None,
            false,
            &guards()
        )
        .unwrap_err()
        .code,
        "history.unknownOperation"
    );
}

#[test]
fn item_rows_flag_restorable_items() {
    let dir = tempfile::tempdir().unwrap();
    let js = JournalService::open(dir.path());
    let bin = MockRecycleBin::new();
    bin.script("C:/b", MockAction::Fail(5));
    let op = recycle_op(&js, &bin, &["C:/a", "C:/b", "C:/c"]);
    let page = items(&js, &op, 0, 2, None).unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(page.items.len(), 2);
    assert!(page.items[0].restorable && !page.items[0].undo_unsupported);
    assert!(!page.items[1].restorable);
    assert!(matches!(
        page.items[1].outcome,
        Some(Outcome::Failed { .. })
    ));
    let page = list(&js, 0, 10, None).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].restorable, 2);
}

#[test]
fn startup_prunes_old_files_and_reports_until_acknowledged() {
    let dir = tempfile::tempdir().unwrap();
    // An earlier launch: one complete old operation, one interrupted operation.
    let interrupted = {
        let mut j = Journal::open(dir.path()).unwrap();
        let mut op = j.begin_operation(ActionKind::Recycle, false).unwrap();
        let _lost = j
            .write_intents(&mut op, vec![intent(ActionKind::Recycle, "C:/x")])
            .unwrap();
        op.id().clone()
    };
    let old = dir.path().join("journal-20000101T000000000Z-p1.jsonl");
    std::fs::write(
        &old,
        "{\"schemaVersion\":1,\"type\":\"opStart\",\"op\":\"old-1\",\"ts\":946684800000,\"kind\":\"recycle\",\"dryRun\":false}\n\
         {\"schemaVersion\":1,\"type\":\"opEnd\",\"op\":\"old-1\",\"ts\":946684800001,\"status\":\"completed\"}\n",
    )
    .unwrap();
    let long_ago = SystemTime::now() - Duration::from_secs(400 * 24 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(&old)
        .unwrap()
        .set_modified(long_ago)
        .unwrap();

    let js = JournalService::open(dir.path());
    let history = HistoryService::default();
    let report = history.startup_report(&js, 90);
    assert!(!old.exists(), "expired file pruned");
    assert_eq!(report.incomplete.len(), 1);
    let IncompleteOperation {
        id,
        pending_items,
        pending_bytes,
        ..
    } = &report.incomplete[0];
    assert_eq!(id, &interrupted);
    assert_eq!((*pending_items, *pending_bytes), (1, 10));
    // Computed once; unknown ids are ignored.
    history
        .acknowledge(&js, &[OperationId("unknown".into())])
        .unwrap();
    assert_eq!(history.startup_report(&js, 90).incomplete.len(), 1);

    history
        .acknowledge(&js, std::slice::from_ref(&interrupted))
        .unwrap();
    assert!(history.startup_report(&js, 90).incomplete.is_empty());
    // The next launch does not report it again.
    let next = HistoryService::default().startup_report(&JournalService::open(dir.path()), 90);
    assert!(next.incomplete.is_empty());
    // The interrupted item stays visible in the history as pending.
    let s = summary(&js, &interrupted);
    assert_eq!(s.pending.count, 1);
    assert!(
        load_index(&js)
            .unwrap()
            .operation(&interrupted)
            .unwrap()
            .acknowledged
    );
}

#[test]
fn unavailable_journal_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-a-dir");
    std::fs::write(&file, "x").unwrap();
    let js = JournalService::open(&file);
    assert_eq!(
        list(&js, 0, 10, None).unwrap_err().code,
        "history.journalUnavailable"
    );
    assert!(
        HistoryService::default()
            .startup_report(&js, 90)
            .incomplete
            .is_empty()
    );
}

#[test]
fn csv_export_creates_new_files_only() {
    let dir = tempfile::tempdir().unwrap();
    let js = JournalService::open(&dir.path().join("journal"));
    let bin = MockRecycleBin::new();
    let op = recycle_op(&js, &bin, &["C:/日本語,x.txt"]);
    let out = dir.path().join("Downloads");
    let a = export_csv(&js, Some(&op), &out).unwrap();
    let b = export_csv(&js, None, &out).unwrap();
    assert_ne!(a, b);
    assert!(
        a.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("OpenDiskSaver-history-")
    );
    let text = std::fs::read_to_string(&a).unwrap();
    assert!(text.starts_with('\u{feff}'));
    assert!(text.contains("\"C:/日本語,x.txt\""));
    assert_eq!(text.lines().count(), 2);
    assert_eq!(
        export_csv(&js, Some(&OperationId("nope".into())), &out)
            .unwrap_err()
            .code,
        "history.unknownOperation"
    );
}

#[test]
fn recycle_service_holds_the_given_bin() {
    let bin = Arc::new(MockRecycleBin::new());
    let svc = RecycleService::with_bin(bin.clone());
    assert!(svc.get().is_ok());
    assert!(bin.calls().is_empty());
}

/// Real round trip: recycle a temp file, journal it, undo through [`restore`]. Only items this
/// test created are touched; leftovers are purged from the bin by the guard (the bin is never
/// emptied). Skipped when the temp dir has no usable Recycle Bin.
#[cfg(windows)]
#[test]
fn real_recycle_bin_round_trip() {
    use ods_core::recycle::{RecycleCandidate, assess};
    use ods_core::volume::DriveType;
    use ods_win::recycle::{WinRecycleBin, list_bin, purge_from_bin};

    fn key(p: &Path) -> String {
        let s = p.to_string_lossy().replace('/', "\\");
        s.strip_prefix(r"\\?\")
            .unwrap_or(&s)
            .to_lowercase()
            .trim_end_matches('\\')
            .to_owned()
    }
    struct Guard {
        dir: PathBuf,
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            let root: PathBuf = self.dir.components().take(2).collect();
            let prefix = key(&self.dir) + "\\";
            if let Ok(entries) = list_bin(&root) {
                for e in entries {
                    if key(&e.info.original).starts_with(&prefix) {
                        let _ = purge_from_bin(&e.recycle_id.to_string_lossy());
                    }
                }
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    let base = std::env::temp_dir().join(format!(
        "ods-history-test-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();
    let c = std::fs::canonicalize(&base).unwrap();
    let s = c.to_string_lossy().into_owned();
    let dir = PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s));
    let _guard = Guard { dir: dir.clone() };

    let bin = WinRecycleBin::new().unwrap();
    let Ok(canon) = ods_win::canon::canonicalize(&dir) else {
        eprintln!("SKIP: cannot canonicalize the temp dir");
        return;
    };
    let vb = bin.volume_bin(canon.volume());
    if vb.drive != DriveType::Fixed || vb.nuke_on_delete {
        eprintln!("SKIP: temp dir has no Recycle Bin");
        return;
    }
    if !assess(&bin, &[RecycleCandidate::new(canon.volume(), 1024 * 1024)]).all_recyclable() {
        eprintln!("SKIP: Recycle Bin too full or unknown");
        return;
    }

    let file = dir.join("undo me.txt");
    std::fs::write(&file, "payload").unwrap();
    let js = JournalService::open(&dir.join("journal"));
    let path = file.to_string_lossy().into_owned();
    let op = recycle_op(&js, &bin, &[&path]);
    assert!(!file.exists(), "file went to the Recycle Bin");
    assert_eq!(summary(&js, &op).restorable, 1);

    let r = restore(
        &js,
        Some(&bin),
        &op,
        None,
        false,
        &RestoreGuards::platform(),
    )
    .unwrap();
    assert_eq!(statuses(&r), vec![(0, RestoreStatus::Restored)]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "payload");
    assert_eq!(summary(&js, &op).restorable, 0);
}

// ---------------------------------------------------------------------------------------------
// Undo of "make online-only" (pin again)
// ---------------------------------------------------------------------------------------------

mod repin_tests {
    use ods_core::online_only::mock::{MockOnlineOnly, checks};
    use ods_core::online_only::{
        DirEntry, PinRecord, PlaceholderCheck, PlaceholderStatus, UnpinExpect, UnpinPolicy,
        UnpinnedItem,
    };

    use super::*;

    /// Journals a completed unpin operation of `files` (`(path, pinned before)`) executed by
    /// `ops`.
    fn unpin_op(js: &JournalService, ops: &MockOnlineOnly, files: &[(&str, bool)]) -> OperationId {
        for (k, (p, pinned)) in files.iter().enumerate() {
            let id = 100 + k as u128;
            ops.add(
                *p,
                if *pinned {
                    checks::pinned(10, id)
                } else {
                    checks::local_in_sync(10, id)
                },
            );
        }
        js.with(|j| {
            let mut op = j.begin_operation(ActionKind::Unpin, false)?;
            let items = files
                .iter()
                .map(|(p, _)| intent(ActionKind::Unpin, p))
                .collect();
            let batch = j.write_intents(&mut op, items)?;
            let outcomes = batch
                .items()
                .iter()
                .zip(files)
                .map(|(i, (_, pinned))| {
                    let u = ops
                        .unpin_file(
                            Path::new(&i.path),
                            UnpinPolicy {
                                allow_pinned: *pinned,
                            },
                            &UnpinExpect::NONE,
                        )
                        .unwrap();
                    Outcome::unpinned(u.record)
                })
                .collect();
            j.write_results(&mut op, batch, outcomes)?;
            let id = op.id().clone();
            j.end_operation(op, EndStatus::Completed)?;
            Ok(id)
        })
        .unwrap()
    }

    fn pin_of(ops: &MockOnlineOnly, p: &str) -> PinState {
        match ops.check(Path::new(p)).unwrap().placeholder {
            PlaceholderStatus::Placeholder(i) => i.pin,
            other => panic!("not a placeholder: {other:?}"),
        }
    }

    fn st(r: &RepinReport) -> Vec<(u32, RepinStatus)> {
        r.items
            .iter()
            .map(|i| (i.index, i.status.clone()))
            .collect()
    }

    /// Delegates to a mock and checks, at every repin, that the journal already holds a
    /// `repin` intent for that path without a result.
    struct Checking<'a> {
        inner: &'a MockOnlineOnly,
        dir: PathBuf,
    }

    impl OnlineOnlyOps for Checking<'_> {
        fn check(&self, path: &Path) -> Result<PlaceholderCheck, OnlineOnlyError> {
            self.inner.check(path)
        }
        fn unpin_file(
            &self,
            _: &Path,
            _: UnpinPolicy,
            _: &UnpinExpect,
        ) -> Result<UnpinnedItem, OnlineOnlyError> {
            panic!("undo never unpins")
        }
        fn repin(&self, path: &Path, record: &PinRecord) -> Result<(), OnlineOnlyError> {
            let index = JournalIndex::load(&self.dir);
            let pending = index
                .operations
                .iter()
                .filter(|o| o.kind == ActionKind::Repin)
                .flat_map(|o| o.items.iter())
                .any(|i| {
                    Path::new(&i.intent.path) == path
                        && i.outcome.is_none()
                        && i.intent.related.is_some()
                        && i.intent.fs_id == record.fs_id
                });
            assert!(pending, "repin without a durable intent: {path:?}");
            self.inner.repin(path, record)
        }
        fn list_dir(&self, _: &Path) -> Result<Vec<DirEntry>, OnlineOnlyError> {
            panic!("undo never lists folders")
        }
    }

    #[test]
    fn repin_restores_the_previous_state_write_ahead() {
        let dir = tempfile::tempdir().unwrap();
        let js = JournalService::open(dir.path());
        let ops = MockOnlineOnly::new();
        let op = unpin_op(&js, &ops, &[("C:/s/a", false), ("C:/s/b", true)]);
        assert_eq!(pin_of(&ops, "C:/s/a"), PinState::Unpinned);
        let s = summary(&js, &op);
        assert_eq!(s.repinnable, 2);
        assert_eq!(s.repin_downloads.count, 1);

        let rows = items(&js, &op, 0, 10, None).unwrap().items;
        assert!(rows.iter().all(|r| r.repinnable && !r.restorable));
        assert_eq!(rows[0].previous_pin, Some(PinState::Unspecified));
        assert_eq!(rows[1].previous_pin, Some(PinState::Pinned));

        let checking = Checking {
            inner: &ops,
            dir: dir.path().to_path_buf(),
        };
        let r = repin(&js, Some(&checking), &op, None, false, true).unwrap();
        assert_eq!(
            st(&r),
            vec![(0, RepinStatus::Repinned), (1, RepinStatus::Repinned)]
        );
        assert!(!r.items[0].downloads && r.items[1].downloads);
        assert_eq!(pin_of(&ops, "C:/s/a"), PinState::Unspecified);
        assert_eq!(pin_of(&ops, "C:/s/b"), PinState::Pinned);

        let index = load_index(&js).unwrap();
        let rop = index
            .operation(r.repin_operation.as_ref().unwrap())
            .unwrap();
        assert_eq!(rop.kind, ActionKind::Repin);
        assert_eq!(
            rop.items[1].intent.related.as_deref(),
            Some(repin_ref(&op, 1).as_str())
        );
        // Not offered again.
        assert_eq!(index.summary(&op).unwrap().repinnable, 0);
        let again = repin(&js, Some(&ops), &op, Some(&[0]), false, false).unwrap();
        assert_eq!(st(&again), vec![(0, RepinStatus::NotRepinnable)]);
        assert!(again.repin_operation.is_none());
    }

    #[test]
    fn repin_to_pinned_needs_the_download_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let js = JournalService::open(dir.path());
        let ops = MockOnlineOnly::new();
        let op = unpin_op(&js, &ops, &[("C:/s/a", false), ("C:/s/b", true)]);
        // Restoring `pinned` (downloads again) is refused without the confirmation; nothing
        // is journaled or changed.
        for sel in [None, Some(&[1u32][..])] {
            assert_eq!(
                repin(&js, Some(&ops), &op, sel, false, false)
                    .unwrap_err()
                    .code,
                "history.confirmDownloads"
            );
        }
        assert_eq!(pin_of(&ops, "C:/s/b"), PinState::Unpinned);
        assert_eq!(summary(&js, &op).repinnable, 2);
        assert_eq!(load_index(&js).unwrap().operations.len(), 1);
        // An item that downloads nothing needs no confirmation.
        let r = repin(&js, Some(&ops), &op, Some(&[0]), false, false).unwrap();
        assert_eq!(st(&r), vec![(0, RepinStatus::Repinned)]);
        let r = repin(&js, Some(&ops), &op, Some(&[1]), false, true).unwrap();
        assert_eq!(st(&r), vec![(1, RepinStatus::Repinned)]);
        assert_eq!(pin_of(&ops, "C:/s/b"), PinState::Pinned);
    }

    /// M1: an unpin item whose result line was never written (crash, journal failure) is
    /// pinned again from the record of its intent; one that was never unpinned is refused
    /// without any change.
    #[test]
    fn repin_falls_back_to_the_intent_record_when_the_result_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let js = JournalService::open(dir.path());
        let ops = MockOnlineOnly::new();
        ops.add("C:/s/a", checks::local_in_sync(10, 100));
        ops.add("C:/s/b", checks::local_in_sync(10, 101));
        let record = |p: &str| {
            let c = ops.check(Path::new(p)).unwrap();
            PinRecord {
                previous: PinState::Unspecified,
                fs_id: c.observed.fs_id,
                volume_serial: c.observed.volume_serial,
                method: ods_core::online_only::UnpinMethod::PinState,
                unexpected_file: false,
            }
        };
        let (ra, rb) = (record("C:/s/a"), record("C:/s/b"));
        // The app ended after unpinning `a` and before `b` and before the result line.
        let op = js
            .with(|j| {
                let mut op = j.begin_operation(ActionKind::Unpin, false)?;
                let items = [("C:/s/a", ra), ("C:/s/b", rb)]
                    .into_iter()
                    .map(|(p, r)| IntentItem {
                        unpin: Some(r),
                        ..intent(ActionKind::Unpin, p)
                    })
                    .collect();
                let _batch = j.write_intents(&mut op, items)?;
                Ok(op.id().clone())
            })
            .unwrap();
        ops.unpin_file(
            Path::new("C:/s/a"),
            UnpinPolicy::default(),
            &UnpinExpect::NONE,
        )
        .unwrap();
        let s = summary(&js, &op);
        assert_eq!(s.pending.count, 2);
        assert_eq!(s.repinnable, 2);
        let r = repin(&js, Some(&ops), &op, None, false, false).unwrap();
        assert_eq!(
            st(&r),
            vec![
                (0, RepinStatus::Repinned),
                (
                    1,
                    RepinStatus::Refused {
                        reason: "pinChanged".into()
                    }
                ),
            ]
        );
        assert_eq!(pin_of(&ops, "C:/s/a"), PinState::Unspecified);
        assert_eq!(pin_of(&ops, "C:/s/b"), PinState::Unspecified);
        assert_eq!(summary(&js, &op).repinnable, 0);
    }

    #[test]
    fn repin_refuses_changed_files_and_dry_runs_change_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let js = JournalService::open(dir.path());
        let ops = MockOnlineOnly::new();
        let op = unpin_op(
            &js,
            &ops,
            &[("C:/s/a", false), ("C:/s/b", false), ("C:/s/c", false)],
        );

        // Dry run: simulated, nothing changes, still offered.
        let r = repin(&js, None, &op, None, true, false).unwrap();
        assert!(r.dry_run);
        assert!(r.items.iter().all(|i| i.status == RepinStatus::Simulated));
        assert_eq!(pin_of(&ops, "C:/s/a"), PinState::Unpinned);
        assert_eq!(summary(&js, &op).repinnable, 3);
        assert_eq!(
            repin(&js, None, &op, None, false, false).unwrap_err().code,
            "history.unsupported"
        );

        // a: replaced by another file; b: the user pinned it since; c: gone.
        ops.add("C:/s/a", checks::local_in_sync(10, 999));
        ops.set_pin(Path::new("C:/s/b"), PinState::Pinned);
        ops.edit(Path::new("C:/s/c"), |n| {
            n.check = Err(OnlineOnlyError::Observe(
                ods_core::pipeline::ObserveError::NotFound,
            ))
        });
        let r = repin(&js, Some(&ops), &op, None, false, false).unwrap();
        assert_eq!(
            st(&r),
            vec![
                (
                    0,
                    RepinStatus::Refused {
                        reason: "identityChanged".into()
                    }
                ),
                (
                    1,
                    RepinStatus::Refused {
                        reason: "pinChanged".into()
                    }
                ),
                (
                    2,
                    RepinStatus::Refused {
                        reason: "missing".into()
                    }
                ),
            ]
        );
        assert_eq!(pin_of(&ops, "C:/s/a"), PinState::Unspecified);
        assert_eq!(pin_of(&ops, "C:/s/b"), PinState::Pinned);
        // Final refusals are not offered again.
        assert_eq!(summary(&js, &op).repinnable, 0);
    }

    /// A follow-up that ended with pending files (app closed) is caught up when the history
    /// is loaded: the files are re-checked read-only and final states are recorded.
    #[test]
    fn history_catches_up_on_stale_follow_ups() {
        let dir = tempfile::tempdir().unwrap();
        let js = JournalService::open(dir.path());
        let ops = MockOnlineOnly::new();
        let op = unpin_op(&js, &ops, &[("C:/s/a", false), ("C:/s/b", false)]);
        let pending =
            DehydrationStatus::Pending(ods_core::online_only::PendingReason::AwaitingProvider);
        js.with(|j| j.record_follow_up(&op, &[(0, pending), (1, pending)]))
            .unwrap();
        // Later the provider freed `a`.
        assert!(ops.provider_dehydrate(Path::new("C:/s/a")));
        let tally = |js: &JournalService| summary(js, &op).follow_up.unwrap();

        // Without the re-check (or while its follow-up still runs) nothing changes.
        list(&js, 0, 10, None).unwrap();
        let active = [op.clone()];
        let busy = FollowUpRecheck {
            ops: &ops,
            active: &active,
        };
        list(&js, 0, 10, Some(busy)).unwrap();
        items(&js, &op, 0, 10, Some(busy)).unwrap();
        assert_eq!((tally(&js).freed.count, tally(&js).pending.count), (0, 2));

        let recheck = FollowUpRecheck {
            ops: &ops,
            active: &[],
        };
        // Later pages do not re-check.
        list(&js, 1, 10, Some(recheck)).unwrap();
        assert_eq!(tally(&js).freed.count, 0);
        let page = list(&js, 0, 10, Some(recheck)).unwrap();
        let f = page.items[0].follow_up.unwrap();
        assert_eq!((f.freed.count, f.pending.count), (1, 1));
        let rows = items(&js, &op, 0, 10, Some(recheck)).unwrap().items;
        assert_eq!(rows[0].follow_up, Some(DehydrationStatus::Freed));
        assert_eq!(rows[1].follow_up, Some(pending));
        // Nothing was changed on disk, and `b` stays pending until it is freed.
        assert_eq!(pin_of(&ops, "C:/s/b"), PinState::Unpinned);
        assert!(ops.provider_dehydrate(Path::new("C:/s/b")));
        let rows = items(&js, &op, 0, 10, Some(recheck)).unwrap().items;
        assert_eq!(rows[1].follow_up, Some(DehydrationStatus::Freed));
    }
}
