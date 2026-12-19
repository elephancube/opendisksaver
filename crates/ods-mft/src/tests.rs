//! Parser, merge and reader tests on synthetic records and volumes.

use std::io;
use std::ops::ControlFlow;

use proptest::prelude::*;

use crate::testutil::{NS_DOS, NS_WIN32, RecordBuilder, build_volume, list_entry};
use crate::*;

const RS: usize = 1024;
const ROOT: u64 = 5 | 5 << 48;

/// Feeds `(record number, record)` pairs and returns the entries and statistics.
fn run(records: &[(u64, Vec<u8>)]) -> (Vec<MftEntry>, MftStats) {
    let mut out = Vec::new();
    let mut sink = |e: MftEntry| {
        out.push(e);
        ControlFlow::Continue(())
    };
    let mut p = MftParser::new();
    for (n, r) in records {
        p.feed(*n, &mut r.clone(), &mut sink).unwrap();
    }
    let stats = p.finish(&mut sink).unwrap();
    (out, stats)
}

fn file(name: &str) -> RecordBuilder {
    RecordBuilder::new(RS)
        .si(0x20, [10, 20, 30])
        .name(ROOT, name, NS_WIN32)
}

fn names(e: &MftEntry) -> Vec<String> {
    e.names
        .iter()
        .map(|n| String::from_utf16_lossy(&n.name))
        .collect()
}

fn by_record(entries: &[MftEntry], r: u64) -> &MftEntry {
    entries
        .iter()
        .find(|e| e.record() == r)
        .expect("entry present")
}

#[test]
fn basic_entries_and_stats() {
    let recs = vec![
        (
            5,
            RecordBuilder::new(RS)
                .seq(5)
                .dir()
                .si(0x06, [1, 2, 3])
                .name(ROOT, ".", NS_WIN32)
                .build(),
        ),
        (
            40,
            file("a.txt")
                .seq(7)
                .name(ROOT, "A~1.TXT", NS_DOS)
                .data_resident("", 100)
                .build(),
        ),
        (41, file("gone").not_in_use().build()),
        (42, vec![0; RS]),
        (43, {
            let mut r = file("baad").build();
            r[0..4].copy_from_slice(b"BAAD");
            r
        }),
        (44, {
            let mut r = file("torn").build();
            r[1022] ^= 0x55;
            r
        }),
        (45, RecordBuilder::new(RS).si(0, [0; 3]).build()),
        // Extension of 40, which has no attribute list.
        (
            46,
            RecordBuilder::new(RS)
                .extension_of(40 | 7 << 48)
                .data_resident("x", 5)
                .build(),
        ),
    ];
    let (entries, stats) = run(&recs);
    assert_eq!(entries.len(), 2);
    let root = by_record(&entries, 5);
    assert!(root.is_dir);
    assert_eq!(root.frn, ROOT);
    assert_eq!(root.attrs, 0x16);
    assert_eq!((root.logical, root.allocated), (0, 0));
    assert!(!root.is_metafile());
    let a = by_record(&entries, 40);
    assert_eq!(a.frn, 40 | 7 << 48);
    assert_eq!(names(a), ["a.txt"]);
    assert_eq!(a.names[0].parent_frn, ROOT);
    assert_eq!((a.logical, a.allocated), (100, 0));
    assert_eq!((a.created, a.modified, a.accessed), (10, 20, 30));
    assert_eq!(a.link_count, 1);
    assert_eq!(a.attrs, 0x20);
    assert_eq!(
        stats,
        MftStats {
            records_total: 8,
            records_read: 8,
            in_use: 4,
            free: 2,
            extension_records: 1,
            entries: 2,
            skipped_bad_magic: 1,
            skipped_bad_fixup: 1,
            skipped_no_name: 1,
            skipped_orphan_extension: 1,
            ..MftStats::default()
        }
    );
    assert_eq!(stats.skipped(), 4);
}

#[test]
fn nameless_reserved_records_are_not_counted_as_skipped() {
    let recs: Vec<_> = [11, 12, 13, 14, 15, 16]
        .map(|r| (r, RecordBuilder::new(RS).si(0, [0; 3]).build()))
        .into();
    let (entries, stats) = run(&recs);
    assert!(entries.is_empty());
    // Only 11 ($Extend, which has a name) and 16 (a user record).
    assert_eq!(stats.skipped_no_name, 2);
}

#[test]
fn attributes_and_sizes_are_finalized() {
    let wof = file("wof.exe")
        .reparse(IO_REPARSE_TAG_WOF)
        .data_nonresident("", 0, &[(4, None)], 16384, 10000, Some(0), 0x8000)
        .data_nonresident(
            "WofCompressedData",
            0,
            &[(1, Some(50))],
            4096,
            3000,
            None,
            0,
        )
        .data_resident("Zone.Identifier", 26);
    let not_wof = file("odd")
        .data_resident("WofCompressedData", 10)
        .data_resident("", 5);
    let dir = RecordBuilder::new(RS)
        .dir()
        .si(0x1000_0000, [0; 3])
        .name(ROOT, "dir", NS_WIN32)
        .data_resident("ads", 7);
    let plain = RecordBuilder::new(RS)
        .si(0, [0; 3])
        .name(ROOT, "plain", NS_WIN32);
    let nr_reparse = RecordBuilder::new(RS)
        .si(0x0040_0400, [0; 3])
        .name_full(ROOT, "cloud", NS_WIN32, 0x9000_601A)
        .reparse_nonresident()
        .data_nonresident("", 0, &[(100, None)], 409_600, 400_000, Some(0), 0x8000);
    let no_si = RecordBuilder::new(RS).name(ROOT, "nosi", NS_WIN32);
    let ea = RecordBuilder::new(RS)
        .si(0x20, [0; 3])
        .name_full(ROOT, "ea", NS_WIN32, 0x40);
    // Directory with extended attributes: 0x4_0000 is FILE_ATTRIBUTE_EA, not RECALL_ON_OPEN.
    let ea_dir = RecordBuilder::new(RS)
        .dir()
        .si(0x1004_0016, [0; 3])
        .name(ROOT, "System32", NS_WIN32);
    let ea_file =
        RecordBuilder::new(RS)
            .si(0x0004_0020, [0; 3])
            .name(ROOT, "kernel32.dll", NS_WIN32);
    // Cloud placeholder directory whose listing is not local: the bit is RECALL_ON_OPEN.
    let recall_dir = RecordBuilder::new(RS)
        .dir()
        .si(0x0004_0410, [0; 3])
        .name(ROOT, "online", NS_WIN32)
        .reparse(0x9000_601A);
    let (e, stats) = run(&[
        (20, wof.build()),
        (21, not_wof.build()),
        (22, dir.build()),
        (23, plain.build()),
        (24, nr_reparse.build()),
        (25, no_si.build()),
        (26, ea.build()),
        (27, ea_dir.build()),
        (28, ea_file.build()),
        (29, recall_dir.build()),
    ]);
    assert_eq!(
        by_record(&e, 27).attrs,
        0x16,
        "EA bit cleared on a directory"
    );
    assert_eq!(by_record(&e, 28).attrs, 0x20, "EA bit cleared on a file");
    assert_eq!(
        by_record(&e, 29).attrs,
        0x0004_0410,
        "RECALL_ON_OPEN kept on a placeholder"
    );
    let w = by_record(&e, 20);
    assert_eq!(w.reparse_tag, IO_REPARSE_TAG_WOF);
    assert_eq!((w.logical, w.allocated), (10000, 4096));
    assert_eq!((w.ads_count, w.ads_logical, w.ads_allocated), (1, 26, 0));
    assert_eq!(w.attrs, 0x20 | 0x400, "reparse bit added");
    let o = by_record(&e, 21);
    assert_eq!(o.reparse_tag, 0);
    assert_eq!(
        (o.ads_count, o.ads_logical),
        (1, 10),
        "WofCompressedData without WOF tag is an ADS"
    );
    assert_eq!(o.logical, 5);
    let d = by_record(&e, 22);
    assert_eq!(d.attrs, 0x10, "internal bit cleared, DIRECTORY added");
    assert_eq!(
        (d.logical, d.allocated, d.ads_count, d.ads_logical),
        (0, 0, 1, 7)
    );
    assert_eq!(by_record(&e, 23).attrs, FILE_ATTRIBUTE_NORMAL);
    let c = by_record(&e, 24);
    assert_eq!(c.reparse_tag, 0x9000_601A, "tag from $FILE_NAME");
    assert_eq!((c.logical, c.allocated), (400_000, 0));
    assert_eq!(stats.nonresident_reparse, 1);
    let n = by_record(&e, 25);
    assert_eq!(
        (n.created, n.modified, n.accessed),
        (100, 101, 103),
        "$FILE_NAME times"
    );
    let x = by_record(&e, 26);
    assert_eq!(x.reparse_tag, 0, "EA size is not a reparse tag");
}

/// Builds a base record at `base` with a resident list naming `exts` (record, seq).
fn listed_base(base: u64, seq: u16, exts: &[(u64, u16)]) -> RecordBuilder {
    let mut list = vec![
        list_entry(0x10, "", 0, base | u64::from(seq) << 48),
        list_entry(0x30, "", 0, base | u64::from(seq) << 48),
    ];
    for &(r, s) in exts {
        list.push(list_entry(0x80, "", 0, r | u64::from(s) << 48));
    }
    RecordBuilder::new(RS)
        .seq(seq)
        .si(0x20, [1, 1, 1])
        .attr_list(&list)
        .name(ROOT, "base", NS_WIN32)
}

fn ext(of: u64, of_seq: u16, seq: u16) -> RecordBuilder {
    RecordBuilder::new(RS)
        .seq(seq)
        .extension_of(of | u64::from(of_seq) << 48)
}

#[test]
fn merges_extension_after_base() {
    let (e, stats) = run(&[
        (50, listed_base(50, 1, &[(51, 3), (52, 1)]).build()),
        (
            51,
            ext(50, 1, 3)
                .name(7 | 1 << 48, "link", NS_WIN32)
                .data_nonresident("", 0, &[(10, Some(100))], 40960, 40000, None, 0)
                .build(),
        ),
        (52, ext(50, 1, 1).data_resident("ads", 9).build()),
        (53, file("after").build()),
    ]);
    assert_eq!(e.len(), 2);
    let b = by_record(&e, 50);
    assert_eq!(names(b), ["base", "link"]);
    assert_eq!(b.link_count, 2);
    assert_eq!((b.logical, b.allocated), (40000, 40960));
    assert_eq!((b.ads_count, b.ads_logical), (1, 9));
    assert_eq!(e[0].record(), 50, "emitted as soon as complete");
    assert_eq!(stats.extension_records, 2);
    assert_eq!(stats.incomplete_entries + stats.skipped(), 0);
}

#[test]
fn merges_extension_before_base() {
    let (e, stats) = run(&[
        (60, ext(70, 2, 1).data_resident("", 500).build()),
        (61, ext(70, 1, 1).data_resident("stale", 1).build()), // wrong base sequence
        (62, ext(70, 2, 1).data_resident("unlisted", 1).build()),
        (70, listed_base(70, 2, &[(60, 1), (61, 1)]).build()),
    ]);
    assert_eq!(e.len(), 1);
    let b = &e[0];
    assert_eq!(b.logical, 500);
    assert_eq!(b.ads_count, 0);
    assert_eq!(stats.skipped_orphan_extension, 2);
    assert_eq!(stats.incomplete_entries, 1, "61 never matched");
}

#[test]
fn missing_and_stray_extensions() {
    let (e, stats) = run(&[
        (80, listed_base(80, 2, &[(81, 1), (82, 1)]).build()),
        (81, ext(80, 1, 1).data_resident("", 5).build()), // stale: base seq 1 != 2
        (82, ext(80, 2, 9).data_resident("", 6).build()), // listed with seq 1, has 9
        (83, ext(80, 2, 1).data_resident("", 7).build()), // not listed
        (85, ext(99, 1, 1).data_resident("", 7).build()), // base 99 never in use
        (99, file("x").not_in_use().build()),
        (100, ext(100, 1, 1).build()), // points to itself
    ]);
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].logical, 0);
    assert_eq!(stats.incomplete_entries, 1);
    assert_eq!(stats.skipped_orphan_extension, 5);
}

#[test]
fn unknown_list_accepts_matching_extensions_until_finish() {
    let base = RecordBuilder::new(RS)
        .seq(4)
        .si(0, [0; 3])
        .attr_list_nonresident(&[(1, Some(9))], 300)
        .name(ROOT, "frag", NS_WIN32);
    let mut emitted_before_finish = 0;
    let mut out = Vec::new();
    let mut p = MftParser::new();
    let recs = [
        (110, base.build()),
        (
            111,
            ext(110, 4, 1)
                .data_nonresident("", 0, &[(5, Some(1))], 20480, 20000, None, 0)
                .build(),
        ),
        (112, ext(110, 4, 1).name(ROOT, "frag2", NS_WIN32).build()),
        (113, ext(110, 3, 1).data_resident("old", 3).build()),
    ];
    for (n, r) in recs {
        p.feed(n, &mut r.clone(), &mut |e: MftEntry| {
            emitted_before_finish += 1;
            out.push(e);
            ControlFlow::Continue(())
        })
        .unwrap();
    }
    assert_eq!(emitted_before_finish, 0);
    let stats = p
        .finish(&mut |e: MftEntry| {
            out.push(e);
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(names(&out[0]), ["frag", "frag2"]);
    assert_eq!(out[0].logical, 20000);
    assert_eq!(stats.incomplete_entries, 0);
    assert_eq!(stats.skipped_orphan_extension, 1);
}

#[test]
fn out_of_order_and_abort() {
    let (_, stats) = run(&[
        (5, file("a").build()),
        (5, file("b").build()),
        (4, file("c").build()),
    ]);
    assert_eq!(stats.skipped_out_of_order, 2);
    assert_eq!(stats.entries, 1);

    let mut p = MftParser::new();
    let r = p.feed(1, &mut file("a").build(), &mut |_| ControlFlow::Break(()));
    assert!(matches!(r, Err(MftError::Aborted)));
}

#[test]
fn names_per_entry_are_capped() {
    // A base with an unknown (non-resident) list accepts every matching extension record;
    // 40 extension records with 30 names each exceed the cap.
    const BIG: usize = 4096;
    let base = RecordBuilder::new(BIG)
        .seq(2)
        .si(0, [0; 3])
        .attr_list_nonresident(&[(1, Some(9))], 300)
        .name(ROOT, "base", NS_WIN32);
    let mut recs = vec![(1000, base.build())];
    for i in 0..40u64 {
        let mut b = RecordBuilder::new(BIG).seq(1).extension_of(1000 | 2 << 48);
        for j in 0..30 {
            b = b.name(ROOT, &format!("n{i}_{j}"), NS_WIN32);
        }
        recs.push((1001 + i, b.build()));
    }
    let (e, stats) = run(&recs);
    assert_eq!(e.len(), 1);
    assert_eq!(e[0].names.len(), MAX_NAMES_PER_ENTRY);
    assert_eq!(e[0].link_count as usize, MAX_NAMES_PER_ENTRY);
    assert_eq!(
        stats.names_dropped,
        (1 + 40 * 30 - MAX_NAMES_PER_ENTRY) as u64
    );
}

#[test]
fn pending_bases_are_capped() {
    let mut out = Vec::new();
    let mut p = MftParser::with_limits(1, 100);
    let recs = [
        (50, listed_base(50, 1, &[(60, 1)]).build()),
        // Over the cap: emitted at once, incomplete.
        (51, listed_base(51, 1, &[(61, 1)]).build()),
        (60, ext(50, 1, 1).data_resident("", 5).build()),
        (61, ext(51, 1, 1).data_resident("", 6).build()),
    ];
    for (n, r) in recs {
        p.feed(n, &mut r.clone(), &mut |e: MftEntry| {
            out.push(e);
            ControlFlow::Continue(())
        })
        .unwrap();
    }
    let stats = p
        .finish(&mut |e: MftEntry| {
            out.push(e);
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(
        out.iter().map(MftEntry::record).collect::<Vec<_>>(),
        [51, 50]
    );
    assert_eq!(by_record(&out, 50).logical, 5);
    assert_eq!(by_record(&out, 51).logical, 0);
    assert_eq!(stats.incomplete_entries, 1);
    assert_eq!(
        stats.skipped_orphan_extension, 1,
        "61 arrived after 51 was emitted"
    );
}

#[test]
fn early_extensions_are_capped() {
    let (out, stats) = {
        let mut out = Vec::new();
        let mut p = MftParser::with_limits(100, 2);
        let recs = [
            (60, ext(70, 1, 1).data_resident("", 500).build()),
            (61, ext(71, 1, 1).data_resident("", 501).build()),
            // Over the cap: dropped.
            (62, ext(72, 1, 1).data_resident("", 502).build()),
            (70, listed_base(70, 1, &[(60, 1)]).build()),
            (71, listed_base(71, 1, &[(61, 1)]).build()),
            (72, listed_base(72, 1, &[(62, 1)]).build()),
            // Room again: 70 and 71 took their early records.
            (73, ext(75, 1, 1).data_resident("", 503).build()),
            (75, listed_base(75, 1, &[(73, 1)]).build()),
        ];
        let mut sink = |e: MftEntry| {
            out.push(e);
            ControlFlow::Continue(())
        };
        for (n, r) in recs {
            p.feed(n, &mut r.clone(), &mut sink).unwrap();
        }
        let stats = p.finish(&mut sink).unwrap();
        (out, stats)
    };
    assert_eq!(by_record(&out, 70).logical, 500);
    assert_eq!(by_record(&out, 71).logical, 501);
    assert_eq!(by_record(&out, 72).logical, 0);
    assert_eq!(by_record(&out, 75).logical, 503);
    assert_eq!(stats.skipped_orphan_extension, 1, "62 dropped");
    assert_eq!(stats.incomplete_entries, 1, "72 never got 62");
}

#[test]
fn parses_standalone_mft_bytes() {
    let mut bytes = [
        file("$MFT").build(),
        vec![0; RS],
        file("two").build(),
        listed_base(3, 1, &[(4, 1)]).build(),
        ext(3, 1, 1).data_resident("", 77).build(),
    ]
    .concat();
    let mut out = Vec::new();
    let stats = parse_mft_bytes(&mut bytes, &mut |e: MftEntry| {
        out.push(e);
        ControlFlow::Continue(())
    })
    .unwrap();
    assert_eq!(out.len(), 3);
    assert_eq!(by_record(&out, 3).logical, 77);
    assert_eq!(stats.records_total, 5);
    assert!(parse_mft_bytes(&mut [0u8; 1024], &mut |_| ControlFlow::Continue(())).is_err());
}

// ---------------------------------------------------------------------------------------------
// Volumes
// ---------------------------------------------------------------------------------------------

/// Records every read and checks sector alignment.
struct Recording {
    inner: MemVolume,
    sector: u64,
    reads: Vec<(u64, usize)>,
}

impl VolumeRead for Recording {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        assert!(
            offset.is_multiple_of(self.sector),
            "unaligned offset {offset}"
        );
        assert_eq!(
            buf.len() as u64 % self.sector,
            0,
            "unaligned length {}",
            buf.len()
        );
        self.reads.push((offset, buf.len()));
        self.inner.read_at(offset, buf)
    }
}

const CLUSTER: u64 = 512;

/// Record 0 describing `runs` (clusters, lcn) with `n` records of `RS` bytes.
fn mft_record0(runs: &[(u64, Option<u64>)], n: usize) -> RecordBuilder {
    let clusters: u64 = runs.iter().map(|r| r.0).sum();
    RecordBuilder::new(RS)
        .si(0x06, [0; 3])
        .name(ROOT, "$MFT", NS_WIN32)
        .data_nonresident("", 0, runs, clusters * CLUSTER, (n * RS) as u64, None, 0)
}

/// `n` records: 0 = `rec0`, 5 = root, the rest numbered user files `f<N>`.
fn records(rec0: Vec<u8>, n: usize, extra: &[(usize, Vec<u8>)]) -> Vec<Vec<u8>> {
    let mut v: Vec<Vec<u8>> = (0..n)
        .map(|i| match i {
            0 => rec0.clone(),
            5 => RecordBuilder::new(RS)
                .seq(5)
                .dir()
                .si(0x06, [0; 3])
                .name(ROOT, ".", NS_WIN32)
                .build(),
            1..16 => vec![0; RS],
            _ => file(&format!("f{i}")).data_resident("", i).build(),
        })
        .collect();
    for (i, r) in extra {
        v[*i] = r.clone();
    }
    v
}

fn scan_all<V: VolumeRead>(reader: &mut MftReader<V>) -> (Vec<MftEntry>, MftStats) {
    let mut out = Vec::new();
    let stats = reader
        .scan(&mut |e: MftEntry| {
            out.push(e);
            ControlFlow::Continue(())
        })
        .unwrap();
    out.sort_by_key(MftEntry::record);
    (out, stats)
}

#[test]
fn reads_contiguous_mft() {
    let n = 32;
    let runs = [(64, Some(16))];
    let recs = records(mft_record0(&runs, n).build(), n, &[]);
    let vol = build_volume(512, 1, RS, 512, &[(Some(16), 64)], &recs);
    let mut reader = MftReader::open(Recording {
        inner: MemVolume(vol),
        sector: 512,
        reads: vec![],
    })
    .unwrap()
    .with_chunk_size(1536); // 1.5 records: records straddle reads
    assert_eq!(reader.record_count(), 32);
    assert_eq!(reader.boot().record_size, 1024);
    assert_eq!(
        reader.mft_runs(),
        [DataRun {
            vcn: 0,
            clusters: 64,
            lcn: Some(16)
        }]
    );
    let (e, stats) = scan_all(&mut reader);
    assert_eq!(e.len(), 2 + 16);
    let mft = by_record(&e, 0);
    assert_eq!((mft.logical, mft.allocated), (32 * 1024, 64 * 512));
    assert!(mft.is_metafile());
    assert_eq!(by_record(&e, 31).logical, 31);
    assert_eq!(stats.records_total, 32);
    assert_eq!(stats.records_read, 32);
    assert_eq!(stats.free, 14);
    assert_eq!(stats.skipped(), 0);
    let vol = reader.into_inner();
    assert!(
        vol.reads
            .iter()
            .skip(2)
            .all(|&(o, l)| o.is_multiple_of(CLUSTER) && (l as u64).is_multiple_of(CLUSTER))
    );
}

#[test]
fn reads_fragmented_mft_with_default_chunks() {
    let n = 32;
    // 21 + 43 clusters: record 10 straddles the fragments.
    let runs = [(21, Some(16)), (43, Some(100))];
    let recs = records(mft_record0(&runs, n).build(), n, &[]);
    let vol = build_volume(512, 1, RS, 256, &[(Some(16), 21), (Some(100), 43)], &recs);
    for chunk in [DEFAULT_CHUNK_SIZE, 512, 1024, 3584] {
        let mut reader = MftReader::open(MemVolume(vol.clone()))
            .unwrap()
            .with_chunk_size(chunk);
        let (e, stats) = scan_all(&mut reader);
        assert_eq!(e.len(), 18, "chunk {chunk}");
        assert_eq!(by_record(&e, 16).logical, 16);
        assert_eq!(stats.skipped(), 0);
    }
}

#[test]
fn reads_mft_with_attribute_list() {
    let n = 32;
    let seq0 = 1;
    let list = [
        list_entry(0x10, "", 0, seq0 << 48),
        list_entry(0x30, "", 0, seq0 << 48),
        list_entry(0x80, "", 0, seq0 << 48),
        list_entry(0x80, "", 41, 15 | 1 << 48),
    ];
    let rec0 = RecordBuilder::new(RS)
        .si(0x06, [0; 3])
        .attr_list(&list)
        .name(ROOT, "$MFT", NS_WIN32)
        .data_nonresident(
            "",
            0,
            &[(41, Some(16))],
            64 * CLUSTER,
            (n * RS) as u64,
            None,
            0,
        );
    let rec15 = ext(0, 1, 1).data_nonresident("", 41, &[(23, Some(100))], 0, 0, None, 0);
    let recs = records(rec0.build(), n, &[(15, rec15.build())]);
    let vol = build_volume(512, 1, RS, 256, &[(Some(16), 41), (Some(100), 23)], &recs);
    let mut reader = MftReader::open(MemVolume(vol)).unwrap();
    assert_eq!(
        reader.mft_runs(),
        [
            DataRun {
                vcn: 0,
                clusters: 41,
                lcn: Some(16)
            },
            DataRun {
                vcn: 41,
                clusters: 23,
                lcn: Some(100)
            }
        ]
    );
    let (e, stats) = scan_all(&mut reader);
    assert_eq!(e.len(), 18);
    assert_eq!(by_record(&e, 0).logical, 32 * 1024);
    assert_eq!(stats.extension_records, 1);
    assert_eq!(stats.skipped() + stats.incomplete_entries, 0);
}

#[test]
fn reads_mft_with_nonresident_attribute_list_and_chained_extensions() {
    let n = 32;
    // Record 16 is described by the second extent, which record 12 describes; listing 16
    // first forces a retry.
    let list = [
        list_entry(0x10, "", 0, 1 << 48),
        list_entry(0x80, "", 0, 1 << 48),
        list_entry(0x80, "", 36, 16 | 1 << 48),
        list_entry(0x80, "", 26, 12 | 1 << 48),
    ]
    .concat();
    let rec0 = RecordBuilder::new(RS)
        .si(0x06, [0; 3])
        .attr_list_nonresident(&[(1, Some(200))], list.len() as u64)
        .name(ROOT, "$MFT", NS_WIN32)
        .data_nonresident(
            "",
            0,
            &[(26, Some(16))],
            64 * CLUSTER,
            (n * RS) as u64,
            None,
            0,
        );
    let rec12 = ext(0, 1, 1).data_nonresident("", 26, &[(10, Some(100))], 0, 0, None, 0);
    let rec16 = ext(0, 1, 1).data_nonresident("", 36, &[(28, Some(150))], 0, 0, None, 0);
    let recs = records(rec0.build(), n, &[(12, rec12.build()), (16, rec16.build())]);
    let mut vol = build_volume(
        512,
        1,
        RS,
        256,
        &[(Some(16), 26), (Some(100), 10), (Some(150), 28)],
        &recs,
    );
    vol[200 * 512..200 * 512 + list.len()].copy_from_slice(&list);
    let mut reader = MftReader::open(MemVolume(vol)).unwrap();
    assert_eq!(reader.mft_runs().len(), 3);
    let (e, stats) = scan_all(&mut reader);
    // 0, 5 and user files 17..32.
    assert_eq!(e.len(), 17);
    assert_eq!(stats.extension_records, 2);
    assert_eq!(stats.skipped(), 0);
    assert_eq!(
        stats.incomplete_entries, 0,
        "unknown list: $MFT emitted at finish"
    );
}

#[test]
fn too_many_mft_extension_records_are_rejected() {
    let n = 32;
    let mut list = vec![list_entry(0x80, "", 0, 1 << 48)];
    for r in 0..=MAX_MFT_EXTENSIONS as u64 {
        list.push(list_entry(0x80, "", 64 + r, (100 + r) | 1 << 48));
    }
    let list = list.concat();
    let clusters = (list.len() as u64).div_ceil(CLUSTER);
    let rec0 = RecordBuilder::new(RS)
        .si(0x06, [0; 3])
        .attr_list_nonresident(&[(clusters, Some(300))], list.len() as u64)
        .name(ROOT, "$MFT", NS_WIN32)
        .data_nonresident(
            "",
            0,
            &[(64, Some(16))],
            64 * CLUSTER,
            (n * RS) as u64,
            None,
            0,
        );
    let recs = records(rec0.build(), n, &[]);
    let mut vol = build_volume(512, 1, RS, 300 + clusters, &[(Some(16), 64)], &recs);
    vol[300 * 512..300 * 512 + list.len()].copy_from_slice(&list);
    let err = MftReader::open(MemVolume(vol)).unwrap_err();
    assert!(
        matches!(err, MftError::MftLayout(m) if m.contains("too many")),
        "{err}"
    );
}

#[test]
fn sparse_mft_run_counts_unmapped_records() {
    let n = 32;
    let runs = [(41, Some(16)), (4, None), (19, Some(100))];
    let recs = records(mft_record0(&runs, n).build(), n, &[]);
    let vol = build_volume(
        512,
        1,
        RS,
        256,
        &[(Some(16), 41), (None, 4), (Some(100), 19)],
        &recs,
    );
    for chunk in [512, DEFAULT_CHUNK_SIZE] {
        let mut reader = MftReader::open(MemVolume(vol.clone()))
            .unwrap()
            .with_chunk_size(chunk);
        let (e, stats) = scan_all(&mut reader);
        // Records 20 (partly), 21, 22 (partly) are lost.
        assert_eq!(stats.skipped_unmapped, 3);
        assert!(e.iter().all(|x| !(20..=22).contains(&x.record())));
        assert_eq!(by_record(&e, 19).logical, 19);
        assert_eq!(by_record(&e, 23).logical, 23);
        assert_eq!(e.len(), 18 - 3);
    }
}

#[test]
fn reader_on_4k_sectors_and_clusters() {
    let n = 16;
    let rs = 4096;
    let rec0 = RecordBuilder::new(rs)
        .si(0x06, [0; 3])
        .name(ROOT, "$MFT", NS_WIN32)
        .data_nonresident("", 0, &[(16, Some(4))], 16 * 4096, (n * rs) as u64, None, 0);
    let recs: Vec<Vec<u8>> = (0..n)
        .map(|i| match i {
            0 => rec0.build(),
            5 => RecordBuilder::new(rs)
                .dir()
                .si(0, [0; 3])
                .name(ROOT, ".", NS_WIN32)
                .build(),
            _ => vec![0; rs],
        })
        .collect();
    let vol = build_volume(4096, 1, rs, 64, &[(Some(4), 16)], &recs);
    let mut reader = MftReader::open(Recording {
        inner: MemVolume(vol),
        sector: 4096,
        reads: vec![],
    })
    .unwrap();
    let (e, _) = scan_all(&mut reader);
    assert_eq!(e.len(), 2);
}

#[test]
fn reader_errors() {
    let n = 32;
    let runs = [(64, Some(16))];
    let recs = records(mft_record0(&runs, n).build(), n, &[]);
    let good = build_volume(512, 1, RS, 512, &[(Some(16), 64)], &recs);

    let mut v = good.clone();
    v[3] = b'F';
    assert!(matches!(
        MftReader::open(MemVolume(v)),
        Err(MftError::NotNtfs)
    ));

    let mut v = good.clone();
    v[16 * 512 + 510] ^= 1; // torn record 0
    assert!(matches!(
        MftReader::open(MemVolume(v)),
        Err(MftError::MftRecord(_))
    ));

    let resident = RecordBuilder::new(RS)
        .si(0, [0; 3])
        .name(ROOT, "$MFT", NS_WIN32)
        .data_resident("", 10);
    let recs2 = records(resident.build(), n, &[]);
    let v = build_volume(512, 1, RS, 512, &[(Some(16), 64)], &recs2);
    assert!(matches!(
        MftReader::open(MemVolume(v)),
        Err(MftError::MftRecord(_))
    ));

    // Extent gap: second extent starts at VCN 45 instead of 41.
    let list = [
        list_entry(0x80, "", 0, 1 << 48),
        list_entry(0x80, "", 45, 15 | 1 << 48),
    ];
    let rec0 = RecordBuilder::new(RS)
        .si(0, [0; 3])
        .attr_list(&list)
        .name(ROOT, "$MFT", NS_WIN32)
        .data_nonresident(
            "",
            0,
            &[(41, Some(16))],
            64 * CLUSTER,
            (n * RS) as u64,
            None,
            0,
        );
    let rec15 = ext(0, 1, 1).data_nonresident("", 45, &[(23, Some(100))], 0, 0, None, 0);
    let recs3 = records(rec0.build(), n, &[(15, rec15.build())]);
    let v = build_volume(512, 1, RS, 256, &[(Some(16), 41), (Some(100), 23)], &recs3);
    assert!(matches!(
        MftReader::open(MemVolume(v)),
        Err(MftError::MftLayout("gap or overlap in $MFT data runs"))
    ));
    // Extension record outside the known extent.
    let rec0 = RecordBuilder::new(RS)
        .si(0, [0; 3])
        .attr_list(&[
            list_entry(0x80, "", 0, 1 << 48),
            list_entry(0x80, "", 21, 15 | 1 << 48),
        ])
        .name(ROOT, "$MFT", NS_WIN32)
        .data_nonresident(
            "",
            0,
            &[(21, Some(16))],
            64 * CLUSTER,
            (n * RS) as u64,
            None,
            0,
        );
    let rec15 = ext(0, 1, 1).data_nonresident("", 21, &[(43, Some(100))], 0, 0, None, 0);
    let recs4 = records(rec0.build(), n, &[(15, rec15.build())]);
    let v = build_volume(512, 1, RS, 256, &[(Some(16), 21), (Some(100), 43)], &recs4);
    assert!(matches!(
        MftReader::open(MemVolume(v)),
        Err(MftError::MftLayout("cannot locate $MFT extension records"))
    ));

    // Volume shorter than the $MFT: I/O error during the scan.
    let mut reader = MftReader::open(MemVolume(good[..40 * 512].to_vec())).unwrap();
    assert!(matches!(
        reader.scan(&mut |_| ControlFlow::Continue(())),
        Err(MftError::Io(_))
    ));
    assert!(matches!(
        MftReader::open(MemVolume(vec![0; 100])),
        Err(MftError::Io(_))
    ));
}

#[test]
fn progress_and_cancellation() {
    struct Sink {
        entries: usize,
        progress: Vec<(u64, u64)>,
        stop_after: usize,
    }
    impl MftSink for Sink {
        fn entry(&mut self, _: MftEntry) -> ControlFlow<()> {
            self.entries += 1;
            ControlFlow::Continue(())
        }
        fn progress(&mut self, done: u64, total: u64) -> ControlFlow<()> {
            self.progress.push((done, total));
            if self.progress.len() >= self.stop_after {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        }
    }
    let n = 32;
    let recs = records(mft_record0(&[(64, Some(16))], n).build(), n, &[]);
    let vol = build_volume(512, 1, RS, 512, &[(Some(16), 64)], &recs);
    let mut s = Sink {
        entries: 0,
        progress: vec![],
        stop_after: usize::MAX,
    };
    MftReader::open(MemVolume(vol.clone()))
        .unwrap()
        .with_chunk_size(8192)
        .scan(&mut s)
        .unwrap();
    assert_eq!(s.progress.len(), 4);
    assert_eq!(s.progress.last(), Some(&(32, 32)));
    let mut s = Sink {
        entries: 0,
        progress: vec![],
        stop_after: 1,
    };
    let r = MftReader::open(MemVolume(vol))
        .unwrap()
        .with_chunk_size(8192)
        .scan(&mut s);
    assert!(matches!(r, Err(MftError::Aborted)));
    assert_eq!(s.entries, 2, "records 0..8: $MFT and the root only");
}

// ---------------------------------------------------------------------------------------------
// Robustness
// ---------------------------------------------------------------------------------------------

fn rich_record() -> RecordBuilder {
    RecordBuilder::new(RS)
        .si(0x420, [1, 2, 3])
        .attr_list(&[
            list_entry(0x80, "", 0, 9 | 1 << 48),
            list_entry(0x80, "", 4, 10 | 1 << 48),
        ])
        .name(ROOT, "rich", NS_WIN32)
        .name(ROOT, "RICH~1", NS_DOS)
        .reparse(IO_REPARSE_TAG_WOF)
        .data_nonresident(
            "",
            0,
            &[(4, Some(30)), (2, None)],
            24576,
            20000,
            Some(8192),
            0x8001,
        )
        .data_nonresident(
            "WofCompressedData",
            0,
            &[(1, Some(50))],
            4096,
            3000,
            None,
            0,
        )
        .data_resident("ads", 12)
}

fn feed_one(rec: &mut [u8]) {
    let mut p = MftParser::new();
    let mut sink = |_| ControlFlow::Continue(());
    let _ = p.feed(9, rec, &mut sink);
    let _ = p.feed(
        10,
        &mut ext(9, 1, 1).data_resident("x", 3).build(),
        &mut sink,
    );
    let _ = p.finish(&mut sink);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn random_records_never_panic(mut rec in proptest::collection::vec(any::<u8>(), RS)) {
        feed_one(&mut rec);
        rec[0..4].copy_from_slice(b"FILE");
        feed_one(&mut rec);
    }

    #[test]
    fn mutated_records_never_panic(
        muts in proptest::collection::vec((0usize..RS, any::<u8>()), 1..12),
        reprotect in any::<bool>(),
    ) {
        let b = rich_record();
        let mut raw = b.build_raw();
        for (i, v) in muts {
            raw[i] = v;
        }
        let mut rec = if reprotect { b.protect(raw) } else { raw };
        feed_one(&mut rec);
    }

    #[test]
    fn random_runlists_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..64), vcn in any::<u64>()) {
        let mut v = Vec::new();
        let _ = crate::runlist::decode(&bytes, vcn, &mut v);
    }

    #[test]
    fn random_boot_sectors_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..600)) {
        let _ = BootSector::parse(&bytes);
    }

    #[test]
    fn mutated_volumes_never_panic(
        muts in proptest::collection::vec((0usize..(64 * 512 + 16 * 512), any::<u8>()), 1..16),
        chunk in 1usize..5000,
    ) {
        let n = 32;
        let list = [
            list_entry(0x80, "", 0, 1 << 48),
            list_entry(0x80, "", 41, 15 | 1 << 48),
        ];
        let rec0 = RecordBuilder::new(RS)
            .si(0x06, [0; 3])
            .attr_list(&list)
            .name(ROOT, "$MFT", NS_WIN32)
            .data_nonresident("", 0, &[(41, Some(16))], 64 * CLUSTER, (n * RS) as u64, None, 0);
        let rec15 = ext(0, 1, 1).data_nonresident("", 41, &[(23, Some(100))], 0, 0, None, 0);
        let recs = records(rec0.build(), n, &[(15, rec15.build()), (20, rich_record().build())]);
        let mut vol = build_volume(512, 1, RS, 256, &[(Some(16), 41), (Some(100), 23)], &recs);
        for (i, v) in muts {
            // Boot sector or anywhere in the two fragments.
            let at = if i < 512 {
                i
            } else if i < 512 + 41 * 512 {
                16 * 512 + (i - 512)
            } else {
                100 * 512 + (i - 512 - 41 * 512) % (23 * 512)
            };
            vol[at] = v;
        }
        if let Ok(r) = MftReader::open(MemVolume(vol)) {
            let _ = r.with_chunk_size(chunk).scan(&mut |_| ControlFlow::Continue(()));
        }
    }

    #[test]
    fn random_mft_bytes_never_panic(mut bytes in proptest::collection::vec(any::<u8>(), 0..4096)) {
        if bytes.len() >= 4 {
            bytes[0..4].copy_from_slice(b"FILE");
        }
        let _ = parse_mft_bytes(&mut bytes, &mut |_| ControlFlow::Continue(()));
    }
}

/// Throughput on one million synthetic records (`cargo test -p ods-mft --release -- --ignored
/// --nocapture bench`).
#[test]
#[ignore = "benchmark"]
fn bench_parse_one_million_records() {
    let template = rich_record().build();
    let plain = file("some-file-name.txt")
        .data_nonresident("", 0, &[(10, Some(100))], 40960, 40000, None, 0)
        .build();
    let mut buf = vec![0u8; RS];
    let mut p = MftParser::new();
    let mut n = 0u64;
    let mut sink = |e: MftEntry| {
        n += e.logical & 1;
        ControlFlow::Continue(())
    };
    let start = std::time::Instant::now();
    for i in 0..1_000_000u64 {
        buf.copy_from_slice(if i % 50 == 0 { &template } else { &plain });
        p.feed(i, &mut buf, &mut sink).unwrap();
    }
    let stats = p.finish(&mut sink).unwrap();
    let elapsed = start.elapsed();
    println!("1M records in {elapsed:?}; {stats:?}");
    assert!(stats.entries >= 980_000);
}
