//! Hardlink replacement: safeguards (one test per refusal), the step sequence with its journal
//! lines, rollbacks, crashes at every step followed by recovery, and undo — all on
//! [`MockLinkFs`].

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Mutex;

use super::mock::{MockFault, MockLinkFs, MockPoint, default_security};
use super::*;
use crate::attrs::{FileAttrs, ReparseTag};
use crate::cloud::{SyncRoot, SyncRootSource};
use crate::journal::{ActionKind, Journal, JournalIndex, OperationId};
use crate::model::{NodeId, Times};
use crate::pipeline::mock::{FaultyJournal, JournalFault, TestScan};
use crate::pipeline::{
    ExecStatus, ExecuteOptions, ExecutionReport, HardlinkExclude, HardlinkGroup, HardlinkPlatform,
    HardlinkPreview, HardlinkSelection, HardlinkUndoStatus, HardlinkWarning, StopCause, UndoGuards,
    execute_hardlink, preview_hardlink, recover_hardlinks, undo_hardlinks,
};
use crate::query::path_of;
use crate::scan::mock::{MockNode, dir, hardlink};
use crate::settings::BulkThresholds;

// ---------------------------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------------------------

const SIZE: u64 = 64;

/// A file with a known last write time (0 means "unknown" to the re-validation).
fn f(name: &str, id: u128) -> MockNode {
    hardlink(name, id, SIZE).times(Times {
        created: 1,
        modified: 1_000 + id as i64,
        accessed: 1,
    })
}

/// `Users/Me/Docs/{a,b,c,d}.bin` (equal size), `Users/Me/Sync/s.bin` in a sync root,
/// `Windows/w.bin` (denied).
fn tree(extra: Vec<MockNode>) -> MockNode {
    let mut docs = vec![
        f("a.bin", 101),
        f("b.bin", 102),
        f("c.bin", 103),
        f("d.bin", 104),
    ];
    docs.extend(extra);
    dir(
        "",
        [
            dir(
                "Users",
                [dir(
                    "Me",
                    [dir("Docs", docs), dir("Sync", [f("s.bin", 105)])],
                )],
            ),
            dir("Windows", [f("w.bin", 106)]),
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

fn scan_with(extra: Vec<MockNode>) -> TestScan {
    TestScan::with(
        tree(extra),
        true,
        vec![sync_root()],
        crate::pipeline::mock::TEST_RULES,
    )
}

fn scan() -> TestScan {
    scan_with(Vec::new())
}

struct Env {
    t: TestScan,
    fs: MockLinkFs,
    dir: tempfile::TempDir,
    journal: Mutex<Journal>,
}

impl Env {
    fn new() -> Self {
        Self::of(scan())
    }

    fn of(t: TestScan) -> Self {
        let fs = MockLinkFs::from_scan(&t.ctx());
        let dir = tempfile::tempdir().unwrap();
        let journal = Mutex::new(Journal::open(dir.path()).unwrap());
        Self {
            t,
            fs,
            dir,
            journal,
        }
    }

    fn node(&self, rel: &str) -> u32 {
        self.t.find(rel).0
    }

    fn path(&self, rel: &str) -> String {
        path_of(&self.t.tree, self.t.find(rel)).unwrap()
    }

    fn sel(&self, keep: &str, replace: &[&str]) -> HardlinkSelection {
        HardlinkSelection {
            groups: vec![HardlinkGroup {
                keep: self.node(keep),
                replace: replace.iter().map(|r| self.node(r)).collect(),
                content_hash: Some("blake3:abc".into()),
            }],
        }
    }

    fn preview(&self, sel: &HardlinkSelection) -> HardlinkPreview {
        preview_hardlink(
            &self.t.ctx(),
            sel,
            &self.fs,
            &BulkThresholds::default(),
            false,
        )
    }

    fn platform(&self) -> HardlinkPlatform<'_> {
        HardlinkPlatform {
            ops: &self.fs,
            bin: &self.fs,
            fs: &self.fs,
            space: &self.fs,
        }
    }

    fn run_with(
        &self,
        p: &HardlinkPreview,
        journal: &dyn crate::pipeline::ActionJournal,
    ) -> ExecutionReport {
        execute_hardlink(
            &self.t.ctx(),
            p,
            &ExecuteOptions::default(),
            self.platform(),
            journal,
            &CancelToken::new(),
            &mut |_| {},
        )
        .unwrap()
    }

    fn run(&self, p: &HardlinkPreview) -> ExecutionReport {
        self.run_with(p, &self.journal)
    }

    fn replace(&self, keep: &str, replace: &[&str]) -> ExecutionReport {
        let p = self.preview(&self.sel(keep, replace));
        assert_eq!(p.summary.items as usize, replace.len(), "{:?}", p.excluded);
        self.run(&p)
    }

    fn index(&self) -> JournalIndex {
        JournalIndex::load(self.dir.path())
    }

    fn recover(&self) -> Vec<crate::pipeline::HardlinkRecoveryResult> {
        recover_hardlinks(&self.index(), &self.journal, &self.fs)
    }

    fn assert_untouched(&self, rel: &str, id: u128) {
        let p = self.path(rel);
        assert_eq!(
            self.fs.id_of(&p),
            Some(FsId(id)),
            "{rel} is its original file"
        );
        assert_eq!(self.fs.links(&p), 1);
        assert!(
            !self.fs.names().iter().any(|n| n.contains(TEMP_TAG)),
            "no temporary name left: {:?}",
            self.fs.names()
        );
    }
}

fn skip_reason(r: &ExecutionReport) -> String {
    match &r.items[0].outcome {
        Outcome::Skipped { reason } => reason.clone(),
        other => panic!("expected a skip, got {other:?}"),
    }
}

fn the_op(env: &Env) -> OperationId {
    env.index()
        .operations
        .iter()
        .find(|o| o.kind == ActionKind::HardlinkReplace)
        .unwrap()
        .id
        .clone()
}

// ---------------------------------------------------------------------------------------------
// Pure pieces
// ---------------------------------------------------------------------------------------------

#[test]
fn temp_names_are_recognizable_and_bounded() {
    let n = temp_name("photo.jpg", 0xAB);
    assert_eq!(n, "photo.jpg.ods-hl-00000000000000ab");
    assert!(!crate::canon::win32_alters_name(&n));
    let long = "x".repeat(250);
    let n = temp_name(&long, 1);
    assert_eq!(n, "ods-hl-0000000000000001");
    assert_ne!(random_suffix(), random_suffix());
}

fn held(id: u128) -> HeldFile {
    HeldFile {
        observed: Observed {
            attrs: FileAttrs::ARCHIVE,
            reparse_tag: ReparseTag::NONE,
            size: 10,
            modified: 5,
            fs_id: Some(FsId(id)),
            volume_serial: Some(7),
            link_count: Some(1),
            final_path: Some(CanonicalPath::new("{v}", format!("d/{id}"))),
        },
        fs_name: "NTFS".into(),
        alternate_streams: Some(0),
        extended_attributes: Some(0),
        security: Some(default_security()),
    }
}

fn expect_of(h: &HeldFile) -> FileExpect {
    let o = &h.observed;
    FileExpect {
        path: String::new(),
        canonical: o.final_path.clone().unwrap(),
        expected: Expected {
            is_dir: false,
            attrs: o.attrs,
            reparse_tag: o.reparse_tag,
            size: o.size,
            modified: o.modified,
            fs_id: o.fs_id,
            link_count: o.link_count,
        },
    }
}

#[test]
fn every_safeguard_refuses_with_its_own_reason() {
    let (a, b) = (held(1), held(2));
    let e = PairExpect {
        keep: expect_of(&a),
        replace: expect_of(&b),
        volume_serial: 7,
        keep_links: Some(1),
    };
    assert_eq!(check_pair(&e, &a, &b), Ok(()));
    type Edit = fn(&mut HeldFile, &mut HeldFile);
    let cases: Vec<(&str, Edit)> = vec![
        ("notNtfs", |a, _| a.fs_name = "ReFS".into()),
        ("notNtfs", |_, b| b.fs_name = "exFAT".into()),
        ("differentVolume", |_, b| b.observed.volume_serial = Some(8)),
        ("differentVolume", |a, b| {
            a.observed.volume_serial = Some(9);
            b.observed.volume_serial = Some(9);
        }),
        ("encrypted", |_, b| b.observed.attrs |= FileAttrs::ENCRYPTED),
        ("encrypted", |a, _| a.observed.attrs |= FileAttrs::ENCRYPTED),
        ("reparsePoint", |a, _| {
            a.observed.reparse_tag = ReparseTag::SYMLINK;
            a.observed.attrs |= FileAttrs::REPARSE_POINT;
        }),
        ("reparsePoint", |_, b| {
            b.observed.reparse_tag = ReparseTag::WOF
        }),
        ("cloudPlaceholder", |_, b| {
            b.observed.attrs |= FileAttrs::RECALL_ON_DATA_ACCESS;
        }),
        ("identityChanged", |_, b| b.observed.fs_id = Some(FsId(3))),
        ("sizeChanged", |_, b| b.observed.size = 11),
        ("modifiedChanged", |_, b| b.observed.modified = 6),
        ("pathChanged", |_, b| {
            b.observed.final_path = Some(CanonicalPath::new("{v}", "elsewhere"));
        }),
        ("pathUnverified", |_, b| b.observed.final_path = None),
        ("keepChanged", |a, _| a.observed.modified = 99),
        ("keepChanged", |a, _| a.observed.fs_id = Some(FsId(4))),
        ("linkCountUnknown", |_, b| b.observed.link_count = None),
        ("linkCountUnknown", |a, _| a.observed.link_count = None),
        ("replaceHasLinks", |_, b| b.observed.link_count = Some(2)),
        ("linkLimit", |a, _| a.observed.link_count = Some(MAX_LINKS)),
        ("alternateStreams", |_, b| b.alternate_streams = Some(1)),
        ("alternateStreams", |a, _| a.alternate_streams = Some(2)),
        ("streamsUnknown", |_, b| b.alternate_streams = None),
        ("ownerDiffers", |_, b| {
            b.security.as_mut().unwrap().owner.push(9);
        }),
        ("daclDiffers", |_, b| {
            b.security.as_mut().unwrap().dacl.as_mut().unwrap()[0][1] = 0;
        }),
        ("daclDiffers", |_, b| {
            b.security.as_mut().unwrap().dacl = None
        }),
        ("daclDiffers", |_, b| {
            b.security.as_mut().unwrap().dacl_protected = true;
        }),
        ("securityUnreadable", |a, _| a.security = None),
        ("cloudPlaceholder", |_, b| {
            b.observed.attrs |= FileAttrs::OFFLINE
        }),
        ("cloudPlaceholder", |a, _| {
            a.observed.attrs |= FileAttrs::OFFLINE
        }),
        ("extendedAttributes", |_, b| {
            b.extended_attributes = Some(12)
        }),
        ("extendedAttributes", |a, _| a.extended_attributes = Some(1)),
        ("extendedAttributesUnknown", |a, _| {
            a.extended_attributes = None
        }),
        ("labelDiffers", |_, b| {
            b.security.as_mut().unwrap().label = vec![vec![0x11, 0, 20, 0]];
        }),
        // A gained a name after re-validation checked its names.
        ("keepChanged", |a, _| a.observed.link_count = Some(2)),
    ];
    for (code, edit) in cases {
        let (mut a2, mut b2) = (a.clone(), b.clone());
        edit(&mut a2, &mut b2);
        assert_eq!(
            check_pair(&e, &a2, &b2),
            Err(code.to_owned()),
            "case {code}"
        );
    }
    // Same file twice; sizes differ although both match their scan state.
    let same = PairExpect {
        keep: expect_of(&a),
        replace: expect_of(&a),
        volume_serial: 7,
        keep_links: None,
    };
    assert_eq!(check_pair(&same, &a, &a), Err("alreadyLinked".into()));
    let mut big = held(2);
    big.observed.size = 20;
    let e2 = PairExpect {
        keep: expect_of(&a),
        replace: expect_of(&big),
        volume_serial: 7,
        keep_links: None,
    };
    assert_eq!(check_pair(&e2, &a, &big), Err("sizeDiffers".into()));
    // A one below the limit is fine.
    let mut a3 = a.clone();
    a3.observed.link_count = Some(MAX_LINKS - 1);
    let e3 = PairExpect {
        keep: expect_of(&a3),
        replace: expect_of(&b),
        volume_serial: 7,
        keep_links: None,
    };
    assert_eq!(check_pair(&e3, &a3, &b), Ok(()));
}

// ---------------------------------------------------------------------------------------------
// Selection and preview
// ---------------------------------------------------------------------------------------------

#[test]
fn preview_counts_pairs_and_shows_the_four_warnings() {
    let env = Env::new();
    let p = env.preview(&env.sel(
        "Users/Me/Docs/a.bin",
        &["Users/Me/Docs/b.bin", "Users/Me/Docs/c.bin"],
    ));
    assert_eq!(p.summary.items, 2);
    assert_eq!(p.summary.logical, 2 * SIZE);
    assert_eq!(p.summary.freed, 2 * SIZE);
    assert_eq!(
        &p.summary.warnings[..4],
        &crate::pipeline::hardlink::REQUIRED_WARNINGS
    );
    assert!(
        p.summary
            .warnings
            .contains(&HardlinkWarning::FreedAfterEmptying)
    );
    assert!(p.summary.bulk.is_none());
    let rows = p.rows(0, 10);
    assert_eq!(rows.total, 2);
    assert_eq!(rows.items[0].keep_path, env.path("Users/Me/Docs/a.bin"));
}

#[test]
fn selection_gates() {
    let t = scan_with(vec![
        f("big.bin", 110).allocated(SIZE),
        hardlink("other.bin", 111, SIZE + 1),
        hardlink("empty.bin", 112, 0),
        hardlink("empty2.bin", 113, 0),
        f("enc.bin", 114).attrs(FileAttrs::ENCRYPTED),
        f("lnk.bin", 116),
        f("lnk2.bin", 116),
        f("bad.", 117),
        f("rp.bin", 118).reparse(ReparseTag::WOF),
    ]);
    let env = Env::of(t);
    let d = |n: &str| format!("Users/Me/Docs/{n}");
    let one = |keep: &str, rep: &str| -> (HardlinkExclude, bool) {
        let p = env.preview(&env.sel(keep, &[rep]));
        assert_eq!(p.summary.items, 0, "{keep} {rep}");
        (p.excluded[0].reason, p.excluded[0].on_keep)
    };
    use HardlinkExclude as X;
    assert_eq!(one(&d("a.bin"), &d("a.bin")).0, X::SameNode);
    assert_eq!(
        one(&d("a.bin"), "Users/Me/Sync/s.bin"),
        (X::SyncFolder, false)
    );
    assert_eq!(
        one("Users/Me/Sync/s.bin", &d("a.bin")),
        (X::SyncFolder, true)
    );
    assert_eq!(one(&d("a.bin"), "Windows/w.bin"), (X::Denied, false));
    assert_eq!(one("Windows/w.bin", &d("a.bin")), (X::Denied, true));
    assert_eq!(one(&d("a.bin"), &d("other.bin")).0, X::SizeDiffers);
    assert_eq!(one(&d("empty.bin"), &d("empty2.bin")).0, X::Empty);
    assert_eq!(one(&d("a.bin"), &d("enc.bin")).0, X::Encrypted);
    assert_eq!(one(&d("a.bin"), &d("lnk.bin")).0, X::ReplaceHasLinks);
    assert_eq!(one(&d("a.bin"), &d("bad.")).0, X::UnsupportedName);
    assert_eq!(one(&d("a.bin"), &d("rp.bin")).0, X::ReparsePoint);
    assert_eq!(one(&d("a.bin"), "Users/Me/Docs").0, X::NotAFile);

    // A kept file that is also replaced elsewhere refuses every pair involved (§8.2); a file
    // is replaced once.
    let sel = HardlinkSelection {
        groups: vec![
            HardlinkGroup {
                keep: env.node(&d("a.bin")),
                replace: vec![env.node(&d("b.bin")), env.node(&d("c.bin"))],
                content_hash: None,
            },
            HardlinkGroup {
                keep: env.node(&d("b.bin")),
                replace: vec![env.node(&d("d.bin"))],
                content_hash: None,
            },
            HardlinkGroup {
                keep: env.node(&d("big.bin")),
                replace: vec![env.node(&d("c.bin")), u32::MAX],
                content_hash: None,
            },
        ],
    };
    let p = env.preview(&sel);
    let reasons: Vec<(u32, X)> = p.excluded.iter().map(|e| (e.node, e.reason)).collect();
    assert!(reasons.contains(&(env.node(&d("b.bin")), X::KeepAlsoReplaced)));
    assert!(reasons.contains(&(env.node(&d("d.bin")), X::KeepAlsoReplaced)));
    assert!(reasons.contains(&(env.node(&d("c.bin")), X::DuplicatePick)));
    assert!(reasons.contains(&(u32::MAX, X::InvalidNode)));
    assert_eq!(p.items.len(), 1);
    assert_eq!(p.items[0].node.0, env.node(&d("c.bin")));
}

#[test]
fn not_ntfs_and_already_linked_are_excluded() {
    let t = TestScan::with(
        tree(Vec::new()),
        false,
        vec![],
        crate::pipeline::mock::TEST_RULES,
    );
    let fs = MockLinkFs::new("", t.root.clone(), 1);
    let sel = HardlinkSelection {
        groups: vec![HardlinkGroup {
            keep: t.find("Users/Me/Docs/a.bin").0,
            replace: vec![t.find("Users/Me/Docs/b.bin").0],
            content_hash: None,
        }],
    };
    let p = preview_hardlink(&t.ctx(), &sel, &fs, &BulkThresholds::default(), false);
    assert_eq!(p.excluded[0].reason, HardlinkExclude::NotNtfs);

    let env = Env::of(scan_with(vec![hardlink("a2.bin", 101, SIZE)]));
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/a2.bin"]));
    assert_eq!(p.summary.items, 0);
    assert!(matches!(
        p.excluded[0].reason,
        HardlinkExclude::AlreadyLinked | HardlinkExclude::ReplaceHasLinks
    ));
}

#[test]
fn bulk_confirmation_counts_pairs() {
    let env = Env::new();
    let p = preview_hardlink(
        &env.t.ctx(),
        &env.sel(
            "Users/Me/Docs/a.bin",
            &["Users/Me/Docs/b.bin", "Users/Me/Docs/c.bin"],
        ),
        &env.fs,
        &BulkThresholds {
            count: 1,
            bytes: 1 << 40,
        },
        false,
    );
    let bulk = p.summary.bulk.clone().unwrap();
    assert_eq!(bulk.expected, "2");
    let err = execute_hardlink(
        &env.t.ctx(),
        &p,
        &ExecuteOptions::default(),
        env.platform(),
        &env.journal,
        &CancelToken::new(),
        &mut |_| {},
    )
    .unwrap_err();
    assert_eq!(err.code(), "actions.confirmationRequired");
}

// ---------------------------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------------------------

#[test]
fn replaces_through_rename_link_recycle_with_write_ahead_steps() {
    let env = Env::new();
    let (a, b) = (
        env.path("Users/Me/Docs/a.bin"),
        env.path("Users/Me/Docs/b.bin"),
    );
    let r = env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    assert_eq!(r.summary.status, ExecStatus::Completed);
    assert_eq!(r.summary.succeeded.items, 1);
    assert!(r.summary.recycled_needs_emptying);
    assert!(r.removed.is_empty(), "the name stays");
    assert_eq!(env.fs.id_of(&b), Some(FsId(101)));
    assert_eq!(env.fs.links(&a), 2);
    assert_eq!(env.fs.content(&b).unwrap(), vec![0x5A; SIZE as usize]);
    let bin = env.fs.bin();
    assert_eq!(bin.len(), 1);
    assert!(bin[0].1.starts_with(&format!("{b}{TEMP_TAG}")), "{bin:?}");
    let ev = env.fs.events();
    assert!(
        ev[0].starts_with(&format!("rename {b} -> {b}{TEMP_TAG}")),
        "{ev:?}"
    );
    assert_eq!(ev[1], format!("link {b}"));
    assert!(ev[2].starts_with("recycle "));
    assert!(!ev.iter().any(|e| e.contains("PERMANENT")));

    let index = env.index();
    let op = &index.operations[0];
    assert_eq!(op.kind, ActionKind::HardlinkReplace);
    let item = &op.items[0];
    let rec = item.intent.hardlink.as_ref().unwrap();
    assert_eq!(rec.keep_path, a);
    assert_eq!(rec.keep_fs_id, FsId(101));
    assert_eq!(rec.replace_fs_id, FsId(102));
    assert_eq!(rec.temp_path, bin[0].1);
    assert_eq!(rec.content_hash.as_deref(), Some("blake3:abc"));
    assert_eq!(item.intent.related.as_deref(), Some(a.as_str()));
    assert_eq!(item.hardlink_step, Some(HardlinkStep::Recycle));
    match &item.outcome {
        Some(Outcome::Succeeded {
            recycle_id: Some(id),
            ..
        }) => assert_eq!(id, &bin[0].0),
        other => panic!("{other:?}"),
    }
    // Written in order: intent, rename, link, recycle, result.
    let text = std::fs::read_to_string(env.journal.lock().unwrap().path()).unwrap();
    let pos = |pat: &str| text.find(pat).unwrap_or_else(|| panic!("{pat} in {text}"));
    assert!(pos(r#""type":"intent""#) < pos(r#""step":"rename""#));
    assert!(pos(r#""step":"rename""#) < pos(r#""step":"link""#));
    assert!(pos(r#""step":"link""#) < pos(r#""step":"recycle""#));
    assert!(pos(r#""step":"recycle""#) < pos(r#""type":"result""#));
    assert_eq!(index.summary(&op.id).unwrap().hardlink_undoable, 1);
    assert_eq!(index.summary(&op.id).unwrap().restorable, 0);
}

#[test]
fn a_file_that_differs_by_one_byte_is_never_replaced() {
    for pos in [0usize, 31, 63] {
        let env = Env::new();
        let b = env.path("Users/Me/Docs/b.bin");
        let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
        env.fs.change(&b, |f| f.content[pos] ^= 1);
        let r = env.run(&p);
        assert_eq!(skip_reason(&r), "contentDiffers", "byte {pos}");
        env.assert_untouched("Users/Me/Docs/b.bin", 102);
        assert!(env.fs.events().is_empty());
        assert!(env.fs.bin().is_empty());
    }
}

#[test]
fn execution_time_refusals_leave_both_files_alone() {
    type Setup = fn(&Env, &str, &str);
    let cases: Vec<(&str, Setup)> = vec![
        ("notNtfs", |e, _, _| e.fs.set_fs_name("FAT32")),
        ("ownerDiffers", |e, _, b| {
            e.fs.change(b, |f| f.security.as_mut().unwrap().owner = vec![1, 2, 3]);
        }),
        ("daclDiffers", |e, a, _| {
            e.fs.change(a, |f| f.security.as_mut().unwrap().dacl = Some(vec![]));
        }),
        ("securityUnreadable", |e, _, b| {
            e.fs.change(b, |f| f.security = None)
        }),
        ("alternateStreams", |e, _, b| {
            e.fs.change(b, |f| f.streams = Some(1))
        }),
        ("streamsUnknown", |e, a, _| {
            e.fs.change(a, |f| f.streams = None)
        }),
        ("encrypted", |e, _, b| {
            e.fs.change(b, |f| f.attrs |= FileAttrs::ENCRYPTED);
        }),
        ("inUse", |e, _, b| e.fs.change(b, |f| f.in_use = true)),
        ("inUse", |e, a, _| e.fs.change(a, |f| f.in_use = true)),
    ];
    for (code, setup) in cases {
        let env = Env::new();
        let (a, b) = (
            env.path("Users/Me/Docs/a.bin"),
            env.path("Users/Me/Docs/b.bin"),
        );
        let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
        setup(&env, &a, &b);
        let r = env.run(&p);
        assert_eq!(skip_reason(&r), code);
        env.assert_untouched("Users/Me/Docs/b.bin", 102);
        assert_eq!(env.fs.links(&a), 1);
        assert!(env.fs.events().is_empty(), "{code}: {:?}", env.fs.events());
    }
}

#[test]
fn changes_since_the_scan_are_refused_at_revalidation() {
    type Setup = fn(&Env, &str, &str);
    let cases: Vec<(&str, Setup)> = vec![
        ("modifiedChanged", |e, _, b| {
            e.fs.change(b, |f| f.modified = 42)
        }),
        ("sizeChanged", |e, _, b| {
            e.fs.change(b, |f| f.content.push(0))
        }),
        ("keepChanged", |e, a, _| e.fs.change(a, |f| f.modified = 42)),
        ("keepMissing", |e, a, _| e.fs.delete_name(a)),
        ("missing", |e, _, b| e.fs.delete_name(b)),
        ("cloudPlaceholder", |e, _, b| {
            e.fs.change(b, |f| f.attrs |= FileAttrs::RECALL_ON_DATA_ACCESS);
        }),
    ];
    for (code, setup) in cases {
        let env = Env::new();
        let (a, b) = (
            env.path("Users/Me/Docs/a.bin"),
            env.path("Users/Me/Docs/b.bin"),
        );
        let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
        setup(&env, &a, &b);
        let r = env.run(&p);
        assert!(
            matches!(&r.items[0].outcome, Outcome::Skipped { reason } if reason == code),
            "{code}: {:?}",
            r.items[0].outcome
        );
        assert!(env.fs.events().is_empty(), "{code}");
    }
}

#[test]
fn link_counts_changed_since_the_scan_are_refused() {
    // B gained a second name: replacing it would not free anything and would break that name.
    let env = Env::new();
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
    env.fs.add_link(&env.path("Users/Me/Docs/b.bin"), 1);
    let r = env.run(&p);
    assert!(
        matches!(r.items[0].outcome, Outcome::Skipped { .. }),
        "{:?}",
        r.items[0].outcome
    );
    assert_eq!(env.fs.links(&env.path("Users/Me/Docs/b.bin")), 2);
    assert!(env.fs.events().is_empty());

    // A reached the link limit.
    let env = Env::new();
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
    env.fs
        .add_link(&env.path("Users/Me/Docs/a.bin"), MAX_LINKS - 1);
    let r = env.run(&p);
    assert!(matches!(r.items[0].outcome, Outcome::Skipped { .. }));
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
}

#[test]
fn a_failed_link_is_rolled_back() {
    let env = Env::new();
    env.fs.fault(MockFault::Fail(MockPoint::Link, 5));
    let r = env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    match &r.items[0].outcome {
        Outcome::Failed { code: 5, message } => {
            assert_eq!(message.as_deref(), Some(failure::LINK));
        }
        other => panic!("{other:?}"),
    }
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
    assert!(env.fs.bin().is_empty());
    let item = &env.index().operations[0].items[0];
    assert_eq!(item.hardlink_step, Some(HardlinkStep::Rollback));
    // A failed item is a recovery candidate; recovery finds it untouched.
    let rec = env.recover();
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0].state, RecoveryState::Untouched);
    assert!(env.recover().is_empty(), "recorded once");
}

#[test]
fn a_link_that_does_not_name_the_kept_file_is_rolled_back() {
    let env = Env::new();
    env.fs.fault(MockFault::LinkSilentlyNothing);
    let r = env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    assert!(matches!(
        &r.items[0].outcome,
        Outcome::Failed { message, .. } if message.as_deref() == Some(failure::VERIFY)
    ));
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
}

#[test]
fn a_failed_rename_changes_nothing() {
    let env = Env::new();
    env.fs.fault(MockFault::Fail(MockPoint::Rename, 32));
    let r = env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    assert!(matches!(
        &r.items[0].outcome,
        Outcome::Failed { code: 32, message } if message.as_deref() == Some(failure::RENAME)
    ));
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
}

#[test]
fn a_refused_recycle_is_rolled_back_and_stops() {
    let env = Env::new();
    env.fs.fault(MockFault::RecycleRefused);
    let r = env.replace(
        "Users/Me/Docs/a.bin",
        &["Users/Me/Docs/b.bin", "Users/Me/Docs/c.bin"],
    );
    assert_eq!(skip_reason(&r), "notRecyclable");
    assert_eq!(r.summary.stop, Some(StopCause::Refused));
    assert!(matches!(r.items[1].outcome, Outcome::NotRun { .. }));
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
    env.assert_untouched("Users/Me/Docs/c.bin", 103);
    assert_eq!(env.fs.links(&env.path("Users/Me/Docs/a.bin")), 1);
}

#[test]
fn a_failed_rollback_is_left_to_recovery() {
    let env = Env::new();
    env.fs.fault(MockFault::Fail(MockPoint::Recycle, 5));
    env.fs.fault(MockFault::Fail(MockPoint::RemoveLink, 5));
    let r = env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    assert!(matches!(
        &r.items[0].outcome,
        Outcome::Failed { message, .. } if message.as_deref() == Some(failure::ROLLBACK)
    ));
    // B is A's file, T still holds B's data.
    let b = env.path("Users/Me/Docs/b.bin");
    assert_eq!(env.fs.id_of(&b), Some(FsId(101)));
    let rec = env.recover();
    assert_eq!(rec[0].state, RecoveryState::RolledBack);
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
    assert_eq!(env.fs.links(&env.path("Users/Me/Docs/a.bin")), 1);
}

#[test]
fn a_journal_failure_before_a_step_stops_and_restores() {
    // Fail the 1st, 2nd or 3rd step line (rename, link, recycle).
    for n in 0..3 {
        let env = Env::new();
        let j = FaultyJournal::new(Journal::open(env.dir.path().join("j")).unwrap());
        j.fail_at(JournalFault::HardlinkStep(n));
        let p = env.preview(&env.sel(
            "Users/Me/Docs/a.bin",
            &["Users/Me/Docs/b.bin", "Users/Me/Docs/c.bin"],
        ));
        let r = env.run_with(&p, &j);
        assert_eq!(r.summary.stop, Some(StopCause::JournalFailed), "step {n}");
        env.assert_untouched("Users/Me/Docs/b.bin", 102);
        env.assert_untouched("Users/Me/Docs/c.bin", 103);
        assert!(env.fs.bin().is_empty());
    }
}

#[test]
fn cancel_before_a_pair_runs_nothing() {
    let env = Env::new();
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
    let c = CancelToken::new();
    c.cancel();
    let r = execute_hardlink(
        &env.t.ctx(),
        &p,
        &ExecuteOptions::default(),
        env.platform(),
        &env.journal,
        &c,
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.summary.status, ExecStatus::Cancelled);
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
}

#[test]
fn dry_run_changes_nothing() {
    let env = Env::new();
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
    let r = execute_hardlink(
        &env.t.ctx(),
        &p,
        &ExecuteOptions {
            dry_run: true,
            ..Default::default()
        },
        env.platform(),
        &env.journal,
        &CancelToken::new(),
        &mut |_| {},
    )
    .unwrap();
    assert_eq!(r.summary.simulated.items, 1);
    assert!(env.fs.events().is_empty());
    assert!(env.recover().is_empty(), "dry runs are never recovered");
}

// ---------------------------------------------------------------------------------------------
// Crashes and recovery
// ---------------------------------------------------------------------------------------------

/// Runs one replacement that "dies" right after `point`; returns the environment.
fn crash_at(point: MockPoint) -> Env {
    let env = Env::new();
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
    env.fs.crash_after(point);
    let died = catch_unwind(AssertUnwindSafe(|| env.run(&p))).is_err();
    assert!(died, "{point:?}");
    env
}

#[test]
fn a_crash_after_any_step_is_recovered_to_the_original_file() {
    for (point, want) in [
        (MockPoint::Rename, RecoveryState::RenamedBack),
        (MockPoint::Link, RecoveryState::RolledBack),
    ] {
        let env = crash_at(point);
        let index = env.index();
        assert!(index.operations[0].is_incomplete());
        let rec = env.recover();
        assert_eq!(rec.len(), 1, "{point:?}");
        assert_eq!(rec[0].state, want, "{point:?}");
        assert!(rec[0].journaled);
        env.assert_untouched("Users/Me/Docs/b.bin", 102);
        assert_eq!(env.fs.links(&env.path("Users/Me/Docs/a.bin")), 1);
        assert_eq!(
            env.index().operations[0].items[0].hardlink_recovery,
            Some(want)
        );
        assert!(env.recover().is_empty(), "recovered once");
    }
    // After the recycle: the replacement had finished; nothing to undo on disk.
    let env = crash_at(MockPoint::Recycle);
    let rec = env.recover();
    assert_eq!(rec[0].state, RecoveryState::Completed);
    assert_eq!(
        env.fs.id_of(&env.path("Users/Me/Docs/b.bin")),
        Some(FsId(101))
    );
    // A crash before anything was renamed (right after the intent) leaves B untouched.
    let env = Env::new();
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
    env.fs
        .change(&env.path("Users/Me/Docs/b.bin"), |f| f.content[0] ^= 1);
    let _ = env.run(&p);
    assert!(env.recover().is_empty(), "skipped items are not candidates");
}

#[test]
fn a_crash_during_rollback_is_recovered() {
    // Link fails → rollback removes nothing (no link) and the rename back crashes after it
    // happened: B is back already.
    let env = Env::new();
    env.fs.fault(MockFault::Fail(MockPoint::Recycle, 5));
    env.fs.crash_after(MockPoint::RemoveLink);
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
    assert!(catch_unwind(AssertUnwindSafe(|| env.run(&p))).is_err());
    // The link B is gone, T holds B's data.
    assert_eq!(env.fs.id_of(&env.path("Users/Me/Docs/b.bin")), None);
    let rec = env.recover();
    assert_eq!(rec[0].state, RecoveryState::RenamedBack);
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
}

#[test]
fn recovery_never_touches_a_name_taken_by_another_file() {
    let env = crash_at(MockPoint::Rename);
    let b = env.path("Users/Me/Docs/b.bin");
    env.fs.add(&b, b"new file by the user", 9);
    let rec = env.recover();
    assert_eq!(
        rec[0].state,
        RecoveryState::Unresolved {
            reason: "replaceChanged".into()
        }
    );
    assert_eq!(env.fs.content(&b).unwrap(), b"new file by the user");
    assert!(
        env.fs.names().iter().any(|n| n.contains(TEMP_TAG)),
        "T kept"
    );
}

// ---------------------------------------------------------------------------------------------
// Undo
// ---------------------------------------------------------------------------------------------

fn undo(env: &Env, op: &OperationId) -> crate::pipeline::HardlinkUndoReport {
    undo_hardlinks(
        &env.index(),
        &env.journal,
        Some(&env.fs),
        Some(&env.fs),
        op,
        None,
        false,
        UndoGuards {
            denylist: &env.t.denylist,
            sync_roots: &env.t.sync_roots,
        },
    )
    .unwrap()
}

#[test]
fn undo_restores_an_independent_file() {
    let env = Env::new();
    let (a, b) = (
        env.path("Users/Me/Docs/a.bin"),
        env.path("Users/Me/Docs/b.bin"),
    );
    env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    let op = the_op(&env);
    let r = undo(&env, &op);
    assert_eq!(r.items[0].status, HardlinkUndoStatus::Undone);
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
    assert_eq!(env.fs.links(&a), 1);
    assert_eq!(env.fs.content(&b).unwrap(), vec![0x5A; SIZE as usize]);
    assert!(env.fs.bin().is_empty());
    let index = env.index();
    assert!(
        index.hardlink_undo_candidates(&op).is_empty(),
        "undone once"
    );
    assert_eq!(index.summary(&op).unwrap().hardlink_undoable, 0);
    let again = undo(&env, &op);
    assert!(again.undo_operation.is_none());
}

#[test]
fn undo_refuses_without_the_recycled_copy_or_after_edits() {
    let env = Env::new();
    let b = env.path("Users/Me/Docs/b.bin");
    env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    let op = the_op(&env);
    let (rid, _) = env.fs.bin()[0].clone();
    env.fs.purge(&rid);
    let r = undo(&env, &op);
    assert_eq!(
        r.items[0].status,
        HardlinkUndoStatus::Refused {
            reason: "notInRecycleBin".into()
        }
    );
    assert_eq!(env.fs.id_of(&b), Some(FsId(101)), "B left as the link");
    assert!(
        env.index().hardlink_undo_candidates(&op).is_empty(),
        "final"
    );

    let env = Env::new();
    let b = env.path("Users/Me/Docs/b.bin");
    env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    let op = the_op(&env);
    env.fs.change(&b, |f| f.modified = 777);
    let r = undo(&env, &op);
    assert_eq!(
        r.items[0].status,
        HardlinkUndoStatus::Refused {
            reason: "linkedFileChanged".into()
        }
    );
    assert_eq!(env.fs.bin().len(), 1, "the copy stays in the bin");
    assert_eq!(
        env.index().hardlink_undo_candidates(&op).len(),
        1,
        "may retry"
    );

    // The kept name was deleted: B is the last name, undo would lose the data.
    let env = Env::new();
    env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    let op = the_op(&env);
    env.fs.delete_name(&env.path("Users/Me/Docs/a.bin"));
    let r = undo(&env, &op);
    assert_eq!(
        r.items[0].status,
        HardlinkUndoStatus::Refused {
            reason: "lastLink".into()
        }
    );
}

#[test]
fn an_interrupted_undo_is_completed_by_recovery() {
    for point in [MockPoint::Restore, MockPoint::RemoveLink] {
        let env = Env::new();
        env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
        let op = the_op(&env);
        env.fs.crash_after(point);
        assert!(catch_unwind(AssertUnwindSafe(|| undo(&env, &op))).is_err());
        let rec = env.recover();
        assert_eq!(rec.len(), 1, "{point:?}");
        assert_eq!(rec[0].action, ActionKind::HardlinkUndo);
        assert!(rec[0].state.is_resolved(), "{:?}", rec[0].state);
        env.assert_untouched("Users/Me/Docs/b.bin", 102);
        assert!(env.index().hardlink_undo_candidates(&op).is_empty());
    }
}

#[test]
fn undo_dry_run_changes_nothing() {
    let env = Env::new();
    env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    let op = the_op(&env);
    let r = undo_hardlinks(
        &env.index(),
        &env.journal,
        None,
        None,
        &op,
        None,
        true,
        UndoGuards {
            denylist: &env.t.denylist,
            sync_roots: &env.t.sync_roots,
        },
    )
    .unwrap();
    assert_eq!(r.items[0].status, HardlinkUndoStatus::Simulated);
    assert_eq!(
        env.fs.id_of(&env.path("Users/Me/Docs/b.bin")),
        Some(FsId(101))
    );
}

#[test]
fn replaced_nodes_are_refused_on_a_second_run() {
    let env = Env::new();
    env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    let p = env.preview(&env.sel("Users/Me/Docs/c.bin", &["Users/Me/Docs/b.bin"]));
    let r = env.run(&p);
    assert_eq!(skip_reason(&r), "identityChanged");
    let _ = NodeId(0);
    let _ = Path::new("");
}

// ---------------------------------------------------------------------------------------------
// R5 review fixes
// ---------------------------------------------------------------------------------------------

#[test]
fn preview_warns_that_attributes_are_replaced() {
    let env = Env::new();
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]));
    assert_eq!(p.summary.warnings[4], HardlinkWarning::AttributesReplaced);
}

#[test]
fn a_recycle_that_moved_t_but_reported_a_failure_is_left_linked() {
    // M1: the executor reports a failure although T is already in the bin. The rollback must
    // not remove the name B (the last copy of B's data would then only be in the bin).
    let env = Env::new();
    let (a, b) = (
        env.path("Users/Me/Docs/a.bin"),
        env.path("Users/Me/Docs/b.bin"),
    );
    env.fs.fault(MockFault::RecycleMovesThenFails(0x8000_4005));
    let r = env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    assert!(
        matches!(&r.items[0].outcome, Outcome::Failed { message, .. }
            if message.as_deref() == Some(failure::RECYCLE_UNCONFIRMED)),
        "{:?}",
        r.items[0].outcome
    );
    assert_eq!(env.fs.id_of(&b), Some(FsId(101)), "B still names A's file");
    assert_eq!(env.fs.links(&a), 2);
    assert!(!env.fs.events().iter().any(|e| e.starts_with("unlink")));
    assert_eq!(env.fs.bin().len(), 1, "T is in the bin");
    // History points at T until recovery confirms the end state.
    let op = the_op(&env);
    let item = &env.index().operation_items(&op, 0, 10).unwrap().items[0];
    assert!(item.hardlink_temp.as_deref().unwrap().contains(TEMP_TAG));
    let rec = env.recover();
    assert_eq!(rec[0].state, RecoveryState::Completed);
    let item = &env.index().operation_items(&op, 0, 10).unwrap().items[0];
    assert_eq!(item.hardlink_temp, None);
}

#[test]
fn a_recycle_that_kept_t_is_still_rolled_back_without_the_pair() {
    // M1, the normal case of the unheld rollback: T is B's file, B is A's: unlink, rename back.
    let env = Env::new();
    env.fs.fault(MockFault::Fail(MockPoint::Recycle, 5));
    let r = env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    assert!(
        matches!(&r.items[0].outcome, Outcome::Failed { code: 5, message }
        if message.as_deref() == Some(failure::RECYCLE))
    );
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
}

#[test]
fn transient_recovery_failures_are_retried() {
    // M2: a crash after the rename, and the first rename back fails (e.g. T open elsewhere).
    let env = crash_at(MockPoint::Rename);
    env.fs.fault(MockFault::Fail(MockPoint::RenameFile, 32));
    let rec = env.recover();
    assert_eq!(
        rec[0].state,
        RecoveryState::Unresolved {
            reason: "renameFailed".into()
        }
    );
    assert!(rec[0].temp_path.contains(TEMP_TAG));
    let op = the_op(&env);
    let item = &env.index().operation_items(&op, 0, 10).unwrap().items[0];
    assert_eq!(
        item.hardlink_temp.as_deref(),
        Some(rec[0].temp_path.as_str())
    );
    // Still a candidate: the next attempt succeeds.
    let rec = env.recover();
    assert_eq!(rec.len(), 1);
    assert_eq!(rec[0].state, RecoveryState::RenamedBack);
    env.assert_untouched("Users/Me/Docs/b.bin", 102);
    assert!(env.recover().is_empty());
}

#[test]
fn recovery_never_reverts_an_edit_of_the_shared_file() {
    // L1: crashed after the link; then the user edits the file through B (or A).
    let env = crash_at(MockPoint::Link);
    let b = env.path("Users/Me/Docs/b.bin");
    env.fs.change(&b, |f| {
        f.content[0] ^= 1;
        f.modified = 9_999;
    });
    let rec = env.recover();
    assert_eq!(
        rec[0].state,
        RecoveryState::Unresolved {
            reason: "linkedFileChanged".into()
        }
    );
    assert_eq!(env.fs.id_of(&b), Some(FsId(101)), "B keeps the edit");
    assert!(
        env.fs.names().iter().any(|n| n.contains(TEMP_TAG)),
        "T kept"
    );
    // Final: not retried, but still shown with T's path.
    assert!(env.recover().is_empty());
    let op = the_op(&env);
    let item = &env.index().operation_items(&op, 0, 10).unwrap().items[0];
    assert!(item.hardlink_temp.is_some());
}

#[test]
fn an_interrupted_undo_never_reverts_an_edit() {
    // L1 for undo: T restored, then the shared file is edited before recovery.
    let env = Env::new();
    env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    let op = the_op(&env);
    env.fs.crash_after(MockPoint::Restore);
    assert!(catch_unwind(AssertUnwindSafe(|| undo(&env, &op))).is_err());
    let b = env.path("Users/Me/Docs/b.bin");
    env.fs.change(&b, |f| f.modified = 4_242);
    let rec = env.recover();
    assert_eq!(
        rec[0].state,
        RecoveryState::Unresolved {
            reason: "linkedFileChanged".into()
        }
    );
    assert_eq!(env.fs.id_of(&b), Some(FsId(101)));
}

#[test]
fn undo_refuses_an_edit_seen_only_on_the_unlink_handle() {
    // L1: `remove_link` itself refuses when the shared file differs from the record.
    let env = Env::new();
    env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    let b = env.path("Users/Me/Docs/b.bin");
    let rec = env.index().operations[0].items[0]
        .intent
        .hardlink
        .clone()
        .unwrap();
    env.fs.change(&b, |f| f.modified = 1);
    let r = env.fs.remove_link(
        Path::new(&b),
        rec.keep_fs_id,
        rec.volume_serial,
        Some(LinkedState::of(&rec)),
    );
    assert_eq!(r, Err(HardlinkError::Mismatch(SkipCode::ModifiedChanged)));
    assert_eq!(env.fs.id_of(&b), Some(FsId(101)));
}

#[test]
fn a_name_gained_by_the_kept_file_after_revalidation_is_refused() {
    // L7
    let env = Env::new();
    env.fs.fault(MockFault::GainKeepLinkOnOpen);
    let r = env.replace("Users/Me/Docs/a.bin", &["Users/Me/Docs/b.bin"]);
    assert_eq!(skip_reason(&r), "keepChanged");
    env.assert_untouched("Users/Me/Docs/b.bin", 102);

    // Links this operation adds itself are expected.
    let env = Env::new();
    let r = env.replace(
        "Users/Me/Docs/a.bin",
        &[
            "Users/Me/Docs/b.bin",
            "Users/Me/Docs/c.bin",
            "Users/Me/Docs/d.bin",
        ],
    );
    assert_eq!(r.summary.succeeded.items, 3, "{:?}", r.items);
    assert_eq!(env.fs.links(&env.path("Users/Me/Docs/a.bin")), 4);
}

#[test]
fn offline_files_are_excluded_at_selection() {
    // L4
    let env = Env::of(scan_with(vec![
        f("off.bin", 120).attrs(FileAttrs::OFFLINE | FileAttrs::ARCHIVE),
    ]));
    let p = env.preview(&env.sel("Users/Me/Docs/a.bin", &["Users/Me/Docs/off.bin"]));
    assert_eq!(p.excluded[0].reason, HardlinkExclude::CloudPlaceholder);
}
