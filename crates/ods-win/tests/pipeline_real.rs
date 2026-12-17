//! The action pipeline with the real Windows re-validation hooks (M3-05), on files the test
//! creates in a fresh directory under `%TEMP%`. Nothing is recycled or deleted: the executor is
//! the in-memory `MockRecycleBin`, so only re-validation touches the disk (attribute reads).
#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicU64;

use ods_core::aggregate::{AggregatedTree, SizeMode, aggregate};
use ods_core::canon::CanonicalPath;
use ods_core::cloud::SyncRoots;
use ods_core::denylist::{Denylist, SystemLocations};
use ods_core::journal::{Journal, Outcome};
use ods_core::model::{NodeId, OptionalColumns, VolumeInfo};
use ods_core::pipeline::{
    ExecuteOptions, FreeSpace, Platform, PreviewOptions, RemovedNodes, Revalidator, ScanContext,
    Selection, SkipCode, check_observed, execute, preview,
};
use ods_core::recycle::mock::MockRecycleBin;
use ods_core::recycle::{CapacitySource, VolumeBin};
use ods_core::rules::{PathVars, RuleSet, RuleSource};
use ods_core::scan::{
    CancelToken, DirBatch, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanRoot, ScanSink,
    Scanner, run_scan,
};
use ods_core::settings::{BulkThresholds, ReviewCondition};
use ods_core::verdict::{Classification, ClassifyInput, classify};
use ods_core::volume::{DriveType, VolumeProvider};
use ods_win::canon::canonicalize;
use ods_win::revalidate::WinRevalidator;
use ods_win::volume::WinVolumeProvider;
use ods_win::walk::WalkScanner;

/// A fresh directory under `%TEMP%`, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!(
            "ods-pipeline-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&p).unwrap();
        // Long names (no 8.3 aliases) so paths compare with the scan's names.
        let c = fs::canonicalize(&p).unwrap();
        let s = c.to_string_lossy().into_owned();
        Self(PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s)))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Junctions are removed as links (remove_dir_all does not follow them).
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn junction(link: &Path, target: &Path) -> bool {
    Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .is_ok_and(|o| o.status.success())
}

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

/// Walk-scans `root`; `denied` plays `%SystemRoot%` for the denylist.
fn scan(root: &Path, denied: &Path, base: &Path) -> Scanned {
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
    let loc = SystemLocations {
        windows: Some(c(denied)),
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
            text: r#"
schema_version = 1
[[rule]]
id = "t.tmp"
pattern = "**/*.tmp"
category = "SafeToDelete"
risk = "low"
regenerable = true
description = { en = "tmp" }
"#,
        }],
        &NoVars,
    )
    .unwrap();
    let root_c = c(root);
    let sync = SyncRoots::default();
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

fn good_bin(volume: &str) -> MockRecycleBin {
    let b = MockRecycleBin::new();
    b.set_bin(VolumeBin {
        volume: volume.into(),
        drive: DriveType::Fixed,
        volume_size: Some(1 << 40),
        nuke_on_delete: false,
        capacity: Some(1 << 30),
        capacity_source: CapacitySource::Volume,
        used: Some(0),
        bin_dir_len: Some(30),
        mount_path: None,
    });
    b
}

#[test]
fn observe_detects_changes_and_junction_swaps() {
    let t = TempDir::new("observe");
    let f = t.0.join("a.txt");
    fs::write(&f, b"hello").unwrap();
    let d = t.0.join("d");
    fs::create_dir(&d).unwrap();
    fs::write(d.join("x"), b"1").unwrap();
    let target = t.0.join("target");
    fs::create_dir(&target).unwrap();
    let r = WinRevalidator;

    let vol = WinVolumeProvider
        .list()
        .unwrap()
        .into_iter()
        .find(|v| {
            t.0.to_string_lossy()
                .to_ascii_uppercase()
                .starts_with(&v.mount_path.to_ascii_uppercase())
        })
        .unwrap()
        .info;
    let before = r.observe(&f).unwrap();
    assert_eq!(before.size, 5);
    assert_eq!(before.link_count, Some(1));
    assert_eq!(before.volume_serial, Some(vol.serial));
    assert_eq!(before.final_path, Some(canonicalize(&f).unwrap()));
    assert!(before.fs_id.is_some() || !vol.fs_id_stable);
    let expected = ods_core::pipeline::Expected {
        is_dir: false,
        attrs: before.attrs,
        reparse_tag: before.reparse_tag,
        size: before.size,
        modified: before.modified,
        fs_id: before.fs_id,
        link_count: before.link_count,
    };
    assert_eq!(
        check_observed(&expected, &r.observe(&f).unwrap(), &vol),
        Ok(())
    );
    fs::write(&f, b"hello world").unwrap();
    assert_eq!(
        check_observed(&expected, &r.observe(&f).unwrap(), &vol),
        Err(SkipCode::SizeChanged)
    );

    let mut names = r.list_dir(&d).unwrap();
    names.sort();
    assert_eq!(names, ["x"]);
    let dir_before = r.observe(&d).unwrap();
    assert!(dir_before.attrs.is_dir());
    fs::remove_dir_all(&d).unwrap();
    if !junction(&d, &target) {
        eprintln!("SKIP junction part: mklink /J failed");
        return;
    }
    let after = r.observe(&d).unwrap();
    assert!(after.attrs.is_dir());
    assert!(after.reparse_tag.is_link());
    let dir_expected = ods_core::pipeline::Expected {
        is_dir: true,
        attrs: dir_before.attrs,
        reparse_tag: dir_before.reparse_tag,
        size: 0,
        modified: 0,
        fs_id: None,
        link_count: None,
    };
    assert_eq!(
        check_observed(&dir_expected, &after, &vol),
        Err(SkipCode::ReparseChanged)
    );
    assert!(r.free_bytes(&t.0).is_some_and(|b| b > 0));
}

#[test]
fn pipeline_skips_changed_swapped_and_denied_hardlinked_items() {
    let t = TempDir::new("pipeline");
    let root = t.0.join("scan");
    let denied = t.0.join("denied");
    let target = t.0.join("target");
    for d in [&root, &denied, &target, &root.join("d")] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(root.join("a.tmp"), b"aaaa").unwrap();
    fs::write(root.join("b.tmp"), b"bbbb").unwrap();
    fs::write(root.join("h.tmp"), b"hhhh").unwrap();
    fs::write(root.join("d").join("x.tmp"), b"x").unwrap();
    // A second name of h.tmp inside the "system" folder, outside the scanned tree.
    fs::hard_link(root.join("h.tmp"), denied.join("w.dll")).unwrap();

    let s = scan(&root, &denied, &t.0);
    let ids = ["a.tmp", "b.tmp", "h.tmp", "d"].map(|n| s.find(n));
    let sel = Selection {
        nodes: ids.iter().map(|n| n.0).collect(),
        rules: vec![],
    };
    let bin = good_bin(s.root.volume());
    let bulk = BulkThresholds::default();
    let p = preview(
        &s.ctx(),
        &sel,
        &bin,
        PreviewOptions {
            bulk: &bulk,
            dry_run: false,
        },
    );
    assert_eq!(p.items.len(), 4, "{:?}", p.excluded);
    assert!(p.items.iter().all(|i| i.recyclability.is_recyclable()));

    // Changes after the scan.
    fs::write(root.join("b.tmp"), b"bbbb and more").unwrap();
    let swapped = {
        fs::remove_dir_all(root.join("d")).unwrap();
        junction(&root.join("d"), &target)
    };

    let jdir = TempDir::new("journal");
    let journal = std::sync::Mutex::new(Journal::open(&jdir.0).unwrap());
    let r = execute(
        &s.ctx(),
        &p,
        &ExecuteOptions::default(),
        Platform {
            bin: &bin,
            fs: &WinRevalidator,
            space: &WinRevalidator,
        },
        &journal,
        &CancelToken::new(),
        &mut |_| {},
    )
    .unwrap();
    let outcome = |name: &str| {
        r.items
            .iter()
            .find(|i| i.path.ends_with(name))
            .unwrap()
            .outcome
            .clone()
    };
    let skipped = |c: SkipCode| Outcome::Skipped {
        reason: c.code().into(),
    };
    assert!(matches!(outcome("a.tmp"), Outcome::Succeeded { .. }));
    assert_eq!(outcome("b.tmp"), skipped(SkipCode::SizeChanged));
    assert_eq!(outcome("h.tmp"), skipped(SkipCode::HardlinkDenied));
    if swapped {
        assert_eq!(outcome(r"\d"), skipped(SkipCode::ReparseChanged));
    } else {
        // Without a junction the folder is gone: still not acted on.
        assert_eq!(outcome(r"\d"), skipped(SkipCode::Missing));
    }
    // The mock executor got exactly the unchanged file, by its full path.
    assert_eq!(bin.recycled(), vec![root.join("a.tmp")]);
    assert!(r.summary.space[0].before.is_some());
    // Files were not touched by the pipeline.
    assert!(root.join("a.tmp").exists() && denied.join("w.dll").exists());
}
