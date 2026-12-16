//! Walk scanner tests against real temp directories (`cargo test -p ods-win walk`).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use ods_core::model::NodeFlags;
use ods_core::scan::mock::tree_lines;
use ods_core::scan::{
    CancelToken, ScanError, ScanProgress, ScanRoot, ScanTree, SkipReason, run_scan,
};
use ods_core::volume::VolumeProvider;

use super::WalkScanner;
use super::enumerate::OPENED;
use crate::volume::WinVolumeProvider;

fn volume_of(p: &Path) -> ods_core::model::VolumeInfo {
    let s = p.to_string_lossy().to_ascii_uppercase();
    WinVolumeProvider
        .list()
        .unwrap()
        .into_iter()
        .find(|v| s.starts_with(&v.mount_path.to_ascii_uppercase()))
        .expect("volume of temp dir")
        .info
}

fn scan_with(root: &Path, progress: &ScanProgress) -> ScanTree {
    let scanner = WalkScanner::new(volume_of(root));
    run_scan(
        &scanner,
        &ScanRoot::new(root),
        progress,
        &CancelToken::new(),
    )
    .expect("scan")
}

fn scan(root: &Path) -> ScanTree {
    scan_with(root, &ScanProgress::new())
}

fn lines(t: &ScanTree) -> Vec<String> {
    tree_lines(&t.table, t.root)
}

/// The tree line for `path` (e.g. `/a/x`), without the `#fs_id` field.
fn line<'a>(lines: &'a [String], path: &str) -> &'a str {
    let l = lines
        .iter()
        .find(|l| l.split(' ').next() == Some(path))
        .unwrap_or_else(|| panic!("{path} not in {lines:#?}"));
    l.split(" #").next().unwrap_or(l)
}

/// `(logical, allocated)` of the node at `path`.
fn sizes(lines: &[String], path: &str) -> (u64, u64) {
    let l = line(lines, path);
    let (a, b) = l.split(' ').nth(1).unwrap().split_once('/').unwrap();
    (a.parse().unwrap(), b.parse().unwrap())
}

fn fs_id(lines: &[String], path: &str) -> Option<String> {
    let l = lines
        .iter()
        .find(|l| l.split(' ').next() == Some(path))
        .unwrap();
    l.split_once(" #").map(|(_, id)| id.to_owned())
}

fn run(cmd: &str, args: &[&str], dir: &Path) -> bool {
    Command::new(cmd)
        .args(args)
        .current_dir(dir)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[test]
fn walk_regular_tree_totals() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    std::fs::create_dir_all(r.join("a/b")).unwrap();
    std::fs::create_dir(r.join("empty")).unwrap();
    std::fs::write(r.join("a/x"), vec![1u8; 100]).unwrap();
    std::fs::write(r.join("a/b/y"), vec![2u8; 2000]).unwrap();
    std::fs::write(r.join("z"), b"").unwrap();
    // A non-ASCII name survives the UTF-16 → WTF-8 round trip.
    std::fs::write(r.join("日本語.txt"), b"abc").unwrap();

    let progress = ScanProgress::new();
    let t = scan_with(r, &progress);
    let l = lines(&t);
    assert_eq!(t.table.len(), 8, "{l:#?}");
    assert_eq!(line(&l, "/"), "/ 0/0 d");
    assert_eq!(line(&l, "/a"), "/a 0/0 d");
    assert_eq!(line(&l, "/empty"), "/empty 0/0 d");
    assert_eq!(sizes(&l, "/a/x").0, 100);
    assert_eq!(sizes(&l, "/a/b/y").0, 2000);
    assert_eq!(sizes(&l, "/z"), (0, 0));
    assert_eq!(sizes(&l, "/日本語.txt").0, 3);
    assert!(sizes(&l, "/a/b/y").1 >= 2000 || sizes(&l, "/a/b/y").1 == 0);
    assert!(
        fs_id(&l, "/a/x").is_some(),
        "NTFS temp volume reports fs_id"
    );

    let snap = progress.snapshot();
    assert_eq!((snap.files, snap.dirs, snap.skipped), (4, 3, 0));
    assert_eq!(snap.bytes_logical, 2103);
    assert_eq!(t.outcome, Default::default());
}

#[test]
fn walk_deep_tree_beyond_max_path() {
    let tmp = tempfile::tempdir().unwrap();
    let seg = "d".repeat(40);
    let mut deep: PathBuf = tmp.path().to_path_buf();
    for _ in 0..12 {
        deep.push(&seg);
    }
    assert!(deep.as_os_str().len() > 260 * 2 - 100);
    // std adds the `\\?\` prefix for long paths itself.
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("leaf.bin"), [0u8; 7]).unwrap();
    assert!(deep.join("leaf.bin").as_os_str().len() > 260);

    let t = scan(tmp.path());
    let l = lines(&t);
    let leaf = format!("/{}/leaf.bin", [seg.as_str(); 12].join("/"));
    assert_eq!(sizes(&l, &leaf).0, 7);
    assert_eq!(t.table.len(), 1 + 12 + 1);
    assert_eq!(t.outcome.skipped_total(), 0);
}

#[test]
fn walk_hardlinks_share_fs_id() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    std::fs::create_dir(r.join("sub")).unwrap();
    std::fs::write(r.join("f"), vec![7u8; 4096]).unwrap();
    std::fs::hard_link(r.join("f"), r.join("sub/g")).unwrap();
    std::fs::write(r.join("other"), b"x").unwrap();

    let l = lines(&scan(r));
    let (a, b) = (fs_id(&l, "/f"), fs_id(&l, "/sub/g"));
    assert!(a.is_some());
    assert_eq!(a, b, "{l:#?}");
    assert_ne!(a, fs_id(&l, "/other"));
    assert_eq!(sizes(&l, "/sub/g").0, 4096);
}

#[test]
fn walk_junction_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    std::fs::create_dir(r.join("target")).unwrap();
    std::fs::write(r.join("target/t.bin"), [0u8; 10]).unwrap();
    assert!(
        run("cmd", &["/c", "mklink", "/J", "j", "target"], r),
        "mklink /J failed"
    );

    let t = scan(r);
    let l = lines(&t);
    assert_eq!(line(&l, "/j"), "/j 0/0 dn");
    assert!(!l.iter().any(|x| x.starts_with("/j/")), "{l:#?}");
    assert_eq!(sizes(&l, "/target/t.bin").0, 10);
    assert_eq!(t.outcome.not_followed_links, 1);
    assert_eq!(t.outcome.skipped_total(), 0);
    assert!(
        (0..t.table.len())
            .filter(|&i| t
                .table
                .flags(ods_core::model::NodeId(i as u32))
                .contains(NodeFlags::NOT_FOLLOWED))
            .count()
            == 1
    );
}

#[test]
fn walk_compressed_file_allocated_below_logical() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    std::fs::write(r.join("c.txt"), "compress me ".repeat(100_000)).unwrap();
    if !run("compact", &["/c", "/q", "c.txt"], r) {
        eprintln!("SKIP: compact /c failed (compression unsupported on the temp volume?)");
        return;
    }
    let l = lines(&scan(r));
    let (logical, allocated) = sizes(&l, "/c.txt");
    assert_eq!(logical, 1_200_000);
    assert!(allocated < logical, "{l:#?}");
}

#[test]
fn walk_sparse_file_allocated_below_logical() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    std::fs::write(r.join("s.bin"), b"").unwrap();
    if !run("fsutil", &["sparse", "setflag", "s.bin"], r) {
        eprintln!("SKIP: fsutil sparse setflag failed (needs admin or unsupported)");
        return;
    }
    let len = 64u64 << 20;
    std::fs::OpenOptions::new()
        .write(true)
        .open(r.join("s.bin"))
        .unwrap()
        .set_len(len)
        .unwrap();
    let _ = run(
        "fsutil",
        &["sparse", "setrange", "s.bin", "0", &len.to_string()],
        r,
    );
    let l = lines(&scan(r));
    let (logical, allocated) = sizes(&l, "/s.bin");
    assert_eq!(logical, len);
    assert!(allocated < logical, "{l:#?}");
}

/// Denies the current user read/list on a directory; restores the ACL on drop.
struct DenyGuard {
    dir: PathBuf,
    user: String,
}

impl DenyGuard {
    fn new(dir: &Path) -> Option<Self> {
        let name = std::env::var("USERNAME").ok()?;
        let user = match std::env::var("USERDOMAIN") {
            Ok(d) if !d.is_empty() => format!("{d}\\{name}"),
            _ => name,
        };
        let deny = format!("{user}:(OI)(CI)(RX)");
        let parent = dir.parent()?;
        let ok = run(
            "icacls",
            &[&dir.to_string_lossy(), "/deny", &deny, "/Q"],
            parent,
        );
        ok.then(|| Self {
            dir: dir.to_path_buf(),
            user,
        })
    }
}

impl Drop for DenyGuard {
    fn drop(&mut self) {
        let _ = Command::new("icacls")
            .args([
                &*self.dir.to_string_lossy(),
                "/remove:d",
                &self.user,
                "/T",
                "/Q",
            ])
            .output();
    }
}

#[test]
fn walk_access_denied_dir_is_one_skip() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    std::fs::create_dir_all(r.join("denied/inner")).unwrap();
    std::fs::write(r.join("denied/secret"), b"s").unwrap();
    std::fs::write(r.join("ok"), b"o").unwrap();
    let Some(_guard) = DenyGuard::new(&r.join("denied")) else {
        panic!("icacls /deny failed");
    };

    let t = scan(r);
    let l = lines(&t);
    assert_eq!(line(&l, "/denied"), "/denied 0/0 di", "{l:#?}");
    assert!(!l.iter().any(|x| x.starts_with("/denied/")));
    assert_eq!(sizes(&l, "/ok").0, 1);
    assert_eq!(t.outcome.skipped_total(), 1, "{:?}", t.outcome);
    assert_eq!(t.outcome.skipped_for(SkipReason::AccessDenied), 1);
}

/// Every handle the walk opened below the temp root is a real (non-link) directory.
#[test]
fn walk_never_opens_files_or_links() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    std::fs::create_dir_all(r.join("a/b")).unwrap();
    std::fs::write(r.join("a/f1"), b"1").unwrap();
    std::fs::write(r.join("a/b/f2"), b"2").unwrap();
    std::fs::write(r.join("f3"), b"3").unwrap();
    assert!(run("cmd", &["/c", "mklink", "/J", "j", "a"], r));

    scan(r);
    let root = r.to_string_lossy().to_ascii_lowercase();
    let opened: Vec<String> = OPENED
        .lock()
        .unwrap()
        .iter()
        .map(|p| String::from_utf16_lossy(p))
        .map(|p| p.trim_start_matches(r"\\?\").to_owned())
        .filter(|p| p.to_ascii_lowercase().starts_with(&root))
        .collect();
    assert_eq!(opened.len(), 3, "root, a, a/b: {opened:#?}");
    for p in &opened {
        let m = std::fs::symlink_metadata(p).unwrap();
        assert!(
            m.is_dir() && !m.file_type().is_symlink(),
            "opened non-dir {p}"
        );
    }
}

#[test]
fn walk_cancelled_and_bad_root() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f"), b"x").unwrap();
    let scanner = WalkScanner::new(volume_of(tmp.path()));
    let cancel = CancelToken::new();
    cancel.cancel();
    let r = run_scan(
        &scanner,
        &ScanRoot::new(tmp.path()),
        &ScanProgress::new(),
        &cancel,
    );
    assert!(matches!(r, Err(ScanError::Cancelled)));

    let r = run_scan(
        &scanner,
        &ScanRoot::new(tmp.path().join("f")),
        &ScanProgress::new(),
        &CancelToken::new(),
    );
    assert!(matches!(r, Err(ScanError::RootInaccessible(_))), "{r:?}");
    let r = run_scan(
        &scanner,
        &ScanRoot::new(tmp.path().join("missing")),
        &ScanProgress::new(),
        &CancelToken::new(),
    );
    assert!(
        matches!(r, Err(ScanError::RootInaccessible(SkipReason::NotFound))),
        "{r:?}"
    );
}

/// Sink that cancels the scan when the first batch arrives and counts batches.
struct CancelOnFirstBatch<'a> {
    cancel: &'a CancelToken,
    batches: std::sync::atomic::AtomicUsize,
}

impl ods_core::scan::ScanSink for CancelOnFirstBatch<'_> {
    fn root(&self, _: &[u8], _: ods_core::scan::RawEntry) -> Result<(), ScanError> {
        Ok(())
    }
    fn batch(&self, _: ods_core::scan::DirBatch) -> Result<(), ScanError> {
        self.batches
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.cancel.cancel();
        Ok(())
    }
}

/// Cancellation is noticed inside a directory, not only between directories: after the first
/// (full) batch of a large directory nothing else is reported.
#[test]
fn walk_cancel_within_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    for i in 0..(super::FLUSH_ENTRIES + 500) {
        std::fs::write(r.join(format!("f{i}")), b"").unwrap();
    }
    std::fs::create_dir(r.join("sub")).unwrap();
    let cancel = CancelToken::new();
    let sink = CancelOnFirstBatch {
        cancel: &cancel,
        batches: 0.into(),
    };
    let scanner = WalkScanner::new(volume_of(r)).threads(1);
    let res = ods_core::scan::Scanner::scan(
        &scanner,
        &ScanRoot::new(r),
        &sink,
        &ScanProgress::new(),
        &cancel,
    );
    assert!(matches!(res, Err(ScanError::Cancelled)), "{res:?}");
    assert_eq!(sink.batches.into_inner(), 1);
}

/// A junction used as the scan root is reported, not enumerated.
#[test]
fn walk_junction_root_not_followed() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    std::fs::create_dir(r.join("target")).unwrap();
    std::fs::write(r.join("target/t.bin"), [0u8; 10]).unwrap();
    assert!(run("cmd", &["/c", "mklink", "/J", "j", "target"], r));
    let t = scan(&r.join("j"));
    assert_eq!(t.table.len(), 1, "{:#?}", lines(&t));
    assert!(t.table.flags(t.root).contains(NodeFlags::NOT_FOLLOWED));
    assert_eq!(t.outcome.not_followed_links, 1);
}

/// If the root's reparse tag cannot be read at all, it is treated as an unknown reparse point
/// (never followed), unless it is `RECALL_ON_OPEN` (unexpanded).
#[test]
fn walk_root_with_unknown_reparse_tag_not_followed() {
    use ods_core::attrs::{FileAttrs, ReparseTag};
    use ods_core::scan::{OutcomeTally, RawEntry, TempDirRefAlloc};

    struct Nop;
    impl ods_core::scan::ScanSink for Nop {
        fn root(&self, _: &[u8], _: RawEntry) -> Result<(), ScanError> {
            Ok(())
        }
        fn batch(&self, _: ods_core::scan::DirBatch) -> Result<(), ScanError> {
            Ok(())
        }
    }
    let (progress, cancel) = (ScanProgress::new(), CancelToken::new());
    let ctx = super::Ctx {
        sink: &Nop,
        progress: &progress,
        cancel: &cancel,
        tally: OutcomeTally::new(),
        alloc: TempDirRefAlloc::new(),
        method: 0.into(),
        cluster: 0,
        with_fs_id: false,
        stop: false.into(),
        fatal: std::sync::Mutex::new(None),
    };
    let entry = |attrs: FileAttrs, tag: u32| RawEntry {
        attrs: FileAttrs::DIRECTORY | attrs,
        reparse_tag: ReparseTag(tag),
        ..RawEntry::dir()
    };

    let mut e = entry(FileAttrs::REPARSE_POINT, 0);
    assert!(!super::root_decision(&ctx, &mut e));
    assert_eq!(e.flags, NodeFlags::NOT_FOLLOWED);
    assert_eq!(ctx.tally.outcome().unknown_reparse, 1);

    let mut e = entry(FileAttrs::REPARSE_POINT | FileAttrs::RECALL_ON_OPEN, 0);
    assert!(!super::root_decision(&ctx, &mut e));
    assert_eq!(e.flags, NodeFlags::UNEXPANDED);

    let mut e = entry(FileAttrs::NONE, 0);
    assert!(super::root_decision(&ctx, &mut e));
    let mut e = entry(FileAttrs::REPARSE_POINT, 0xA000_0003);
    assert!(!super::root_decision(&ctx, &mut e));
    assert_eq!(ctx.tally.outcome().not_followed_links, 1);
}

#[test]
fn walk_single_thread_matches_parallel() {
    let tmp = tempfile::tempdir().unwrap();
    let r = tmp.path();
    for i in 0..20 {
        let d = r.join(format!("d{i}"));
        std::fs::create_dir_all(d.join("x")).unwrap();
        for k in 0..5 {
            std::fs::write(d.join(format!("x/f{k}")), vec![0u8; i * 10 + k]).unwrap();
        }
    }
    let v = volume_of(r);
    let go = |threads| {
        let s = WalkScanner::new(v.clone()).threads(threads);
        let t = run_scan(
            &s,
            &ScanRoot::new(r),
            &ScanProgress::new(),
            &CancelToken::new(),
        )
        .unwrap();
        lines(&t)
    };
    assert_eq!(go(1), go(8));
}

/// Manual timing: `cargo test -p ods-win --release walk_perf -- --ignored --nocapture`.
#[test]
#[ignore = "manual timing over a system directory"]
fn walk_perf_system32() {
    let root = std::env::var("ODS_WALK_ROOT").unwrap_or_else(|_| r"C:\Windows\System32".into());
    let root = PathBuf::from(root);
    let scanner = WalkScanner::new(volume_of(&root));
    let progress = ScanProgress::new();
    let start = Instant::now();
    let t = run_scan(
        &scanner,
        &ScanRoot::new(&root),
        &progress,
        &CancelToken::new(),
    )
    .unwrap();
    let el = start.elapsed();
    let s = progress.snapshot();
    println!(
        "walk {}: {} files, {} dirs, {} nodes, {:.1} GiB logical, {:?}; skipped {} {:?}; links {}, unknown reparse {}",
        root.display(),
        s.files,
        s.dirs,
        t.table.len(),
        s.bytes_logical as f64 / (1u64 << 30) as f64,
        el,
        t.outcome.skipped_total(),
        t.outcome.skipped,
        t.outcome.not_followed_links,
        t.outcome.unknown_reparse,
    );
}
