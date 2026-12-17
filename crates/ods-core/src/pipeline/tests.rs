use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::mock::{FaultyJournal, JournalFault, MockFs, TEST_VOLUME, TestScan};
use super::*;
use crate::attrs::{FileAttrs, ReparseTag};
use crate::cloud::{SyncRoot, SyncRootSource};
use crate::denylist::{DenyReason, SystemLocations};
use crate::journal::{JournalIndex, NotRunReason};
use crate::model::{NodeId, Times};
use crate::recycle::mock::{MockAction, MockCall, MockRecycleBin};
use crate::recycle::{
    BatchItem, BatchReport, CapacitySource, NotRecyclableReason, Recyclability, RecycleBin,
    RestoreCheck, RestoreError, VolumeBin,
};
use crate::scan::CancelToken;
use crate::scan::mock::*;
use crate::settings::BulkThresholds;
use crate::verdict::Verdict;
use crate::volume::DriveType;

const MTIME: i64 = 133_000_000_000_000_000;

fn fixture() -> MockNode {
    dir(
        "",
        [
            dir(
                "Windows",
                [dir(
                    "System32",
                    [file("k.dll", 10), hardlink("h.dll", 77, 40)],
                )],
            ),
            dir(
                "Users",
                [dir(
                    "Me",
                    [
                        dir(
                            "proj",
                            [
                                dir(
                                    "node_modules",
                                    [file("a.js", 100), dir("lib", [file("b.js", 200)])],
                                ),
                                file("main.rs", 5),
                            ],
                        ),
                        file("x.tmp", 50).fs_id(500).times(Times {
                            modified: MTIME,
                            ..Times::default()
                        }),
                        file("y.tmp", 60),
                        file("crash.dmp", 70),
                        file("notes.txt", 30),
                        hardlink("h.tmp", 77, 40),
                        hardlink("pair1.txt", 88, 20),
                        hardlink("pair2.txt", 88, 20),
                        dir("cloudy", [file("ok.txt", 1), online_only("o.txt", 5)]),
                        dir("linky", [file("ok.txt", 1), junction("j")]),
                        dir("Sync", [file("s.txt", 3)]),
                    ],
                )],
            ),
        ],
    )
}

fn sync_root() -> SyncRoot {
    SyncRoot {
        path: TestScan::path("Users/Me/Sync"),
        display_path: r"C:\Users\Me\Sync".into(),
        provider: "OneDrive".into(),
        display_name: "OneDrive".into(),
        registered: true,
        source: SyncRootSource::CloudFiles,
    }
}

fn scan() -> TestScan {
    TestScan::with(fixture(), true, vec![sync_root()], mock::TEST_RULES)
}

fn good_bin() -> MockRecycleBin {
    let b = MockRecycleBin::new();
    b.set_bin(VolumeBin {
        volume: TEST_VOLUME.into(),
        drive: DriveType::Fixed,
        volume_size: Some(1 << 40),
        nuke_on_delete: false,
        capacity: Some(1 << 30),
        capacity_source: CapacitySource::Volume,
        used: Some(0),
        bin_dir_len: Some(20),
        mount_path: Some("C:\\".into()),
    });
    b
}

fn manual(ids: &[NodeId]) -> Selection {
    Selection {
        nodes: ids.iter().map(|n| n.0).collect(),
        rules: vec![],
    }
}

fn opts(dry_run: bool) -> PreviewOptions<'static> {
    static BULK: BulkThresholds = BulkThresholds {
        count: 1000,
        bytes: 10 << 30,
    };
    PreviewOptions {
        bulk: &BULK,
        dry_run,
    }
}

fn excluded_reason(o: &SelectionOutcome, id: NodeId) -> ExcludeReason {
    o.excluded
        .iter()
        .find(|e| e.node == id.0)
        .unwrap_or_else(|| panic!("{id:?} not excluded: {o:?}"))
        .reason
}

struct Env {
    dir: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }
    fn journal(&self) -> FaultyJournal {
        FaultyJournal::new(crate::journal::Journal::open(self.dir.path()).unwrap())
    }
    fn index(&self) -> JournalIndex {
        JournalIndex::load(self.dir.path())
    }
}

fn run(
    s: &TestScan,
    p: &Preview,
    o: &ExecuteOptions,
    bin: &dyn RecycleBin,
    fs: &MockFs,
    j: &dyn ActionJournal,
    cancel: &CancelToken,
) -> Result<ExecutionReport, ExecuteError> {
    execute(
        &s.ctx(),
        p,
        o,
        Platform { bin, fs, space: fs },
        j,
        cancel,
        &mut |_| {},
    )
}

fn real() -> ExecuteOptions {
    ExecuteOptions::default()
}

// ---------------------------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------------------------

#[test]
fn keep_denied_sync_cloud_and_root_are_excluded() {
    let s = scan();
    let ids = [
        s.find("Windows/System32/k.dll"),
        s.find("Users/Me/Sync/s.txt"),
        s.find("Users/Me/cloudy/o.txt"),
        s.find("Users/Me/linky/j"),
        s.find("Users/Me"),
        s.tree.root(),
    ];
    let mut sel = manual(&ids);
    sel.nodes.push(999_999);
    let o = select(&s.ctx(), &sel);
    assert!(o.items.is_empty(), "{:?}", o.items);
    assert_eq!(excluded_reason(&o, ids[0]), ExcludeReason::Denied);
    assert_eq!(excluded_reason(&o, ids[1]), ExcludeReason::SyncFolder);
    assert_eq!(excluded_reason(&o, ids[2]), ExcludeReason::CloudPlaceholder);
    assert_eq!(excluded_reason(&o, ids[3]), ExcludeReason::Link);
    // The current profile folder as a whole is denied (its contents are not).
    assert_eq!(excluded_reason(&o, ids[4]), ExcludeReason::Denied);
    assert_eq!(excluded_reason(&o, ids[5]), ExcludeReason::ScanRoot);
    assert_eq!(
        excluded_reason(&o, NodeId(999_999)),
        ExcludeReason::InvalidNode
    );
}

#[test]
fn hardlink_with_any_denied_name_is_excluded() {
    let s = scan();
    let h = s.find("Users/Me/h.tmp");
    let o = select(&s.ctx(), &manual(&[h]));
    assert!(o.items.is_empty());
    let e = &o.excluded[0];
    assert_eq!(e.reason, ExcludeReason::Denied);
    assert_eq!(e.deny, Some(DenyReason::SystemRoot));
}

#[test]
fn review_and_unclassified_need_a_manual_pick() {
    let s = scan();
    let dmp = s.find("Users/Me/crash.dmp");
    let by_rule = select(
        &s.ctx(),
        &Selection {
            nodes: vec![],
            rules: vec!["t.dump".into(), "t.tmp".into()],
        },
    );
    assert_eq!(
        excluded_reason(&by_rule, dmp),
        ExcludeReason::NeedsManualSelection
    );
    let picked: Vec<_> = by_rule.items.iter().map(|i| i.path.as_str()).collect();
    assert_eq!(picked, [r"Users\Me\x.tmp", r"Users\Me\y.tmp"]);

    let notes = s.find("Users/Me/notes.txt");
    let o = select(&s.ctx(), &manual(&[dmp, notes]));
    assert_eq!(o.items.len(), 2);
    assert_eq!(o.items[0].verdict, Verdict::Review);
    assert_eq!(o.items[1].verdict, Verdict::Unclassified);
}

#[test]
fn folder_is_one_item_and_covers_its_contents() {
    let s = scan();
    let nm = s.find("Users/Me/proj/node_modules");
    let a = s.find("Users/Me/proj/node_modules/a.js");
    let lib = s.find("Users/Me/proj/node_modules/lib");
    let o = select(&s.ctx(), &manual(&[a, nm, lib, nm]));
    assert_eq!(o.items.len(), 1);
    assert_eq!(o.merged, 3);
    let it = &o.items[0];
    assert!(it.is_dir);
    assert_eq!((it.files, it.dirs, it.logical, it.freed), (2, 1, 300, 300));
    // `lib\b.js` = 8 UTF-16 units.
    assert_eq!(it.subtree_rel_len, Some(8));
}

#[test]
fn folder_with_anything_blocked_inside_is_rejected_with_the_blocker() {
    let s = scan();
    for (folder, cause) in [
        ("Users/Me/cloudy", ExcludeReason::CloudPlaceholder),
        ("Users/Me/linky", ExcludeReason::Link),
    ] {
        let id = s.find(folder);
        let o = select(&s.ctx(), &manual(&[id]));
        assert!(o.items.is_empty());
        let e = &o.excluded[0];
        assert_eq!(e.reason, ExcludeReason::FolderNotActionable);
        assert_eq!(e.blocker.as_ref().unwrap().reason, cause, "{folder}");
        // Files inside may still be picked one by one.
        let ok = s.find(&format!("{folder}/ok.txt"));
        assert_eq!(select(&s.ctx(), &manual(&[id, ok])).items.len(), 1);
    }
}

#[test]
fn folder_containing_a_hardlink_with_a_denied_name_is_rejected() {
    let tree = dir(
        "",
        [
            dir("Windows", [hardlink("w.dll", 5, 9)]),
            dir("Users", [dir("Me", [dir("d", [hardlink("w.dll", 5, 9)])])]),
        ],
    );
    let s = TestScan::new(tree);
    let o = select(&s.ctx(), &manual(&[s.find("Users/Me/d")]));
    let b = o.excluded[0].blocker.as_ref().unwrap();
    assert_eq!(b.reason, ExcludeReason::Denied);
}

#[test]
fn removed_nodes_cannot_be_selected_again() {
    let s = scan();
    let nm = s.find("Users/Me/proj/node_modules");
    s.removed.insert_all([nm]);
    let a = s.find("Users/Me/proj/node_modules/a.js");
    let o = select(&s.ctx(), &manual(&[a]));
    assert_eq!(excluded_reason(&o, a), ExcludeReason::AlreadyRemoved);
    let proj = s.find("Users/Me/proj");
    let o = select(&s.ctx(), &manual(&[proj]));
    assert_eq!(
        o.excluded[0].blocker.as_ref().unwrap().reason,
        ExcludeReason::AlreadyRemoved
    );
    assert!(s.removed.is_removed(s.tree.table(), a));
}

// ---------------------------------------------------------------------------------------------
// Preview
// ---------------------------------------------------------------------------------------------

#[test]
fn preview_counts_freed_bytes_hardlink_aware() {
    let tree = dir(
        "",
        [dir(
            "Users",
            [dir(
                "Me",
                [
                    file("a.tmp", 10),
                    hardlink("p1.tmp", 9, 20),
                    hardlink("p2.tmp", 9, 20),
                ],
            )],
        )],
    );
    let s = TestScan::new(tree);
    let sel = Selection {
        nodes: vec![],
        rules: vec!["t.tmp".into()],
    };
    let p = preview(&s.ctx(), &sel, &good_bin(), opts(false));
    assert_eq!(p.summary.items, 3);
    assert_eq!(p.summary.freed_when_emptied, 10);
    assert_eq!(p.summary.hardlinked_items, 2);
    assert!(
        p.summary
            .warnings
            .contains(&PreviewWarning::Hardlinks { items: 2 })
    );
    assert!(
        p.summary
            .warnings
            .contains(&PreviewWarning::RecycleFreesAfterEmptying)
    );
    assert!(!p.summary.permanent_delete_offered);
    assert!(p.summary.bulk.is_none());
}

#[test]
fn preview_offers_permanent_delete_only_for_non_recyclable_items() {
    let s = scan();
    let x = s.find("Users/Me/x.tmp");
    // Unknown bin facts: not recyclable.
    let p = preview(&s.ctx(), &manual(&[x]), &MockRecycleBin::new(), opts(false));
    assert!(p.summary.permanent_delete_offered);
    assert_eq!(
        p.items[0].recyclability,
        Recyclability::NotRecyclable(NotRecyclableReason::UnsupportedDrive)
    );
    assert_eq!(p.rows(PreviewFilter::NotRecyclable, 0, 10).total, 1);
    assert_eq!(p.rows(PreviewFilter::Recyclable, 0, 10).total, 0);
    assert!(
        p.summary
            .warnings
            .contains(&PreviewWarning::PermanentDeleteIrreversible)
    );
}

#[test]
fn bulk_confirmation_by_count_or_bytes() {
    let s = scan();
    let x = s.find("Users/Me/x.tmp");
    let y = s.find("Users/Me/y.tmp");
    let bulk = BulkThresholds {
        count: 1,
        bytes: 1 << 40,
    };
    let p = preview(
        &s.ctx(),
        &manual(&[x, y]),
        &good_bin(),
        PreviewOptions {
            bulk: &bulk,
            dry_run: false,
        },
    );
    let b = p.summary.bulk.as_ref().unwrap();
    assert_eq!(b.expected, "2");
    assert!(b.count_exceeded && !b.bytes_exceeded);
    let bulk = BulkThresholds {
        count: 100,
        bytes: 100,
    };
    let p = preview(
        &s.ctx(),
        &manual(&[x, y]),
        &good_bin(),
        PreviewOptions {
            bulk: &bulk,
            dry_run: false,
        },
    );
    assert!(p.summary.bulk.as_ref().unwrap().bytes_exceeded);
}

#[test]
fn confirmation_normalization() {
    assert_eq!(normalize_confirmation(" 1,234 "), "1234");
    assert_eq!(normalize_confirmation("１２３４"), "1234");
    assert_eq!(normalize_confirmation("1.234"), "1234");
    assert_eq!(normalize_confirmation("12a"), "12a");
}

// ---------------------------------------------------------------------------------------------
// Re-validation
// ---------------------------------------------------------------------------------------------

fn revalidate_one(s: &TestScan, path: &str, fs: &MockFs) -> Result<(), RevalidationFailure> {
    let id = s.find(path);
    let o = select(&s.ctx(), &manual(&[id]));
    assert_eq!(o.items.len(), 1, "{path}: {:?}", o.excluded);
    revalidate_item(&s.ctx(), &o.items[0], fs, &CancelToken::new())
}

fn skip(c: SkipCode) -> Result<(), RevalidationFailure> {
    Err(RevalidationFailure::Skip(c))
}

#[test]
fn unchanged_items_pass() {
    let s = scan();
    let fs = MockFs::from_scan(&s.ctx());
    assert_eq!(revalidate_one(&s, "Users/Me/x.tmp", &fs), Ok(()));
    assert_eq!(revalidate_one(&s, "Users/Me/proj", &fs), Ok(()));
    // Two names, both allowed.
    assert_eq!(revalidate_one(&s, "Users/Me/pair1.txt", &fs), Ok(()));
}

#[test]
fn changed_files_are_skipped() {
    let s = scan();
    let p = r"Users\Me\x.tmp";
    type Change = fn(&mut Observed);
    let cases: [(Change, SkipCode); 9] = [
        (|o| o.size += 1, SkipCode::SizeChanged),
        (|o| o.modified += 1, SkipCode::ModifiedChanged),
        (|o| o.fs_id = Some(FsId(12345)), SkipCode::IdentityChanged),
        (|o| o.fs_id = None, SkipCode::IdentityUnknown),
        (|o| o.volume_serial = Some(0x9999), SkipCode::VolumeChanged),
        (
            |o| o.attrs |= FileAttrs::RECALL_ON_DATA_ACCESS,
            SkipCode::CloudPlaceholder,
        ),
        (
            |o| {
                o.reparse_tag = ReparseTag::CLOUD;
                o.attrs |= FileAttrs::REPARSE_POINT;
            },
            SkipCode::CloudPlaceholder,
        ),
        (
            |o| o.final_path = Some(TestScan::path("Windows/x.tmp")),
            SkipCode::PathChanged,
        ),
        (|o| o.link_count = None, SkipCode::LinkCountUnknown),
    ];
    for (change, code) in cases {
        let fs = MockFs::from_scan(&s.ctx());
        fs.change(p, change);
        assert_eq!(revalidate_one(&s, "Users/Me/x.tmp", &fs), skip(code));
    }
    let fs = MockFs::from_scan(&s.ctx());
    fs.remove(p);
    assert_eq!(
        revalidate_one(&s, "Users/Me/x.tmp", &fs),
        skip(SkipCode::Missing)
    );
    fs.set_volume_gone(true);
    assert_eq!(
        revalidate_one(&s, "Users/Me/y.tmp", &fs),
        Err(RevalidationFailure::VolumeGone)
    );
}

use crate::model::FsId;

#[test]
fn folder_replaced_by_a_junction_is_rejected() {
    let s = scan();
    let fs = MockFs::from_scan(&s.ctx());
    fs.change(r"Users\Me\proj\node_modules", |o| {
        o.reparse_tag = ReparseTag::MOUNT_POINT;
        o.attrs |= FileAttrs::REPARSE_POINT;
        o.final_path = Some(TestScan::path(r"Users/Me/proj/node_modules"));
    });
    assert_eq!(
        revalidate_one(&s, "Users/Me/proj/node_modules", &fs),
        skip(SkipCode::ReparseChanged)
    );
    // A folder below the item swapped for a junction is caught by the subtree walk.
    let fs = MockFs::from_scan(&s.ctx());
    fs.change(r"Users\Me\proj\node_modules\lib", |o| {
        o.reparse_tag = ReparseTag::MOUNT_POINT;
        o.attrs |= FileAttrs::REPARSE_POINT;
    });
    assert_eq!(
        revalidate_one(&s, "Users/Me/proj", &fs),
        skip(SkipCode::ReparseChanged)
    );
    // A folder above the item swapped: the final path leads elsewhere.
    let fs = MockFs::from_scan(&s.ctx());
    fs.change(r"Users\Me\proj\node_modules", |o| {
        o.final_path = Some(TestScan::path("Windows/System32/node_modules"));
    });
    assert_eq!(
        revalidate_one(&s, "Users/Me/proj/node_modules", &fs),
        skip(SkipCode::PathChanged)
    );
}

#[test]
fn folder_contents_changed_since_the_scan() {
    let s = scan();
    let fs = MockFs::from_scan(&s.ctx());
    fs.add_to_listing(r"Users\Me\proj\node_modules\lib", "new.js");
    assert_eq!(
        revalidate_one(&s, "Users/Me/proj", &fs),
        skip(SkipCode::ContentsChanged)
    );
    let fs = MockFs::from_scan(&s.ctx());
    fs.change(r"Users\Me\proj\node_modules\lib\b.js", |o| o.size = 1);
    assert_eq!(
        revalidate_one(&s, "Users/Me/proj", &fs),
        skip(SkipCode::SizeChanged)
    );
    let fs = MockFs::from_scan(&s.ctx());
    fs.remove(r"Users\Me\proj\main.rs");
    assert_eq!(
        revalidate_one(&s, "Users/Me/proj", &fs),
        skip(SkipCode::ContentsChanged)
    );
}

#[test]
fn walk_scan_hardlink_with_a_denied_name_is_rejected_at_revalidation() {
    // Walk scan (no stable ids, no link counts): the tree does not know the other name.
    let tree = dir(
        "",
        [dir(
            "Users",
            [dir("Me", [file("h.tmp", 40), dir("d", [file("i.tmp", 4)])])],
        )],
    );
    let s = TestScan::with(tree, false, vec![], mock::TEST_RULES);
    let fs = MockFs::from_scan(&s.ctx());
    let denied = || {
        Ok(vec![
            TestScan::path("Users/Me/h.tmp"),
            TestScan::path("Windows/System32/h.dll"),
        ])
    };
    fs.change(r"Users\Me\h.tmp", |o| o.link_count = Some(2));
    fs.set_hardlink_names(r"Users\Me\h.tmp", denied());
    assert_eq!(
        revalidate_one(&s, "Users/Me/h.tmp", &fs),
        skip(SkipCode::HardlinkDenied)
    );
    fs.change(r"Users\Me\d\i.tmp", |o| o.link_count = Some(2));
    fs.set_hardlink_names(r"Users\Me\d\i.tmp", denied());
    assert_eq!(
        revalidate_one(&s, "Users/Me/d", &fs),
        skip(SkipCode::HardlinkDenied)
    );
    fs.set_hardlink_names(r"Users\Me\h.tmp", Err(ObserveError::AccessDenied));
    assert_eq!(
        revalidate_one(&s, "Users/Me/h.tmp", &fs),
        skip(SkipCode::HardlinkNamesUnavailable)
    );
    fs.set_hardlink_names(
        r"Users\Me\h.tmp",
        Ok(vec![
            TestScan::path("Users/Me/h.tmp"),
            TestScan::path("Users/Me/Sync/h.tmp"),
        ]),
    );
    let s2 = TestScan::with(
        dir(
            "",
            [dir(
                "Users",
                [dir("Me", [file("h.tmp", 40), dir("Sync", [])])],
            )],
        ),
        false,
        vec![sync_root()],
        mock::TEST_RULES,
    );
    let fs2 = MockFs::from_scan(&s2.ctx());
    fs2.change(r"Users\Me\h.tmp", |o| o.link_count = Some(2));
    fs2.set_hardlink_names(
        r"Users\Me\h.tmp",
        Ok(vec![
            TestScan::path("Users/Me/h.tmp"),
            TestScan::path("Users/Me/Sync/h.tmp"),
        ]),
    );
    assert_eq!(
        revalidate_one(&s2, "Users/Me/h.tmp", &fs2),
        skip(SkipCode::SyncFolder)
    );
}

// ---------------------------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------------------------

fn tmp_scan(n: usize) -> TestScan {
    let files: Vec<MockNode> = (0..n).map(|i| file(format!("f{i:05}.tmp"), 1)).collect();
    TestScan::new(dir("", [dir("Users", [dir("Me", [dir("t", files)])])]))
}

fn all_tmp() -> Selection {
    Selection {
        nodes: vec![],
        rules: vec!["t.tmp".into()],
    }
}

fn recycle_calls(b: &MockRecycleBin) -> Vec<Vec<PathBuf>> {
    b.calls()
        .into_iter()
        .filter_map(|c| match c {
            MockCall::Recycle(v) => Some(v),
            _ => None,
        })
        .collect()
}

#[test]
fn recycles_in_batches_and_journals_everything() {
    let s = tmp_scan(BATCH_MAX_ITEMS + 5);
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    fs.set_free(&[100, 2000]);
    let env = Env::new();
    let o = ExecuteOptions {
        typed_confirmation: p.summary.bulk.as_ref().map(|b| b.expected.clone()),
        ..real()
    };
    let mut seen = Vec::new();
    let r = execute(
        &s.ctx(),
        &p,
        &o,
        Platform {
            bin: &bin,
            fs: &fs,
            space: &fs,
        },
        &env.journal(),
        &CancelToken::new(),
        &mut |pr| seen.push(*pr),
    )
    .unwrap();
    assert_eq!(recycle_calls(&bin).len(), 2);
    assert_eq!(r.summary.status, ExecStatus::Completed);
    assert_eq!(r.summary.succeeded.items as usize, BATCH_MAX_ITEMS + 5);
    assert_eq!(r.removed.len(), BATCH_MAX_ITEMS + 5);
    assert!(r.summary.recycled_needs_emptying && r.summary.journal_complete);
    assert_eq!(r.summary.space[0].before, Some(100));
    assert_eq!(r.summary.space[0].after, Some(2000));
    assert_eq!(seen.len(), 3);
    assert_eq!(seen.last().unwrap().batch, 2);
    let idx = env.index();
    let op = &idx.operations[0];
    assert!(!op.is_incomplete());
    assert_eq!(op.items.len(), BATCH_MAX_ITEMS + 5);
    assert!(op.end.is_some());
    assert!(
        op.items[0]
            .intent
            .canonical
            .as_deref()
            .unwrap()
            .contains("Volume{")
    );
}

/// Asserts, at every executor call, that each item's intent is durably in the journal and has
/// no result yet.
struct CheckingBin {
    inner: MockRecycleBin,
    dir: PathBuf,
    calls: AtomicUsize,
}

impl CheckingBin {
    fn check(&self, items: &[BatchItem]) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let idx = JournalIndex::load(&self.dir);
        let op = &idx.operations[0];
        for p in items.iter().map(|i| &i.path) {
            let e = op
                .items
                .iter()
                .find(|i| Path::new(&i.intent.path) == p)
                .unwrap_or_else(|| panic!("no intent for {p:?}"));
            assert!(e.outcome.is_none(), "result written before execution");
        }
    }
}

impl RecycleBin for CheckingBin {
    fn volume_bin(&self, volume: &str) -> VolumeBin {
        self.inner.volume_bin(volume)
    }
    fn recycle(&self, items: &[BatchItem], cancel: &CancelToken) -> BatchReport {
        self.check(items);
        self.inner.recycle(items, cancel)
    }
    fn delete_permanently(
        &self,
        items: &[BatchItem],
        consent: PermanentDeleteConsent,
        cancel: &CancelToken,
    ) -> BatchReport {
        self.check(items);
        self.inner.delete_permanently(items, consent, cancel)
    }
    fn restore(
        &self,
        id: &str,
        original: &Path,
        check: &RestoreCheck<'_>,
    ) -> Result<PathBuf, RestoreError> {
        self.inner.restore(id, original, check)
    }
}

#[test]
fn intent_is_durable_before_the_executor_runs() {
    let s = scan();
    let env = Env::new();
    let bin = CheckingBin {
        inner: good_bin(),
        dir: env.dir.path().to_path_buf(),
        calls: AtomicUsize::new(0),
    };
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(bin.calls.load(Ordering::SeqCst), 1);
    assert_eq!(r.summary.succeeded.items, 2);
}

#[test]
fn dry_run_never_calls_the_executor() {
    let s = scan();
    let bin = good_bin();
    let mut sel = all_tmp();
    sel.nodes.push(s.find("Users/Me/proj").0);
    let p = preview(&s.ctx(), &sel, &bin, opts(true));
    assert!(p.summary.warnings.contains(&PreviewWarning::DryRun));
    let fs = MockFs::from_scan(&s.ctx());
    let env = Env::new();
    // Even with consent and a non-dry-run request now: the preview was a dry run.
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert!(
        bin.calls()
            .iter()
            .all(|c| matches!(c, MockCall::VolumeBin(_)))
    );
    assert_eq!(r.summary.simulated.items, 3);
    assert!(r.removed.is_empty());
    assert!(r.summary.dry_run);
    let op = &env.index().operations[0];
    assert!(op.dry_run);
    assert!(
        op.items
            .iter()
            .all(|i| i.outcome == Some(Outcome::Simulated))
    );

    // Dry run requested at execution time also wins over a real preview.
    let p = preview(&s.ctx(), &sel, &bin, opts(false));
    let o = ExecuteOptions {
        dry_run: true,
        ..real()
    };
    let r = run(&s, &p, &o, &bin, &fs, &env.journal(), &CancelToken::new()).unwrap();
    assert_eq!(r.summary.simulated.items, 3);
    assert!(recycle_calls(&bin).is_empty());
}

#[test]
fn dry_run_with_permanent_consent_deletes_nothing() {
    let s = scan();
    let bin = MockRecycleBin::new(); // nothing recyclable
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(true));
    let fs = MockFs::from_scan(&s.ctx());
    let o = ExecuteOptions {
        permanent_delete: Some(PermanentDeleteConsent::granted_for_this_operation()),
        ..real()
    };
    let r = run(
        &s,
        &p,
        &o,
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert!(bin.deleted().is_empty());
    assert_eq!(r.summary.simulated.items, 2);
}

#[test]
fn changed_items_are_skipped_and_journaled() {
    let s = scan();
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    fs.change(r"Users\Me\x.tmp", |o| o.size = 1);
    let env = Env::new();
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(bin.recycled(), vec![PathBuf::from(r"Users\Me\y.tmp")]);
    assert_eq!(r.summary.skipped.items, 1);
    assert_eq!(r.summary.skipped_by_reason[0].reason, "sizeChanged");
    let op = &env.index().operations[0];
    assert_eq!(op.items.len(), 2);
    assert!(op.items.iter().any(|i| matches!(
        &i.outcome,
        Some(Outcome::Skipped { reason }) if reason == "sizeChanged"
    )));
}

#[test]
fn non_recyclable_items_need_per_operation_consent() {
    let s = scan();
    let bin = MockRecycleBin::new();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let env = Env::new();
    // Without consent: skipped, nothing deleted, but journaled as skipped (audit trail).
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(r.summary.status, ExecStatus::Completed);
    assert_eq!(r.summary.skipped.items, 2);
    assert!(r.items.iter().all(|i| i.journaled));
    assert!(bin.deleted().is_empty() && bin.recycled().is_empty());
    assert!(
        bin.calls()
            .iter()
            .all(|c| matches!(c, MockCall::VolumeBin(_)))
    );
    let idx = env.index();
    assert_eq!(idx.operations.len(), 1);
    let op = &idx.operations[0];
    assert_eq!(op.kind, ActionKind::Recycle);
    assert!(!op.is_incomplete() && op.end.is_some());
    assert_eq!(op.items.len(), 2);
    assert!(op.items.iter().all(|i| matches!(
        &i.outcome,
        Some(Outcome::Skipped { reason }) if reason == "notRecyclable"
    )));
    // With consent: deleted permanently.
    let o = ExecuteOptions {
        permanent_delete: Some(PermanentDeleteConsent::granted_for_this_operation()),
        ..real()
    };
    let r = run(&s, &p, &o, &bin, &fs, &env.journal(), &CancelToken::new()).unwrap();
    assert_eq!(bin.deleted().len(), 2);
    assert_eq!(r.summary.deleted_permanently.items, 2);
    assert!(!r.summary.recycled_needs_emptying);
    let idx = env.index();
    let op = idx
        .operations
        .iter()
        .find(|o| o.id == r.summary.operation.clone().unwrap())
        .unwrap();
    // A permanent-delete-only operation is recorded as such (not as `recycle`).
    assert_eq!(op.kind, ActionKind::PermanentDelete);
    assert!(
        op.items
            .iter()
            .all(|i| i.intent.action == ActionKind::PermanentDelete)
    );
    assert_eq!(
        idx.summary(&op.id).unwrap().deleted_permanently.count,
        2,
        "history counts them as deleted permanently"
    );
}

#[test]
fn permanent_consent_is_refused_when_not_offered() {
    let s = scan();
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let o = ExecuteOptions {
        permanent_delete: Some(PermanentDeleteConsent::granted_for_this_operation()),
        ..real()
    };
    let fs = MockFs::from_scan(&s.ctx());
    let e = run(
        &s,
        &p,
        &o,
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    );
    assert!(matches!(e, Err(ExecuteError::PermanentDeleteNotOffered)));
    assert!(bin.deleted().is_empty());
}

#[test]
fn recyclability_is_rechecked_per_batch() {
    let s = scan();
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let mut full = bin.volume_bin(TEST_VOLUME);
    full.used = full.capacity;
    bin.set_bin(full);
    let fs = MockFs::from_scan(&s.ctx());
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert!(bin.recycled().is_empty());
    assert_eq!(r.summary.skipped_by_reason[0].reason, "notRecyclable");
}

#[test]
fn bulk_confirmation_is_enforced() {
    let s = tmp_scan(1001);
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    assert_eq!(p.summary.bulk.as_ref().unwrap().expected, "1001");
    let fs = MockFs::from_scan(&s.ctx());
    let env = Env::new();
    let e = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    );
    assert!(matches!(e, Err(ExecuteError::ConfirmationRequired)));
    let wrong = ExecuteOptions {
        typed_confirmation: Some("1000".into()),
        ..real()
    };
    let e = run(
        &s,
        &p,
        &wrong,
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    );
    assert!(matches!(e, Err(ExecuteError::ConfirmationMismatch)));
    assert!(recycle_calls(&bin).is_empty());
    assert!(env.index().operations.is_empty());
    let ok = ExecuteOptions {
        typed_confirmation: Some("1,001".into()),
        ..real()
    };
    let r = run(&s, &p, &ok, &bin, &fs, &env.journal(), &CancelToken::new()).unwrap();
    assert_eq!(r.summary.succeeded.items, 1001);
}

#[test]
fn journal_failure_at_begin_executes_nothing() {
    let s = scan();
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let j = Env::new().journal();
    j.fail_at(JournalFault::Begin);
    let e = run(&s, &p, &real(), &bin, &fs, &j, &CancelToken::new());
    assert!(matches!(e, Err(ExecuteError::Journal(_))));
    assert!(recycle_calls(&bin).is_empty());
}

#[test]
fn journal_failure_on_intents_aborts_before_execution() {
    let s = scan();
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let env = Env::new();
    let j = env.journal();
    j.fail_at(JournalFault::Intents(0));
    let r = run(&s, &p, &real(), &bin, &fs, &j, &CancelToken::new()).unwrap();
    assert!(recycle_calls(&bin).is_empty());
    assert_eq!(r.summary.stop, Some(StopCause::JournalFailed));
    assert_eq!(r.summary.status, ExecStatus::Aborted);
    assert_eq!(r.summary.not_run.items, 2);
    assert!(r.removed.is_empty());
}

#[test]
fn journal_failure_on_results_stops_and_leaves_the_batch_incomplete() {
    let s = tmp_scan(BATCH_MAX_ITEMS + 1);
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let env = Env::new();
    let j = env.journal();
    j.fail_at(JournalFault::Results(0));
    let o = ExecuteOptions {
        typed_confirmation: Some("1001".into()),
        ..real()
    };
    let r = run(&s, &p, &o, &bin, &fs, &j, &CancelToken::new()).unwrap();
    assert_eq!(recycle_calls(&bin).len(), 1);
    assert_eq!(r.summary.stop, Some(StopCause::JournalFailed));
    assert!(!r.summary.journal_complete);
    assert_eq!(r.summary.not_run.items, 1);
    assert_eq!(r.summary.succeeded.items as usize, BATCH_MAX_ITEMS);
    let op = &env.index().operations[0];
    assert!(op.is_incomplete());
    assert!(op.end.is_none());
}

#[test]
fn cancel_between_batches() {
    let s = tmp_scan(BATCH_MAX_ITEMS + 3);
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let cancel = CancelToken::new();
    let o = ExecuteOptions {
        typed_confirmation: p.summary.bulk.as_ref().map(|b| b.expected.clone()),
        ..real()
    };
    let env = Env::new();
    let c2 = cancel.clone();
    let r = execute(
        &s.ctx(),
        &p,
        &o,
        Platform {
            bin: &bin,
            fs: &fs,
            space: &fs,
        },
        &env.journal(),
        &cancel,
        &mut |pr| {
            if pr.batch == 1 {
                c2.cancel();
            }
        },
    )
    .unwrap();
    assert_eq!(recycle_calls(&bin).len(), 1);
    assert_eq!(r.summary.status, ExecStatus::Cancelled);
    assert_eq!(r.summary.not_run.items, 3);
    assert!(r.items.iter().any(|i| i.outcome
        == Outcome::NotRun {
            reason: NotRunReason::Cancelled
        }));
    let op = &env.index().operations[0];
    assert!(!op.is_incomplete());
    assert_eq!(op.end.unwrap().1, crate::journal::EndStatus::Cancelled);
}

#[test]
fn cancel_inside_the_executor_is_passed_through() {
    let s = scan();
    let bin = good_bin();
    bin.script(r"Users\Me\y.tmp", MockAction::CancelBefore);
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(r.summary.succeeded.items, 1);
    assert_eq!(r.summary.not_run.items, 1);
    assert_eq!(r.summary.status, ExecStatus::Cancelled);
}

#[test]
fn volume_gone_stops_remaining_batches() {
    // During re-validation: nothing runs.
    let s = scan();
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    fs.set_volume_gone(true);
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(r.summary.stop, Some(StopCause::VolumeGone));
    assert!(recycle_calls(&bin).is_empty());
    assert_eq!(r.summary.not_run.items, 2);

    // During execution: the executor reports it; later batches never start.
    let s = tmp_scan(BATCH_MAX_ITEMS + 2);
    let bin = good_bin();
    bin.script(r"Users\Me\t\f00003.tmp", MockAction::VolumeGone);
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let o = ExecuteOptions {
        typed_confirmation: p.summary.bulk.as_ref().map(|b| b.expected.clone()),
        ..real()
    };
    let r = run(
        &s,
        &p,
        &o,
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(recycle_calls(&bin).len(), 1);
    assert_eq!(r.summary.stop, Some(StopCause::VolumeGone));
    assert_eq!(r.summary.failed.items, 1);
    assert_eq!(r.summary.not_run.items as usize, BATCH_MAX_ITEMS + 2 - 4);
}

#[test]
fn refusal_stops_the_operation() {
    let s = scan();
    let bin = good_bin();
    bin.script(r"Users\Me\x.tmp", MockAction::Refuse);
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(r.summary.stop, Some(StopCause::Refused));
    assert!(bin.recycled().is_empty());
}

#[test]
fn stale_preview_is_refused() {
    let s = scan();
    let other = tmp_scan(3);
    let bin = good_bin();
    let p = preview(&other.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let e = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    );
    assert!(matches!(e, Err(ExecuteError::StalePreview)));
}

#[test]
fn folder_items_are_recycled_whole() {
    let s = scan();
    let bin = good_bin();
    let nm = s.find("Users/Me/proj/node_modules");
    let p = preview(&s.ctx(), &manual(&[nm]), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(
        bin.recycled(),
        vec![PathBuf::from(r"Users\Me\proj\node_modules")]
    );
    s.removed.insert_all(r.removed.iter().copied());
    let b = s.find("Users/Me/proj/node_modules/lib/b.js");
    assert!(s.removed.is_removed(s.tree.table(), b));
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    );
    // The same preview again: re-validation still sees the mock disk unchanged, but a fresh
    // preview refuses the removed node.
    assert!(r.is_ok());
    let again = preview(&s.ctx(), &manual(&[nm]), &bin, opts(false));
    assert_eq!(again.excluded[0].reason, ExcludeReason::AlreadyRemoved);
}

#[test]
fn result_rows_are_paged_and_filtered() {
    let s = scan();
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    fs.change(r"Users\Me\x.tmp", |o| o.size = 1);
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &Env::new().journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(r.rows(ResultFilter::All, 0, 10).total, 2);
    assert_eq!(
        r.rows(ResultFilter::Skipped, 0, 10).items[0].path,
        r"Users\Me\x.tmp"
    );
    assert_eq!(r.rows(ResultFilter::Succeeded, 1, 10).items.len(), 0);
}

// ---------------------------------------------------------------------------------------------
// Review R3 regressions
// ---------------------------------------------------------------------------------------------

/// H1: names Win32 path normalization or the shell would alter are never acted on: `foo.`
/// would be recycled (or deleted) as its sibling `foo`.
#[test]
fn names_win32_would_alter_are_excluded() {
    let s = TestScan::new(dir(
        "",
        [dir(
            "Users",
            [dir(
                "Me",
                [
                    file("foo.tmp", 1),
                    file("foo.tmp.", 2),
                    file("bar.tmp ", 3),
                    file("CON.tmp", 4),
                    file("nul", 5),
                    dir("dot.", [file("in.tmp", 6)]),
                    dir("holder", [file("ok.tmp", 7), file("COM1", 8)]),
                    dir("fine", [file("ok.tmp", 9)]),
                ],
            )],
        )],
    ));
    let picks = [
        "Users/Me/foo.tmp.",
        "Users/Me/bar.tmp ",
        "Users/Me/CON.tmp",
        "Users/Me/nul",
        "Users/Me/dot./in.tmp",
        "Users/Me/dot.",
    ];
    let o = select(
        &s.ctx(),
        &manual(&picks.iter().map(|p| s.find(p)).collect::<Vec<_>>()),
    );
    assert!(o.items.is_empty(), "{:?}", o.items);
    for p in picks {
        assert_eq!(
            excluded_reason(&o, s.find(p)),
            ExcludeReason::UnsupportedName,
            "{p}"
        );
    }
    // A folder with such a name inside is rejected as a whole, with the blocker.
    let holder = s.find("Users/Me/holder");
    let o = select(&s.ctx(), &manual(&[holder, s.find("Users/Me/fine")]));
    assert_eq!(o.items.len(), 1);
    let e = o.excluded.iter().find(|e| e.node == holder.0).unwrap();
    assert_eq!(e.reason, ExcludeReason::FolderNotActionable);
    assert_eq!(
        e.blocker.as_ref().unwrap().reason,
        ExcludeReason::UnsupportedName
    );
    // The rule selection never takes them either; the regular sibling is taken.
    let o = select(&s.ctx(), &all_tmp());
    let taken: Vec<&str> = o.items.iter().map(|i| i.path.as_str()).collect();
    assert!(taken.contains(&r"Users\Me\foo.tmp"), "{taken:?}");
    assert!(
        taken
            .iter()
            .all(|p| !p.ends_with('.') && !p.ends_with(' ') && !p.contains("CON")),
        "{taken:?}"
    );
}

/// L6: the selection's own denylist re-check uses every name of the file known in the tree,
/// also when the selected row is an extra hardlink name (which knows only its own name), even
/// if the classification were wrong.
#[test]
fn every_tree_name_of_a_hardlink_is_rechecked_at_selection() {
    // The denied name comes first in scan order, so it is the owner row and the allowed
    // name is the extra row that only knows itself.
    let tree = dir(
        "",
        [
            dir("data", [dir("apps", [hardlink("h.tmp", 5, 10)])]),
            dir("zz", [dir("proj", [hardlink("h.tmp", 5, 10)])]),
        ],
    );
    // Classified with a denylist that does not know `data/apps` ...
    let mut s = TestScan::build(
        tree,
        true,
        vec![],
        mock::TEST_RULES,
        &TestScan::locations(),
        &[],
    );
    let a = s.find("zz/proj/h.tmp");
    let b = s.find("data/apps/h.tmp");
    assert!(
        s.tree.link_owner(a).is_some() || s.tree.link_owner(b).is_some(),
        "one row is an extra hardlink name"
    );
    let o = select(&s.ctx(), &manual(&[a, b]));
    assert_eq!(o.items.len(), 2, "lenient denylist: both names pass");
    // ... while the pipeline's denylist (as at execution) denies it as a program folder:
    // both rows are refused, whichever of them is the extra name.
    let strict = SystemLocations {
        additional_program_files: vec![TestScan::path("data/apps")],
        ..TestScan::locations()
    };
    s.denylist = crate::denylist::Denylist::new(&strict);
    let o = select(&s.ctx(), &manual(&[a, b]));
    assert!(o.items.is_empty(), "{:?}", o.items);
    for id in [a, b] {
        assert_eq!(excluded_reason(&o, id), ExcludeReason::Denied);
    }
}

fn discovery_warning() -> crate::cloud::DiscoveryWarning {
    crate::cloud::DiscoveryWarning {
        source: SyncRootSource::DropboxInfo,
        message: "info.json unreadable".into(),
    }
}

/// M3: with incomplete sync-folder discovery the preview shows a blocking warning and only a
/// dry run executes.
#[test]
fn incomplete_sync_discovery_blocks_execution() {
    let s = TestScan::build(
        fixture(),
        true,
        vec![sync_root()],
        mock::TEST_RULES,
        &TestScan::locations(),
        &[discovery_warning()],
    );
    let bin = good_bin();
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    assert!(p.summary.sync_discovery_incomplete);
    assert!(
        p.summary
            .warnings
            .contains(&PreviewWarning::SyncDiscoveryIncomplete {
                sources: vec![SyncRootSource::DropboxInfo]
            })
    );
    let fs = MockFs::from_scan(&s.ctx());
    let env = Env::new();
    assert!(matches!(
        check_execute(&p, &real()),
        Err(ExecuteError::SyncDiscoveryIncomplete)
    ));
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    );
    assert!(matches!(r, Err(ExecuteError::SyncDiscoveryIncomplete)));
    assert_eq!(
        ExecuteError::SyncDiscoveryIncomplete.code(),
        "actions.syncDiscoveryIncomplete"
    );
    // Even a preview computed without the flag cannot run on such a scan.
    let mut forged = p.clone();
    forged.summary.sync_discovery_incomplete = false;
    let r = run(
        &s,
        &forged,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    );
    assert!(matches!(r, Err(ExecuteError::SyncDiscoveryIncomplete)));
    assert!(bin.recycled().is_empty() && bin.deleted().is_empty());
    assert!(env.index().operations.is_empty());
    // A dry run is allowed (it changes nothing).
    let dry = ExecuteOptions {
        dry_run: true,
        ..real()
    };
    let r = run(&s, &p, &dry, &bin, &fs, &env.journal(), &CancelToken::new()).unwrap();
    assert!(r.summary.dry_run && r.summary.simulated.items > 0);
    assert!(bin.recycled().is_empty());
}

/// M1: every item reaches the executor with its scan-time identity; an item that changed
/// between re-validation and the action is skipped by the executor and not reported removed.
#[test]
fn executor_gets_identities_and_late_changes_are_skipped() {
    let s = scan();
    let bin = good_bin();
    bin.script(
        r"Users\Me\x.tmp",
        MockAction::ChangedBeforeAction(SkipCode::IdentityChanged),
    );
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let env = Env::new();
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    )
    .unwrap();
    let ids = bin.identities();
    assert_eq!(ids.len(), 2);
    for (path, id) in &ids {
        let id = id.as_ref().expect("identity");
        let node = s.find(&path.to_string_lossy().replace('\\', "/"));
        assert_eq!(
            id.canonical,
            crate::canon::node_path(s.tree.table(), &s.root, node)
        );
        assert_eq!(id.expected, Expected::of(s.tree.table(), node));
        assert_eq!(id.volume_serial, s.tree.volume().serial);
    }
    let x = r
        .items
        .iter()
        .find(|i| i.path == r"Users\Me\x.tmp")
        .unwrap();
    assert_eq!(
        x.outcome,
        Outcome::Skipped {
            reason: "identityChanged".into()
        }
    );
    assert!(!r.removed.contains(&NodeId(x.node)));
    assert_eq!(r.summary.status, ExecStatus::Completed);
    assert_eq!(r.summary.succeeded.items, 1);
}

/// M2: an item the OS deleted instead of recycling counts as deleted permanently (not as
/// recycled), and the journal marks it.
#[test]
fn deleted_instead_of_recycled_is_reported_as_permanent() {
    let s = scan();
    let bin = good_bin();
    bin.script(r"Users\Me\x.tmp", MockAction::DeletedNotRecycled);
    bin.script(r"Users\Me\y.tmp", MockAction::DeletedNotRecycled);
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let env = Env::new();
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    )
    .unwrap();
    assert_eq!(r.summary.succeeded.items, 2);
    assert_eq!(r.summary.deleted_permanently.items, 2);
    assert_eq!(r.summary.deleted_not_recycled.items, 2);
    assert!(
        !r.summary.recycled_needs_emptying,
        "nothing went to the Recycle Bin"
    );
    assert_eq!(r.removed.len(), 2);
    let idx = env.index();
    let op = &idx.operations[0];
    assert!(op.items.iter().all(|i| {
        i.outcome
            .as_ref()
            .is_some_and(Outcome::is_deleted_not_recycled)
    }));
    let sum = idx.summary(&op.id).unwrap();
    assert_eq!(sum.deleted_not_recycled.count, 2);
    assert_eq!(sum.deleted_permanently.count, 2);
    assert_eq!(sum.restorable, 0);
}

/// G1, G2: the space change carries the mount path, and failures get a short reason key.
#[test]
fn space_has_a_mount_path_and_failures_a_reason() {
    let s = scan();
    let bin = good_bin();
    bin.script(r"Users\Me\x.tmp", MockAction::Fail(0x8007_0020));
    bin.script(r"Users\Me\y.tmp", MockAction::Fail(0x8000_4005));
    let p = preview(&s.ctx(), &all_tmp(), &bin, opts(false));
    let fs = MockFs::from_scan(&s.ctx());
    let env = Env::new();
    let r = run(
        &s,
        &p,
        &real(),
        &bin,
        &fs,
        &env.journal(),
        &CancelToken::new(),
    )
    .unwrap();
    let msg = |path: &str| match &r.items.iter().find(|i| i.path == path).unwrap().outcome {
        Outcome::Failed { message, .. } => message.clone(),
        o => panic!("{o:?}"),
    };
    assert_eq!(msg(r"Users\Me\x.tmp").as_deref(), Some("inUse"));
    assert_eq!(
        msg(r"Users\Me\y.tmp"),
        None,
        "no key: the UI shows the code"
    );
    assert_eq!(r.summary.space[0].volume, TEST_VOLUME);
    // The mock root is named "" (no mount path); a real scan's root is its mount path.
    assert_eq!(r.summary.space[0].mount_path, None);
}
