//! `WalkScanner`: parallel directory walk without administrator rights (spec §6.3, M1-06).
//!
//! - Each directory is opened once with `FILE_LIST_DIRECTORY | SYNCHRONIZE` (no data access,
//!   reparse points not followed) and read in bulk with
//!   `GetFileInformationByHandleEx(FileIdExtdDirectoryInfo)` into a 64 KiB buffer; volumes that
//!   reject it fall back to `FileIdBothDirectoryInfo`, then `FindFirstFileExW`.
//! - **Files are never opened.** Directories are opened only when
//!   [`traversal_decision`] says `Follow`, so `RECALL_ON_OPEN` cloud folders, links and unknown
//!   reparse directories are never enumerated (spec §6.4).
//! - Cloud placeholders are exposed process-wide on creation ([`expose_placeholders`]).
//! - Paths are built as UTF-16 below a `\\?\` root, so `MAX_PATH` does not apply.
//! - Subdirectories are scheduled on a rayon pool (work stealing); cancellation is checked
//!   per directory and per entry; per-directory errors are counted as skips.
//! - With the `FindFirstFileExW` fallback, allocation sizes are estimated (logical size rounded
//!   up to the cluster size, 0 for content that is not local).
//! - Link counts and alternate streams are unknown in this mode; `fs_id` is reported only on
//!   volumes with stable ids. Directory entries carry size 0.

mod enumerate;
mod path;
mod placeholder;

#[cfg(test)]
mod tests;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, PoisonError};

use ods_core::attrs::{FileAttrs, ReparseTag};
use ods_core::model::{FsId, NodeFlags, Times, VolumeInfo};
use ods_core::scan::{
    CancelToken, DirBatch, OutcomeTally, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanRoot,
    ScanSink, Scanner, SkipReason, TempDirRef, TempDirRefAlloc,
};
use ods_core::traversal::{Traversal, traversal_decision};
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
use windows::core::PCWSTR;

use enumerate::{DirEntry, Handle, Method};
pub use placeholder::expose_placeholders;

/// Batches are flushed to the sink after this many entries.
const FLUSH_ENTRIES: usize = 4096;
/// Win32 `ERROR_DIRECTORY`: the root is not a directory.
const ERROR_DIRECTORY: u32 = 267;

/// Parallel directory-walk scanner for one Windows volume.
#[derive(Debug, Clone)]
pub struct WalkScanner {
    volume: VolumeInfo,
    threads: usize,
}

impl WalkScanner {
    /// A scanner for `volume` (used for `fs_id` trust and reported back with the result).
    /// The first call in a process also exposes cloud placeholders.
    pub fn new(volume: VolumeInfo) -> Self {
        expose_placeholders();
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        Self {
            volume,
            // Directory listing is I/O-bound; a few more threads than cores keeps disks busy.
            threads: cores.clamp(4, 16),
        }
    }

    /// Sets the number of worker threads (at least 1).
    pub fn threads(mut self, n: usize) -> Self {
        self.threads = n.max(1);
        self
    }
}

/// A directory to enumerate.
struct Job {
    /// Verbatim path without NUL.
    path: Vec<u16>,
    dir: TempDirRef,
}

/// State shared by all workers of one scan.
struct Ctx<'a> {
    sink: &'a dyn ScanSink,
    progress: &'a ScanProgress,
    cancel: &'a CancelToken,
    tally: OutcomeTally,
    alloc: TempDirRefAlloc,
    method: AtomicU8,
    /// Bytes per cluster of the scanned volume (0 if unknown).
    cluster: u64,
    with_fs_id: bool,
    stop: AtomicBool,
    fatal: Mutex<Option<ScanError>>,
}

impl Ctx<'_> {
    fn fail(&self, e: ScanError) {
        let mut f = self.fatal.lock().unwrap_or_else(PoisonError::into_inner);
        if f.is_none() {
            *f = Some(e);
        }
        self.stop.store(true, Ordering::Relaxed);
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn send(&self, batch: DirBatch) -> bool {
        self.progress.add_batch(&batch);
        match self.sink.batch(batch) {
            Ok(()) => true,
            Err(e) => {
                self.fail(e);
                false
            }
        }
    }

    /// Converts a listed entry into a [`RawEntry`] and applies the traversal decision
    /// (flags and counters). Returns `true` if the entry is a directory to enumerate.
    fn classify(&self, e: &DirEntry) -> (RawEntry, bool) {
        let attrs = FileAttrs(e.attrs);
        let tag = ReparseTag(e.reparse_tag);
        let is_dir = attrs.is_dir();
        let mut raw = RawEntry {
            is_dir,
            logical: if is_dir { 0 } else { e.logical },
            allocated: if is_dir { 0 } else { e.allocated },
            attrs,
            reparse_tag: tag,
            times: e.times,
            fs_id: if self.with_fs_id {
                e.file_id.map(FsId)
            } else {
                None
            },
            ..RawEntry::default()
        };
        let follow = self.apply_decision(&mut raw);
        (raw, follow)
    }

    /// Sets flags / `dir_ref` on `raw` per [`traversal_decision`] and bumps the outcome
    /// counters. Returns `true` for `Follow`.
    fn apply_decision(&self, raw: &mut RawEntry) -> bool {
        match traversal_decision(raw.is_dir, raw.attrs, raw.reparse_tag) {
            Traversal::File => false,
            Traversal::Follow => {
                raw.dir_ref = Some(self.alloc.next());
                true
            }
            Traversal::NotFollowedLink => {
                raw.flags = NodeFlags::NOT_FOLLOWED;
                self.tally.not_followed_link();
                false
            }
            Traversal::NotFollowedUnknownReparse => {
                raw.flags = NodeFlags::NOT_FOLLOWED;
                self.tally.unknown_reparse();
                false
            }
            Traversal::Unexpanded => {
                raw.flags = NodeFlags::UNEXPANDED;
                self.tally.unexpanded_dir();
                false
            }
        }
    }
}

/// Enumerates one directory, reports its entries and schedules its subdirectories.
fn run_dir<'s>(ctx: &'s Ctx<'s>, scope: &rayon::Scope<'s>, job: Job, handle: Option<Handle>) {
    if ctx.stopped() {
        return;
    }
    if let Err(e) = ctx.cancel.check() {
        ctx.fail(e);
        return;
    }
    let path_nul = path::with_nul(&job.path);
    let mut batch = DirBatch::with_capacity(job.dir, 64);
    let mut children = Vec::new();
    let mut sink_ok = true;
    let result = enumerate::enumerate(
        &path_nul,
        handle,
        &ctx.method,
        ctx.cluster,
        &mut |name, e| {
            // Per entry (an atomic load), so a huge directory does not delay cancellation.
            if let Err(err) = ctx.cancel.check() {
                ctx.fail(err);
                return false;
            }
            let (raw, follow) = ctx.classify(e);
            if follow && let Some(r) = raw.dir_ref {
                // TODO(security-hardening): child paths are rebuilt as strings and reopened by
                // path, so a directory swapped for a link between listing and opening (TOCTOU) is
                // opened by name. `FILE_FLAG_OPEN_REPARSE_POINT` keeps the swapped-in link itself
                // from being followed, but a future version should open children relative to the
                // parent handle (`NtCreateFile` with `RootDirectory`).
                children.push(Job {
                    path: path::join(&job.path, name),
                    dir: r,
                });
            }
            batch.push_utf16(name, raw);
            if batch.len() >= FLUSH_ENTRIES {
                let full = std::mem::replace(&mut batch, DirBatch::with_capacity(job.dir, 64));
                sink_ok = ctx.send(full);
            }
            sink_ok && !ctx.stopped()
        },
    );
    if !sink_ok || ctx.stopped() {
        return;
    }
    if let Err(code) = result {
        ctx.tally.skip(SkipReason::from_win32(code), ctx.progress);
        batch.incomplete = true;
    }
    if (!batch.is_empty() || batch.incomplete) && !ctx.send(batch) {
        return;
    }
    for child in children {
        scope.spawn(move |s| run_dir(ctx, s, child, None));
    }
}

/// [`Ctx::apply_decision`] for the scan root, except that a reparse point whose tag is still
/// unknown is never followed (it may be a junction or symlink): it is reported as an unknown
/// reparse point. `RECALL_ON_OPEN` keeps its precedence (unexpanded).
fn root_decision(ctx: &Ctx<'_>, root: &mut RawEntry) -> bool {
    if root.attrs.contains(FileAttrs::REPARSE_POINT)
        && !root.reparse_tag.is_some()
        && !root.attrs.contains(FileAttrs::RECALL_ON_OPEN)
    {
        root.flags = NodeFlags::NOT_FOLLOWED;
        ctx.tally.unknown_reparse();
        return false;
    }
    ctx.apply_decision(root)
}

fn last_error() -> u32 {
    // SAFETY: reads the calling thread's last-error value; no preconditions.
    unsafe { GetLastError() }.0
}

impl Scanner for WalkScanner {
    fn volume(&self) -> &VolumeInfo {
        &self.volume
    }

    fn scan(
        &self,
        root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError> {
        cancel.check()?;
        let root_path = path::verbatim(&root.path)
            .map_err(|e| ScanError::RootInaccessible(SkipReason::from_io_error(&e)))?;
        let root_nul = path::with_nul(&root_path);

        // Attributes first, without opening anything: the root may be a RECALL_ON_OPEN folder.
        // SAFETY: `root_nul` is a NUL-terminated wide string that outlives the call.
        let attrs = unsafe { GetFileAttributesW(PCWSTR(root_nul.as_ptr())) };
        if attrs == INVALID_FILE_ATTRIBUTES {
            return Err(ScanError::RootInaccessible(SkipReason::from_win32(
                last_error(),
            )));
        }
        let attrs = FileAttrs(attrs);
        if !attrs.is_dir() {
            return Err(ScanError::RootInaccessible(SkipReason::from_win32(
                ERROR_DIRECTORY,
            )));
        }

        let ctx = Ctx {
            sink,
            progress,
            cancel,
            tally: OutcomeTally::new(),
            alloc: TempDirRefAlloc::new(),
            method: AtomicU8::new(Method::Extd as u8),
            cluster: enumerate::cluster_size(&root_path),
            with_fs_id: self.columns().fs_id,
            stop: AtomicBool::new(false),
            fatal: Mutex::new(None),
        };
        let mut root_entry = RawEntry {
            attrs,
            ..RawEntry::dir()
        };

        let handle = if attrs.contains(FileAttrs::RECALL_ON_OPEN) {
            None
        } else {
            // FILE_READ_ATTRIBUTES for the reparse tag and times; retry without it if denied.
            let h = enumerate::open_dir(&root_nul, true)
                .or_else(|_| enumerate::open_dir(&root_nul, false))
                .map_err(|c| ScanError::RootInaccessible(SkipReason::from_win32(c)))?;
            if let Some((a, tag, times)) = enumerate::handle_info(&h) {
                root_entry.attrs = FileAttrs(a);
                root_entry.reparse_tag = ReparseTag(tag);
                root_entry.times = times;
            } else {
                root_entry.times = Times::default();
            }
            Some(h)
        };
        if root_entry.attrs.contains(FileAttrs::REPARSE_POINT) && !root_entry.reparse_tag.is_some()
        {
            // The tag could not be read from the handle (e.g. FILE_READ_ATTRIBUTES denied):
            // read it from the parent's listing, which does not open the target.
            if let Some(tag) = enumerate::find_self_reparse_tag(&root_path) {
                root_entry.reparse_tag = ReparseTag(tag);
            }
        }
        let follow = root_decision(&ctx, &mut root_entry);
        sink.root(&[], root_entry)?;

        if let (true, Some(h), Some(dir)) = (follow, handle, root_entry.dir_ref) {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(self.threads)
                .thread_name(|i| format!("ods-walk-{i}"))
                .build()
                .map_err(|e| ScanError::Io(io::Error::other(e)))?;
            let job = Job {
                path: root_path,
                dir,
            };
            let ctx_ref = &ctx;
            pool.scope(move |s| run_dir(ctx_ref, s, job, Some(h)));
        }

        if let Some(e) = ctx
            .fatal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            return Err(e);
        }
        Ok(ctx.tally.outcome())
    }
}
