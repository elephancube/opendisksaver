//! Real-machine check of "make online-only" against a real sync provider (Dropbox, OneDrive):
//! walk scan of one test folder → classification with the machine's real sync folders →
//! preview → execute → follow-up → undo (pin again), with the real Cloud Files implementation.
//!
//! Ignored by default. It runs only on a folder named `OpenDiskSaver-test` given in
//! `ODS_REAL_ONLINE_DIR` that lies inside a sync folder registered with the Cloud Files API,
//! and it acts only on the files directly inside that folder. The journal goes to a temp
//! folder (not the app's). Run:
//!
//! ```text
//! $env:ODS_REAL_ONLINE_DIR = "$env:USERPROFILE\Dropbox\OpenDiskSaver-test"
//! cargo test -p ods-win --test online_real_folder -- --ignored --exact --nocapture real_folder_online_only_and_undo
//! ```

#![cfg(windows)]
#![allow(clippy::print_stdout, clippy::print_stderr)]

mod test_sync_provider;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use ods_core::aggregate::{SizeMode, aggregate};
use ods_core::canon::CanonicalPath;
use ods_core::cloud::{CloudState, SyncRoots};
use ods_core::denylist::{Denylist, SystemLocations};
use ods_core::journal::{Journal, JournalIndex};
use ods_core::model::{NodeFlags, OptionalColumns, VolumeInfo};
use ods_core::online_only::{OnlineOnlyOps, PollConfig};
use ods_core::pipeline::{
    ExecuteOptions, FollowUp, FreeSpace, OnlineOnlyOptions, OnlinePlatform, RemovedNodes,
    ScanContext, Selection, execute_online_only, preview_online_only,
};
use ods_core::rules::{PathVars, RuleSet, RuleSource};
use ods_core::scan::{
    CancelToken, DirBatch, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanRoot, ScanSink,
    Scanner, run_scan,
};
use ods_core::settings::{BulkThresholds, ReviewCondition};
use ods_core::verdict::{ClassifyInput, classify};
use ods_core::volume::VolumeProvider;
use ods_win::canon::canonicalize;
use ods_win::cloud::WinCloudState;
use ods_win::cloudfiles::WinOnlineOnly;
use ods_win::revalidate::WinRevalidator;
use ods_win::volume::WinVolumeProvider;
use ods_win::walk::WalkScanner;
use test_sync_provider::raw_placeholder_info;

/// Names the scan root after its full path so display paths are OS paths (as the app does).
struct Named {
    inner: WalkScanner,
    name: String,
}

struct NamedSink<'a> {
    inner: &'a dyn ScanSink,
    name: &'a str,
}

impl ScanSink for NamedSink<'_> {
    fn root(&self, _name: &[u8], entry: RawEntry) -> Result<(), ScanError> {
        self.inner.root(self.name.as_bytes(), entry)
    }
    fn batch(&self, batch: DirBatch) -> Result<(), ScanError> {
        self.inner.batch(batch)
    }
}

impl Scanner for Named {
    fn volume(&self) -> &VolumeInfo {
        self.inner.volume()
    }
    fn columns(&self) -> OptionalColumns {
        self.inner.columns()
    }
    fn scan(
        &self,
        root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError> {
        let sink = NamedSink {
            inner: sink,
            name: &self.name,
        };
        self.inner.scan(root, &sink, progress, cancel)
    }
}

struct NoVars;

impl PathVars for NoVars {
    fn resolve(&self, _: &str) -> Option<CanonicalPath> {
        None
    }
}

fn attrs(p: &Path) -> u32 {
    use std::os::windows::fs::MetadataExt;
    std::fs::symlink_metadata(p).map_or(0, |m| m.file_attributes())
}

fn state(p: &Path) -> String {
    let pin = raw_placeholder_info(p).map(|i| i.PinState.0);
    format!("attrs 0x{:08x}, pin {pin:?}", attrs(p))
}

fn free_bytes(dir: &Path) -> Option<u64> {
    WinRevalidator.free_bytes(dir)
}

fn files_of(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
        .collect();
    v.sort();
    v
}

#[test]
#[ignore = "real machine: acts on files in a real sync folder; set ODS_REAL_ONLINE_DIR"]
fn real_folder_online_only_and_undo() {
    let Ok(dir) = std::env::var("ODS_REAL_ONLINE_DIR") else {
        eprintln!("ODS_REAL_ONLINE_DIR not set: skipped");
        return;
    };
    let dir = PathBuf::from(dir);
    assert_eq!(
        dir.file_name().and_then(|n| n.to_str()),
        Some("OpenDiskSaver-test"),
        "only a folder named OpenDiskSaver-test is accepted"
    );
    let dir_c = canonicalize(&dir).expect("canonical test folder");

    // The machine's real sync folders: the test folder must be inside a registered one.
    let discovery = WinCloudState.discover_sync_roots();
    let sync = SyncRoots::new(discovery.roots);
    let idx = sync
        .containing(&dir_c.folded())
        .expect("the test folder is not inside a sync folder found on this machine");
    let root = &sync.roots()[usize::from(idx)];
    assert!(
        root.registered,
        "the sync folder is not registered with Cloud Files"
    );
    println!(
        "sync folder: {} ({}), discovery warnings: {}",
        root.display_name,
        root.provider,
        discovery.warnings.len()
    );

    let files = files_of(&dir);
    println!("before:");
    for f in &files {
        println!(
            "  {}: {}",
            f.file_name().unwrap().to_string_lossy(),
            state(f)
        );
    }

    // Scan only the test folder, named by its full path (as the app's display paths are).
    let upper = dir.to_string_lossy().to_ascii_uppercase();
    let vol = WinVolumeProvider
        .list()
        .unwrap()
        .into_iter()
        .find(|v| upper.starts_with(&v.mount_path.to_ascii_uppercase()))
        .expect("volume of the test folder")
        .info;
    let raw = run_scan(
        &Named {
            inner: WalkScanner::new(vol),
            name: dir.to_string_lossy().into_owned(),
        },
        &ScanRoot::new(&dir),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .unwrap();
    let tree = aggregate(raw);
    // System locations are not under the test folder: empty stand-ins in a temp folder keep
    // the denylist real (unknown locations would deny everything, which is the safe default).
    let base = tempfile::Builder::new()
        .prefix("ods-real-online-sys-")
        .tempdir()
        .unwrap();
    for d in ["win", "pf", "pf86", "pd"] {
        std::fs::create_dir_all(base.path().join(d)).unwrap();
    }
    let c = |p: &Path| canonicalize(p).unwrap();
    let denylist = Denylist::new(&SystemLocations {
        windows: Some(c(&base.path().join("win"))),
        program_files: Some(c(&base.path().join("pf"))),
        program_files_x86: Some(c(&base.path().join("pf86"))),
        program_data: Some(c(&base.path().join("pd"))),
        other_profiles: Some(vec![]),
        ..SystemLocations::default()
    });
    let rules = RuleSet::from_sources(
        &[RuleSource {
            name: "t.toml",
            text: "schema_version = 1\n",
        }],
        &NoVars,
    )
    .unwrap();
    let classification = classify(
        &ClassifyInput {
            tree: &tree,
            root: &dir_c,
            denylist: &denylist,
            sync_roots: &sync,
            sync_warnings: &[],
            rules: &rules,
            review: ReviewCondition::default(),
            now: 0,
        },
        &CancelToken::new(),
        &AtomicU64::new(0),
    )
    .unwrap();
    let removed = RemovedNodes::new();
    let ctx = ScanContext {
        tree: &tree,
        classification: &classification,
        root: &dir_c,
        denylist: &denylist,
        sync_roots: &sync,
        removed: &removed,
    };

    // Pick the files directly inside the folder (never the folder itself).
    let t = &tree;
    let picks: Vec<u32> = t
        .children(t.root(), SizeMode::Allocated)
        .iter()
        .copied()
        .filter(|&c| !t.table().flags(c).contains(NodeFlags::IS_DIR))
        .map(|c| {
            println!(
                "  verdict {}: {:?}",
                String::from_utf8_lossy(t.table().name_bytes(c)),
                classification.verdict(c)
            );
            c.0
        })
        .collect();
    let sel = Selection {
        nodes: picks,
        rules: vec![],
    };
    let bulk = BulkThresholds::default();
    let p = preview_online_only(&ctx, &sel, OnlineOnlyOptions::default(), &bulk, false);
    let s = &p.summary;
    println!(
        "preview: files {}, expected freed {} B, already unpinned {:?}, pinned available {:?}, excluded {:?}, left below {:?}, warnings {:?}",
        s.files,
        s.expected_freed,
        s.already_unpinned,
        s.pinned_available,
        s.excluded_by_reason,
        s.left_below,
        s.warnings
    );
    for i in &p.items {
        assert!(
            Path::new(&i.path).starts_with(&dir),
            "an item outside the test folder: {}",
            i.path
        );
    }
    if p.items.is_empty() {
        println!("nothing to make online-only: stopping here");
        return;
    }

    let jdir = tempfile::Builder::new()
        .prefix("ods-real-online-journal-")
        .tempdir()
        .unwrap();
    let ops = WinOnlineOnly::new();
    let journal = Mutex::new(Journal::open(jdir.path()).unwrap());
    let free_before = free_bytes(&dir);
    let exec = execute_online_only(
        &ctx,
        &p,
        &ExecuteOptions {
            dry_run: false,
            typed_confirmation: None,
            permanent_delete: None,
        },
        OnlinePlatform {
            ops: &ops,
            space: &WinRevalidator,
        },
        &journal,
        &CancelToken::new(),
        &mut |_| {},
    )
    .unwrap();
    let summary = &exec.report.summary;
    println!(
        "execute: succeeded {:?}, skipped {:?}, failed {:?}, journal complete {}",
        summary.succeeded, summary.skipped, summary.failed, summary.journal_complete
    );
    for f in &files {
        println!(
            "  {}: {}",
            f.file_name().unwrap().to_string_lossy(),
            state(f)
        );
    }

    // Follow-up like the app: first check soon, then every 5 s, for up to 10 minutes.
    let op = summary.operation.clone().unwrap();
    let cfg = PollConfig {
        first_delay: Duration::from_secs(2),
        interval: Duration::from_secs(5),
        total: Duration::from_secs(600),
    };
    let start = Instant::now();
    let mut fu = FollowUp::new(op.clone(), exec.follow_up, cfg, Duration::ZERO, free_before);
    while !fu.is_finished() {
        std::thread::sleep(Duration::from_secs(1));
        if fu.poll_due(start.elapsed(), &ops) {
            let pr = fu.progress();
            println!(
                "  {:>4} s: freed {:?}, pending {:?} (awaiting provider {}, not in sync {}, provider schedule {}), failed {:?}",
                start.elapsed().as_secs(),
                pr.freed,
                pr.pending,
                pr.awaiting_provider,
                pr.not_in_sync,
                pr.provider_schedule,
                pr.failed
            );
        }
    }
    let pr = fu.progress();
    let free_after = free_bytes(&dir);
    println!(
        "follow-up done after {} s: freed {:?}, pending {:?}, failed {:?}; free space {:?} -> {:?} (delta {:?} B)",
        start.elapsed().as_secs(),
        pr.freed,
        pr.pending,
        pr.failed,
        free_before,
        free_after,
        free_before
            .zip(free_after)
            .map(|(a, b)| i128::from(b) - i128::from(a))
    );
    journal
        .lock()
        .unwrap()
        .record_follow_up(&op, &fu.final_statuses())
        .unwrap();
    println!("after follow-up:");
    for f in &files {
        println!(
            "  {}: {}",
            f.file_name().unwrap().to_string_lossy(),
            state(f)
        );
    }

    // Undo: pin again to the previous state, as the history screen does.
    let index = JournalIndex::load(jdir.path());
    let candidates = index.repin_candidates(&op);
    println!("undo candidates: {}", candidates.len());
    for c in &candidates {
        assert!(Path::new(&c.path).starts_with(&dir));
        let r = ops.repin(Path::new(&c.path), &c.record);
        println!(
            "  repin {} (previous {:?}, downloads {}): {:?} -> {}",
            Path::new(&c.path).file_name().unwrap().to_string_lossy(),
            c.record.previous,
            c.downloads(),
            r.as_ref().map(|_| ()),
            state(Path::new(&c.path))
        );
    }
    println!("free space after undo: {:?}", free_bytes(&dir));
}
