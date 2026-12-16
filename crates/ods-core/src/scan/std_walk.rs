//! A portable scanner built on `std::fs` only (M1-05).
//!
//! `StdWalkScanner` exists for non-Windows builds and for OS-independent tests. The real
//! Windows scanner is `ods-win`'s `WalkScanner`.
//!
//! * Directories are walked in parallel with rayon; one task per subdirectory.
//! * Symlinks are never followed (`symlink_metadata` semantics) and file contents are never
//!   opened.
//! * Unix: `fs_id` = `(dev << 64) | ino`, `allocated` = `blocks * 512`, link count = `nlink`.
//! * Windows: no `fs_id`, `allocated` = logical size (documented limitation). Attributes come
//!   from `file_attributes()`. The reparse tag is not available through `std`, so a directory
//!   with the reparse-point attribute is treated as a symlink (not followed); reparse files
//!   are ordinary files.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::SystemTime;

use super::{
    CancelToken, DirBatch, OutcomeTally, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanRoot,
    ScanSink, Scanner, SkipReason, TempDirRef, TempDirRefAlloc,
};
use crate::attrs::{FileAttrs, ReparseTag};
use crate::model::{
    FileTime, FsKind, NodeFlags, OptionalColumns, Times, VolumeInfo, filetime_from_unix,
};
use crate::traversal::{Traversal, traversal_decision};

/// Parallel `std::fs` scanner.
#[derive(Debug, Clone)]
pub struct StdWalkScanner {
    volume: VolumeInfo,
    threads: Option<usize>,
}

impl Default for StdWalkScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl StdWalkScanner {
    /// A scanner with a generic volume description.
    pub fn new() -> Self {
        Self {
            volume: VolumeInfo {
                guid: String::new(),
                serial: 0,
                fs_kind: FsKind::Other("unknown".into()),
                fs_id_stable: cfg!(unix),
                label: String::new(),
                total: 0,
                free: 0,
            },
            threads: None,
        }
    }

    /// A scanner describing the volume of `root` as far as `std` can tell (device number on
    /// unix as serial).
    pub fn for_root(root: &Path) -> Self {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut s = Self::new();
        #[cfg(unix)]
        if let Ok(md) = std::fs::metadata(root) {
            use std::os::unix::fs::MetadataExt;
            s.volume.serial = md.dev();
            s.volume.guid = format!("dev:{}", md.dev());
        }
        let _ = root;
        s
    }

    /// Replaces the volume description.
    pub fn with_volume(mut self, volume: VolumeInfo) -> Self {
        self.volume = volume;
        self
    }

    /// Uses a dedicated rayon pool with `n` threads instead of the global pool.
    pub fn threads(mut self, n: usize) -> Self {
        self.threads = Some(n.max(1));
        self
    }
}

struct Ctx<'a> {
    sink: &'a dyn ScanSink,
    progress: &'a ScanProgress,
    cancel: &'a CancelToken,
    tally: OutcomeTally,
    alloc: TempDirRefAlloc,
    error: Mutex<Option<ScanError>>,
}

impl Ctx<'_> {
    fn fail(&self, e: ScanError) {
        let mut g = self.error.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            *g = Some(e);
        }
    }

    fn failed(&self) -> bool {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }
}

fn to_filetime(t: std::io::Result<SystemTime>) -> FileTime {
    t.ok()
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |d| {
            filetime_from_unix(
                i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
                d.subsec_nanos(),
            )
        })
}

fn times_of(md: &std::fs::Metadata) -> Times {
    Times {
        created: to_filetime(md.created()),
        modified: to_filetime(md.modified()),
        accessed: to_filetime(md.accessed()),
    }
}

/// Builds the entry (without `flags` / `dir_ref`) for non-followed metadata.
fn raw_entry(md: &std::fs::Metadata) -> RawEntry {
    let ft = md.file_type();
    let is_symlink = ft.is_symlink();
    let is_dir = ft.is_dir();
    let mut e = RawEntry {
        is_dir,
        times: times_of(md),
        ..RawEntry::default()
    };
    if is_dir {
        e.attrs = FileAttrs::DIRECTORY;
    }
    if is_symlink {
        // Links count for nothing; they are shown as not followed.
        e.attrs |= FileAttrs::REPARSE_POINT;
        e.reparse_tag = ReparseTag::SYMLINK;
    } else if !is_dir {
        e.logical = md.len();
        e.allocated = md.len();
    }
    #[cfg(unix)]
    {
        use crate::model::FsId;
        use std::os::unix::fs::MetadataExt;
        if !is_dir && !is_symlink {
            e.allocated = md.blocks().saturating_mul(512);
            e.fs_id = Some(FsId((u128::from(md.dev()) << 64) | u128::from(md.ino())));
            e.link_count = Some(u32::try_from(md.nlink()).unwrap_or(u32::MAX));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let attrs = md.file_attributes();
        e.attrs = FileAttrs(attrs);
        if attrs & FileAttrs::REPARSE_POINT.bits() != 0 && is_dir {
            // The tag is unknown to std; treat a reparse directory as a symlink.
            e.reparse_tag = ReparseTag::SYMLINK;
        }
        if is_symlink {
            e.logical = 0;
            e.allocated = 0;
        }
    }
    e
}

#[cfg(unix)]
fn name_bytes(name: &std::ffi::OsStr) -> std::borrow::Cow<'_, [u8]> {
    // Unix names may be arbitrary bytes; the model requires WTF-8, so use lossy UTF-8.
    match name.to_string_lossy() {
        std::borrow::Cow::Borrowed(s) => std::borrow::Cow::Borrowed(s.as_bytes()),
        std::borrow::Cow::Owned(s) => std::borrow::Cow::Owned(s.into_bytes()),
    }
}

#[cfg(not(unix))]
fn name_bytes(name: &std::ffi::OsStr) -> std::borrow::Cow<'_, [u8]> {
    // On Windows `OsStr` is WTF-8 internally.
    std::borrow::Cow::Borrowed(name.as_encoded_bytes())
}

fn walk<'s>(ctx: &'s Ctx<'s>, path: PathBuf, dir: TempDirRef, scope: &rayon::Scope<'s>) {
    if ctx.failed() {
        return;
    }
    if let Err(e) = ctx.cancel.check() {
        ctx.fail(e);
        return;
    }
    let mut batch = DirBatch::new(dir);
    let rd = match std::fs::read_dir(&path) {
        Ok(rd) => rd,
        Err(e) => {
            ctx.tally.skip(SkipReason::from_io_error(&e), ctx.progress);
            batch.incomplete = true;
            send(ctx, batch);
            return;
        }
    };
    let mut subdirs: Vec<(PathBuf, TempDirRef)> = Vec::new();
    for item in rd {
        let de = match item {
            Ok(de) => de,
            Err(e) => {
                ctx.tally.skip(SkipReason::from_io_error(&e), ctx.progress);
                batch.incomplete = true;
                continue;
            }
        };
        let md = match de.metadata() {
            Ok(md) => md,
            Err(e) => {
                ctx.tally.skip(SkipReason::from_io_error(&e), ctx.progress);
                continue;
            }
        };
        let mut entry = raw_entry(&md);
        match traversal_decision(entry.is_dir, entry.attrs, entry.reparse_tag) {
            Traversal::File => {}
            Traversal::Follow => {
                let r = ctx.alloc.next();
                entry.dir_ref = Some(r);
                subdirs.push((de.path(), r));
            }
            Traversal::NotFollowedLink => {
                ctx.tally.not_followed_link();
                entry.flags = NodeFlags::NOT_FOLLOWED;
            }
            Traversal::NotFollowedUnknownReparse => {
                ctx.tally.unknown_reparse();
                entry.flags = NodeFlags::NOT_FOLLOWED;
            }
            Traversal::Unexpanded => {
                ctx.tally.unexpanded_dir();
                entry.flags = NodeFlags::UNEXPANDED;
            }
        }
        batch.push_wtf8(&name_bytes(&de.file_name()), entry);
    }
    if !send(ctx, batch) {
        return;
    }
    for (p, r) in subdirs {
        scope.spawn(move |s| walk(ctx, p, r, s));
    }
}

/// Sends a batch; returns false (after recording the error) if the sink failed.
fn send(ctx: &Ctx<'_>, batch: DirBatch) -> bool {
    if batch.is_empty() && !batch.incomplete {
        return true;
    }
    ctx.progress.add_batch(&batch);
    match ctx.sink.batch(batch) {
        Ok(()) => true,
        Err(e) => {
            ctx.fail(e);
            false
        }
    }
}

impl Scanner for StdWalkScanner {
    fn volume(&self) -> &VolumeInfo {
        &self.volume
    }

    fn columns(&self) -> OptionalColumns {
        OptionalColumns {
            fs_id: cfg!(unix) && self.volume.fs_id_stable,
            ..OptionalColumns::default()
        }
    }

    fn scan(
        &self,
        root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError> {
        cancel.check()?;
        // The root itself is followed if it is a link: the user chose it.
        let md = std::fs::metadata(&root.path)
            .map_err(|e| ScanError::RootInaccessible(SkipReason::from_io_error(&e)))?;
        if !md.is_dir() {
            return Err(ScanError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "scan root is not a directory",
            )));
        }
        let ctx = Ctx {
            sink,
            progress,
            cancel,
            tally: OutcomeTally::new(),
            alloc: TempDirRefAlloc::new(),
            error: Mutex::new(None),
        };
        let root_ref = ctx.alloc.next();
        let mut entry = raw_entry(&md);
        entry.dir_ref = Some(root_ref);
        let name = root.path.file_name().map_or_else(
            || root.path.to_string_lossy().into_owned().into_bytes(),
            |n| name_bytes(n).into_owned(),
        );
        sink.root(&name, entry)?;

        let run = || rayon::scope(|s| walk(&ctx, root.path.clone(), root_ref, s));
        match self.threads {
            Some(n) => {
                let pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(n)
                    .build()
                    .map_err(|e| ScanError::Io(std::io::Error::other(e)))?;
                pool.install(run);
            }
            None => run(),
        }
        if let Some(e) = ctx
            .error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return Err(e);
        }
        cancel.check()?;
        Ok(ctx.tally.outcome())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{ScanTree, run_scan};
    use std::fs;

    fn scan(root: &Path, cancel: &CancelToken) -> Result<ScanTree, ScanError> {
        let s = StdWalkScanner::for_root(root).threads(4);
        run_scan(&s, &ScanRoot::new(root), &ScanProgress::new(), cancel)
    }

    fn find(t: &ScanTree, name: &str) -> Vec<crate::model::NodeId> {
        (0..t.table.len())
            .map(|i| crate::model::NodeId(i as u32))
            .filter(|&id| t.table.display_name(id) == name)
            .collect()
    }

    #[test]
    fn counts_and_totals() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        fs::write(p.join("a.txt"), vec![0u8; 100]).unwrap();
        fs::create_dir_all(p.join("sub/deep/er")).unwrap();
        fs::write(p.join("sub/b.bin"), vec![0u8; 2000]).unwrap();
        fs::write(p.join("sub/deep/er/c"), vec![0u8; 5]).unwrap();
        fs::create_dir(p.join("empty")).unwrap();

        let progress = ScanProgress::new();
        let s = StdWalkScanner::for_root(p);
        let t = run_scan(&s, &ScanRoot::new(p), &progress, &CancelToken::new()).unwrap();
        // root + 4 dirs + 3 files
        assert_eq!(t.table.len(), 1 + 4 + 3);
        let snap = progress.snapshot();
        assert_eq!((snap.files, snap.dirs), (3, 4));
        assert_eq!(snap.bytes_logical, 2105);
        assert!(snap.bytes_allocated >= 2105 || cfg!(unix));
        assert_eq!(t.outcome.skipped_total(), 0);
        let c = find(&t, "c");
        assert_eq!(c.len(), 1);
        assert_eq!(t.table.logical(c[0]), 5);
        assert!(find(&t, "empty").len() == 1);
    }

    #[test]
    fn times_are_filetime() {
        let d = tempfile::tempdir().unwrap();
        fs::write(d.path().join("f"), b"x").unwrap();
        let t = scan(d.path(), &CancelToken::new()).unwrap();
        let f = find(&t, "f")[0];
        // After 2001 in FILETIME (1.26e17) and not a raw unix value.
        assert!(t.table.times(f).modified > 126_000_000_000_000_000);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        fs::create_dir(p.join("real")).unwrap();
        fs::write(p.join("real/f"), vec![1u8; 10]).unwrap();
        std::os::unix::fs::symlink(p.join("real"), p.join("lnk")).unwrap();
        let t = scan(p, &CancelToken::new()).unwrap();
        assert_eq!(t.outcome.not_followed_links, 1);
        assert_eq!(find(&t, "f").len(), 1, "file reached only via the real dir");
        let l = find(&t, "lnk")[0];
        assert!(t.table.flags(l).contains(NodeFlags::NOT_FOLLOWED));
    }

    #[cfg(unix)]
    #[test]
    fn hardlinks_share_fs_id() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        fs::write(p.join("one"), vec![7u8; 4096]).unwrap();
        fs::write(p.join("other"), b"y").unwrap();
        fs::hard_link(p.join("one"), p.join("two")).unwrap();
        let t = scan(p, &CancelToken::new()).unwrap();
        let one = t.table.fs_id(find(&t, "one")[0]);
        let two = t.table.fs_id(find(&t, "two")[0]);
        let other = t.table.fs_id(find(&t, "other")[0]);
        assert!(one.is_some());
        assert_eq!(one, two);
        assert_ne!(one, other);
    }

    #[test]
    fn cancelled_returns_error() {
        let d = tempfile::tempdir().unwrap();
        fs::create_dir(d.path().join("x")).unwrap();
        let c = CancelToken::new();
        c.cancel();
        assert!(matches!(scan(d.path(), &c), Err(ScanError::Cancelled)));
    }

    #[test]
    fn missing_root_is_error() {
        let d = tempfile::tempdir().unwrap();
        let r = scan(&d.path().join("nope"), &CancelToken::new());
        assert!(matches!(r, Err(ScanError::RootInaccessible(_))));
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_dir_is_skip() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let locked = d.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("f"), b"x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read_dir(&locked).is_ok() {
            // Running as root: permissions are not enforced.
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let t = scan(d.path(), &CancelToken::new());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        let t = t.unwrap();
        assert_eq!(t.outcome.skipped_for(SkipReason::AccessDenied), 1);
        let l = find(&t, "locked")[0];
        assert!(t.table.flags(l).contains(NodeFlags::INCOMPLETE));
    }
}
