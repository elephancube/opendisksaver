//! Memory / time measurements on a synthetic tree (run with `--release -- --ignored --nocapture`).

use std::time::Instant;

use ods_core::aggregate::{SizeMode, aggregate};
use ods_core::scan::mock::{MockNode, MockScanner, dir, file, hardlink, mock_volume};
use ods_core::scan::{CancelToken, ScanProgress, ScanRoot, run_scan};

const TARGET_NODES: usize = 1_200_000;
const MAX_BYTES_PER_NODE: f64 = 160.0;

/// Small deterministic PRNG (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// A realistic name: ASCII mostly (avg ~20 bytes), some Japanese / accented.
fn name(rng: &mut Rng, i: usize, is_dir: bool) -> String {
    const STEMS: [&str; 8] = [
        "report",
        "image_cache",
        "node_modules",
        "Microsoft.Windows",
        "data",
        "backup",
        "thumb",
        "log",
    ];
    let stem = STEMS[rng.below(8) as usize];
    let ext = if is_dir {
        ""
    } else {
        [".dll", ".txt", ".png", ".json", ".manifest", ".mui"][rng.below(6) as usize]
    };
    match i % 20 {
        0 => format!("ファイル_{i}{ext}"),
        1 => format!("café_résumé_{i}{ext}"),
        _ => format!("{stem}_{i:07}_x{ext}"),
    }
}

/// ~`total` nodes: ~10% directories, ~3% of files are hardlink names (pairs/triples).
fn build_tree(total: usize) -> (MockNode, usize) {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let n_dirs = total / 10;
    // Dir i (>0) hangs under an earlier dir; biased to recent dirs for depth.
    let mut parent = vec![0usize; n_dirs];
    for (i, p) in parent.iter_mut().enumerate().skip(1) {
        let span = (i as u64).min(2000);
        *p = i - 1 - rng.below(span) as usize;
    }
    let mut kids: Vec<Vec<MockNode>> = (0..n_dirs).map(|_| Vec::new()).collect();
    let n_files = total - n_dirs;
    let mut next_id: u128 = 1;
    let mut f = 0;
    let mut count = n_dirs;
    while f < n_files {
        let d = rng.below(n_dirs as u64) as usize;
        let size = rng.below(1 << 20);
        if rng.below(100) < 3 {
            // A hardlinked file with 2-3 names in random directories.
            let id = next_id;
            next_id += 1;
            let names = 2 + rng.below(2) as usize;
            for k in 0..names {
                let d2 = if k == 0 {
                    d
                } else {
                    rng.below(n_dirs as u64) as usize
                };
                kids[d2].push(hardlink(name(&mut rng, f, false), id, size));
                f += 1;
                count += 1;
            }
        } else {
            let id = next_id;
            next_id += 1;
            kids[d].push(file(name(&mut rng, f, false), size).fs_id(id));
            f += 1;
            count += 1;
        }
    }
    // Parents precede children, so build bottom-up in reverse index order.
    let mut subdirs: Vec<Vec<usize>> = (0..n_dirs).map(|_| Vec::new()).collect();
    for (c, &p) in parent.iter().enumerate().skip(1) {
        subdirs[p].push(c);
    }
    let mut built: Vec<Option<MockNode>> = (0..n_dirs).map(|_| None).collect();
    for i in (0..n_dirs).rev() {
        let mut ch = std::mem::take(&mut kids[i]);
        for &c in &subdirs[i] {
            ch.push(built[c].take().expect("child built"));
        }
        built[i] = Some(dir(
            if i == 0 {
                String::new()
            } else {
                name(&mut rng, i, true)
            },
            ch,
        ));
    }
    (built[0].take().expect("root"), count)
}

#[test]
#[ignore = "perf measurement"]
fn perf_memory_and_time_1_2m_nodes() {
    let t0 = Instant::now();
    let (root, approx) = build_tree(TARGET_NODES);
    let gen_time = t0.elapsed();
    let scanner = MockScanner::new(mock_volume(true), root);

    let t1 = Instant::now();
    let tree = run_scan(
        &scanner,
        &ScanRoot::new("/"),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .expect("scan");
    let build = t1.elapsed();
    drop(scanner);

    let n = tree.table.len();
    let table_bytes = tree.table.heap_bytes();
    let name_bytes = tree.table.names().heap_bytes();
    let t2 = Instant::now();
    let agg = aggregate(tree);
    let agg_time = t2.elapsed();
    let agg_bytes = agg.heap_bytes();

    let table_per = table_bytes as f64 / n as f64;
    let agg_per = agg_bytes as f64 / n as f64;
    let total_per = (table_bytes + agg_bytes) as f64 / n as f64;
    let merged = (0..n)
        .filter(|&i| {
            agg.table()
                .flags(ods_core::model::NodeId(i as u32))
                .contains(ods_core::model::NodeFlags::LINK_EXTRA)
        })
        .count();
    let root_size = agg.size(agg.root(), SizeMode::Logical);
    println!("PERF nodes={n} (approx {approx}) tree-gen={gen_time:?}");
    println!("PERF run_scan(build table)={build:?} aggregate={agg_time:?}");
    println!(
        "PERF table={table_bytes} B ({table_per:.1} B/node, names={name_bytes} B = {:.1} B/node) \
         aggregate={agg_bytes} B ({agg_per:.1} B/node) total={total_per:.1} B/node",
        name_bytes as f64 / n as f64
    );
    println!("PERF link-extra rows={merged} root logical={root_size}");
    assert!(merged > 0, "expected merged hardlinks");
    assert!(
        total_per <= MAX_BYTES_PER_NODE,
        "{total_per:.1} B/node exceeds {MAX_BYTES_PER_NODE}"
    );
}
