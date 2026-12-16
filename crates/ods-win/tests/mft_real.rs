//! Speed and memory measurements of the whole fast-scan pipeline the app uses:
//! scanner -> `TreeBuilder` (`run_scan_with`) -> `aggregate`. All tests are `#[ignore]`d.
//!
//! Synthetic (no UAC, any machine; the record stream is generated lazily, so the process
//! memory is only the scan result):
//!
//! ```text
//! cargo test -p ods-win --release --test mft_real synthetic -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Environment: `ODS_SYNTH_FILES` (default 1000000), `ODS_MAX_NODES` (folder-only switch-over,
//! default 5000000), `ODS_SYNTH_LATE_PARENT_PCT` (files listed before their directory, default 5).
//!
//! Real C: drive through the elevated helper (shows ONE UAC prompt; build the helper first so
//! it sits next to the test executable):
//!
//! ```text
//! cargo build --release -p ods-mft-helper
//! cargo test -p ods-win --release --test mft_real real_c_drive -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Run one test per process (`--test-threads=1` and a name filter), because the peak working
//! set is a per-process figure. `ODS_MFT_VOLUME` selects another drive (default `C:`).
//!
//! Drop diagnostics and the MFT vs walk differential (ONE UAC prompt for the helper; the walk
//! runs non-elevated in the test process; prints masked directory paths only):
//!
//! ```text
//! cargo build --profile profiling -p ods-mft-helper
//! cargo test --profile profiling -p ods-win --test mft_real real_drop_diagnostics -- --ignored --nocapture --test-threads=1
//! ```
//!
//! `ODS_DIFF_MIN_FILES` / `ODS_DIFF_MIN_MIB` set the differential's print thresholds
//! (default 50 files / 64 MiB), `ODS_DIAG_TOP` the number of cut-off directories (default 20).
//! The walk half alone (no UAC) prints the per-folder table:
//!
//! ```text
//! cargo test --profile profiling -p ods-win --test mft_real walk_folder_summary -- --ignored --nocapture --test-threads=1
//! ```
#![cfg(windows)]
#![allow(unsafe_code, clippy::print_stdout)]

mod common;

use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ods_core::aggregate::aggregate;
use ods_core::model::{FsKind, VolumeInfo};
use ods_core::scan::{
    BuildLimits, CancelToken, DirBatch, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanRoot,
    ScanSink, Scanner, run_scan_with,
};
use ods_core::volume::{VolumeEntry, VolumeProvider};
use ods_ipc::{ScanOptions, ServerMsg, VolumeSpec, WireName, WireRecord};
use ods_mft::make_frn;
use ods_win::mft_pipe::{ClientConfig, HelperLauncher, MftSession, default_helper_path};
use ods_win::mft_scanner::diag::{DropAnalysis, PathMask};
use ods_win::mft_scanner::{MftScanner, RecordStreamScanner};
use ods_win::volume::WinVolumeProvider;

// ---------------------------------------------------------------------------------------------
// Process memory (GetProcessMemoryInfo without extra `windows` features)
// ---------------------------------------------------------------------------------------------

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct ProcessMemoryCountersEx {
    cb: u32,
    page_fault_count: u32,
    peak_working_set: usize,
    working_set: usize,
    quota_peak_paged_pool: usize,
    quota_paged_pool: usize,
    quota_peak_non_paged_pool: usize,
    quota_non_paged_pool: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetProcessMemoryInfo(
        process: *mut c_void,
        counters: *mut ProcessMemoryCountersEx,
        cb: u32,
    ) -> i32;
}

fn memory() -> ProcessMemoryCountersEx {
    let mut c = ProcessMemoryCountersEx {
        cb: size_of::<ProcessMemoryCountersEx>() as u32,
        ..Default::default()
    };
    // SAFETY: -1 is the current-process pseudo handle; `c` is a valid, correctly sized struct.
    let ok = unsafe { K32GetProcessMemoryInfo(-1isize as *mut c_void, &raw mut c, c.cb) };
    assert_ne!(ok, 0, "GetProcessMemoryInfo failed");
    c
}

fn mib(b: usize) -> f64 {
    b as f64 / (1024.0 * 1024.0)
}

// ---------------------------------------------------------------------------------------------
// Timing wrapper
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct Marks {
    scan_start: Option<Instant>,
    first_entries: Option<Instant>,
    scan_end: Option<Instant>,
}

/// Records when the first entries reach the sink and when the scanner returns.
struct Timed<'a> {
    inner: &'a dyn Scanner,
    marks: Mutex<Marks>,
}

struct TimedSink<'a> {
    inner: &'a dyn ScanSink,
    marks: &'a Mutex<Marks>,
}

impl ScanSink for TimedSink<'_> {
    fn root(&self, name: &[u8], entry: RawEntry) -> Result<(), ScanError> {
        self.inner.root(name, entry)
    }

    fn batch(&self, batch: DirBatch) -> Result<(), ScanError> {
        self.marks
            .lock()
            .unwrap()
            .first_entries
            .get_or_insert_with(Instant::now);
        self.inner.batch(batch)
    }
}

impl Scanner for Timed<'_> {
    fn volume(&self) -> &VolumeInfo {
        self.inner.volume()
    }

    fn columns(&self) -> ods_core::model::OptionalColumns {
        self.inner.columns()
    }

    fn scan(
        &self,
        root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError> {
        self.marks.lock().unwrap().scan_start = Some(Instant::now());
        let r = self.inner.scan(
            root,
            &TimedSink {
                inner: sink,
                marks: &self.marks,
            },
            progress,
            cancel,
        );
        self.marks.lock().unwrap().scan_end = Some(Instant::now());
        r
    }
}

/// Runs scan -> build -> aggregate and prints the report. `pipeline_start` is when the user
/// "pressed the button" (before the helper was launched), `connected` when the helper's pipe
/// was up (UAC time ends there), both if known.
fn measure(
    label: &str,
    scanner: &dyn Scanner,
    root: &str,
    pipeline_start: Instant,
    connected: Option<&Mutex<Option<Instant>>>,
) {
    let limits = std::env::var("ODS_MAX_NODES")
        .ok()
        .and_then(|v| v.parse().ok())
        .map_or_else(BuildLimits::default, |max_nodes| BuildLimits { max_nodes });
    let before = memory();
    let timed = Timed {
        inner: scanner,
        marks: Mutex::new(Marks::default()),
    };
    let progress = ScanProgress::new();
    let tree = run_scan_with(
        &timed,
        &ScanRoot::new(root),
        &progress,
        &CancelToken::new(),
        limits,
    )
    .expect("scan");
    let built = Instant::now();
    let folder_only = tree.outcome.folder_only;
    let skipped = tree.outcome.skipped_total();
    let orphaned = tree.outcome.orphaned;
    let table_heap = tree.table.heap_bytes();
    let agg = aggregate(tree);
    let done = Instant::now();
    let after = memory();

    let m = timed.marks.lock().unwrap();
    let scan_start = m.scan_start.unwrap();
    let scan_end = m.scan_end.unwrap();
    let first = m.first_entries.unwrap_or(scan_end);
    let connected = connected.and_then(|c| *c.lock().unwrap());
    let nodes = agg.len().max(1);
    let heap_after_agg = agg.table().heap_bytes() + agg.heap_bytes();
    let root_stats = agg.stats(agg.root()).copied().unwrap_or_default();
    let d = |a: Instant, b: Instant| b.duration_since(a).as_secs_f64();

    println!("=== {label} ===");
    if let Some(c) = connected {
        println!(
            "helper start -> pipe connected (UAC + launch): {:.2} s",
            d(pipeline_start, c)
        );
        println!(
            "helper scan (connected -> last record mapped): {:.2} s",
            d(c, scan_end)
        );
        println!(
            "time to first record batch:  {:.2} s (after connect)",
            d(c, first)
        );
    } else {
        println!("time to first record batch:  {:.2} s", d(scan_start, first));
        println!(
            "record stream mapped:        {:.2} s",
            d(scan_start, scan_end)
        );
    }
    println!(
        "scanner returned -> tree built:        {:.2} s",
        d(scan_end, built)
    );
    println!(
        "aggregate:                             {:.2} s",
        d(built, done)
    );
    println!(
        "total (start -> aggregated):           {:.2} s",
        d(pipeline_start, done)
    );
    println!(
        "nodes: {nodes}  files: {}  dirs: {}  skipped: {skipped}  orphaned: {orphaned}  folder_only: {folder_only}",
        root_stats.file_count, root_stats.dir_count
    );
    println!(
        "table heap {:.1} MiB, table+aggregation heap {:.1} MiB ({:.1} B/node)",
        mib(table_heap),
        mib(heap_after_agg),
        heap_after_agg as f64 / nodes as f64
    );
    println!(
        "working set {:.1} -> {:.1} MiB, PEAK working set {:.1} MiB",
        mib(before.working_set),
        mib(after.working_set),
        mib(after.peak_working_set)
    );
    println!(
        "private bytes {:.1} -> {:.1} MiB, PEAK pagefile (commit) {:.1} MiB",
        mib(before.private_usage),
        mib(after.private_usage),
        mib(after.peak_pagefile_usage)
    );
    println!(
        "bytes/node: private delta {:.1}, peak working set delta {:.1}",
        after.private_usage.saturating_sub(before.private_usage) as f64 / nodes as f64,
        after.peak_working_set.saturating_sub(before.working_set) as f64 / nodes as f64
    );
    drop(m);
    std::hint::black_box(&agg);
}

// ---------------------------------------------------------------------------------------------
// Synthetic volume
// ---------------------------------------------------------------------------------------------

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// A volume of about `files` files: every tenth record is a directory (fan-out 8 tree), 3 % of
/// the files have a second hardlink name, sizes and names are pseudo-random. A real MFT mostly
/// lists a directory before its files; `late_parent_pct` percent of the files are placed in a
/// directory that appears *later* in record order (the builder has to park them).
fn synthetic_records(files: u64, late_parent_pct: u64) -> impl Iterator<Item = WireRecord> + Send {
    let total = files + files / 9; // files + directories
    let ndirs = (total / 10).max(1);
    let dir_record = |j: u64| 10 * (j + 2);
    let root = WireRecord {
        frn: make_frn(5, 5),
        is_dir: true,
        attrs: 0x10,
        reparse_tag: 0,
        logical: 0,
        allocated: 0,
        created: 1,
        modified: 2,
        accessed: 3,
        link_count: 1,
        ads_count: 0,
        ads_logical: 0,
        ads_allocated: 0,
        names: vec![WireName {
            parent_frn: make_frn(5, 5),
            name: utf16("."),
        }],
    };
    std::iter::once(root).chain((16..16 + total).map(move |r| {
        let h = splitmix(r);
        let is_dir = r % 10 == 0;
        let (parent, name) = if is_dir {
            let j = r / 10 - 2;
            let p = if j == 0 {
                make_frn(5, 5)
            } else {
                make_frn(dir_record((j - 1) / 8), 1)
            };
            (p, format!("dir_{j:07}"))
        } else {
            let earlier = (r / 10).saturating_sub(2).max(1).min(ndirs);
            let j = if (h >> 40) % 100 < late_parent_pct {
                h % ndirs
            } else {
                h % earlier
            };
            (
                make_frn(dir_record(j), 1),
                format!("file_{r:08}_{:04x}.dat", h & 0xffff),
            )
        };
        let mut names = vec![WireName {
            parent_frn: parent,
            name: utf16(&name),
        }];
        if !is_dir && h % 100 < 3 {
            names.push(WireName {
                parent_frn: make_frn(dir_record((h >> 20) % ndirs), 1),
                name: utf16(&format!("link_{r:08}.dat")),
            });
        }
        let size = if is_dir {
            0
        } else {
            (h >> 8) % (1 << (4 + (h >> 58) % 20))
        };
        WireRecord {
            frn: make_frn(r, 1),
            is_dir,
            attrs: if is_dir { 0x10 } else { 0x20 },
            reparse_tag: 0,
            logical: size,
            allocated: size.div_ceil(4096) * 4096,
            created: 1_000 + r,
            modified: 2_000 + r,
            accessed: 3_000 + r,
            link_count: names.len() as u32,
            ads_count: 0,
            ads_logical: 0,
            ads_allocated: 0,
            names,
        }
    }))
}

fn fixture_volume() -> VolumeInfo {
    VolumeInfo {
        guid: r"\\?\Volume{00000000-0000-0000-0000-0000000000aa}\".into(),
        serial: 1,
        fs_kind: FsKind::Ntfs,
        fs_id_stable: true,
        label: "Synthetic".into(),
        total: 1 << 40,
        free: 1 << 39,
    }
}

#[test]
#[ignore = "measurement"]
fn synthetic_volume_pipeline() {
    let files: u64 = std::env::var("ODS_SYNTH_FILES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1_000_000);
    let late: u64 = std::env::var("ODS_SYNTH_LATE_PARENT_PCT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    let scanner = RecordStreamScanner::new(
        fixture_volume(),
        Box::new(move || Box::new(synthetic_records(files, late))),
    );
    measure(
        &format!("synthetic volume, {files} files (record stream -> builder -> aggregate)"),
        &scanner,
        r"C:\",
        Instant::now(),
        None,
    );
}

// ---------------------------------------------------------------------------------------------
// Real volume through the elevated helper (UAC prompt!)
// ---------------------------------------------------------------------------------------------

#[test]
#[ignore = "measurement; shows a UAC prompt and reads the real MFT"]
fn real_c_drive_elevated() {
    let (mount, vol) = test_volume();
    let vol = vol.info;
    let helper = helper_path();
    println!("helper: {}", helper.display());

    let connected = std::sync::Arc::new(Mutex::new(None::<Instant>));
    let c2 = std::sync::Arc::clone(&connected);
    let launcher = HelperLauncher::Elevated {
        helper,
        parent_window: None,
    };
    let config = ClientConfig {
        connect_timeout: Duration::from_secs(120),
        ..ClientConfig::default()
    };
    let scanner = MftScanner::with_session_factory(
        vol,
        Box::new(move || {
            let s = MftSession::launch(&launcher, &config);
            *c2.lock().unwrap() = Some(Instant::now());
            s
        }),
    );
    measure(
        &format!("REAL {mount} via elevated helper"),
        &scanner,
        &format!(r"{mount}\"),
        Instant::now(),
        Some(&connected),
    );
}

/// The volume under test (`ODS_MFT_VOLUME`, default `C:`) and its entry.
fn test_volume() -> (String, VolumeEntry) {
    let mount = std::env::var("ODS_MFT_VOLUME").unwrap_or_else(|_| "C:".into());
    let upper = mount.to_ascii_uppercase();
    let vol = WinVolumeProvider
        .list()
        .expect("volumes")
        .into_iter()
        .find(|v| v.mount_path.to_ascii_uppercase().starts_with(&upper))
        .expect("volume");
    (mount, vol)
}

/// The helper is built into the same directory as the cargo output; test executables live in
/// `deps/`, so look one level up when it is not next to the test binary.
fn helper_path() -> PathBuf {
    let mut helper = default_helper_path().expect("helper path");
    if !helper.exists() {
        let up = helper
            .parent()
            .and_then(|d| d.parent())
            .map(|d| d.join("ods-mft-helper.exe"));
        helper = up.filter(|p| p.exists()).unwrap_or(helper);
    }
    helper
}

/// Reads all records of `mount` through the elevated helper (UAC prompt).
fn collect_records(mount: &str) -> Vec<WireRecord> {
    let helper = helper_path();
    println!("helper: {}", helper.display());
    let config = ClientConfig {
        connect_timeout: Duration::from_secs(120),
        // A development build runs from `target\`; this is a measurement, not the product.
        verify_helper_location: false,
        ..ClientConfig::default()
    };
    let mut session = MftSession::launch(
        &HelperLauncher::Elevated {
            helper,
            parent_window: None,
        },
        &config,
    )
    .expect("launch helper");
    session
        .start_scan(
            VolumeSpec::parse(mount).expect("volume spec"),
            ScanOptions::default(),
        )
        .expect("start scan");
    let mut records = Vec::new();
    loop {
        match session.next_message().expect("helper stream") {
            Some(ServerMsg::RecordBatch(b)) => records.extend(b.records),
            Some(ServerMsg::Warning(w)) => println!("helper warning: {:?} x{}", w.kind, w.count),
            Some(ServerMsg::Error(e)) => panic!("helper error: {:?} {}", e.kind, e.detail),
            Some(ServerMsg::Done(d)) => {
                println!(
                    "helper done: read {} slots, sent {} records, skipped {}",
                    d.records_read, d.records_sent, d.records_skipped
                );
                break;
            }
            Some(_) => {}
            None => panic!("stream ended early"),
        }
    }
    let _ = session.close_and_wait(Duration::from_secs(10));
    records
}

fn used_space(mount: &str) -> u64 {
    let upper = mount.to_ascii_uppercase();
    WinVolumeProvider
        .list()
        .expect("volumes")
        .into_iter()
        .find(|v| v.mount_path.to_ascii_uppercase().starts_with(&upper))
        .map_or(0, |v| v.info.total.saturating_sub(v.info.free))
}

#[test]
#[ignore = "diagnostics; shows a UAC prompt, reads the real MFT and walks the whole volume"]
fn real_drop_diagnostics() {
    let (mount, vol) = test_volume();
    let root = format!(r"{mount}\");
    let mask = PathMask::current_user();
    let user = std::env::var("USERNAME").ok();
    let top: usize = std::env::var("ODS_DIAG_TOP")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);

    let t = Instant::now();
    let records = collect_records(&mount);
    println!(
        "=== MFT {mount}: {} records in {:.1} s",
        records.len(),
        t.elapsed().as_secs_f64()
    );
    let analysis = DropAnalysis::analyze(&records, &mask);
    print!("{}", analysis.report(top));

    let records = Arc::new(records);
    let tree = common::scan_records(vol.info.clone(), Arc::clone(&records), &root);
    let orphaned = tree.outcome.orphaned;
    println!(
        "scan orphaned {orphaned}, analysis {} -> {}",
        analysis.total_dropped(),
        if orphaned == analysis.total_dropped() {
            "MATCH"
        } else {
            "MISMATCH (diagnostics do not explain every drop)"
        }
    );
    drop(records);
    let mft = common::agg(tree);
    let mft_sum = common::folder_summary(&mft, &mask, user.as_deref());
    let mft_total = common::root_stats(&mft);
    drop(mft);

    let t = Instant::now();
    let walk = common::agg(common::walk_tree(vol.info.clone(), &root));
    println!(
        "=== Walk {mount}: {:.1} s, skipped {}, not followed {}, unexpanded {}, unknown reparse {}",
        t.elapsed().as_secs_f64(),
        walk.outcome().skipped_total(),
        walk.outcome().not_followed_links,
        walk.outcome().unexpanded_dirs,
        walk.outcome().unknown_reparse,
    );
    let walk_sum = common::folder_summary(&walk, &mask, user.as_deref());
    let walk_total = common::root_stats(&walk);
    drop(walk);

    common::print_diff(&mft_sum, &walk_sum, common::DiffThreshold::from_env());
    let used = used_space(&mount);
    common::print_totals("MFT", mft_total, used);
    common::print_totals("Walk", walk_total, used);
}

#[test]
#[ignore = "walks the whole real volume"]
fn walk_folder_summary() {
    let (mount, vol) = test_volume();
    let mask = PathMask::current_user();
    let user = std::env::var("USERNAME").ok();
    let t = Instant::now();
    let walk = common::agg(common::walk_tree(vol.info.clone(), &format!(r"{mount}\")));
    println!(
        "=== Walk {mount}: {:.1} s, skipped {}, not followed {}, unexpanded {}, unknown reparse {}",
        t.elapsed().as_secs_f64(),
        walk.outcome().skipped_total(),
        walk.outcome().not_followed_links,
        walk.outcome().unexpanded_dirs,
        walk.outcome().unknown_reparse,
    );
    let sum = common::folder_summary(&walk, &mask, user.as_deref());
    common::print_summary("Walk", &sum);
    common::print_totals("Walk", common::root_stats(&walk), used_space(&mount));
}
