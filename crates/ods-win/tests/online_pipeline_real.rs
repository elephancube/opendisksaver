//! End to end "make online-only" (M4-03, M4-04 integration): walk scan → classification →
//! preview → execute (write-ahead journal) → follow-up → undo (pin again), with the real
//! Cloud Files implementation, against a temporary sync root registered by the test itself.
//! Only files inside that root are touched; it is unregistered and deleted afterwards. The
//! test labels its own root as a OneDrive folder for the classifier (no real sync folder is
//! read or changed). Skipped (with a message) where the Cloud Files filter is unavailable.

#![cfg(windows)]
#![allow(clippy::print_stdout, clippy::print_stderr)]

mod test_sync_provider;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use ods_core::aggregate::{AggregatedTree, SizeMode, aggregate};
use ods_core::canon::CanonicalPath;
use ods_core::cloud::{SyncRoot, SyncRootSource, SyncRoots};
use ods_core::denylist::{Denylist, SystemLocations};
use ods_core::journal::{ActionKind, Journal, JournalIndex, Outcome};
use ods_core::model::{NodeId, OptionalColumns, VolumeInfo};
use ods_core::online_only::{DehydrationStatus, OnlineOnlyOps, PinState, PollConfig};
use ods_core::pipeline::{
    ExcludeReason, ExecuteOptions, FollowUp, OnlineOnlyOptions, OnlinePlatform, RemovedNodes,
    ScanContext, Selection, execute_online_only, preview_online_only,
};
use ods_core::rules::{PathVars, RuleSet, RuleSource};
use ods_core::scan::{
    CancelToken, DirBatch, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanRoot, ScanSink,
    Scanner, run_scan,
};
use ods_core::settings::{BulkThresholds, ReviewCondition};
use ods_core::verdict::{Classification, ClassifyInput, Verdict, classify};
use ods_core::volume::VolumeProvider;
use ods_win::canon::canonicalize;
use ods_win::cloudfiles::WinOnlineOnly;
use ods_win::revalidate::WinRevalidator;
use ods_win::volume::WinVolumeProvider;
use ods_win::walk::WalkScanner;
use test_sync_provider::*;
use windows::Win32::Storage::CloudFilters::*;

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

struct Scanned {
    tree: AggregatedTree,
    classification: Classification,
    root: CanonicalPath,
    denylist: Denylist,
    sync: SyncRoots,
    removed: RemovedNodes,
}

impl Scanned {
    fn ctx(&self) -> ScanContext<'_> {
        ScanContext {
            tree: &self.tree,
            classification: &self.classification,
            root: &self.root,
            denylist: &self.denylist,
            sync_roots: &self.sync,
            removed: &self.removed,
        }
    }

    fn find(&self, rel: &str) -> NodeId {
        let t = &self.tree;
        let mut cur = t.root();
        for part in rel.split('/') {
            cur = *t
                .children(cur, SizeMode::Allocated)
                .iter()
                .find(|&&c| t.table().name_bytes(c) == part.as_bytes())
                .unwrap_or_else(|| panic!("no {rel}"));
        }
        cur
    }
}

/// Walk-scans the test sync root and classifies it with that root as a registered OneDrive
/// folder. `base` holds the (empty) stand-ins for the system locations.
fn scan(root: &Path, base: &Path) -> Scanned {
    let upper = root.to_string_lossy().to_ascii_uppercase();
    let vol = WinVolumeProvider
        .list()
        .unwrap()
        .into_iter()
        .find(|v| upper.starts_with(&v.mount_path.to_ascii_uppercase()))
        .expect("volume of the temp dir")
        .info;
    let scanner = Named {
        inner: WalkScanner::new(vol),
        name: root.to_string_lossy().into_owned(),
    };
    let raw = run_scan(
        &scanner,
        &ScanRoot::new(root),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .unwrap();
    let tree = aggregate(raw);
    let c = |p: &Path| canonicalize(p).unwrap();
    for d in ["win", "pf", "pf86", "pd"] {
        std::fs::create_dir_all(base.join(d)).unwrap();
    }
    let loc = SystemLocations {
        windows: Some(c(&base.join("win"))),
        program_files: Some(c(&base.join("pf"))),
        program_files_x86: Some(c(&base.join("pf86"))),
        program_data: Some(c(&base.join("pd"))),
        other_profiles: Some(vec![]),
        ..SystemLocations::default()
    };
    let denylist = Denylist::new(&loc);
    let rules = RuleSet::from_sources(
        &[RuleSource {
            name: "t.toml",
            text: "schema_version = 1\n",
        }],
        &NoVars,
    )
    .unwrap();
    let root_c = c(root);
    let sync = SyncRoots::new([SyncRoot {
        path: root_c.clone(),
        display_path: root.to_string_lossy().into_owned(),
        provider: "OneDrive".into(),
        display_name: "OneDrive - Test".into(),
        registered: true,
        source: SyncRootSource::CloudFiles,
    }]);
    let classification = classify(
        &ClassifyInput {
            tree: &tree,
            root: &root_c,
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
    Scanned {
        tree,
        classification,
        root: root_c,
        denylist,
        sync,
        removed: RemovedNodes::new(),
    }
}

fn pin_of(p: &Path) -> Option<i32> {
    raw_placeholder_info(p).map(|i| i.PinState.0)
}

#[test]
fn make_online_only_end_to_end_with_follow_up_and_undo() {
    let Some(r) = provider_or_skip() else { return };
    let base = tempfile::Builder::new()
        .prefix("ods-online-e2e-")
        .tempdir()
        .unwrap();
    let jdir = tempfile::Builder::new()
        .prefix("ods-online-journal-")
        .tempdir()
        .unwrap();
    std::fs::create_dir_all(r.path("docs")).unwrap();
    let a = r.write_local("docs/a.bin", 64 * 1024, true);
    let b = r.write_local("docs/b.bin", 32 * 1024, true);
    let dirty = r.write_local("docs/dirty.bin", 16 * 1024, false);
    let pinned = r.write_local("docs/pinned.bin", 8 * 1024, true);
    r.set_pin(&pinned, CF_PIN_STATE_PINNED, CF_SET_PIN_FLAG_NONE);

    let s = scan(&r.root, base.path());
    let ctx = s.ctx();
    let node = |rel: &str| s.find(rel);
    assert_eq!(
        s.classification.verdict(node("docs/a.bin")),
        Verdict::OnlineOnlyCandidate,
        "a local, in-sync file in a OneDrive folder"
    );

    // Preview of the folder: the two eligible files; the dirty one and the pinned one stay.
    let sel = Selection {
        nodes: vec![node("docs").0],
        rules: vec![],
    };
    let bulk = BulkThresholds::default();
    let p = preview_online_only(&ctx, &sel, OnlineOnlyOptions::default(), &bulk, false);
    let paths: Vec<PathBuf> = p.items.iter().map(|i| PathBuf::from(&i.path)).collect();
    assert_eq!(paths.len(), 2, "{:?}", p.summary);
    assert!(paths.iter().all(|x| x == &a || x == &b), "{paths:?}");
    assert_eq!(p.summary.pinned_available.files, 1);
    assert!(
        p.summary
            .left_below
            .iter()
            .any(|c| c.reason == ExcludeReason::CloudNotInSync && c.items == 1),
        "{:?}",
        p.summary.left_below
    );

    // Execute for real (inside the test root only), journaled write-ahead.
    let ops = WinOnlineOnly::new();
    let journal = Mutex::new(Journal::open(jdir.path()).unwrap());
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
    assert_eq!(summary.action, ActionKind::Unpin);
    assert_eq!(summary.succeeded.items, 2, "{summary:?}");
    assert!(summary.journal_complete);
    assert_eq!(pin_of(&a), Some(CF_PIN_STATE_UNPINNED.0));
    assert_eq!(pin_of(&b), Some(CF_PIN_STATE_UNPINNED.0));
    assert_eq!(
        pin_of(&dirty),
        Some(CF_PIN_STATE_UNSPECIFIED.0),
        "left alone"
    );
    assert_eq!(pin_of(&pinned), Some(CF_PIN_STATE_PINNED.0), "left alone");
    assert_eq!(exec.follow_up.len(), 2);

    // Follow-up: pending until the provider (played by the test) dehydrates.
    let op = summary.operation.clone().unwrap();
    let cfg = PollConfig {
        first_delay: Duration::ZERO,
        interval: Duration::from_secs(1),
        total: Duration::from_secs(60),
    };
    let mut fu = FollowUp::new(op.clone(), exec.follow_up, cfg, Duration::ZERO, None);
    assert!(fu.poll_due(Duration::ZERO, &ops));
    assert_eq!(fu.progress().pending.items, 2);
    let (done, failed) = r.provider_sweep();
    assert!(failed.is_empty(), "{failed:?}");
    assert_eq!(done.len(), 2);
    assert!(fu.poll_due(Duration::from_secs(1), &ops));
    assert!(fu.is_finished());
    assert_eq!(fu.progress().freed.items, 2);
    journal
        .lock()
        .unwrap()
        .record_follow_up(&op, &fu.final_statuses())
        .unwrap();

    // History: both items are freed and can be pinned again.
    let index = JournalIndex::load(jdir.path());
    let entry = index.operation(&op).unwrap();
    assert!(
        entry
            .items
            .iter()
            .all(|i| i.follow_up == Some(DehydrationStatus::Freed))
    );
    let candidates = index.repin_candidates(&op);
    assert_eq!(candidates.len(), 2);
    for c in &candidates {
        assert_eq!(c.record.previous, PinState::Unspecified);
        assert!(!c.downloads());
        // Undo: the same file, still UNPINNED → the previous state (no download).
        ops.repin(Path::new(&c.path), &c.record).unwrap();
        assert_eq!(pin_of(Path::new(&c.path)), Some(CF_PIN_STATE_UNSPECIFIED.0));
    }
    // No hydration was caused by any of this (the test's provider counts fetches).
    assert_eq!(r.own_fetches(), 0);
    assert!(matches!(
        entry.items[0].outcome,
        Some(Outcome::Succeeded { unpin: Some(_), .. })
    ));
}
