//! Hardlink replacement end to end on real NTFS (M5-03): Walk scan of a fresh directory under
//! `%TEMP%` → preview → execute with [`WinHardlinkOps`] and the real Recycle Bin → undo; plus
//! a 1-byte difference, a file in use, an injected `CreateHardLinkW` failure and a process
//! killed between the rename and the link (recovered on "next start").
//!
//! Every test works only on files it creates. A guard permanently removes from the Recycle Bin
//! exactly the items whose original path lies in the test directory (also when a test fails);
//! the bin is never emptied. A test is skipped (passes with a note) when `%TEMP%` is not on a
//! fixed NTFS drive with a working Recycle Bin that has room for the test's few megabytes.

#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ods_core::aggregate::{AggregatedTree, SizeMode, aggregate};
use ods_core::canon::CanonicalPath;
use ods_core::cloud::SyncRoots;
use ods_core::denylist::{Denylist, SystemLocations};
use ods_core::hardlink::{HardlinkOps, RecoveryState};
use ods_core::journal::{ActionKind, Journal, JournalIndex, Outcome};
use ods_core::model::{NodeId, OptionalColumns, VolumeInfo};
use ods_core::pipeline::{
    ExecuteOptions, ExecutionReport, HardlinkGroup, HardlinkPlatform, HardlinkPreview,
    HardlinkSelection, HardlinkUndoStatus, RemovedNodes, ScanContext, UndoGuards, execute_hardlink,
    preview_hardlink, recover_hardlinks, undo_hardlinks,
};
use ods_core::recycle::{RecycleBin, RecycleCandidate, assess};
use ods_core::rules::{PathVars, RuleSet, RuleSource};
use ods_core::scan::{
    CancelToken, DirBatch, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanRoot, ScanSink,
    Scanner, run_scan,
};
use ods_core::settings::{BulkThresholds, ReviewCondition};
use ods_core::verdict::{Classification, ClassifyInput, classify};
use ods_core::volume::{DriveType, VolumeProvider};
use ods_win::canon::canonicalize;
use ods_win::hardlink::{HookPoint, WinHardlinkOps};
use ods_win::recycle::{WinRecycleBin, list_bin, purge_from_bin};
use ods_win::revalidate::WinRevalidator;
use ods_win::volume::WinVolumeProvider;
use ods_win::walk::WalkScanner;

// ---------------------------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------------------------

fn key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_lowercase();
    s.trim_end_matches('\\').to_owned()
}

/// The test directory (files under `data\`, the journal under `journal\`) plus Recycle Bin
/// cleanup.
struct Fixture {
    dir: PathBuf,
    data: PathBuf,
    root: PathBuf,
    bin: WinRecycleBin,
}

impl Fixture {
    /// `None` (skip) if the environment cannot run the test safely.
    fn new(name: &str) -> Option<Self> {
        let dir = std::env::temp_dir().join(format!(
            "ods-hardlink-test-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        Self::at(&dir, name)
    }

    fn at(dir: &Path, name: &str) -> Option<Self> {
        fs::create_dir_all(dir.join("data")).unwrap();
        // Long names (no 8.3 aliases) so paths compare with the scan's names.
        let c = fs::canonicalize(dir).unwrap();
        let s = c.to_string_lossy().into_owned();
        let dir = PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s));
        let root: PathBuf = dir.components().take(2).collect();
        let bin = WinRecycleBin::new().unwrap();
        let f = Self {
            data: dir.join("data"),
            dir,
            root,
            bin,
        };
        let canon = canonicalize(&f.dir).ok()?;
        let vb = f.bin.volume_bin(canon.volume());
        if vb.drive != DriveType::Fixed || vb.nuke_on_delete {
            eprintln!("SKIP {name}: temp dir not on a fixed drive with a Recycle Bin ({vb:?})");
            return None;
        }
        let a = assess(
            &f.bin,
            &[RecycleCandidate::new(canon.volume(), 16 * 1024 * 1024)],
        );
        if !a.all_recyclable() {
            eprintln!("SKIP {name}: Recycle Bin too full or unknown");
            return None;
        }
        let (p1, p2) = (f.data.join("probe1"), f.data.join("probe2"));
        fs::write(&p1, b"x").unwrap();
        fs::write(&p2, b"x").unwrap();
        let h = WinHardlinkOps::new();
        let fs_ok = h
            .open_pair(&p1, &p2)
            .map(|p| p.keep().fs_name.eq_ignore_ascii_case("NTFS"))
            .unwrap_or(false);
        fs::remove_file(&p1).unwrap();
        fs::remove_file(&p2).unwrap();
        if !fs_ok {
            eprintln!("SKIP {name}: temp dir not on NTFS");
            return None;
        }
        Some(f)
    }

    fn file(&self, name: &str, content: &[u8]) -> PathBuf {
        let p = self.data.join(name);
        fs::write(&p, content).unwrap();
        p
    }

    fn journal_dir(&self) -> PathBuf {
        self.dir.join("journal")
    }

    fn our_bin_items(&self) -> Vec<String> {
        let prefix = key(&self.dir) + "\\";
        list_bin(&self.root)
            .unwrap_or_default()
            .into_iter()
            .filter(|e| key(&e.info.original).starts_with(&prefix))
            .map(|e| e.info.original.to_string_lossy().into_owned())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let prefix = key(&self.dir) + "\\";
        if let Ok(entries) = list_bin(&self.root) {
            for e in entries {
                if key(&e.info.original).starts_with(&prefix)
                    && let Err(err) = purge_from_bin(&e.recycle_id.to_string_lossy())
                {
                    eprintln!("cleanup: could not purge a test item: {err}");
                }
            }
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Deterministic, non-uniform content of `len` bytes.
fn content(len: usize) -> Vec<u8> {
    let mut x: u32 = 0x1234_5678;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Scan (as pipeline_real.rs: display paths are OS paths)
// ---------------------------------------------------------------------------------------------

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

    fn find(&self, name: &str) -> NodeId {
        let t = &self.tree;
        *t.children(t.root(), SizeMode::Allocated)
            .iter()
            .find(|&&c| t.table().name_bytes(c) == name.as_bytes())
            .unwrap_or_else(|| panic!("no {name}"))
    }
}

fn scan(f: &Fixture) -> Scanned {
    let root = &f.data;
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
    let c = |p: &Path| {
        fs::create_dir_all(p).unwrap();
        canonicalize(p).unwrap()
    };
    let sys = f.dir.join("sys");
    let loc = SystemLocations {
        windows: Some(c(&sys.join("windows"))),
        program_files: Some(c(&sys.join("pf"))),
        program_files_x86: Some(c(&sys.join("pf86"))),
        program_data: Some(c(&sys.join("pd"))),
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

fn preview(s: &Scanned, bin: &WinRecycleBin, keep: &str, replace: &[&str]) -> HardlinkPreview {
    let sel = HardlinkSelection {
        groups: vec![HardlinkGroup {
            keep: s.find(keep).0,
            replace: replace.iter().map(|r| s.find(r).0).collect(),
            content_hash: None,
        }],
    };
    let p = preview_hardlink(&s.ctx(), &sel, bin, &BulkThresholds::default(), false);
    assert_eq!(p.summary.items as usize, replace.len(), "{:?}", p.excluded);
    p
}

fn run(
    s: &Scanned,
    f: &Fixture,
    ops: &WinHardlinkOps,
    p: &HardlinkPreview,
    journal: &Mutex<Journal>,
) -> ExecutionReport {
    execute_hardlink(
        &s.ctx(),
        p,
        &ExecuteOptions::default(),
        HardlinkPlatform {
            ops,
            bin: &f.bin,
            fs: &WinRevalidator,
            space: &WinRevalidator,
        },
        journal,
        &CancelToken::new(),
        &mut |_| {},
    )
    .unwrap()
}

fn links(p: &Path) -> u32 {
    WinHardlinkOps::new()
        .inspect(p)
        .unwrap()
        .and_then(|o| o.link_count)
        .unwrap_or(0)
}

fn id(p: &Path) -> Option<ods_core::model::FsId> {
    WinHardlinkOps::new()
        .inspect(p)
        .unwrap()
        .and_then(|o| o.fs_id)
}

fn no_temp_left(dir: &Path) {
    let names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !names.iter().any(|n| n.contains(".ods-hl-")),
        "temporary name left: {names:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[test]
fn replace_then_undo_on_ntfs() {
    let Some(f) = Fixture::new("replace") else {
        return;
    };
    let data = content(3 * 1024 * 1024 + 17);
    let a = f.file("a.bin", &data);
    let b = f.file("b.bin", &data);
    let b_id = id(&b);
    let s = scan(&f);
    let p = preview(&s, &f.bin, "a.bin", &["b.bin"]);
    let journal = Mutex::new(Journal::open(f.journal_dir()).unwrap());
    let ops = WinHardlinkOps::new();
    let r = run(&s, &f, &ops, &p, &journal);
    assert!(
        matches!(r.items[0].outcome, Outcome::Succeeded { .. }),
        "{:?}",
        r.items[0].outcome
    );
    assert_eq!(links(&a), 2);
    assert_eq!(id(&a), id(&b), "B now names A's file");
    assert_eq!(
        fs::read(&b).unwrap(),
        data,
        "B readable with the same contents"
    );
    no_temp_left(&f.data);
    let binned = f.our_bin_items();
    assert_eq!(binned.len(), 1, "{binned:?}");
    assert!(binned[0].contains("b.bin.ods-hl-"), "{binned:?}");

    // Undo: B is an independent file again (its original file, restored from the bin).
    let index = JournalIndex::load(&f.journal_dir());
    let op = index
        .operations
        .iter()
        .find(|o| o.kind == ActionKind::HardlinkReplace)
        .unwrap()
        .id
        .clone();
    let u = undo_hardlinks(
        &index,
        &journal,
        Some(&ops),
        Some(&f.bin),
        &op,
        None,
        false,
        UndoGuards {
            denylist: &s.denylist,
            sync_roots: &s.sync,
        },
    )
    .unwrap();
    assert_eq!(u.items[0].status, HardlinkUndoStatus::Undone, "{u:?}");
    assert_eq!(links(&a), 1);
    assert_eq!(links(&b), 1);
    assert_eq!(id(&b), b_id, "B is its original file again");
    assert_eq!(fs::read(&b).unwrap(), data);
    assert_eq!(fs::read(&a).unwrap(), data);
    no_temp_left(&f.data);
    assert!(f.our_bin_items().is_empty());
}

#[test]
fn a_one_byte_difference_is_never_replaced() {
    let Some(f) = Fixture::new("differ") else {
        return;
    };
    let data = content(2 * 1024 * 1024);
    let mut other = data.clone();
    *other.last_mut().unwrap() ^= 1;
    let a = f.file("a.bin", &data);
    let b = f.file("b.bin", &other);
    let b_id = id(&b);
    let s = scan(&f);
    let p = preview(&s, &f.bin, "a.bin", &["b.bin"]);
    let journal = Mutex::new(Journal::open(f.journal_dir()).unwrap());
    let r = run(&s, &f, &WinHardlinkOps::new(), &p, &journal);
    assert!(
        matches!(&r.items[0].outcome, Outcome::Skipped { reason } if reason == "contentDiffers"),
        "{:?}",
        r.items[0].outcome
    );
    assert_eq!(id(&b), b_id);
    assert_eq!(links(&a), 1);
    assert_eq!(fs::read(&b).unwrap(), other);
    no_temp_left(&f.data);
    assert!(f.our_bin_items().is_empty());
}

#[test]
fn a_file_open_for_writing_is_skipped_as_in_use() {
    use std::os::windows::fs::OpenOptionsExt;
    let Some(f) = Fixture::new("inuse") else {
        return;
    };
    let data = content(4096);
    f.file("a.bin", &data);
    let b = f.file("b.bin", &data);
    let s = scan(&f);
    let p = preview(&s, &f.bin, "a.bin", &["b.bin"]);
    let writer = fs::OpenOptions::new()
        .write(true)
        .share_mode(7)
        .open(&b)
        .unwrap();
    let journal = Mutex::new(Journal::open(f.journal_dir()).unwrap());
    let r = run(&s, &f, &WinHardlinkOps::new(), &p, &journal);
    drop(writer);
    assert!(
        matches!(&r.items[0].outcome, Outcome::Skipped { reason } if reason == "inUse"),
        "{:?}",
        r.items[0].outcome
    );
    assert_eq!(links(&b), 1);
    no_temp_left(&f.data);
}

#[test]
fn a_failed_link_is_rolled_back_on_ntfs() {
    let Some(f) = Fixture::new("rollback") else {
        return;
    };
    let data = content(64 * 1024);
    let a = f.file("a.bin", &data);
    let b = f.file("b.bin", &data);
    let b_id = id(&b);
    let s = scan(&f);
    let p = preview(&s, &f.bin, "a.bin", &["b.bin"]);
    let journal = Mutex::new(Journal::open(f.journal_dir()).unwrap());
    let ops = WinHardlinkOps::with_hook(Arc::new(|at| (at == HookPoint::Link).then_some(1142)));
    let r = run(&s, &f, &ops, &p, &journal);
    assert!(
        matches!(r.items[0].outcome, Outcome::Failed { code: 1142, .. }),
        "{:?}",
        r.items[0].outcome
    );
    assert_eq!(id(&b), b_id, "B renamed back");
    assert_eq!(links(&a), 1);
    assert_eq!(fs::read(&b).unwrap(), data);
    no_temp_left(&f.data);
    assert!(f.our_bin_items().is_empty());
}

const KILL_ENV: &str = "ODS_HARDLINK_KILL_CHILD_DIR";
const KILL_MODE_ENV: &str = "ODS_HARDLINK_KILL_MODE";

/// Where the child stops forever (the parent kills it there).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KillAt {
    /// After B was renamed to T, before the link.
    Link,
    /// After the link, inside the Recycle Bin call (T not moved yet).
    Recycle,
    /// During the rollback of a failed recycle: after the name B was removed, before T is
    /// renamed back.
    Rollback,
    /// During an undo: T restored from the Recycle Bin, before the name B is removed.
    Undo,
}

impl KillAt {
    fn name(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Recycle => "recycle",
            Self::Rollback => "rollback",
            Self::Undo => "undo",
        }
    }

    fn parse(s: &str) -> Self {
        match s {
            "recycle" => Self::Recycle,
            "rollback" => Self::Rollback,
            "undo" => Self::Undo,
            _ => Self::Link,
        }
    }
}

/// Signals the parent and blocks forever.
fn park(ready: &Path) -> ! {
    let tmp = ready.with_extension("tmp");
    fs::write(&tmp, b"1").unwrap();
    fs::rename(&tmp, ready).unwrap();
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

/// The real Recycle Bin, except that `recycle` either parks the process (kill test) or
/// reports a failure without moving anything (forces the rollback).
struct ChildBin {
    inner: WinRecycleBin,
    ready: PathBuf,
    park_in_recycle: bool,
}

impl RecycleBin for ChildBin {
    fn volume_bin(&self, volume: &str) -> ods_core::recycle::VolumeBin {
        self.inner.volume_bin(volume)
    }
    fn recycle(
        &self,
        items: &[ods_core::recycle::BatchItem],
        _cancel: &CancelToken,
    ) -> ods_core::recycle::BatchReport {
        if self.park_in_recycle {
            park(&self.ready);
        }
        ods_core::recycle::BatchReport {
            outcomes: vec![
                Outcome::Failed {
                    code: 0x8000_4005,
                    message: None,
                };
                items.len()
            ],
            stop: None,
        }
    }
    fn delete_permanently(
        &self,
        items: &[ods_core::recycle::BatchItem],
        consent: ods_core::recycle::PermanentDeleteConsent,
        cancel: &CancelToken,
    ) -> ods_core::recycle::BatchReport {
        self.inner.delete_permanently(items, consent, cancel)
    }
    fn restore(
        &self,
        recycle_id: &str,
        original: &Path,
        check: &ods_core::recycle::RestoreCheck<'_>,
    ) -> Result<PathBuf, ods_core::recycle::RestoreError> {
        self.inner.restore(recycle_id, original, check)
    }
}

/// Child side of the kill tests: replaces `b.bin` by a link to `a.bin` (or undoes that
/// replacement) and stops forever at the point named by [`KILL_MODE_ENV`]. Does nothing
/// unless started by one of the `killed_*` tests.
#[test]
fn hardlink_kill_child() {
    let Some(dir) = std::env::var_os(KILL_ENV) else {
        return;
    };
    let mode = KillAt::parse(&std::env::var(KILL_MODE_ENV).unwrap_or_default());
    let f = Fixture::at(Path::new(&dir), "kill-child").expect("checked by the parent");
    let ready = f.dir.join("ready");
    let journal = Mutex::new(Journal::open(f.journal_dir()).unwrap());
    let hook_ready = ready.clone();
    let park_at = match mode {
        KillAt::Link => Some(HookPoint::Link),
        KillAt::Rollback => Some(HookPoint::RenameFile),
        KillAt::Undo => Some(HookPoint::RemoveLink),
        KillAt::Recycle => None,
    };
    let ops = WinHardlinkOps::with_hook(Arc::new(move |at| {
        if Some(at) == park_at {
            park(&hook_ready);
        }
        None
    }));
    if mode == KillAt::Undo {
        let s = scan(&f);
        let index = JournalIndex::load(&f.journal_dir());
        let op = index
            .operations
            .iter()
            .find(|o| o.kind == ActionKind::HardlinkReplace)
            .unwrap()
            .id
            .clone();
        let _ = undo_hardlinks(
            &index,
            &journal,
            Some(&ops),
            Some(&f.bin),
            &op,
            None,
            false,
            UndoGuards {
                denylist: &s.denylist,
                sync_roots: &s.sync,
            },
        );
    } else {
        let s = scan(&f);
        let p = preview(&s, &f.bin, "a.bin", &["b.bin"]);
        let bin = ChildBin {
            inner: WinRecycleBin::new().unwrap(),
            ready: ready.clone(),
            park_in_recycle: mode == KillAt::Recycle,
        };
        let real_bin;
        let bin: &dyn RecycleBin = if mode == KillAt::Link {
            real_bin = WinRecycleBin::new().unwrap();
            &real_bin
        } else {
            &bin
        };
        let _ = execute_hardlink(
            &s.ctx(),
            &p,
            &ExecuteOptions::default(),
            HardlinkPlatform {
                ops: &ops,
                bin,
                fs: &WinRevalidator,
                space: &WinRevalidator,
            },
            &journal,
            &CancelToken::new(),
            &mut |_| {},
        );
    }
    // The fixture must not clean up the parent's directory.
    std::mem::forget(f);
    unreachable!("the parent kills this process at {mode:?}");
}

/// Runs the child until it parks at `mode`, then kills it.
fn kill_child_at(f: &Fixture, mode: KillAt) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "hardlink_kill_child",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(KILL_ENV, &f.dir)
        .env(KILL_MODE_ENV, mode.name())
        .spawn()
        .unwrap();
    let ready = f.dir.join("ready");
    let start = Instant::now();
    while !ready.exists() {
        if start.elapsed() > Duration::from_secs(120) || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            panic!("child did not reach {mode:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(!status.success());
    let _ = fs::remove_file(&ready);
}

/// "Next start": recovers from the journal, checks the end state and that it is recorded.
fn recover_and_check(
    f: &Fixture,
    want: RecoveryState,
    a: &Path,
    b: &Path,
    b_id: Option<ods_core::model::FsId>,
    data: &[u8],
) {
    let index = JournalIndex::load(&f.journal_dir());
    let journal = Mutex::new(Journal::open(f.journal_dir()).unwrap());
    let rec = recover_hardlinks(&index, &journal, &WinHardlinkOps::new());
    assert_eq!(rec.len(), 1, "{rec:?}");
    assert_eq!(rec[0].state, want);
    assert_eq!(id(b), b_id, "B is its original file again");
    assert_eq!(links(a), 1);
    assert_eq!(fs::read(b).unwrap(), data);
    no_temp_left(&f.data);
    let again = recover_hardlinks(
        &JournalIndex::load(&f.journal_dir()),
        &journal,
        &WinHardlinkOps::new(),
    );
    assert!(again.is_empty(), "recorded once");
}

#[test]
fn killed_between_rename_and_link_is_recovered() {
    if std::env::var_os(KILL_ENV).is_some() {
        return;
    }
    let Some(f) = Fixture::new("kill") else {
        return;
    };
    let data = content(256 * 1024);
    let a = f.file("a.bin", &data);
    let b = f.file("b.bin", &data);
    let b_id = id(&b);
    kill_child_at(&f, KillAt::Link);
    // The "crash" state: B renamed away, no link yet.
    assert_eq!(id(&b), None, "B is at its temporary name");
    recover_and_check(&f, RecoveryState::RenamedBack, &a, &b, b_id, &data);
}

#[test]
fn killed_after_link_before_recycle_is_recovered() {
    if std::env::var_os(KILL_ENV).is_some() {
        return;
    }
    let Some(f) = Fixture::new("kill-recycle") else {
        return;
    };
    let data = content(128 * 1024);
    let a = f.file("a.bin", &data);
    let b = f.file("b.bin", &data);
    let b_id = id(&b);
    kill_child_at(&f, KillAt::Recycle);
    assert_eq!(id(&b), id(&a), "B names A's file, T still holds B's");
    recover_and_check(&f, RecoveryState::RolledBack, &a, &b, b_id, &data);
    assert!(f.our_bin_items().is_empty());
}

#[test]
fn killed_during_rollback_is_recovered() {
    if std::env::var_os(KILL_ENV).is_some() {
        return;
    }
    let Some(f) = Fixture::new("kill-rollback") else {
        return;
    };
    let data = content(128 * 1024);
    let a = f.file("a.bin", &data);
    let b = f.file("b.bin", &data);
    let b_id = id(&b);
    kill_child_at(&f, KillAt::Rollback);
    // The link B was removed; T not renamed back yet.
    assert_eq!(id(&b), None);
    recover_and_check(&f, RecoveryState::RenamedBack, &a, &b, b_id, &data);
}

#[test]
fn killed_during_undo_is_recovered() {
    if std::env::var_os(KILL_ENV).is_some() {
        return;
    }
    let Some(f) = Fixture::new("kill-undo") else {
        return;
    };
    let data = content(128 * 1024);
    let a = f.file("a.bin", &data);
    let b = f.file("b.bin", &data);
    let b_id = id(&b);
    {
        let s = scan(&f);
        let p = preview(&s, &f.bin, "a.bin", &["b.bin"]);
        let journal = Mutex::new(Journal::open(f.journal_dir()).unwrap());
        let r = run(&s, &f, &WinHardlinkOps::new(), &p, &journal);
        assert!(matches!(r.items[0].outcome, Outcome::Succeeded { .. }));
    }
    kill_child_at(&f, KillAt::Undo);
    // T restored next to B, B still names A's file.
    assert_eq!(id(&b), id(&a));
    assert!(f.our_bin_items().is_empty(), "T left the bin");
    recover_and_check(&f, RecoveryState::RolledBack, &a, &b, b_id, &data);
    let index = JournalIndex::load(&f.journal_dir());
    let op = index
        .operations
        .iter()
        .find(|o| o.kind == ActionKind::HardlinkReplace)
        .unwrap()
        .id
        .clone();
    assert!(index.hardlink_undo_candidates(&op).is_empty(), "undone");
}
