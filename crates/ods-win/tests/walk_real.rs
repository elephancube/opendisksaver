//! Real-disk walks (Windows only; run with `--release -- --ignored --nocapture`).
#![cfg(windows)]

use std::path::PathBuf;
use std::time::Instant;

use ods_core::aggregate::{SizeMode, aggregate};
use ods_core::model::{NodeFlags, NodeId};
use ods_core::scan::{CancelToken, ScanProgress, ScanRoot, run_scan};
use ods_core::volume::VolumeProvider;
use ods_win::volume::WinVolumeProvider;
use ods_win::walk::WalkScanner;

fn walk_report(path: &std::path::Path, expect_merge: bool) {
    let upper = path.to_string_lossy().to_ascii_uppercase();
    let vol = WinVolumeProvider
        .list()
        .expect("volumes")
        .into_iter()
        .find(|v| upper.starts_with(&v.mount_path.to_ascii_uppercase()))
        .expect("volume of path")
        .info;
    let stable = vol.fs_id_stable;
    let scanner = WalkScanner::new(vol);
    let t = Instant::now();
    let tree = run_scan(
        &scanner,
        &ScanRoot::new(path),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .expect("scan");
    let scan_time = t.elapsed();
    let skipped = tree.outcome.skipped_total();
    let not_followed = tree.outcome.not_followed_links;
    let t = Instant::now();
    let agg = aggregate(tree);
    let agg_time = t.elapsed();
    let n = agg.len();
    let extra = (0..n)
        .filter(|&i| {
            agg.table()
                .flags(NodeId(i as u32))
                .contains(NodeFlags::LINK_EXTRA)
        })
        .count();
    let entities = n - extra;
    let logical = agg.size(agg.root(), SizeMode::Logical);
    let allocated = agg.size(agg.root(), SizeMode::Allocated);
    println!(
        "WALK {}: entries={n} entities={entities} (link-extra rows={extra}) merged={} \
         logical={logical} allocated={allocated} scan={scan_time:?} aggregate={agg_time:?} \
         skipped={skipped} not_followed={not_followed}",
        path.display(),
        agg.hardlinks_merged()
    );
    if expect_merge {
        if stable {
            assert!(entities < n, "expected hardlinks to merge");
        } else {
            println!("WALK note: volume ids not stable; merge assertion skipped");
        }
    }
}

fn windir() -> PathBuf {
    PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into()))
}

#[test]
#[ignore = "walks the real disk"]
fn walk_real_winsxs() {
    walk_report(&windir().join("WinSxS"), true);
}

#[test]
#[ignore = "walks the real disk"]
fn walk_real_system32() {
    walk_report(&windir().join("System32"), false);
}
