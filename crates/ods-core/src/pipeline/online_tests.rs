//! Tests of "make online-only" through the pipeline ([`super::online`]) and its follow-up
//! ([`super::follow_up`]) with the mocks.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use super::mock::{FaultyJournal, JournalFault, MockFs, TestScan, online_ops_from_scan};
use super::*;
use crate::attrs::{FileAttrs, ReparseTag};
use crate::cloud::{DiscoveryWarning, SyncRoot, SyncRootSource};
use crate::journal::{
    ActionKind, EndStatus, IntentItem, Journal, JournalIndex, Outcome, repin_ref,
};
use crate::model::Times;
use crate::online_only::mock::MockOnlineOnly;
use crate::online_only::{
    DehydrationStatus, DirEntry, FailReason, OnlineOnlyError, OnlineOnlyOps, PendingReason,
    PinRecord, PinState, PlaceholderCheck, PollConfig, Refusal, UnpinExpect, UnpinPolicy,
    UnpinnedItem,
};
use crate::scan::CancelToken;
use crate::scan::mock::{MockNode, dir, file, online_only};
use crate::settings::BulkThresholds;

const OD: &str = r"Users\Me\OneDrive";

fn local(name: &str, size: u64, id: u128) -> MockNode {
    file(name, size).reparse(ReparseTag::cloud(6)).fs_id(id)
}

fn root(rel: &str, provider: &str, registered: bool) -> SyncRoot {
    SyncRoot {
        path: TestScan::path(rel),
        display_path: format!("C:\\{}", rel.replace('/', "\\")),
        provider: provider.into(),
        display_name: provider.into(),
        registered,
        source: if registered {
            SyncRootSource::CloudFiles
        } else {
            SyncRootSource::DropboxInfo
        },
    }
}

fn tree() -> MockNode {
    let both = FileAttrs::PINNED | FileAttrs::UNPINNED;
    dir(
        "",
        [dir(
            "Users",
            [dir(
                "Me",
                [
                    dir(
                        "OneDrive",
                        [
                            local("a.doc", 100, 1),
                            local("b.doc", 200, 2),
                            local("pinned.doc", 50, 3).attrs(FileAttrs::PINNED),
                            local("excluded", 9, 4).attrs(both),
                            file("ph", 20).reparse(ReparseTag::cloud(2)).fs_id(5),
                            online_only("cloud", 1000).fs_id(6),
                            file("plain", 4).fs_id(7),
                            dir("sub", [local("c.doc", 300, 8)]).reparse(ReparseTag::cloud(6)),
                            dir("$RECYCLE.BIN", [local("r", 1, 9)]),
                        ],
                    ),
                    dir("Legacy", [local("d", 40, 10)]),
                    dir("Box", [local("b", 30, 11)]),
                    dir("docs", [file("x.tmp", 10).fs_id(12)]),
                ],
            )],
        )],
    )
}

fn sync() -> Vec<SyncRoot> {
    vec![
        root("Users/Me/OneDrive", "OneDrive", true),
        root("Users/Me/Legacy", "Dropbox", false),
        root("Users/Me/Box", "Box", true),
    ]
}

fn scan() -> TestScan {
    TestScan::with(tree(), true, sync(), super::mock::TEST_RULES)
}

fn unlimited() -> BulkThresholds {
    BulkThresholds {
        count: u64::MAX,
        bytes: u64::MAX,
    }
}

fn pick(t: &TestScan, paths: &[&str]) -> Selection {
    Selection {
        nodes: paths.iter().map(|p| t.find(p).0).collect(),
        rules: Vec::new(),
    }
}

fn od(name: &str) -> PathBuf {
    PathBuf::from(format!(r"{OD}\{name}"))
}

fn options(allow_pinned: bool) -> OnlineOnlyOptions {
    OnlineOnlyOptions {
        allow_pinned,
        min_age_days: None,
    }
}

struct Run {
    exec: Result<OnlineOnlyExecution, ExecuteError>,
    dir: tempfile::TempDir,
}

fn run(
    t: &TestScan,
    p: &OnlineOnlyPreview,
    ops: &dyn OnlineOnlyOps,
    dry_run: bool,
    cancel: &CancelToken,
) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let journal = Mutex::new(Journal::open(dir.path()).unwrap());
    let fs = MockFs::new();
    fs.set_free(&[1000, 1600]);
    let exec = execute_online_only(
        &t.ctx(),
        p,
        &ExecuteOptions {
            dry_run,
            ..Default::default()
        },
        OnlinePlatform { ops, space: &fs },
        &journal,
        cancel,
        &mut |_| {},
    );
    Run { exec, dir }
}

fn outcome_of<'a>(r: &'a ExecutionReport, path: &Path) -> &'a Outcome {
    &r.items
        .iter()
        .find(|i| Path::new(&i.path) == path)
        .unwrap_or_else(|| panic!("no result for {}", path.display()))
        .outcome
}

fn skipped(reason: &str) -> Outcome {
    Outcome::Skipped {
        reason: reason.into(),
    }
}

#[test]
fn a_sync_root_folder_expands_to_its_candidates_only() {
    let t = scan();
    let ctx = t.ctx();
    let sel = pick(
        &t,
        &[
            "Users/Me/OneDrive",
            "Users/Me/OneDrive/a.doc",
            "Users/Me/Legacy/d",
            "Users/Me/Box/b",
            "Users/Me/docs/x.tmp",
            "Users/Me/Legacy",
            "Users/Me/docs",
        ],
    );
    let p = preview_online_only(&ctx, &sel, options(false), &unlimited(), false);
    let paths: Vec<&str> = p.items.iter().map(|i| i.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            r"Users\Me\OneDrive\a.doc",
            r"Users\Me\OneDrive\b.doc",
            r"Users\Me\OneDrive\sub\c.doc"
        ]
    );
    let s = &p.summary;
    assert_eq!((s.files, s.allocated, s.expected_freed), (3, 600, 600));
    assert_eq!(s.merged, 1, "a.doc is inside the picked folder");
    assert_eq!(s.pinned_available.files, 1);
    assert_eq!(s.pinned_available.allocated, 50);
    assert_eq!(s.pinned_included.files, 0);
    assert_eq!(s.roots.len(), 1);
    assert_eq!(s.roots[0].tally.allocated, 600);
    let reason = |q: &str| t_reason(&p, t.find(q).0);
    assert_eq!(
        reason("Users/Me/Legacy/d"),
        ExcludeReason::UnregisteredSyncFolder
    );
    assert_eq!(
        reason("Users/Me/Legacy"),
        ExcludeReason::UnregisteredSyncFolder
    );
    assert_eq!(
        reason("Users/Me/Box/b"),
        ExcludeReason::ProviderNotSupported
    );
    assert_eq!(
        reason("Users/Me/docs/x.tmp"),
        ExcludeReason::NotInSupportedSyncRoot
    );
    assert_eq!(
        reason("Users/Me/docs"),
        ExcludeReason::NotInSupportedSyncRoot
    );
    let below = |r: ExcludeReason| {
        s.left_below
            .iter()
            .find(|c| c.reason == r)
            .map_or(0, |c| c.items)
    };
    assert_eq!(below(ExcludeReason::Pinned), 1);
    assert_eq!(below(ExcludeReason::CloudExcluded), 1);
    assert_eq!(below(ExcludeReason::CloudNotInSync), 1);
    assert_eq!(below(ExcludeReason::AlreadyOnlineOnly), 1);
    assert_eq!(below(ExcludeReason::CloudStateUnknown), 1);
    assert_eq!(below(ExcludeReason::Denied), 1);
    assert!(
        s.warnings
            .iter()
            .any(|w| matches!(w, PreviewWarning::ProviderFreesLater))
    );
    assert_eq!(p.rows(0, 10).items[0].root, "OneDrive");

    // The opt-in adds the pinned file (only it).
    let p = preview_online_only(&ctx, &sel, options(true), &unlimited(), false);
    assert_eq!(p.summary.files, 4);
    assert_eq!(p.summary.pinned_included.files, 1);
    assert_eq!(p.summary.pinned_available.files, 0);
    assert!(
        p.items
            .iter()
            .any(|i| i.pinned && i.path.ends_with("pinned.doc"))
    );
    assert!(
        p.summary
            .warnings
            .iter()
            .any(|w| matches!(w, PreviewWarning::PinnedIncluded { items: 1, .. }))
    );
}

fn pview(t: &TestScan, sel: &Selection) -> OnlineOnlyPreview {
    preview_online_only(&t.ctx(), sel, options(false), &unlimited(), false)
}

fn t_reason(p: &OnlineOnlyPreview, node: u32) -> ExcludeReason {
    p.excluded
        .iter()
        .find(|e| e.node == node)
        .unwrap_or_else(|| panic!("node {node} not excluded"))
        .reason
}

#[test]
fn single_file_picks_follow_the_same_gates() {
    let t = scan();
    let sel = pick(
        &t,
        &[
            "Users/Me/OneDrive/pinned.doc",
            "Users/Me/OneDrive/excluded",
            "Users/Me/OneDrive/ph",
            "Users/Me/OneDrive/cloud",
            "Users/Me/OneDrive/plain",
            "Users/Me/OneDrive/$RECYCLE.BIN/r",
            "Users/Me/OneDrive/$RECYCLE.BIN",
            "Users/Me/OneDrive/sub/c.doc",
        ],
    );
    let p = pview(&t, &sel);
    assert_eq!(p.items.len(), 1);
    let r = |q: &str| t_reason(&p, t.find(q).0);
    assert_eq!(r("Users/Me/OneDrive/pinned.doc"), ExcludeReason::Pinned);
    assert_eq!(
        r("Users/Me/OneDrive/excluded"),
        ExcludeReason::CloudExcluded
    );
    assert_eq!(r("Users/Me/OneDrive/ph"), ExcludeReason::CloudNotInSync);
    assert_eq!(
        r("Users/Me/OneDrive/cloud"),
        ExcludeReason::AlreadyOnlineOnly
    );
    assert_eq!(
        r("Users/Me/OneDrive/plain"),
        ExcludeReason::CloudStateUnknown
    );
    assert_eq!(r("Users/Me/OneDrive/$RECYCLE.BIN/r"), ExcludeReason::Denied);
    assert_eq!(r("Users/Me/OneDrive/$RECYCLE.BIN"), ExcludeReason::Denied);
    // Nothing selected at all.
    let p = pview(&t, &Selection::default());
    assert!(p.items.is_empty());
    assert!(
        p.summary
            .warnings
            .iter()
            .any(|w| matches!(w, PreviewWarning::NothingToMakeOnlineOnly))
    );
}

#[test]
fn execution_unpins_exactly_the_candidates_and_journals_undo_records() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive"]));
    let r = run(&t, &p, &ops, false, &CancelToken::new());
    let exec = r.exec.unwrap();
    assert_eq!(
        ops.unpin_calls(),
        [od("a.doc"), od("b.doc"), od(r"sub\c.doc")]
    );
    let s = &exec.report.summary;
    assert_eq!(s.action, ActionKind::Unpin);
    assert_eq!(s.status, ExecStatus::Completed);
    assert_eq!(s.succeeded.items, 3);
    assert_eq!(s.succeeded.freed, 600);
    assert!(!s.recycled_needs_emptying);
    assert!(s.journal_complete);
    assert_eq!(s.space[0].before, Some(1000));
    assert!(exec.report.removed.is_empty(), "unpinned files stay");
    assert_eq!(exec.follow_up.len(), 3);
    assert_eq!(
        exec.follow_up.iter().map(|f| f.index).collect::<Vec<_>>(),
        [0, 1, 2]
    );
    assert_eq!(exec.follow_up[0].record.previous, PinState::Unspecified);

    let idx = JournalIndex::load(r.dir.path());
    let op = &idx.operations[0];
    assert_eq!(op.kind, ActionKind::Unpin);
    assert!(!op.dry_run);
    assert_eq!(op.end.map(|e| e.1), Some(EndStatus::Completed));
    assert_eq!(op.items.len(), 3);
    for (i, f) in op.items.iter().zip(&exec.follow_up) {
        assert_eq!(i.intent.action, ActionKind::Unpin);
        assert_eq!(i.outcome.as_ref().unwrap().pin_record(), Some(&f.record));
    }
    let cands = idx.repin_candidates(&op.id);
    assert_eq!(cands.len(), 3);
    assert!(cands.iter().all(|c| !c.downloads()));
    assert_eq!(idx.list_operations(0, 10).items[0].repinnable, 3);
}

#[test]
fn a_dry_run_previews_the_same_and_unpins_nothing() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    let sel = pick(&t, &["Users/Me/OneDrive"]);
    let real = pview(&t, &sel);
    let dry = preview_online_only(&t.ctx(), &sel, options(false), &unlimited(), true);
    assert_eq!(real.items, dry.items);
    assert_eq!(real.summary.expected_freed, dry.summary.expected_freed);
    let r = run(&t, &dry, &ops, false, &CancelToken::new());
    let exec = r.exec.unwrap();
    assert!(ops.unpin_calls().is_empty());
    assert_eq!(exec.report.summary.simulated.items, 3);
    assert!(exec.follow_up.is_empty());
    let idx = JournalIndex::load(r.dir.path());
    assert!(idx.operations[0].dry_run);
    // A real preview executed with the dry-run option set is a dry run too.
    let r = run(&t, &real, &ops, true, &CancelToken::new());
    assert!(r.exec.unwrap().report.summary.dry_run);
    assert!(ops.unpin_calls().is_empty());
}

#[test]
fn changes_after_the_scan_are_skipped_and_pinned_ones_need_the_opt_in() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    ops.edit(&od("a.doc"), |n| {
        if let Ok(c) = &mut n.check {
            c.observed.size = 101;
        }
    });
    // The user pinned b.doc after the scan: refused even with the opt-in.
    ops.set_pin(&od("b.doc"), PinState::Pinned);
    ops.edit(&od(r"sub\c.doc"), |n| {
        if let Ok(c) = &mut n.check
            && let crate::online_only::PlaceholderStatus::Placeholder(i) = &mut c.placeholder
        {
            i.in_sync = false;
        }
    });
    let p = preview_online_only(
        &t.ctx(),
        &pick(&t, &["Users/Me/OneDrive"]),
        options(true),
        &unlimited(),
        false,
    );
    let r = run(&t, &p, &ops, false, &CancelToken::new());
    let rep = r.exec.unwrap().report;
    assert_eq!(ops.unpin_calls(), [od("pinned.doc")]);
    assert_eq!(*outcome_of(&rep, &od("a.doc")), skipped("sizeChanged"));
    assert_eq!(*outcome_of(&rep, &od("b.doc")), skipped("pinned"));
    assert_eq!(*outcome_of(&rep, &od(r"sub\c.doc")), skipped("notInSync"));
    let rec = outcome_of(&rep, &od("pinned.doc")).pin_record().unwrap();
    assert_eq!(rec.previous, PinState::Pinned);
    let idx = JournalIndex::load(r.dir.path());
    let c = idx.repin_candidates(&idx.operations[0].id);
    assert_eq!(c.len(), 1);
    assert!(c[0].downloads(), "restoring PINNED downloads again");
    assert_eq!(idx.list_operations(0, 1).items[0].repin_downloads.count, 1);
}

#[test]
fn missing_moved_and_replaced_files_are_skipped() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    ops.edit(&od("a.doc"), |n| {
        n.check = Err(OnlineOnlyError::Observe(ObserveError::NotFound))
    });
    ops.edit(&od("b.doc"), |n| {
        if let Ok(c) = &mut n.check {
            c.observed.final_path = Some(TestScan::path("Users/Me/elsewhere/b.doc"));
        }
    });
    ops.edit(&od(r"sub\c.doc"), |n| {
        if let Ok(c) = &mut n.check {
            c.observed.fs_id = Some(crate::model::FsId(999));
        }
    });
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive"]));
    let rep = run(&t, &p, &ops, false, &CancelToken::new())
        .exec
        .unwrap()
        .report;
    assert!(ops.unpin_calls().is_empty());
    assert_eq!(*outcome_of(&rep, &od("a.doc")), skipped("missing"));
    assert_eq!(*outcome_of(&rep, &od("b.doc")), skipped("pathChanged"));
    assert_eq!(
        *outcome_of(&rep, &od(r"sub\c.doc")),
        skipped("identityChanged")
    );
}

/// Swaps the file between re-validation and `unpin_file`: another eligible placeholder gets
/// the path just before it is unpinned. With `ignore_expect` the platform does not check the
/// expected identity on its handle (a broken platform), so the pipeline's after-check is what
/// catches it.
struct Swapping<'a> {
    ops: &'a MockOnlineOnly,
    ignore_expect: bool,
}

impl OnlineOnlyOps for Swapping<'_> {
    fn check(&self, path: &Path) -> Result<PlaceholderCheck, OnlineOnlyError> {
        self.ops.check(path)
    }
    fn unpin_file(
        &self,
        path: &Path,
        policy: UnpinPolicy,
        expect: &UnpinExpect,
    ) -> Result<UnpinnedItem, OnlineOnlyError> {
        self.ops.edit(path, |n| {
            if let Ok(c) = &mut n.check {
                c.observed.fs_id = Some(crate::model::FsId(4242));
            }
        });
        if self.ignore_expect {
            self.ops.unpin_file(path, policy, &UnpinExpect::NONE)
        } else {
            self.ops.unpin_file(path, policy, expect)
        }
    }
    fn repin(&self, path: &Path, record: &PinRecord) -> Result<(), OnlineOnlyError> {
        self.ops.repin(path, record)
    }
    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>, OnlineOnlyError> {
        self.ops.list_dir(path)
    }
}

#[test]
fn a_file_swapped_right_before_unpinning_is_refused_on_the_handle() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive/a.doc"]));
    let sw = Swapping {
        ops: &ops,
        ignore_expect: false,
    };
    let exec = run(&t, &p, &sw, false, &CancelToken::new()).exec.unwrap();
    assert_eq!(
        *outcome_of(&exec.report, &od("a.doc")),
        skipped("identityChanged")
    );
    assert!(exec.follow_up.is_empty());
    // Refused before anything changed: no pin change, no repin needed.
    let back = ops.check(&od("a.doc")).unwrap();
    assert_eq!(back.info().unwrap().pin, PinState::Unspecified);
    assert!(
        !ops.calls()
            .iter()
            .any(|c| matches!(c, crate::online_only::mock::MockCall::Repin(..)))
    );
}

#[test]
fn a_file_swapped_right_before_unpinning_is_pinned_back() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive/a.doc"]));
    let sw = Swapping {
        ops: &ops,
        ignore_expect: true,
    };
    let r = run(&t, &p, &sw, false, &CancelToken::new());
    let exec = r.exec.unwrap();
    assert_eq!(
        *outcome_of(&exec.report, &od("a.doc")),
        skipped("identityChanged")
    );
    assert!(exec.follow_up.is_empty());
    let back = ops.check(&od("a.doc")).unwrap();
    assert_eq!(back.info().unwrap().pin, PinState::Unspecified);
}

#[test]
fn a_swapped_file_that_cannot_be_pinned_back_is_not_a_plain_success() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    ops.edit(&od("a.doc"), |n| {
        n.repin_error = Some(OnlineOnlyError::Os {
            op: crate::online_only::OsOp::SetPinState,
            code: 5,
        });
    });
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive/a.doc"]));
    let sw = Swapping {
        ops: &ops,
        ignore_expect: true,
    };
    let exec = run(&t, &p, &sw, false, &CancelToken::new()).exec.unwrap();
    let rec = outcome_of(&exec.report, &od("a.doc"))
        .pin_record()
        .copied()
        .expect("journaled with its record (undoable)");
    assert!(rec.unexpected_file);
    assert_eq!(rec.fs_id, Some(crate::model::FsId(4242)));
}

#[test]
fn unpin_errors_are_reported_per_file() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    ops.edit(&od("a.doc"), |n| {
        n.unpin_error = Some(OnlineOnlyError::Os {
            op: crate::online_only::OsOp::SetPinState,
            code: 32,
        });
    });
    ops.edit(&od("b.doc"), |n| {
        n.unpin_error = Some(OnlineOnlyError::Refused(Refusal::NotInSync));
    });
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive"]));
    let exec = run(&t, &p, &ops, false, &CancelToken::new()).exec.unwrap();
    assert_eq!(
        *outcome_of(&exec.report, &od("a.doc")),
        Outcome::Failed {
            code: 32,
            message: Some("inUse".into())
        }
    );
    assert_eq!(
        *outcome_of(&exec.report, &od("b.doc")),
        skipped("notInSync")
    );
    assert!(matches!(
        outcome_of(&exec.report, &od(r"sub\c.doc")),
        Outcome::Succeeded { .. }
    ));
    assert_eq!(exec.follow_up.len(), 1);
    assert_eq!(exec.follow_up[0].index, 2);
}

#[test]
fn stops_journal_faults_and_discovery_warnings() {
    let t = scan();
    let sel = pick(&t, &["Users/Me/OneDrive"]);
    // Volume gone during re-validation: nothing runs.
    let ops = online_ops_from_scan(&t.ctx());
    ops.edit(&od("b.doc"), |n| {
        n.check = Err(OnlineOnlyError::Observe(ObserveError::VolumeGone));
    });
    let p = pview(&t, &sel);
    let exec = run(&t, &p, &ops, false, &CancelToken::new()).exec.unwrap();
    assert!(ops.unpin_calls().is_empty());
    assert_eq!(exec.report.summary.status, ExecStatus::Aborted);
    assert_eq!(exec.report.summary.stop, Some(StopCause::VolumeGone));
    assert_eq!(exec.report.summary.not_run.items, 3);

    // Cancelled before the first batch.
    let ops = online_ops_from_scan(&t.ctx());
    let cancel = CancelToken::new();
    cancel.cancel();
    let exec = run(&t, &p, &ops, false, &cancel).exec.unwrap();
    assert!(ops.unpin_calls().is_empty());
    assert_eq!(exec.report.summary.status, ExecStatus::Cancelled);

    // Intents cannot be written: nothing runs.
    let dir = tempfile::tempdir().unwrap();
    let j = FaultyJournal::new(Journal::open(dir.path()).unwrap());
    j.fail_at(JournalFault::Intents(0));
    let fs = MockFs::new();
    let exec = execute_online_only(
        &t.ctx(),
        &p,
        &ExecuteOptions::default(),
        OnlinePlatform {
            ops: &ops,
            space: &fs,
        },
        &j,
        &CancelToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert!(ops.unpin_calls().is_empty());
    assert_eq!(exec.report.summary.stop, Some(StopCause::JournalFailed));

    // Discovery warnings: only a dry run.
    let warn = DiscoveryWarning {
        source: SyncRootSource::DropboxInfo,
        message: "x".into(),
    };
    let tw = TestScan::build(
        tree(),
        true,
        sync(),
        super::mock::TEST_RULES,
        &TestScan::locations(),
        &[warn],
    );
    let sel = pick(&tw, &["Users/Me/OneDrive"]);
    let p = preview_online_only(&tw.ctx(), &sel, options(false), &unlimited(), false);
    assert!(p.summary.sync_discovery_incomplete);
    let ops = online_ops_from_scan(&tw.ctx());
    let r = run(&tw, &p, &ops, false, &CancelToken::new());
    assert!(matches!(r.exec, Err(ExecuteError::SyncDiscoveryIncomplete)));
    let r = run(&tw, &p, &ops, true, &CancelToken::new());
    assert_eq!(r.exec.unwrap().report.summary.simulated.items, 3);
    assert!(ops.unpin_calls().is_empty());
}

#[test]
fn bulk_confirmation_and_consent_rules() {
    let t = scan();
    let sel = pick(&t, &["Users/Me/OneDrive"]);
    let p = preview_online_only(
        &t.ctx(),
        &sel,
        options(false),
        &BulkThresholds { count: 2, bytes: 1 },
        false,
    );
    assert_eq!(p.summary.bulk.as_ref().unwrap().expected, "3");
    let ok = ExecuteOptions {
        typed_confirmation: Some("3".into()),
        ..Default::default()
    };
    assert!(check_execute_online(&p, &ok).is_ok());
    assert!(matches!(
        check_execute_online(&p, &ExecuteOptions::default()),
        Err(ExecuteError::ConfirmationRequired)
    ));
    let consent = ExecuteOptions {
        typed_confirmation: Some("3".into()),
        permanent_delete: Some(PermanentDeleteConsent::granted_for_this_operation()),
        ..Default::default()
    };
    assert!(matches!(
        check_execute_online(&p, &consent),
        Err(ExecuteError::PermanentDeleteNotOffered)
    ));
    // A preview of another scan.
    let other = TestScan::with(
        dir("", [file("z", 1)]),
        true,
        Vec::new(),
        super::mock::TEST_RULES,
    );
    let ops = MockOnlineOnly::new();
    assert!(matches!(
        run(&other, &p, &ops, false, &CancelToken::new()).exec,
        Err(ExecuteError::StalePreview)
    ));
}

#[test]
fn follow_up_reports_freed_pending_and_failed_and_is_journaled() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive"]));
    let r = run(&t, &p, &ops, false, &CancelToken::new());
    let exec = r.exec.unwrap();
    let op = exec.report.summary.operation.clone().unwrap();
    let cfg = PollConfig {
        first_delay: Duration::from_secs(2),
        interval: Duration::from_secs(10),
        total: Duration::from_secs(60),
    };
    let mut f = FollowUp::new(
        op.clone(),
        exec.follow_up.clone(),
        cfg,
        Duration::ZERO,
        Some(1000),
    );
    assert_eq!(f.next_due(), Some(Duration::from_secs(2)));
    assert!(!f.poll_due(Duration::from_secs(1), &ops));
    assert!(ops.provider_dehydrate(&od("a.doc")));
    ops.set_pin(&od("b.doc"), PinState::Pinned);
    assert!(f.poll_due(Duration::from_secs(2), &ops));
    f.set_free_now(Some(1100));
    let pr = f.progress();
    assert_eq!(pr.freed.items, 1);
    assert_eq!(pr.freed.allocated, 100);
    assert_eq!(pr.failed.items, 1);
    assert_eq!(pr.pending.items, 1);
    assert_eq!(pr.awaiting_provider, 1);
    assert_eq!((pr.free_before, pr.free_now), (Some(1000), Some(1100)));
    assert!(!pr.finished);
    assert_eq!(f.rows(FollowUpFilter::Pending, 0, 10).items[0].index, 2);
    assert_eq!(
        f.rows(FollowUpFilter::Failed, 0, 10).items[0].status,
        DehydrationStatus::Failed(FailReason::PinChanged)
    );
    // The provider frees the last file: finished.
    assert!(ops.provider_dehydrate(&od(r"sub\c.doc")));
    assert!(f.poll_due(Duration::from_secs(12), &ops));
    assert!(f.is_finished());
    assert_eq!(f.progress().freed.items, 2);

    let mut j = Journal::open(r.dir.path()).unwrap();
    j.record_follow_up(&op, &f.final_statuses()).unwrap();
    let idx = JournalIndex::load(r.dir.path());
    let entry = idx.operation(&op).unwrap();
    assert_eq!(entry.items[0].follow_up, Some(DehydrationStatus::Freed));
    assert_eq!(
        entry.items[1].follow_up,
        Some(DehydrationStatus::Failed(FailReason::PinChanged))
    );
    let s = idx.summary(&op).unwrap();
    let fu = s.follow_up.unwrap();
    assert_eq!(
        (fu.freed.count, fu.failed.count, fu.pending.count),
        (2, 1, 0)
    );
    let page = idx.operation_items(&op, 0, 10).unwrap();
    assert_eq!(page.items[2].follow_up, Some(DehydrationStatus::Freed));
    let mut csv = Vec::new();
    idx.write_csv(Some(&op), &mut csv).unwrap();
    let csv = String::from_utf8(csv).unwrap();
    assert!(csv.contains("previousPin=unspecified"));
    assert!(csv.contains("failed:pinChanged"));
}

#[test]
fn a_stopped_follow_up_keeps_pending_items_pending() {
    let item = FollowUpItem {
        index: 0,
        node: 1,
        path: "x".into(),
        record: PinRecord {
            previous: PinState::Unspecified,
            fs_id: Some(crate::model::FsId(1)),
            volume_serial: Some(7),
            method: crate::online_only::UnpinMethod::PinState,
            unexpected_file: false,
        },
        logical: 5,
        allocated: 8,
    };
    let mut f = FollowUp::new(
        crate::journal::OperationId("op".into()),
        vec![item],
        PollConfig::default(),
        Duration::ZERO,
        None,
    );
    f.stop();
    assert!(f.is_finished());
    assert!(f.progress().stopped);
    assert!(!f.poll_due(Duration::from_secs(1000), &MockOnlineOnly::new()));
    assert_eq!(
        f.final_statuses(),
        [(
            0,
            DehydrationStatus::Pending(PendingReason::AwaitingProvider)
        )]
    );
}

#[test]
fn repinned_items_are_not_offered_again() {
    let tmp = tempfile::tempdir().unwrap();
    let mut j = Journal::open(tmp.path()).unwrap();
    let rec = PinRecord {
        previous: PinState::Pinned,
        fs_id: Some(crate::model::FsId(5)),
        volume_serial: Some(7),
        method: crate::online_only::UnpinMethod::PinState,
        unexpected_file: false,
    };
    let item = |path: &str| IntentItem {
        action: ActionKind::Unpin,
        path: path.into(),
        canonical: None,
        size: 10,
        fs_id: rec.fs_id,
        volume_serial: rec.volume_serial,
        related: None,
        unpin: None,
        hardlink: None,
    };
    let mut op = j.begin_operation(ActionKind::Unpin, false).unwrap();
    let b = j
        .write_intents(&mut op, vec![item("a"), item("b"), item("c")])
        .unwrap();
    j.write_results(
        &mut op,
        b,
        vec![
            Outcome::unpinned(rec),
            Outcome::unpinned(rec),
            Outcome::unpinned(rec),
        ],
    )
    .unwrap();
    let unpin_op = op.id().clone();
    j.end_operation(op, EndStatus::Completed).unwrap();
    let mut op = j.begin_operation(ActionKind::Repin, false).unwrap();
    let repin = |idx: u32| IntentItem {
        action: ActionKind::Repin,
        related: Some(repin_ref(&unpin_op, idx)),
        unpin: None,
        hardlink: None,
        ..item("x")
    };
    let b = j
        .write_intents(&mut op, vec![repin(0), repin(1), repin(2)])
        .unwrap();
    j.write_results(
        &mut op,
        b,
        vec![
            Outcome::succeeded(None),
            skipped("pinChanged"),
            skipped("osError"),
        ],
    )
    .unwrap();
    j.end_operation(op, EndStatus::Completed).unwrap();
    let idx = JournalIndex::load(tmp.path());
    let c = idx.repin_candidates(&unpin_op);
    assert_eq!(c.iter().map(|c| c.index).collect::<Vec<_>>(), [2]);
    assert_eq!(idx.summary(&unpin_op).unwrap().repinnable, 1);
}

#[test]
fn an_interrupted_unpin_batch_is_reported_at_startup() {
    let tmp = tempfile::tempdir().unwrap();
    {
        let mut j = Journal::open(tmp.path()).unwrap();
        let mut op = j.begin_operation(ActionKind::Unpin, false).unwrap();
        let _pending = j
            .write_intents(
                &mut op,
                vec![IntentItem {
                    action: ActionKind::Unpin,
                    path: "p".into(),
                    canonical: None,
                    size: 42,
                    fs_id: None,
                    volume_serial: None,
                    related: None,
                    unpin: None,
                    hardlink: None,
                }],
            )
            .unwrap();
        // The process dies here: no results, no end.
    }
    let j = Journal::open(tmp.path()).unwrap();
    let report = j.startup_scan();
    assert_eq!(report.incomplete.len(), 1);
    assert_eq!(report.incomplete[0].kind, ActionKind::Unpin);
    assert_eq!(report.incomplete[0].pending_items, 1);
    assert_eq!(report.incomplete[0].pending_bytes, 42);
    // Nothing is offered for undo: the state of the item is unknown.
    let idx = JournalIndex::load(tmp.path());
    assert!(idx.repin_candidates(&idx.operations[0].id).is_empty());
}

#[test]
fn unpin_records_round_trip_and_old_lines_still_read() {
    let rec = PinRecord {
        previous: PinState::Pinned,
        fs_id: Some(crate::model::FsId(0x1234)),
        volume_serial: Some(0xABCD),
        method: crate::online_only::UnpinMethod::Attributes,
        unexpected_file: false,
    };
    let s = serde_json::to_string(&Outcome::unpinned(rec)).unwrap();
    assert_eq!(
        s,
        r#"{"status":"succeeded","unpin":{"previous":"pinned","fsId":"00000000000000000000000000001234","volumeSerial":43981,"method":"attributes"}}"#
    );
    let back: Outcome = serde_json::from_str(&s).unwrap();
    assert_eq!(back.pin_record(), Some(&rec));
    // A result written before unpin records existed.
    let old: Outcome = serde_json::from_str(r#"{"status":"succeeded","recycleId":"$R1"}"#).unwrap();
    assert_eq!(old, Outcome::succeeded(Some("$R1".into())));
    assert!(old.pin_record().is_none());
    // A malformed file id fails the record (and with it the line) instead of guessing.
    assert!(
        serde_json::from_str::<PinRecord>(
            r#"{"previous":"pinned","fsId":"xyz","volumeSerial":1,"method":"pinState"}"#
        )
        .is_err()
    );
}

#[test]
fn every_non_candidate_is_refused_before_unpin_file() {
    // Re-validation alone must stop these even if a stale preview claimed them: build the
    // preview from a scan where they were candidates, then change the disk.
    let t = scan();
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive"]));
    for change in 0..6 {
        let ops = online_ops_from_scan(&t.ctx());
        let path = od("a.doc");
        ops.edit(&path, |n| {
            let Ok(c) = &mut n.check else { return };
            match change {
                0 => c.placeholder = crate::online_only::PlaceholderStatus::NotPlaceholder,
                1 => c.observed.attrs |= FileAttrs::PINNED | FileAttrs::UNPINNED,
                2 => c.parent_attrs = Some(FileAttrs::DIRECTORY | FileAttrs::PINNED),
                3 => c.observed.reparse_tag = ReparseTag::MOUNT_POINT,
                4 => {
                    c.observed.final_path = Some(TestScan::path("Users/Me/Legacy/a.doc"));
                }
                _ => c.observed.final_path = Some(TestScan::path("Windows/a.doc")),
            }
        });
        let rep = run(&t, &p, &ops, false, &CancelToken::new()).exec.unwrap();
        assert!(
            !ops.unpin_calls().contains(&path),
            "change {change}: {:?}",
            outcome_of(&rep.report, &path)
        );
        assert!(matches!(
            outcome_of(&rep.report, &path),
            Outcome::Skipped { .. }
        ));
    }
}

const DAY: i64 = 864_000_000_000;

fn used(days_ago: i64) -> Times {
    let t = super::mock::TEST_NOW - days_ago * DAY;
    Times {
        created: t,
        modified: t,
        accessed: t,
    }
}

/// Like [`tree`], with last-use times on the OneDrive files.
fn aged_scan() -> TestScan {
    let mut root = tree();
    for (name, days) in [
        ("a.doc", 800),
        ("b.doc", 120),
        ("pinned.doc", 800),
        ("c.doc", 10),
    ] {
        assert!(root.set_times(name, used(days)));
    }
    TestScan::with(root, true, sync(), super::mock::TEST_RULES)
}

fn aged(allow_pinned: bool, days: Option<u32>) -> OnlineOnlyOptions {
    OnlineOnlyOptions {
        allow_pinned,
        min_age_days: days,
    }
}

#[test]
fn an_age_bucket_selects_only_candidates_not_used_for_that_long() {
    let t = aged_scan();
    let ctx = t.ctx();
    let sel = pick(&t, &["Users/Me/OneDrive"]);
    let names = |p: &OnlineOnlyPreview| -> Vec<String> {
        p.items
            .iter()
            .map(|i| i.path.rsplit('\\').next().unwrap().to_string())
            .collect()
    };
    let year = preview_online_only(&ctx, &sel, aged(false, Some(365)), &unlimited(), false);
    assert_eq!(
        names(&year),
        ["a.doc"],
        "pinned.doc is old but needs the opt-in"
    );
    assert_eq!(year.summary.expected_freed, 100);
    assert_eq!(
        year.summary.pinned_available.files, 1,
        "what the opt-in would add"
    );
    assert!(year.summary.pinned_included.files == 0);
    let left: BTreeMap<_, _> = year
        .summary
        .left_below
        .iter()
        .map(|c| (c.reason, c.items))
        .collect();
    assert_eq!(
        left.get(&ExcludeReason::TooRecent),
        Some(&2),
        "b.doc and c.doc"
    );

    let d90 = preview_online_only(&ctx, &sel, aged(false, Some(90)), &unlimited(), false);
    assert_eq!(names(&d90), ["a.doc", "b.doc"]);
    assert_eq!(d90.summary.expected_freed, 300);

    // Files without any known time never qualify for an age selection.
    let unknown = preview_online_only(&ctx, &sel, aged(false, Some(0)), &unlimited(), false);
    assert_eq!(names(&unknown), ["a.doc", "b.doc", "c.doc"]);
    let all = preview_online_only(&ctx, &sel, aged(false, None), &unlimited(), false);
    assert_eq!(all.items.len(), 3);
}

#[test]
fn an_age_bucket_adds_pinned_files_only_with_the_opt_in() {
    let t = aged_scan();
    let ctx = t.ctx();
    let sel = pick(&t, &["Users/Me/OneDrive"]);
    let with = preview_online_only(&ctx, &sel, aged(true, Some(365)), &unlimited(), false);
    let paths: Vec<_> = with
        .items
        .iter()
        .map(|i| (i.path.as_str(), i.pinned))
        .collect();
    assert_eq!(
        paths,
        [
            (r"Users\Me\OneDrive\a.doc", false),
            (r"Users\Me\OneDrive\pinned.doc", true)
        ]
    );
    // A pinned file that is too recent stays out even with the opt-in.
    let recent = preview_online_only(&ctx, &sel, aged(true, Some(1000)), &unlimited(), false);
    assert!(recent.items.is_empty());
    assert_eq!(recent.excluded.len(), 1);
    assert_eq!(recent.excluded[0].reason, ExcludeReason::NoCandidates);
}

#[test]
fn an_age_bucket_still_goes_through_the_other_gates_on_single_picks() {
    let t = aged_scan();
    let ctx = t.ctx();
    let sel = pick(
        &t,
        &[
            "Users/Me/OneDrive/b.doc",
            "Users/Me/Legacy/d",
            "Users/Me/OneDrive/plain",
        ],
    );
    let p = preview_online_only(&ctx, &sel, aged(false, Some(365)), &unlimited(), false);
    assert!(p.items.is_empty());
    let r = |q: &str| t_reason(&p, t.find(q).0);
    assert_eq!(r("Users/Me/OneDrive/b.doc"), ExcludeReason::TooRecent);
    assert_eq!(
        r("Users/Me/Legacy/d"),
        ExcludeReason::UnregisteredSyncFolder
    );
}

// --- review fixes (M4 data safety) -------------------------------------------------------------

/// M1: every intent of a real run carries the pin state and identity seen at re-validation;
/// undo falls back to it when the result line is missing (and never for dry runs).
#[test]
fn intents_carry_the_undo_record_and_history_falls_back_to_it() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive/a.doc"]));
    let r = run(&t, &p, &ops, false, &CancelToken::new());
    let exec = r.exec.unwrap();
    let op = exec.report.summary.operation.clone().unwrap();
    let index = JournalIndex::load(r.dir.path());
    let entry = index.operation(&op).unwrap();
    let it = &entry.items[0];
    let rec = it.intent.unpin.expect("intent carries the undo record");
    assert_eq!(rec.previous, PinState::Unspecified);
    assert_eq!(rec.fs_id, Some(crate::model::FsId(1)));
    assert_eq!(rec.volume_serial, Some(t.ctx().tree.volume().serial));
    assert_eq!(
        it.outcome.as_ref().unwrap().pin_record().unwrap().fs_id,
        rec.fs_id
    );

    // A journal whose result line is missing: the intent's record is the candidate.
    let jdir = tempfile::tempdir().unwrap();
    let mut j = Journal::open(jdir.path()).unwrap();
    for dry in [false, true] {
        let mut h = j.begin_operation(ActionKind::Unpin, dry).unwrap();
        let _b = j
            .write_intents(
                &mut h,
                vec![IntentItem {
                    unpin: Some(rec),
                    ..it.intent.clone()
                }],
            )
            .unwrap();
        let id = h.id().clone();
        drop(h);
        let index = JournalIndex::load(jdir.path());
        let c = index.repin_candidates(&id);
        if dry {
            assert!(c.is_empty(), "a dry run never unpinned anything");
        } else {
            assert_eq!(c.len(), 1);
            assert_eq!(c[0].record, rec);
            assert_eq!(index.summary(&id).unwrap().repinnable, 1);
        }
    }
}

/// L7: files already unpinned (Dropbox's default; Dropbox itself is advice-only now, but any
/// provider may mark files so) are counted apart, not as space this action frees, and the
/// follow-up does not wait for them.
#[test]
fn already_unpinned_files_are_reported_apart() {
    let t = TestScan::with(
        dir(
            "",
            [dir(
                "Users",
                [dir(
                    "Me",
                    [dir(
                        "OneDrive",
                        [
                            local("a.doc", 100, 1),
                            local("u.doc", 70, 2).attrs(FileAttrs::UNPINNED),
                        ],
                    )],
                )],
            )],
        ),
        true,
        vec![root("Users/Me/OneDrive", "OneDrive", true)],
        super::mock::TEST_RULES,
    );
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive"]));
    let s = &p.summary;
    assert_eq!(s.files, 2);
    assert_eq!(s.already_unpinned.files, 1);
    assert_eq!(s.expected_freed, s.allocated - s.already_unpinned.allocated);
    assert!(s.warnings.contains(&PreviewWarning::AlreadyUnpinned {
        items: 1,
        allocated: s.already_unpinned.allocated,
    }));

    let ops = online_ops_from_scan(&t.ctx());
    let exec = run(&t, &p, &ops, false, &CancelToken::new()).exec.unwrap();
    assert_eq!(exec.follow_up.len(), 2);
    let mut fu = FollowUp::new(
        exec.report.summary.operation.clone().unwrap(),
        exec.follow_up,
        PollConfig {
            first_delay: Duration::ZERO,
            interval: Duration::from_secs(1),
            total: Duration::from_secs(600),
        },
        Duration::ZERO,
        None,
    );
    // `a` is freed by the provider; `u` was unpinned before and is not waited for.
    assert!(ops.provider_dehydrate(&od("a.doc")));
    assert!(fu.poll_due(Duration::ZERO, &ops));
    let pr = fu.progress();
    assert!(pr.finished, "nothing left to wait for");
    assert_eq!(pr.freed.items, 1);
    assert_eq!(pr.provider_schedule, 1);
    assert_eq!(pr.pending.items, 1);
}

/// OneDrive and a registered (Cloud Files) Dropbox folder side by side.
fn dropbox_tree() -> MockNode {
    dir(
        "",
        [dir(
            "Users",
            [dir(
                "Me",
                [
                    dir("OneDrive", [local("a.doc", 100, 1)]),
                    dir(
                        "Dropbox",
                        [local("d.doc", 400, 2), dir("sub", [local("e.doc", 70, 3)])],
                    ),
                ],
            )],
        )],
    )
}

fn dropbox_scan(dropbox_provider: &str) -> TestScan {
    TestScan::with(
        dropbox_tree(),
        true,
        vec![
            root("Users/Me/OneDrive", "OneDrive", true),
            root("Users/Me/Dropbox", dropbox_provider, true),
        ],
        super::mock::TEST_RULES,
    )
}

#[test]
fn dropbox_is_advice_only_never_unpinned() {
    let t = dropbox_scan("Dropbox");
    let ctx = t.ctx();
    // Still a candidate: the space it could free is shown.
    assert_eq!(
        ctx.classification.verdict(t.find("Users/Me/Dropbox/d.doc")),
        crate::verdict::Verdict::OnlineOnlyCandidate
    );
    // A mixed pick: the Dropbox file and folder are excluded with their own reason.
    let sel = pick(
        &t,
        &[
            "Users/Me/OneDrive/a.doc",
            "Users/Me/Dropbox/d.doc",
            "Users/Me/Dropbox/sub",
        ],
    );
    let p = pview(&t, &sel);
    assert_eq!(p.summary.files, 1);
    assert_eq!(p.summary.expected_freed, 100);
    assert_eq!(
        t_reason(&p, t.find("Users/Me/Dropbox/d.doc").0),
        ExcludeReason::ProviderManaged
    );
    assert_eq!(
        t_reason(&p, t.find("Users/Me/Dropbox/sub").0),
        ExcludeReason::ProviderManaged
    );
    assert_eq!(
        t_reason(
            &pview(&t, &pick(&t, &["Users/Me/Dropbox"])),
            t.find("Users/Me/Dropbox").0
        ),
        ExcludeReason::ProviderManaged
    );
    let ops = online_ops_from_scan(&ctx);
    let r = run(&t, &p, &ops, false, &CancelToken::new());
    assert_eq!(r.exec.unwrap().report.summary.succeeded.items, 1);
    assert_eq!(ops.unpin_calls(), [od("a.doc")]);
}

#[test]
fn dropbox_is_refused_again_at_execution() {
    // A preview made while the folder looked like OneDrive (e.g. a stale preview) must still
    // never unpin once the folder is known to be Dropbox: the re-validation checks it again.
    let before = dropbox_scan("OneDrive");
    let p = pview(&before, &pick(&before, &["Users/Me/Dropbox"]));
    assert_eq!(p.summary.files, 2);
    let now = dropbox_scan("Dropbox");
    assert!(p.matches(&now.ctx()));
    let ops = online_ops_from_scan(&now.ctx());
    let r = run(&now, &p, &ops, false, &CancelToken::new());
    let exec = r.exec.unwrap();
    assert!(ops.unpin_calls().is_empty());
    assert_eq!(exec.report.summary.succeeded.items, 0);
    for i in &exec.report.items {
        assert_eq!(i.outcome, skipped(SkipCode::SyncFolder.code()));
    }
}

/// A follow-up that ended with pending files (app closed, time up) is caught up later: the
/// history re-checks the pending files read-only and records the final states.
#[test]
fn stale_follow_ups_are_rechecked_and_recorded() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive"]));
    let r = run(&t, &p, &ops, false, &CancelToken::new());
    let exec = r.exec.unwrap();
    let op = exec.report.summary.operation.clone().unwrap();
    assert_eq!(exec.follow_up.len(), 3);
    // The app closed right away: every file recorded as pending.
    let mut fu = FollowUp::new(
        op.clone(),
        exec.follow_up,
        PollConfig::default(),
        Duration::ZERO,
        None,
    );
    fu.stop();
    let mut j = Journal::open(r.dir.path()).unwrap();
    j.record_follow_up(&op, &fu.final_statuses()).unwrap();
    let index = JournalIndex::load(r.dir.path());
    assert_eq!(
        index.summary(&op).unwrap().follow_up.unwrap().pending.count,
        3
    );

    // Later: a.doc freed by the provider, b.doc pinned again by the user, c.doc on a volume
    // that is not connected now.
    assert!(ops.provider_dehydrate(&od("a.doc")));
    ops.set_pin(&od("b.doc"), PinState::Pinned);
    ops.insert(
        od(r"sub\c.doc"),
        crate::online_only::mock::MockNode::new(Err(OnlineOnlyError::Observe(
            ObserveError::VolumeGone,
        ))),
    );
    let stale = index.stale_follow_ups(|_| true, RECHECK_MAX_ITEMS);
    assert_eq!(stale.len(), 3);
    assert!(index.stale_follow_ups(|_| false, 10).is_empty());
    assert_eq!(index.stale_follow_ups(|_| true, 1).len(), 1);
    let before = ops.unpin_calls().len();
    let found = recheck_stale(&stale, &ops);
    assert_eq!(
        ops.unpin_calls().len(),
        before,
        "re-check never changes anything"
    );
    assert_eq!(
        found,
        vec![(
            op.clone(),
            vec![
                (stale[0].index, DehydrationStatus::Freed),
                (
                    stale[1].index,
                    DehydrationStatus::Failed(FailReason::PinChanged)
                ),
            ]
        )]
    );
    for (o, st) in &found {
        j.record_follow_up(o, st).unwrap();
    }
    let index = JournalIndex::load(r.dir.path());
    let f = index.summary(&op).unwrap().follow_up.unwrap();
    assert_eq!((f.freed.count, f.failed.count, f.pending.count), (1, 1, 1));
    // Only c.doc is left to check on a later load.
    let stale = index.stale_follow_ups(|_| true, RECHECK_MAX_ITEMS);
    assert_eq!(stale.len(), 1);
    assert_eq!(stale[0].path, od(r"sub\c.doc").to_string_lossy());

    // A still-pending file is left as recorded.
    let pending_ops = online_ops_from_scan(&t.ctx());
    pending_ops.set_pin(&od(r"sub\c.doc"), PinState::Unpinned);
    assert!(recheck_stale(&stale, &pending_ops).is_empty());
}

#[test]
fn stale_follow_ups_skip_dry_runs() {
    let t = scan();
    let ops = online_ops_from_scan(&t.ctx());
    let p = pview(&t, &pick(&t, &["Users/Me/OneDrive"]));
    let r = run(&t, &p, &ops, true, &CancelToken::new());
    r.exec.unwrap();
    let index = JournalIndex::load(r.dir.path());
    assert!(index.stale_follow_ups(|_| true, 10).is_empty());
}
