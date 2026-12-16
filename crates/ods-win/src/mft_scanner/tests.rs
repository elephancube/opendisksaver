//! Record-to-tree mapping tests with synthetic records (no helper, no pipe). The pipe
//! end-to-end tests live in `tests/mft_scanner.rs`.

use ods_core::aggregate::aggregate;
use ods_core::attrs::{FileAttrs, ReparseTag};
use ods_core::model::{FsKind, NodeId, OptionalColumns, StreamInfo, VolumeInfo};
use ods_core::scan::mock::tree_lines;
use ods_core::scan::{
    CancelToken, ScanError, ScanOutcome, ScanProgress, ScanRoot, ScanSink, ScanTree, Scanner,
    SkipReason, run_scan,
};
use ods_ipc::{WarningKind, WireName, WireRecord};
use ods_mft::make_frn;

use super::ingest::{FLUSH_ENTRIES, OTHER_BASE};
use super::*;

fn volume() -> VolumeInfo {
    VolumeInfo {
        guid: r"\\?\Volume{00000000-0000-0000-0000-000000000001}\".into(),
        serial: 1,
        fs_kind: FsKind::Ntfs,
        fs_id_stable: true,
        label: "T".into(),
        total: 1 << 30,
        free: 1 << 29,
    }
}

fn name(parent: u64, n: &str) -> WireName {
    WireName {
        parent_frn: make_frn(parent, 1),
        name: n.encode_utf16().collect(),
    }
}

fn base(record: u64, is_dir: bool, names: Vec<WireName>) -> WireRecord {
    WireRecord {
        frn: make_frn(record, 1),
        is_dir,
        attrs: if is_dir { 0x10 } else { 0x20 },
        reparse_tag: 0,
        logical: if is_dir { 0 } else { 100 },
        allocated: if is_dir { 0 } else { 4096 },
        created: 10,
        modified: 20,
        accessed: 30,
        link_count: u32::try_from(names.len()).unwrap(),
        ads_count: 0,
        ads_logical: 0,
        ads_allocated: 0,
        names,
    }
}

fn file(record: u64, parent: u64, n: &str) -> WireRecord {
    base(record, false, vec![name(parent, n)])
}

fn dir(record: u64, parent: u64, n: &str) -> WireRecord {
    base(record, true, vec![name(parent, n)])
}

fn root() -> WireRecord {
    base(5, true, vec![name(5, ".")])
}

fn fid(record: u64) -> u128 {
    u128::from(make_frn(record, 1))
}

/// Feeds scripted records (in the given order) through [`Ingest`].
struct Scripted {
    volume: VolumeInfo,
    records: Vec<WireRecord>,
    warnings: Vec<(WarningKind, u64)>,
}

impl Scripted {
    fn new(records: Vec<WireRecord>) -> Self {
        Self {
            volume: volume(),
            records,
            warnings: Vec::new(),
        }
    }
}

impl Scanner for Scripted {
    fn volume(&self) -> &VolumeInfo {
        &self.volume
    }

    fn columns(&self) -> OptionalColumns {
        OptionalColumns {
            fs_id: true,
            link_count: true,
            streams: true,
        }
    }

    fn scan(
        &self,
        _root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        _cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError> {
        let mut ing = Ingest::new(sink, progress, true);
        for r in &self.records {
            ing.record(r)?;
        }
        for &(k, n) in &self.warnings {
            ing.warning(k, n, 1000);
        }
        assert!(ing.root_seen());
        ing.finish()
    }
}

fn run(records: Vec<WireRecord>) -> ScanTree {
    run_scan(
        &Scripted::new(records),
        &ScanRoot::new(r"C:\"),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .unwrap()
}

#[test]
fn builds_tree_when_children_precede_parents() {
    // MFT order: leaf first, its directory later, the root last.
    let t = run(vec![
        file(40, 30, "leaf.txt"),
        file(41, 5, "top.bin"),
        dir(30, 20, "b"),
        dir(20, 5, "a"),
        root(),
    ]);
    assert_eq!(
        tree_lines(&t.table, t.root),
        [
            format!("/ 0/0 d #{}", fid(5)),
            format!("/a 0/0 d #{}", fid(20)),
            format!("/a/b 0/0 d #{}", fid(30)),
            format!("/a/b/leaf.txt 100/4096 #{}", fid(40)),
            format!("/top.bin 100/4096 #{}", fid(41)),
        ]
    );
    assert_eq!(t.outcome.orphaned, 0);
    assert_eq!(t.outcome.skipped_total(), 0);
}

#[test]
fn copies_link_count_streams_and_times() {
    let mut f = file(20, 5, "f");
    f.link_count = 1;
    f.ads_count = 2;
    f.ads_allocated = 8192;
    let t = run(vec![root(), f]);
    let id = (0..t.table.len() as u32)
        .map(NodeId)
        .find(|&i| t.table.display_name(i) == "f")
        .unwrap();
    assert_eq!(t.table.link_count(id), Some(1));
    assert_eq!(
        t.table.streams(id),
        Some(StreamInfo {
            count: 2,
            bytes: 8192
        })
    );
    assert_eq!(t.table.fs_id(id).map(|f| f.0), Some(fid(20)));
}

#[test]
fn hardlinks_are_charged_once() {
    let mut h = file(50, 20, "h1");
    h.names.push(name(30, "h2"));
    h.link_count = 2;
    let t = run(vec![
        root(),
        dir(20, 5, "a"),
        dir(30, 5, "b"),
        h,
        file(51, 30, "y"),
    ]);
    assert_eq!(t.table.len(), 1 + 2 + 3, "one node per name");
    let agg = aggregate(t);
    assert!(agg.hardlinks_merged());
    let s = agg.stats(agg.root()).unwrap();
    // 100 bytes for the hardlinked file (once) + 100 for y.
    assert_eq!(s.logical, 200);
    assert_eq!(s.allocated, 8192);
    assert_eq!(s.file_count, 2);
}

#[test]
fn unreachable_records_are_dropped_and_counted() {
    let t = run(vec![
        root(),
        file(10_000, 5, "ok"),
        // A two-directory cycle with a file in it, never reaching the root.
        dir(30, 31, "c1"),
        dir(31, 30, "c2"),
        file(32, 30, "in-cycle"),
        // A dangling parent that never appears.
        file(33, 999, "dangling"),
        // A directory that is its own parent.
        dir(34, 34, "self"),
        // A file whose parent is a file.
        file(35, 10_000, "under-file"),
    ]);
    assert_eq!(
        tree_lines(&t.table, t.root),
        [
            format!("/ 0/0 d #{}", fid(5)),
            format!("/ok 100/4096 #{}", fid(10_000)),
        ]
    );
    // c1, c2 + in-cycle (parked), dangling + under-file (dropped at the end), self (parked).
    assert_eq!(t.outcome.orphaned, 6);
}

#[test]
fn links_and_cloud_dirs_are_not_followed_and_their_children_dropped() {
    let mut junction = dir(20, 5, "junction");
    junction.attrs |= FileAttrs::REPARSE_POINT.0;
    junction.reparse_tag = ReparseTag::MOUNT_POINT.0;
    let mut cloud = dir(21, 5, "cloud");
    cloud.attrs |= FileAttrs::RECALL_ON_OPEN.0;
    let mut odd = dir(22, 5, "odd");
    odd.attrs |= FileAttrs::REPARSE_POINT.0;
    odd.reparse_tag = 0x8000_0099;
    let mut symfile = file(23, 5, "sym");
    symfile.attrs |= FileAttrs::REPARSE_POINT.0;
    symfile.reparse_tag = ReparseTag::SYMLINK.0;
    let mut onedrive = dir(24, 5, "OneDrive");
    onedrive.attrs |= FileAttrs::REPARSE_POINT.0;
    onedrive.reparse_tag = ReparseTag::cloud(0).0;
    let t = run(vec![
        // One child before its directory, one after.
        file(60, 20, "before"),
        root(),
        junction,
        file(61, 20, "after"),
        cloud,
        file(62, 21, "hidden"),
        odd,
        file(63, 22, "x"),
        symfile,
        onedrive,
        file(64, 24, "doc.txt"),
    ]);
    let lines = tree_lines(&t.table, t.root);
    let paths: Vec<&str> = lines.iter().map(|l| l.split(' ').next().unwrap()).collect();
    assert_eq!(
        paths,
        [
            "/",
            "/OneDrive",
            "/OneDrive/doc.txt",
            "/cloud",
            "/junction",
            "/odd",
            "/sym"
        ]
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("/junction") && l.contains(" dn "))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("/cloud") && l.contains(" du "))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("/odd") && l.contains(" dn "))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("/sym") && l.contains(" n "))
    );
    assert_eq!(t.outcome.not_followed_links, 2); // junction + symlink file
    assert_eq!(t.outcome.unknown_reparse, 1);
    assert_eq!(t.outcome.unexpanded_dirs, 1);
    assert_eq!(t.outcome.orphaned, 4); // before, after, hidden, x
}

/// A cloud directory (sync root) flagged `RECALL_ON_OPEN`, as on a real volume.
fn recall_cloud_dir(record: u64, parent: u64, n: &str) -> WireRecord {
    let mut d = dir(record, parent, n);
    d.attrs |= FileAttrs::REPARSE_POINT.0 | FileAttrs::RECALL_ON_OPEN.0;
    d.reparse_tag = 0x9000_F01A;
    d
}

fn paths(t: &ScanTree) -> Vec<String> {
    tree_lines(&t.table, t.root)
        .iter()
        .map(|l| l.split(' ').next().unwrap().to_owned())
        .collect()
}

#[test]
fn cloud_recall_dirs_are_expanded_from_the_mft_in_any_order() {
    let orders: Vec<Vec<WireRecord>> = vec![
        // Children after the parent.
        vec![
            root(),
            recall_cloud_dir(21, 5, "Dropbox"),
            file(60, 21, "a.bin"),
            dir(30, 21, "sub"),
            file(61, 30, "b.bin"),
        ],
        // Children before the parent.
        vec![
            file(61, 30, "b.bin"),
            file(60, 21, "a.bin"),
            dir(30, 21, "sub"),
            recall_cloud_dir(21, 5, "Dropbox"),
            root(),
        ],
        // Mixed.
        vec![
            file(60, 21, "a.bin"),
            root(),
            dir(30, 21, "sub"),
            recall_cloud_dir(21, 5, "Dropbox"),
            file(61, 30, "b.bin"),
        ],
    ];
    for recs in orders {
        let t = run(recs);
        assert_eq!(
            paths(&t),
            [
                "/",
                "/Dropbox",
                "/Dropbox/a.bin",
                "/Dropbox/sub",
                "/Dropbox/sub/b.bin"
            ]
        );
        let lines = tree_lines(&t.table, t.root);
        // Still a cloud directory (attributes and tag kept), but not flagged unexpanded.
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("/Dropbox ") && !l.contains(" du")),
            "{lines:?}"
        );
        assert_eq!(t.outcome.unexpanded_dirs, 0);
        assert_eq!(t.outcome.orphaned, 0);
        let cloud = t.table.reparse_tag(NodeId(1));
        assert!(cloud.is_cloud());
        assert!(t.table.attrs(NodeId(1)).contains(FileAttrs::RECALL_ON_OPEN));
        let agg = aggregate(t);
        let s = agg.stats(agg.root()).unwrap();
        assert_eq!(s.file_count, 2);
        assert_eq!(s.allocated, 2 * 4096);
    }
}

#[test]
fn cloud_recall_dir_with_children_flushed_before_its_declaration_is_expanded() {
    // Enough children to be flushed (batch limit) before the directory record arrives.
    let mut recs: Vec<WireRecord> = (0..(FLUSH_ENTRIES as u64 + 10))
        .map(|i| file(100_000 + i, 21, "f"))
        .collect();
    recs.push(recall_cloud_dir(21, 5, "Dropbox"));
    recs.push(root());
    let t = run(recs);
    assert_eq!(t.outcome.unexpanded_dirs, 0);
    assert_eq!(t.outcome.orphaned, 0);
    assert_eq!(t.table.len(), 2 + FLUSH_ENTRIES + 10);
}

#[test]
fn cloud_recall_dir_without_children_stays_unexpanded() {
    for recs in [
        vec![
            root(),
            recall_cloud_dir(21, 5, "OneDrive"),
            file(60, 5, "x"),
        ],
        vec![
            file(60, 5, "x"),
            recall_cloud_dir(21, 5, "OneDrive"),
            root(),
        ],
    ] {
        let t = run(recs);
        assert_eq!(paths(&t), ["/", "/OneDrive", "/x"]);
        assert!(
            tree_lines(&t.table, t.root)
                .iter()
                .any(|l| l.starts_with("/OneDrive") && l.contains(" du ")),
        );
        assert_eq!(t.outcome.unexpanded_dirs, 1);
        assert_eq!(t.outcome.orphaned, 0);
    }
}

#[test]
fn hidden_cloud_recall_dir_is_not_counted_as_unexpanded() {
    // Below a link: dropped with its subtree, nothing flagged or counted for it.
    let mut junction = dir(20, 5, "junction");
    junction.attrs |= FileAttrs::REPARSE_POINT.0;
    junction.reparse_tag = ReparseTag::MOUNT_POINT.0;
    let t = run(vec![
        root(),
        junction,
        recall_cloud_dir(21, 20, "inner"),
        file(60, 21, "f"),
    ]);
    assert_eq!(paths(&t), ["/", "/junction"]);
    assert_eq!(t.outcome.unexpanded_dirs, 0);
    assert_eq!(t.outcome.orphaned, 2);
}

#[test]
fn recall_dir_with_unknown_reparse_tag_is_still_unexpanded() {
    let mut d = dir(21, 5, "odd");
    d.attrs |= FileAttrs::REPARSE_POINT.0 | FileAttrs::RECALL_ON_OPEN.0;
    d.reparse_tag = 0x8000_0099;
    let t = run(vec![root(), d, file(60, 21, "child")]);
    assert_eq!(paths(&t), ["/", "/odd"]);
    assert_eq!(t.outcome.unexpanded_dirs, 1);
    assert_eq!(t.outcome.orphaned, 1);
}

#[test]
fn diagnostics_follow_cloud_recall_dirs() {
    let recs = vec![
        file(60, 21, "a"),
        root(),
        recall_cloud_dir(21, 5, "Dropbox"),
        recall_cloud_dir(22, 5, "Empty"),
    ];
    let t = run(recs.clone());
    assert_eq!(t.outcome.orphaned, 0);
    assert_eq!(analyze(&recs).total_dropped(), 0);
}

#[test]
fn duplicate_directory_declarations_do_not_break_the_protocol() {
    let mut multi = dir(20, 5, "a");
    multi.names.push(name(5, "a-second-name"));
    let t = run(vec![
        root(),
        multi,
        dir(20, 5, "again"),
        root(),
        file(21, 20, "f"),
    ]);
    assert_eq!(
        tree_lines(&t.table, t.root),
        [
            format!("/ 0/0 d #{}", fid(5)),
            format!("/a 0/0 d #{}", fid(20)),
            format!("/a/f 100/4096 #{}", fid(21)),
        ]
    );
    // second name, duplicate record, second root.
    assert_eq!(t.outcome.orphaned, 3);
}

#[test]
fn hostile_values_do_not_panic() {
    let mut f = file(20, 5, "f");
    f.logical = u64::MAX;
    f.allocated = u64::MAX;
    f.created = u64::MAX;
    f.attrs = u32::MAX;
    let mut nameless = file(21, 5, "x");
    nameless.names.clear();
    let t = run(vec![root(), f, nameless]);
    assert_eq!(t.table.len(), 2);
    assert_eq!(t.outcome.orphaned, 1);
    let id = NodeId(1);
    assert_eq!(t.table.logical(id), u64::MAX);
    // The directory attribute comes from the record flag, not from the attribute bits.
    assert!(
        !t.table
            .flags(id)
            .contains(ods_core::model::NodeFlags::IS_DIR)
    );
}

#[test]
fn large_directories_are_split_into_batches() {
    let n = FLUSH_ENTRIES * 2 + 17;
    let mut recs = vec![dir(20, 5, "big")];
    recs.extend((0..n).map(|i| file(100 + i as u64, 20, &format!("f{i}"))));
    recs.push(root());
    let t = run(recs);
    assert_eq!(t.table.len(), 1 + 1 + n);
    assert_eq!(t.outcome.orphaned, 0);
}

#[test]
fn warnings_become_clamped_skips() {
    let mut s = Scripted::new(vec![root()]);
    s.warnings = vec![
        (WarningKind::CorruptRecord, 7),
        (WarningKind::BadFixup, 2),
        (WarningKind::ReadError, u64::MAX),
    ];
    let progress = ScanProgress::new();
    let t = run_scan(&s, &ScanRoot::new(r"C:\"), &progress, &CancelToken::new()).unwrap();
    let skips = &t.outcome.skipped;
    assert_eq!(skips.len(), 3);
    assert_eq!(t.outcome.skipped_for(SkipReason::Other(OTHER_BASE | 2)), 7);
    assert_eq!(t.outcome.skipped_for(SkipReason::Other(OTHER_BASE | 1)), 2);
    // Clamped to the 1000 MFT slots the scripted scan claims.
    assert_eq!(
        t.outcome.skipped_for(SkipReason::Other(OTHER_BASE | 5)),
        1000
    );
    assert_eq!(progress.snapshot().skipped, 1009);
}

#[test]
fn progress_counts_entries_per_name() {
    let mut h = file(50, 5, "h1");
    h.names.push(name(5, "h2"));
    let progress = ScanProgress::new();
    run_scan(
        &Scripted::new(vec![root(), dir(20, 5, "d"), h, file(51, 20, "f")]),
        &ScanRoot::new(r"C:\"),
        &progress,
        &CancelToken::new(),
    )
    .unwrap();
    let s = progress.snapshot();
    assert_eq!((s.files, s.dirs), (3, 1));
}

#[test]
fn failure_codes_and_downcast() {
    use std::path::PathBuf;
    let cases = [
        (ClientError::ElevationCancelled, "uacDeclined"),
        (
            ClientError::HelperNotFound(PathBuf::from("x")),
            "helperMissing",
        ),
        (
            ClientError::HelperLocationUnsafe {
                path: PathBuf::from("x"),
                detail: String::new(),
            },
            "helperUnsafeLocation",
        ),
        (ClientError::ConnectTimeout, "helperFailed"),
        (ClientError::HelperExited { code: Some(1) }, "helperFailed"),
    ];
    for (e, code) in cases {
        let scan_err = MftFailure::from(e).into_scan_error();
        let f = MftFailure::from_scan_error(&scan_err).expect("typed failure");
        assert_eq!(f.reason_code(), code);
    }
    assert_eq!(
        remote_failure(ErrorKind::NotNtfs, "").reason_code(),
        "unsupportedVolume"
    );
    assert_eq!(
        remote_failure(ErrorKind::Io, "").reason_code(),
        "helperFailed"
    );
    assert!(MftFailure::from_scan_error(&ScanError::Cancelled).is_none());
    assert!(MftFailure::from_scan_error(&ScanError::Io(io::Error::other("plain"))).is_none());
}

#[test]
fn volume_spec_from_root_or_guid() {
    let s =
        MftScanner::with_session_factory(volume(), Box::new(|| Err(ClientError::ConnectTimeout)));
    assert_eq!(
        s.volume_spec(&ScanRoot::new(r"C:\")).unwrap(),
        VolumeSpec::DriveLetter(b'C')
    );
    assert!(matches!(
        s.volume_spec(&ScanRoot::new(r"C:\Users")).unwrap(),
        VolumeSpec::Guid(_)
    ));
    let mut v = volume();
    v.guid = "/".into();
    let s = MftScanner::with_session_factory(v, Box::new(|| Err(ClientError::ConnectTimeout)));
    assert!(s.volume_spec(&ScanRoot::new(r"C:\Users")).is_err());
}

#[test]
fn columns_enable_mft_only_data() {
    let s =
        MftScanner::with_session_factory(volume(), Box::new(|| Err(ClientError::ConnectTimeout)));
    let c = s.columns();
    assert!(c.fs_id && c.link_count && c.streams);
}

#[test]
fn connect_failure_is_a_typed_scan_error() {
    let s = MftScanner::with_session_factory(
        volume(),
        Box::new(|| Err(ClientError::ElevationCancelled)),
    );
    let e = s
        .scan(
            &ScanRoot::new(r"C:\"),
            &NullSink,
            &ScanProgress::new(),
            &CancelToken::new(),
        )
        .unwrap_err();
    assert_eq!(
        MftFailure::from_scan_error(&e).unwrap().reason_code(),
        "uacDeclined"
    );
}

struct NullSink;

impl ScanSink for NullSink {
    fn root(&self, _: &[u8], _: ods_core::scan::RawEntry) -> Result<(), ScanError> {
        Ok(())
    }
    fn batch(&self, _: ods_core::scan::DirBatch) -> Result<(), ScanError> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------------------------
// Parent keys, hidden subtrees and the drop diagnostics
// ---------------------------------------------------------------------------------------------

use super::diag::{DropAnalysis, DropReason, NotFollowedKind, PathMask};

fn name_seq(parent: u64, seq: u16, n: &str) -> WireName {
    WireName {
        parent_frn: make_frn(parent, seq),
        name: n.encode_utf16().collect(),
    }
}

fn unknown_tag_dir(record: u64, parent: u64, n: &str) -> WireRecord {
    let mut d = dir(record, parent, n);
    d.attrs |= FileAttrs::REPARSE_POINT.0;
    d.reparse_tag = 0x9000_1018; // WCI_1: not in the spec table, so not followed
    d
}

/// Remembers which directories batches were sent for.
#[derive(Default)]
struct BatchLog(std::sync::Mutex<Vec<u64>>);

impl ScanSink for BatchLog {
    fn root(&self, _: &[u8], _: ods_core::scan::RawEntry) -> Result<(), ScanError> {
        Ok(())
    }
    fn batch(&self, b: ods_core::scan::DirBatch) -> Result<(), ScanError> {
        self.0.lock().unwrap().push(b.dir.0);
        Ok(())
    }
}

fn ingest_only(records: &[WireRecord]) -> (ScanOutcome, Vec<u64>) {
    let log = BatchLog::default();
    let progress = ScanProgress::new();
    let mut ing = Ingest::new(&log, &progress, true);
    for r in records {
        ing.record(r).unwrap();
    }
    let outcome = ing.finish().unwrap();
    (outcome, log.0.into_inner().unwrap())
}

fn analyze(records: &[WireRecord]) -> DropAnalysis {
    DropAnalysis::analyze(records, &PathMask::default())
}

#[test]
fn names_with_a_stale_parent_sequence_are_not_attached() {
    // Record 20 is directory "a" with sequence 1; record 21 still names (20, seq 2), i.e. a
    // directory that no longer exists in that record.
    let stale = base(21, false, vec![name_seq(20, 2, "stale")]);
    let mut stale_dir = base(22, true, vec![name_seq(20, 7, "stale-dir")]);
    stale_dir.attrs = 0x10;
    let recs = vec![
        root(),
        dir(20, 5, "a"),
        stale,
        stale_dir,
        file(23, 22, "below-stale-dir"),
        file(24, 20, "ok"),
    ];
    let t = run(recs.clone());
    let paths: Vec<String> = tree_lines(&t.table, t.root)
        .iter()
        .map(|l| l.split(' ').next().unwrap().to_owned())
        .collect();
    assert_eq!(paths, ["/", "/a", "/a/ok"]);
    assert_eq!(t.outcome.orphaned, 3);
    let a = analyze(&recs);
    assert_eq!(a.total_dropped(), 3);
    assert_eq!(a.by_reason[&(DropReason::ParentSeqMismatch, true)].names, 2);
    // The file below the stale directory is cut off one level up.
    assert_eq!(
        a.by_reason[&(DropReason::ParentSeqMismatch, false)].names,
        1
    );
}

#[test]
fn root_children_need_the_root_sequence() {
    let mut r = root();
    r.frn = make_frn(5, 5);
    r.names = vec![name_seq(5, 5, ".")];
    let recs = vec![
        r,
        base(20, false, vec![name_seq(5, 5, "good")]),
        base(21, false, vec![name_seq(5, 4, "stale")]),
    ];
    let t = run(recs.clone());
    assert_eq!(t.table.len(), 2);
    assert_eq!(t.outcome.orphaned, 1);
    assert_eq!(analyze(&recs).total_dropped(), 1);
}

#[test]
fn subtrees_below_unfollowed_directories_never_reach_the_builder() {
    // odd (unknown tag) <- sub <- deep <- file, in an order where descendants arrive before
    // their ancestors and before the reason to hide them is known.
    let recs = vec![
        root(),
        file(70, 41, "deep-file"),
        dir(41, 40, "deep"),
        file(71, 40, "sub-file"),
        dir(40, 22, "sub"),
        unknown_tag_dir(22, 5, "odd"),
        // After the parent is known: dropped at once.
        file(72, 41, "late-deep-file"),
        dir(42, 41, "late-dir"),
        file(73, 42, "late-dir-file"),
    ];
    let (outcome, batches) = ingest_only(&recs);
    // sub, deep, deep-file, sub-file, late-deep-file, late-dir, late-dir-file
    assert_eq!(outcome.orphaned, 7);
    assert_eq!(outcome.unknown_reparse, 1);
    for hidden in [22, 40, 41, 42] {
        assert!(
            !batches.contains(&make_frn(hidden, 1)),
            "batch sent below hidden directory {hidden}: {batches:?}"
        );
    }
    let a = analyze(&recs);
    assert_eq!(a.total_dropped(), 7);
    let reason = DropReason::ParentNotFollowed {
        kind: NotFollowedKind::UnknownReparse,
        tag: 0x9000_1018,
        attrs: FileAttrs::REPARSE_POINT.0,
    };
    assert_eq!(a.by_reason[&(reason, true)].names, 1); // sub
    assert_eq!(a.by_reason[&(reason, false)].names, 6);
    assert_eq!(a.top[0].path, r"\odd");
    assert_eq!(a.top[0].tally.names, 7);
    assert_eq!(a.top[0].tally.dirs, 3);
    // Every record below "odd" is lost entirely.
    assert_eq!(a.lost[&reason].records, 7);
}

#[test]
fn nameless_and_misplaced_directories_hide_their_subtrees() {
    let mut nameless = dir(30, 5, "x");
    nameless.names.clear();
    let recs = vec![
        file(60, 30, "under-nameless"),
        root(),
        nameless,
        file(61, 30, "under-nameless-2"),
        file(50, 5, "a-file"),
        dir(31, 50, "dir-under-file"),
        file(62, 31, "f"),
    ];
    let (outcome, batches) = ingest_only(&recs);
    assert_eq!(outcome.orphaned, 5);
    assert!(!batches.contains(&make_frn(30, 1)));
    assert!(!batches.contains(&make_frn(31, 1)));
    let a = analyze(&recs);
    assert_eq!(a.total_dropped(), 5);
    assert_eq!(a.by_reason[&(DropReason::NoName, true)].names, 1);
    assert_eq!(a.by_reason[&(DropReason::ParentNameless, true)].names, 2);
    assert_eq!(a.by_reason[&(DropReason::ParentIsFile, true)].names, 1);
    assert_eq!(a.by_reason[&(DropReason::ParentIsFile, false)].names, 1);
}

#[test]
fn diagnostics_match_the_scan_on_mixed_streams() {
    let mut junction = dir(20, 5, "junction");
    junction.attrs |= FileAttrs::REPARSE_POINT.0;
    junction.reparse_tag = ReparseTag::MOUNT_POINT.0;
    let mut cloud = dir(21, 5, "cloud");
    cloud.attrs |= FileAttrs::RECALL_ON_OPEN.0;
    let mut multi = dir(25, 5, "multi");
    multi.names.push(name(5, "multi-second"));
    let mut hl = file(80, 24, "h1");
    hl.names.push(name(20, "h2-under-junction"));
    let mut big = vec![
        file(60, 20, "before"),
        root(),
        junction,
        file(61, 20, "after"),
        cloud,
        file(62, 21, "hidden"),
        unknown_tag_dir(22, 5, "odd"),
        dir(23, 22, "odd-sub"),
        file(63, 23, "x"),
        dir(24, 5, "plain"),
        hl,
        multi,
        dir(25, 5, "again"),
        root(),
        dir(30, 31, "c1"),
        dir(31, 30, "c2"),
        file(32, 30, "in-cycle"),
        file(33, 999, "dangling"),
        dir(34, 34, "self"),
    ];
    // Enough files to force pressure flushes before their directories are known.
    big.extend((0..(FLUSH_ENTRIES as u64 + 10)).map(|i| file(100_000 + i, 26, "f")));
    big.push(dir(26, 24, "late"));
    let t = run(big.clone());
    let a = analyze(&big);
    assert_eq!(a.total_dropped(), t.outcome.orphaned);
    // before, after, hidden, odd-sub, x, h2, multi-second, again, second root, c1, c2,
    // in-cycle, dangling, self
    assert_eq!(t.outcome.orphaned, 14);
    let cycle: u64 = [true, false]
        .iter()
        .filter_map(|&d| a.by_reason.get(&(DropReason::Cycle, d)))
        .map(|t| t.names)
        .sum();
    assert_eq!(cycle, 4);
    // h1 survives through its first name, so only "dangling" is lost of the plain files.
    assert_eq!(a.lost[&DropReason::ParentMissing].records, 1);
}

#[test]
fn path_mask_hides_profiles_and_depth() {
    let m = PathMask {
        user: Some("Alice".into()),
    };
    let p = |c: &[&str]| m.mask(&c.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
    assert_eq!(p(&[]), r"\");
    assert_eq!(p(&["Windows", "WinSxS"]), r"\Windows\WinSxS");
    assert_eq!(
        p(&["Users", "alice", "AppData"]),
        r"\Users\%USERNAME%\AppData"
    );
    assert_eq!(
        p(&["Users", "Bob", "AppData"]),
        r"\Users\%OTHER_USER%\AppData"
    );
    assert_eq!(
        p(&["Users", "Public", "Documents"]),
        r"\Users\Public\Documents"
    );
    assert_eq!(
        p(&["users", "ALICE", "AppData", "Local", "Secret"]),
        r"\users\%USERNAME%\AppData\..."
    );
    assert_eq!(p(&["a", "b", "c", "d"]), r"\a\b\c\...");
}
