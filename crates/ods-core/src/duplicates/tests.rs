use super::mock::{MockFile, MockReader};
use super::*;
use crate::attrs::FileAttrs;
use crate::cloud::{SyncRoot, SyncRootSource};
use crate::pipeline::mock::{TEST_RULES, TestScan};
use crate::scan::CancelToken;
use crate::scan::mock::*;

const KIB: u64 = 1024;

/// Deterministic content of `len` bytes from `seed`.
fn bytes(len: u64, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

fn opts(min_size: u64) -> DuplicateOptions {
    DuplicateOptions {
        min_size,
        concurrency: 1,
    }
}

fn data(children: impl IntoIterator<Item = MockNode>) -> MockNode {
    dir("", [dir("Users", [dir("Me", [dir("data", children)])])])
}

fn p(name: &str) -> String {
    format!(r"Users\Me\data\{name}")
}

fn run(scan: &TestScan, reader: &MockReader, o: DuplicateOptions) -> DuplicateReport {
    find_duplicates(
        &scan.ctx(),
        reader,
        o,
        &DuplicateProgress::new(),
        &CancelToken::new(),
    )
    .expect("detection")
}

fn paths(g: &DuplicateGroup) -> Vec<&str> {
    g.files.iter().map(|f| f.path.as_str()).collect()
}

#[test]
fn identical_files_form_one_group() {
    let size = 300 * KIB;
    let scan = TestScan::new(data([
        file("a.bin", size),
        file("b.bin", size),
        file("c.bin", size),
        file("d.bin", size),
    ]));
    let r = MockReader::new();
    for n in ["a.bin", "b.bin", "c.bin"] {
        r.insert(p(n), MockFile::new(bytes(size, 1)));
    }
    r.insert(p("d.bin"), MockFile::new(bytes(size, 2)));
    let rep = run(&scan, &r, opts(1));
    assert_eq!(rep.groups().len(), 1);
    let g = &rep.groups()[0];
    assert_eq!(paths(g), [p("a.bin"), p("b.bin"), p("c.bin")]);
    assert_eq!(g.size, size);
    assert_eq!(g.hash, *blake3::hash(&bytes(size, 1)).as_bytes());
    assert_eq!(g.reclaimable, 2 * size);
    let s = rep.summary();
    assert_eq!((s.groups, s.files, s.reclaimable), (1, 3, 2 * size));
    assert_eq!(s.candidates, 4);
    // d.bin differs at the head: never read whole.
    assert_eq!(r.bytes_read(p("d.bin")), 2 * PARTIAL_BLOCK);
    // The others were read in both stages.
    assert_eq!(r.bytes_read(p("a.bin")), 2 * PARTIAL_BLOCK + size);
}

#[test]
fn same_size_different_content_is_not_a_duplicate() {
    let size = 200 * KIB;
    let scan = TestScan::new(data([file("a.bin", size), file("b.bin", size)]));
    let r = MockReader::new();
    r.insert(p("a.bin"), MockFile::new(bytes(size, 1)));
    r.insert(p("b.bin"), MockFile::new(bytes(size, 9)));
    let rep = run(&scan, &r, opts(1));
    assert!(rep.groups().is_empty());
    assert_eq!(r.bytes_read(p("a.bin")), 2 * PARTIAL_BLOCK);
}

#[test]
fn same_head_and_tail_different_middle_is_not_a_duplicate() {
    let size = 300 * KIB;
    let scan = TestScan::new(data([file("a.bin", size), file("b.bin", size)]));
    let a = bytes(size, 1);
    let mut b = a.clone();
    b[(size / 2) as usize] ^= 0xFF;
    let r = MockReader::new();
    r.insert(p("a.bin"), MockFile::new(a));
    r.insert(p("b.bin"), MockFile::new(b));
    let rep = run(&scan, &r, opts(1));
    assert!(rep.groups().is_empty());
    // The partial stage could not tell them apart; the full stage did.
    assert_eq!(r.bytes_read(p("b.bin")), 2 * PARTIAL_BLOCK + size);
}

#[test]
fn small_files_are_hashed_whole_once() {
    let size = 100 * KIB; // ≤ 2 blocks: the partial stage reads everything
    let scan = TestScan::new(data([file("a.bin", size), file("b.bin", size)]));
    let r = MockReader::new();
    r.insert(p("a.bin"), MockFile::new(bytes(size, 3)));
    r.insert(p("b.bin"), MockFile::new(bytes(size, 3)));
    let rep = run(&scan, &r, opts(1));
    assert_eq!(rep.groups().len(), 1);
    assert_eq!(
        rep.groups()[0].hash,
        *blake3::hash(&bytes(size, 3)).as_bytes()
    );
    assert_eq!(r.bytes_read(p("a.bin")), size);
    assert_eq!(rep.summary().bytes_read, 2 * size);
}

#[test]
fn unique_sizes_and_small_or_empty_files_are_never_read() {
    let scan = TestScan::new(data([
        file("big.bin", 3 << 20),
        file("other.bin", 4 << 20),
        file("small1.bin", 1000),
        file("small2.bin", 1000),
        file("empty1.bin", 0),
        file("empty2.bin", 0),
    ]));
    let r = MockReader::new();
    let rep = run(&scan, &r, DuplicateOptions::default());
    assert!(r.calls().is_empty(), "{:?}", r.calls());
    let s = rep.summary();
    assert_eq!(s.min_size, DEFAULT_MIN_SIZE);
    assert_eq!(s.candidates, 2);
    let count = |reason| {
        s.excluded
            .iter()
            .find(|e| e.reason == reason)
            .map_or(0, |e| e.files)
    };
    assert_eq!(count(DuplicateExclusion::TooSmall), 2);
    assert_eq!(count(DuplicateExclusion::Empty), 2);
}

fn sync_root() -> SyncRoot {
    SyncRoot {
        path: TestScan::path("Users/Me/data/Sync"),
        display_path: r"C:\Users\Me\data\Sync".into(),
        provider: "OneDrive".into(),
        display_name: "OneDrive".into(),
        registered: true,
        source: SyncRootSource::CloudFiles,
    }
}

fn dropbox_root() -> SyncRoot {
    SyncRoot {
        path: TestScan::path("Users/Me/data/Dropbox"),
        display_path: r"C:\Users\Me\data\Dropbox".into(),
        provider: "Dropbox".into(),
        display_name: "Dropbox".into(),
        registered: false,
        source: SyncRootSource::DropboxInfo,
    }
}

#[test]
fn cloud_sync_denied_and_link_files_are_never_read() {
    let size = 300 * KIB;
    let tree = dir(
        "",
        [
            dir("Windows", [file("sys.bin", size)]),
            dir(
                "Users",
                [dir(
                    "Me",
                    [dir(
                        "data",
                        [
                            file("a.bin", size),
                            file("b.bin", size),
                            online_only("online.bin", size),
                            file("pinned.bin", size).attrs(FileAttrs::PINNED),
                            file("recall.bin", size).attrs(FileAttrs::RECALL_ON_OPEN),
                            file("offline.bin", size).attrs(FileAttrs::OFFLINE),
                            file("cloudtag.bin", size).reparse(crate::attrs::ReparseTag::CLOUD),
                            file("link.bin", size)
                                .attrs(FileAttrs::REPARSE_POINT)
                                .reparse(crate::attrs::ReparseTag::SYMLINK),
                            dir("Sync", [file("s.bin", size)]),
                            dir("Dropbox", [file("d.bin", size)]),
                            dir("odd", [file("con", size)]),
                        ],
                    )],
                )],
            ),
        ],
    );
    let scan = TestScan::with(tree, true, vec![sync_root(), dropbox_root()], TEST_RULES);
    let r = MockReader::new();
    let never = [
        r"Windows\sys.bin".to_owned(),
        p("online.bin"),
        p("pinned.bin"),
        p("recall.bin"),
        p("offline.bin"),
        p("cloudtag.bin"),
        p("link.bin"),
        p(r"Sync\s.bin"),
        p(r"Dropbox\d.bin"),
        p(r"odd\con"),
    ];
    for path in never.iter().chain([&p("a.bin"), &p("b.bin")]) {
        r.insert(path.clone(), MockFile::new(bytes(size, 1)));
    }
    let rep = run(&scan, &r, opts(1));
    for path in &never {
        assert!(!r.opened(path), "{path} was opened");
    }
    assert_eq!(rep.groups().len(), 1);
    assert_eq!(paths(&rep.groups()[0]), [p("a.bin"), p("b.bin")]);
    let s = rep.summary();
    let count = |reason| {
        s.excluded
            .iter()
            .find(|e| e.reason == reason)
            .map_or(0, |e| e.files)
    };
    assert_eq!(count(DuplicateExclusion::Denied), 1);
    assert_eq!(count(DuplicateExclusion::SyncFolder), 2);
    assert_eq!(count(DuplicateExclusion::CloudPlaceholder), 5);
    assert_eq!(count(DuplicateExclusion::ReparsePoint), 1);
    assert_eq!(count(DuplicateExclusion::UnsupportedName), 1);
    assert_eq!(s.candidates, 2);
}

#[test]
fn removed_files_are_skipped() {
    let size = 300 * KIB;
    let scan = TestScan::new(data([
        file("a.bin", size),
        file("b.bin", size),
        file("c.bin", size),
    ]));
    scan.removed.insert_all([scan.find("Users/Me/data/c.bin")]);
    let r = MockReader::new();
    for n in ["a.bin", "b.bin", "c.bin"] {
        r.insert(p(n), MockFile::new(bytes(size, 1)));
    }
    let rep = run(&scan, &r, opts(1));
    assert!(!r.opened(p("c.bin")));
    assert_eq!(paths(&rep.groups()[0]), [p("a.bin"), p("b.bin")]);
}

#[test]
fn merged_hardlinks_count_as_one_physical_file() {
    let size = 300 * KIB;
    // h1 and h2 are two names of one file; c is a real copy.
    let scan = TestScan::new(data([
        hardlink("h1.bin", 77, size).link_count(2),
        hardlink("h2.bin", 77, size).link_count(2),
        file("c.bin", size),
    ]));
    let r = MockReader::new();
    for n in ["h1.bin", "h2.bin", "c.bin"] {
        r.insert(p(n), MockFile::new(bytes(size, 1)));
    }
    let rep = run(&scan, &r, opts(1));
    assert_eq!(rep.groups().len(), 1);
    let g = &rep.groups()[0];
    assert_eq!(g.files.len(), 2);
    // Only one name of the hardlinked file was read.
    assert!(r.opened(p("h1.bin")) ^ r.opened(p("h2.bin")));
    let h = g.files.iter().find(|f| f.path.contains("h")).unwrap();
    assert_eq!(h.other_paths.len(), 1);
    assert_eq!(g.reclaimable, size);
    assert_eq!(rep.summary().hardlink_names, 1);
}

#[test]
fn two_names_of_one_file_alone_are_not_duplicates() {
    let size = 300 * KIB;
    let scan = TestScan::new(data([
        hardlink("h1.bin", 77, size),
        hardlink("h2.bin", 77, size),
    ]));
    let r = MockReader::new();
    for n in ["h1.bin", "h2.bin"] {
        r.insert(p(n), MockFile::new(bytes(size, 1)));
    }
    let rep = run(&scan, &r, opts(1));
    assert!(rep.groups().is_empty());
    assert!(
        r.calls().is_empty(),
        "a single physical file needs no reading"
    );
}

#[test]
fn hardlinks_found_by_handle_identity_are_merged() {
    // No file ids in the scan (walk scan): the reader's identity tells the names apart.
    let size = 300 * KIB;
    let scan = TestScan::new(data([
        file("n1.bin", size),
        file("n2.bin", size),
        file("copy.bin", size),
    ]));
    let r = MockReader::new();
    r.insert(p("n1.bin"), MockFile::new(bytes(size, 1)).identity(9, 5));
    r.insert(p("n2.bin"), MockFile::new(bytes(size, 1)).identity(9, 5));
    r.insert(p("copy.bin"), MockFile::new(bytes(size, 1)).identity(9, 6));
    let rep = run(&scan, &r, opts(1));
    assert_eq!(rep.groups().len(), 1);
    let g = &rep.groups()[0];
    assert_eq!(g.files.len(), 2);
    let n = g.files.iter().find(|f| f.path.contains("n1")).unwrap();
    assert_eq!(n.other_paths, [p("n2.bin")]);
    assert_eq!(n.merged.len(), 1);
    assert_eq!(g.reclaimable, size);

    // Without the copy, the two names are not duplicates.
    let scan = TestScan::new(data([file("n1.bin", size), file("n2.bin", size)]));
    let rep = run(&scan, &r, opts(1));
    assert!(rep.groups().is_empty());
}

#[test]
fn identity_is_ignored_on_volumes_without_stable_ids() {
    let size = 300 * KIB;
    let scan = TestScan::with(
        data([file("n1.bin", size), file("n2.bin", size)]),
        false,
        vec![],
        TEST_RULES,
    );
    let r = MockReader::new();
    r.insert(p("n1.bin"), MockFile::new(bytes(size, 1)).identity(9, 5));
    r.insert(p("n2.bin"), MockFile::new(bytes(size, 1)).identity(9, 5));
    let rep = run(&scan, &r, opts(1));
    assert_eq!(rep.groups().len(), 1);
}

#[test]
fn names_outside_the_tree_free_nothing() {
    use super::detect::freeable;
    assert_eq!(freeable(100, None, 1), 100);
    assert_eq!(freeable(100, Some(1), 1), 100);
    assert_eq!(freeable(100, Some(2), 2), 100);
    // A third name somewhere else keeps the data.
    assert_eq!(freeable(100, Some(3), 2), 0);
}

#[test]
fn cloud_file_seen_at_open_is_dropped_unread() {
    let size = 300 * KIB;
    let scan = TestScan::new(data([
        file("a.bin", size),
        file("b.bin", size),
        file("c.bin", size),
    ]));
    let r = MockReader::new();
    r.insert(p("a.bin"), MockFile::new(bytes(size, 1)));
    r.insert(p("b.bin"), MockFile::new(bytes(size, 1)));
    r.insert(
        p("c.bin"),
        MockFile {
            cloud: true,
            ..MockFile::new(bytes(size, 1))
        },
    );
    let rep = run(&scan, &r, opts(1));
    assert_eq!(r.bytes_read(p("c.bin")), 0);
    assert_eq!(paths(&rep.groups()[0]), [p("a.bin"), p("b.bin")]);
    assert_eq!(rep.summary().cloud_at_read, 1);
}

#[test]
fn files_changed_since_the_scan_or_while_read_are_dropped() {
    let size = 300 * KIB;
    let scan = TestScan::new(data([
        file("a.bin", size),
        file("b.bin", size),
        file("grown.bin", size),
        file("busy.bin", size),
        file("locked.bin", size),
    ]));
    let r = MockReader::new();
    r.insert(p("a.bin"), MockFile::new(bytes(size, 1)));
    r.insert(p("b.bin"), MockFile::new(bytes(size, 1)));
    // Bigger on disk than in the scan.
    r.insert(p("grown.bin"), MockFile::new(bytes(size + 1, 1)));
    r.insert(
        p("busy.bin"),
        MockFile {
            changes_while_read: true,
            ..MockFile::new(bytes(size, 1))
        },
    );
    r.insert(
        p("locked.bin"),
        MockFile {
            fail: true,
            ..MockFile::new(bytes(size, 1))
        },
    );
    let rep = run(&scan, &r, opts(1));
    assert_eq!(rep.groups().len(), 1);
    assert_eq!(paths(&rep.groups()[0]), [p("a.bin"), p("b.bin")]);
    let s = rep.summary();
    assert_eq!(s.changed, 2);
    assert_eq!(s.read_failed, 1);
}

#[test]
fn file_replaced_between_stages_is_dropped() {
    let size = 300 * KIB;
    let scan = TestScan::new(data([
        file("a.bin", size),
        file("b.bin", size),
        file("c.bin", size),
    ]));
    let r = MockReader::new();
    for (i, n) in ["a.bin", "b.bin", "c.bin"].into_iter().enumerate() {
        r.insert(
            p(n),
            MockFile::new(bytes(size, 1)).identity(1, 10 + i as u128),
        );
    }
    // Same content, but another file (new id) when the full stage reopens it.
    r.replace_on_reopen(p("c.bin"), MockFile::new(bytes(size, 1)).identity(1, 99));
    let rep = run(&scan, &r, opts(1));
    assert_eq!(paths(&rep.groups()[0]), [p("a.bin"), p("b.bin")]);
    assert_eq!(rep.summary().changed, 1);
}

#[test]
fn cancellation_stops_detection() {
    let size = 300 * KIB;
    let scan = TestScan::new(data([
        file("a.bin", size),
        file("b.bin", size),
        file("c.bin", size),
    ]));
    let r = MockReader::new();
    for n in ["a.bin", "b.bin", "c.bin"] {
        r.insert(p(n), MockFile::new(bytes(size, 1)));
    }
    let cancel = CancelToken::new();
    r.cancel_after_opens(1, cancel.clone());
    let e =
        find_duplicates(&scan.ctx(), &r, opts(1), &DuplicateProgress::new(), &cancel).unwrap_err();
    assert_eq!(e, DuplicateError::Cancelled);
    // The first file stopped at its first chunk check; the rest were never opened.
    assert_eq!(
        r.calls()
            .iter()
            .filter(|c| matches!(c, mock::MockCall::Open(_)))
            .count(),
        1
    );
}

#[test]
fn concurrent_reading_gives_the_same_result() {
    let size = 300 * KIB;
    let mut files = Vec::new();
    let r = MockReader::new();
    for i in 0..24u8 {
        let name = format!("f{i}.bin");
        files.push(file(name.as_str(), size + u64::from(i % 3)));
        r.insert(
            p(&name),
            MockFile::new(bytes(size + u64::from(i % 3), i % 6)),
        );
    }
    let scan = TestScan::new(data(files));
    let one = run(&scan, &r, opts(1));
    let many = run(
        &scan,
        &r,
        DuplicateOptions {
            min_size: 1,
            concurrency: 8,
        },
    );
    assert_eq!(one, many);
    // Sizes s, s+1, s+2 with seeds i % 6: two contents per size, 4 files each.
    assert_eq!(one.groups().len(), 6);
    assert!(one.groups().iter().all(|g| g.files.len() == 4));
}

#[test]
fn progress_ends_done_and_pages_work() {
    let size = 300 * KIB;
    let scan = TestScan::new(data([
        file("a.bin", size),
        file("b.bin", size),
        file("x.bin", 2 * size),
        file("y.bin", 2 * size),
        file("z.bin", 2 * size),
    ]));
    let r = MockReader::new();
    for n in ["a.bin", "b.bin"] {
        r.insert(p(n), MockFile::new(bytes(size, 1)));
    }
    for n in ["x.bin", "y.bin", "z.bin"] {
        r.insert(p(n), MockFile::new(bytes(2 * size, 1)));
    }
    let progress = DuplicateProgress::new();
    let rep = find_duplicates(&scan.ctx(), &r, opts(1), &progress, &CancelToken::new()).unwrap();
    assert_eq!(progress.snapshot().stage, DuplicateStage::Done);

    let groups = rep.group_rows(0, 10);
    assert_eq!(groups.total, 2);
    // Largest reclaimable first.
    assert_eq!(groups.items[0].reclaimable, 4 * size);
    assert_eq!(groups.items[0].copies, 3);
    assert_eq!(groups.items[0].hash.len(), 64);
    assert_eq!(groups.items[1].reclaimable, size);
    let files = rep.file_rows(0, 1, 10).unwrap();
    assert_eq!(files.total, 3);
    assert_eq!(files.items.len(), 2);
    assert_eq!(files.items[0].path, p("y.bin"));
    assert!(rep.file_rows(5, 0, 10).is_none());
    assert!(rep.group_rows(10, 10).items.is_empty());
}

#[test]
fn review_and_rule_verdicts_are_candidates() {
    // `*.tmp` is SafeToDelete and `*.dmp` Review in the test rules: both may be duplicates.
    let size = 300 * KIB;
    let scan = TestScan::new(data([file("a.tmp", size), file("b.dmp", size)]));
    let r = MockReader::new();
    r.insert(p("a.tmp"), MockFile::new(bytes(size, 1)));
    r.insert(p("b.dmp"), MockFile::new(bytes(size, 1)));
    let rep = run(&scan, &r, opts(1));
    let g = &rep.groups()[0];
    assert_eq!(g.files[0].verdict, Verdict::SafeToDelete);
    assert_eq!(g.files[1].verdict, Verdict::Review);
}
