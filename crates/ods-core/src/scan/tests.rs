use super::mock::*;
use super::*;
use crate::attrs::{FileAttrs, ReparseTag};
use crate::model::{FsId, NodeFlags, NodeId, OptionalColumns, StreamInfo};

fn sample() -> MockNode {
    dir(
        "",
        [
            dir(
                "a",
                [
                    file("x", 10),
                    hardlink("h1", 42, 100),
                    dir("deep", [dir("er", [file("leaf", 1).allocated(4096)])]),
                ],
            ),
            dir("b", [hardlink("h2", 42, 100), file("y", 3)]),
            junction("j"),
            unexpanded("cloud"),
            online_only("remote.bin", 5000),
            dir("odd", [dir("weird", [])]).reparse(ReparseTag(0x8000_0099)),
            file("empty", 0),
        ],
    )
}

fn scan(s: &MockScanner) -> Result<ScanTree, ScanError> {
    run_scan(
        s,
        &ScanRoot::new("/"),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
}

fn lines(s: &MockScanner) -> Vec<String> {
    let t = scan(s).unwrap();
    tree_lines(&t.table, t.root)
}

fn assert_parents_first(t: &ScanTree) {
    assert_eq!(t.root, NodeId(0));
    assert_eq!(t.table.parent(t.root), NodeId::NONE);
    for (i, p) in t.table.parents().iter().enumerate().skip(1) {
        assert!(p.is_some() && p.0 < i as u32, "node {i} has parent {p:?}");
    }
}

#[test]
fn scan_builds_expected_tree() {
    let s = MockScanner::new(mock_volume(true), sample());
    let t = scan(&s).unwrap();
    assert_parents_first(&t);
    assert_eq!(
        tree_lines(&t.table, t.root),
        [
            "/ 0/0 d",
            "/a 0/0 d",
            "/a/deep 0/0 d",
            "/a/deep/er 0/0 d",
            "/a/deep/er/leaf 1/4096",
            "/a/h1 100/100 #42",
            "/a/x 10/10",
            "/b 0/0 d",
            "/b/h2 100/100 #42",
            "/b/y 3/3",
            "/cloud 0/0 du",
            "/empty 0/0",
            "/j 0/0 dn",
            "/odd 0/0 dn",
            "/remote.bin 5000/0 o",
        ]
    );
    assert_eq!(t.outcome.not_followed_links, 1);
    assert_eq!(t.outcome.unknown_reparse, 1);
    assert_eq!(t.outcome.unexpanded_dirs, 1);
    assert_eq!(t.outcome.skipped_total(), 0);
    assert_eq!(t.outcome.orphaned, 0);
    assert_eq!(t.volume, mock_volume(true));
}

#[test]
fn reverse_order_and_chunks_give_same_tree() {
    let base = lines(&MockScanner::new(mock_volume(true), sample()));
    for order in [EmitOrder::DepthFirst, EmitOrder::Reverse] {
        for chunk in [1, 2, 100] {
            let s = MockScanner::new(mock_volume(true), sample())
                .order(order)
                .chunk(chunk);
            let t = scan(&s).unwrap();
            assert_parents_first(&t);
            assert_eq!(
                tree_lines(&t.table, t.root),
                base,
                "{order:?} chunk {chunk}"
            );
        }
    }
}

#[test]
fn builder_resolves_out_of_order_batches_directly() {
    // Grandchild batch, then child batch, then root: everything parked until the root arrives.
    let mut b = TreeBuilder::new(OptionalColumns::default());
    let mut g = DirBatch::new(TempDirRef(20));
    g.push_str("g.txt", RawEntry::file(7));
    b.add_batch(g).unwrap();
    let mut c = DirBatch::new(TempDirRef(10));
    c.push_str(
        "sub",
        RawEntry {
            dir_ref: Some(TempDirRef(20)),
            ..RawEntry::dir()
        },
    );
    b.add_batch(c).unwrap();
    let mut never = DirBatch::new(TempDirRef(99));
    never.push_str("lost1", RawEntry::file(1));
    never.push_str("lost2", RawEntry::file(1));
    b.add_batch(never).unwrap();
    let root = b
        .add_root(
            b"root",
            RawEntry {
                dir_ref: Some(TempDirRef(10)),
                ..RawEntry::dir()
            },
        )
        .unwrap();
    assert_eq!(root, NodeId(0));
    let built = b.finish().unwrap();
    assert_eq!(built.table.len(), 3);
    assert_eq!(built.orphaned, 2);
    assert_eq!(
        tree_lines(&built.table, built.root),
        ["/ 0/0 d", "/sub 0/0 d", "/sub/g.txt 7/7"]
    );
}

#[test]
fn builder_rejects_protocol_violations() {
    let mut b = TreeBuilder::new(OptionalColumns::default());
    b.add_root(b"", RawEntry::dir()).unwrap();
    assert!(matches!(
        b.add_root(b"", RawEntry::dir()),
        Err(ScanError::Protocol(_))
    ));

    let mut b = TreeBuilder::new(OptionalColumns::default());
    let declare = |r| RawEntry {
        dir_ref: Some(TempDirRef(r)),
        ..RawEntry::dir()
    };
    b.add_root(b"", declare(1)).unwrap();
    let mut batch = DirBatch::new(TempDirRef(1));
    batch.push_str("dup", declare(1));
    assert!(matches!(b.add_batch(batch), Err(ScanError::Protocol(_))));

    let mut b = TreeBuilder::new(OptionalColumns::default());
    b.add_root(b"", declare(1)).unwrap();
    let mut batch = DirBatch::new(TempDirRef(1));
    batch.push_str(
        "f",
        RawEntry {
            dir_ref: Some(TempDirRef(2)),
            ..RawEntry::file(1)
        },
    );
    assert!(matches!(b.add_batch(batch), Err(ScanError::Protocol(_))));

    let b = TreeBuilder::new(OptionalColumns::default());
    assert!(matches!(b.finish(), Err(ScanError::Protocol(_))));
}

/// A wide tree with enough directories to interleave several producer threads.
fn wide_tree() -> MockNode {
    dir(
        "",
        (0..40).map(|i| {
            dir(
                format!("d{i}"),
                (0..25).map(move |j| {
                    if j == 0 {
                        dir("sub", [file("s", i), hardlink("hl", 1, 9)])
                    } else {
                        file(format!("f{j}"), i * 100 + j)
                    }
                }),
            )
        }),
    )
}

#[test]
fn multi_threaded_producers() {
    let expected = lines(&MockScanner::new(mock_volume(true), wide_tree()));
    assert_eq!(expected.len(), 1 + 40 * (1 + 24 + 1 + 2));
    for order in [EmitOrder::DepthFirst, EmitOrder::Reverse] {
        for threads in [2, 4, 8] {
            let s = MockScanner::new(mock_volume(true), wide_tree())
                .threads(threads)
                .order(order)
                .chunk(7);
            let progress = ScanProgress::new();
            let t = run_scan(&s, &ScanRoot::new("/"), &progress, &CancelToken::new()).unwrap();
            assert_parents_first(&t);
            assert_eq!(tree_lines(&t.table, t.root), expected);
            let p = progress.snapshot();
            assert_eq!(p.dirs, 80);
            assert_eq!(p.files, 40 * 26);
            assert_eq!(p.skipped, 0);
            // Hardlinks are counted per name during the scan (merging is aggregation's job).
            let files_logical: u64 = (0..40u64)
                .map(|i| i + 9 + (1..25).map(|j| i * 100 + j).sum::<u64>())
                .sum();
            assert_eq!(p.bytes_logical, files_logical);
            assert_eq!(p.bytes_allocated, files_logical);
        }
    }
}

#[test]
fn shared_sink_from_raw_threads() {
    // Producers that are not a `Scanner`: several threads sharing one `ChannelSink`.
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
    let sink = ChannelSink::new(tx);
    let handle =
        std::thread::spawn(move || TreeBuilder::new(OptionalColumns::default()).consume(rx));
    std::thread::scope(|s| {
        for t in 0..4u64 {
            let sink = &sink;
            s.spawn(move || {
                let mut b = DirBatch::new(TempDirRef(0));
                b.push_str(
                    &format!("t{t}"),
                    RawEntry {
                        dir_ref: Some(TempDirRef(t + 1)),
                        ..RawEntry::dir()
                    },
                );
                sink.batch(b).unwrap();
                let mut b = DirBatch::new(TempDirRef(t + 1));
                for i in 0..50 {
                    b.push_str(&format!("f{i}"), RawEntry::file(i));
                }
                sink.batch(b).unwrap();
            });
        }
        sink.root(
            b"",
            RawEntry {
                dir_ref: Some(TempDirRef(0)),
                ..RawEntry::dir()
            },
        )
        .unwrap();
    });
    drop(sink);
    let built = handle.join().unwrap().unwrap();
    assert_eq!(built.table.len(), 1 + 4 * 51);
    assert_eq!(built.orphaned, 0);
}

#[test]
fn cancellation() {
    for threads in [1, 4] {
        let token = CancelToken::new();
        let s = MockScanner::new(mock_volume(true), wide_tree())
            .threads(threads)
            .cancel_after_dirs(3);
        let r = run_scan(&s, &ScanRoot::new("/"), &ScanProgress::new(), &token);
        assert!(matches!(r, Err(ScanError::Cancelled)), "{r:?}");
        assert!(token.is_cancelled());
    }
    // Cancelled before starting.
    let token = CancelToken::new();
    token.clone().cancel();
    let s = MockScanner::new(mock_volume(true), sample());
    let r = run_scan(&s, &ScanRoot::new("/"), &ScanProgress::new(), &token);
    assert!(matches!(r, Err(ScanError::Cancelled)));
    assert!(token.check().is_err());
}

#[test]
fn skip_counting() {
    let tree = dir(
        "",
        [
            dir("locked", [file("never", 1)]).skip(SkipReason::AccessDenied),
            dir(
                "a",
                [
                    file("busy", 1).skip(SkipReason::SharingViolation),
                    file("gone", 1).skip(SkipReason::NotFound),
                    file("gone2", 1).skip(SkipReason::NotFound),
                    file("ok", 2),
                    file("weird", 1).skip(SkipReason::Other(1234)),
                ],
            ),
        ],
    );
    let progress = ScanProgress::new();
    let s = MockScanner::new(mock_volume(false), tree);
    let t = run_scan(&s, &ScanRoot::new("/"), &progress, &CancelToken::new()).unwrap();
    assert_eq!(
        tree_lines(&t.table, t.root),
        ["/ 0/0 d", "/a 0/0 d", "/a/ok 2/2", "/locked 0/0 di"]
    );
    let o = &t.outcome;
    assert_eq!(o.skipped_total(), 5);
    assert_eq!(progress.snapshot().skipped, 5);
    assert_eq!(o.skipped_for(SkipReason::AccessDenied), 1);
    assert_eq!(o.skipped_for(SkipReason::SharingViolation), 1);
    assert_eq!(o.skipped_for(SkipReason::NotFound), 2);
    assert_eq!(o.skipped_for(SkipReason::PathTooLong), 0);
    assert_eq!(o.skipped_for(SkipReason::Other(1234)), 1);
    // Sorted by reason, zero counts omitted.
    let reasons: Vec<_> = o.skipped.iter().map(|s| s.reason).collect();
    assert_eq!(
        reasons,
        [
            SkipReason::AccessDenied,
            SkipReason::SharingViolation,
            SkipReason::NotFound,
            SkipReason::Other(1234)
        ]
    );
    let json = serde_json::to_string(o).unwrap();
    assert!(
        json.contains(r#"{"reason":"accessDenied","count":1}"#),
        "{json}"
    );
    assert!(
        json.contains(r#"{"reason":{"other":1234},"count":1}"#),
        "{json}"
    );
    assert!(json.contains(r#""notFollowedLinks":0"#), "{json}");
}

#[test]
fn skip_reason_classification() {
    assert_eq!(SkipReason::from_win32(5), SkipReason::AccessDenied);
    assert_eq!(SkipReason::from_win32(32), SkipReason::SharingViolation);
    assert_eq!(SkipReason::from_win32(2), SkipReason::NotFound);
    assert_eq!(SkipReason::from_win32(206), SkipReason::PathTooLong);
    assert_eq!(SkipReason::from_win32(1117), SkipReason::Other(1117));
    let e = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    assert_eq!(SkipReason::from_io_error(&e), SkipReason::AccessDenied);
    let e = std::io::Error::from(std::io::ErrorKind::NotFound);
    assert_eq!(SkipReason::from_io_error(&e), SkipReason::NotFound);
    #[cfg(windows)]
    assert_eq!(
        SkipReason::from_io_error(&std::io::Error::from_raw_os_error(32)),
        SkipReason::SharingViolation
    );
}

#[test]
fn names_with_unpaired_surrogates() {
    // "a" + lone high surrogate + "b", and a lone low surrogate, and a valid pair (U+1F600).
    let lone_high: [u16; 3] = [0x61, 0xD800, 0x62];
    let lone_low: [u16; 1] = [0xDC00];
    let pair: [u16; 2] = [0xD83D, 0xDE00];
    let tree = dir("", [dir(lone_high, [file(lone_low, 1)]), file(pair, 2)]);
    let t = scan(&MockScanner::new(mock_volume(true), tree)).unwrap();
    let names = t.table.names();
    let utf16: Vec<Vec<u16>> = (1..t.table.len())
        .map(|i| names.to_utf16(t.table.name(NodeId(i as u32))))
        .collect();
    assert!(utf16.contains(&lone_high.to_vec()));
    assert!(utf16.contains(&lone_low.to_vec()));
    assert!(utf16.contains(&pair.to_vec()));
    let display: Vec<String> = tree_lines(&t.table, t.root);
    assert!(
        display.contains(&"/a\u{FFFD}b/\u{FFFD} 1/1".to_owned()),
        "{display:?}"
    );
    assert!(
        display.contains(&"/\u{1F600} 2/2".to_owned()),
        "{display:?}"
    );

    // Raw UTF-16 straight into a batch.
    let mut b = DirBatch::new(TempDirRef(0));
    b.push_utf16(&lone_high, RawEntry::file(1));
    b.push_str("plain", RawEntry::file(2));
    let got: Vec<_> = b.iter().map(|(n, e)| (n.to_vec(), e.logical)).collect();
    assert_eq!(got[0].0, crate::wtf8::encode_utf16(&lone_high));
    assert_eq!(got[1], (b"plain".to_vec(), 2));
}

#[test]
fn optional_columns_are_recorded_for_aggregation() {
    let tree = dir(
        "",
        [
            hardlink("a", 7, 10).link_count(2).streams(StreamInfo {
                count: 1,
                bytes: 26,
            }),
            hardlink("b", 7, 10).link_count(2),
        ],
    );
    let all = OptionalColumns {
        fs_id: true,
        link_count: true,
        streams: true,
    };
    let t = scan(&MockScanner::new(mock_volume(true), tree.clone()).columns(all)).unwrap();
    let ids = [NodeId(1), NodeId(2)];
    for id in ids {
        assert_eq!(t.table.fs_id(id), Some(FsId(7)));
        assert_eq!(t.table.link_count(id), Some(2));
    }
    assert_eq!(
        t.table.streams(ids[0]),
        Some(StreamInfo {
            count: 1,
            bytes: 26
        })
    );
    assert_eq!(t.table.streams(ids[1]), None);

    // Unstable volume: ids are not trusted, so not stored.
    let t = scan(&MockScanner::new(mock_volume(false), tree)).unwrap();
    assert_eq!(t.table.columns(), OptionalColumns::default());
    assert_eq!(t.table.fs_id(NodeId(1)), None);
}

#[test]
fn builder_derives_flags_and_masks_foreign_ones() {
    let mut b = TreeBuilder::new(OptionalColumns::default());
    b.add_root(
        b"",
        RawEntry {
            dir_ref: Some(TempDirRef(0)),
            ..RawEntry::dir()
        },
    )
    .unwrap();
    let mut batch = DirBatch::new(TempDirRef(0));
    batch.incomplete = true;
    batch.push_str(
        "f",
        RawEntry {
            attrs: FileAttrs::RECALL_ON_DATA_ACCESS,
            // Aggregation-only flags from a scanner are dropped.
            flags: NodeFlags::LINK_EXTRA | NodeFlags::HAS_EXTRA_NAMES | NodeFlags::IS_DIR,
            ..RawEntry::file(5)
        },
    );
    b.add_batch(batch).unwrap();
    let t = b.finish().unwrap().table;
    assert_eq!(
        t.flags(NodeId(0)),
        NodeFlags::IS_DIR | NodeFlags::INCOMPLETE
    );
    assert_eq!(t.flags(NodeId(1)), NodeFlags::ONLINE_ONLY);
}

#[test]
fn sink_closed_when_builder_fails() {
    // The scanner reports the root twice; the builder stops and the scan reports the
    // protocol error rather than the scanner's SinkClosed.
    struct Bad(crate::model::VolumeInfo);
    impl Scanner for Bad {
        fn volume(&self) -> &crate::model::VolumeInfo {
            &self.0
        }
        fn scan(
            &self,
            _: &ScanRoot,
            sink: &dyn ScanSink,
            _: &ScanProgress,
            _: &CancelToken,
        ) -> Result<ScanOutcome, ScanError> {
            sink.root(b"", RawEntry::dir())?;
            sink.root(b"", RawEntry::dir())?;
            for _ in 0..10_000 {
                sink.batch(DirBatch::new(TempDirRef(1)))?;
            }
            Ok(ScanOutcome::default())
        }
    }
    let r = scan_dyn(&Bad(mock_volume(true)));
    assert!(matches!(r, Err(ScanError::Protocol(_))), "{r:?}");
}

fn scan_dyn(s: &dyn Scanner) -> Result<ScanTree, ScanError> {
    run_scan(
        s,
        &ScanRoot::new("/"),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
}

#[test]
fn progress_snapshot_serializes_camel_case() {
    let p = ScanProgress::new();
    p.add_entry(&RawEntry::file(10));
    p.add_entry(&RawEntry::dir());
    p.add_skipped(2);
    let s = p.snapshot();
    assert_eq!((s.files, s.dirs, s.bytes_logical, s.skipped), (1, 1, 10, 2));
    let json = serde_json::to_string(&s).unwrap();
    assert!(json.contains(r#""bytesAllocated":10"#), "{json}");
}

#[test]
fn dir_ref_alloc_is_unique_across_threads() {
    let alloc = TempDirRefAlloc::new();
    let mut all: Vec<TempDirRef> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..4)
            .map(|_| s.spawn(|| (0..1000).map(|_| alloc.next()).collect::<Vec<_>>()))
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    all.sort();
    all.dedup();
    assert_eq!(all.len(), 4000);
}
