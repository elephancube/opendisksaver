//! Scanning: the [`Scanner`] trait, the batch protocol between scanners and the tree builder,
//! progress, cancellation and the scan outcome (spec §6, plan §3.1).
//!
//! # Protocol
//!
//! A scanner reports what it finds to a [`ScanSink`]:
//!
//! 1. exactly one [`ScanSink::root`] call describing the scan root, then
//! 2. any number of [`DirBatch`]es, each listing (some of) the entries of one directory.
//!
//! Directories are referenced by scanner-assigned [`TempDirRef`]s, not by paths or node ids:
//! an entry that the scanner will enumerate carries `dir_ref: Some(r)`, and the batches with
//! its contents carry `dir: r`. Batches may arrive in any order and from any thread (a child's
//! batch may arrive before the batch that declares the child); one directory may be split into
//! several batches. The [`TreeBuilder`] resolves everything and produces a [`NodeTable`] in
//! which **every parent has a smaller [`NodeId`] than its children** (root = `NodeId(0)`).
//!
//! Hardlinks are *not* merged here: every name is its own node, and the builder records
//! `fs_id` (on volumes with stable ids) so that aggregation (M1-04) can merge them.
//!
//! The usual entry point is [`run_scan`], which runs a scanner on the calling thread and the
//! builder on a helper thread connected by a bounded channel.

mod builder;
pub mod mock;
pub mod std_walk;

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};

use serde::{Deserialize, Serialize};

pub use builder::{BuildLimits, BuiltTree, ChannelSink, ScanMessage, TreeBuilder};
pub use std_walk::StdWalkScanner;

use crate::attrs::{FileAttrs, ReparseTag};
use crate::model::{
    FsId, ModelError, NodeFlags, NodeId, NodeTable, OptionalColumns, StreamInfo, Times, VolumeInfo,
};
use crate::wtf8;

// ---------------------------------------------------------------------------------------------
// Scanner and sink
// ---------------------------------------------------------------------------------------------

/// What to scan: a volume root or a folder on the scanner's volume.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ScanRoot {
    /// Path of the root directory (e.g. `C:\` or `\\?\Volume{…}\`).
    pub path: PathBuf,
}

impl ScanRoot {
    /// Scan root at `path`.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

/// A file-system scanner for one volume (`MftScanner`, `WalkScanner`, `StdWalkScanner`, mocks).
pub trait Scanner: Send + Sync {
    /// The volume this scanner reads.
    fn volume(&self) -> &VolumeInfo;

    /// Optional node-table columns this scanner can fill. The default allocates `fs_id` only
    /// when the volume's ids are stable; MFT scanners also enable `link_count` and `streams`.
    fn columns(&self) -> OptionalColumns {
        OptionalColumns {
            fs_id: self.volume().fs_id_stable,
            ..OptionalColumns::default()
        }
    }

    /// Scans `root`, reporting entries to `sink` (which may be called from any number of
    /// threads), updating `progress`, and checking `cancel` at least once per directory.
    ///
    /// Per-entry failures are counted as skips in the returned [`ScanOutcome`], never fatal.
    /// Returns [`ScanError::Cancelled`] when cancelled.
    fn scan(
        &self,
        root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError>;
}

/// Receiver of scan results. Implementations are `Sync` so parallel producers can share one.
pub trait ScanSink: Sync {
    /// Reports the scan root (exactly once, before or after batches). `name` is WTF-8 and is
    /// typically empty or the root's own name. Set `entry.dir_ref` to enumerate it.
    fn root(&self, name: &[u8], entry: RawEntry) -> Result<(), ScanError>;

    /// Reports (part of) the contents of a directory.
    ///
    /// Fails with [`ScanError::SinkClosed`] if the consumer stopped; the scanner should then
    /// return that error.
    fn batch(&self, batch: DirBatch) -> Result<(), ScanError>;
}

// ---------------------------------------------------------------------------------------------
// Entries and batches
// ---------------------------------------------------------------------------------------------

/// Scanner-assigned identity of a directory whose contents are reported in [`DirBatch`]es.
///
/// Values are opaque to the builder; they only need to be unique within one scan (a walk
/// scanner can use [`TempDirRefAlloc`], an MFT scanner the directory's record number).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TempDirRef(pub u64);

/// Thread-safe allocator of unique [`TempDirRef`]s.
#[derive(Debug, Default)]
pub struct TempDirRefAlloc(AtomicU64);

impl TempDirRefAlloc {
    /// Creates an allocator starting at 0.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns a fresh reference.
    pub fn next(&self) -> TempDirRef {
        TempDirRef(self.0.fetch_add(1, Ordering::Relaxed))
    }
}

/// Metadata of one directory entry as read by a scanner (the name is stored in the batch).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RawEntry {
    /// `true` for directories.
    pub is_dir: bool,
    /// Logical size (end of file).
    pub logical: u64,
    /// Allocated (on-disk) size.
    pub allocated: u64,
    /// File attributes.
    pub attrs: FileAttrs,
    /// Reparse tag ([`ReparseTag::NONE`] if none).
    pub reparse_tag: ReparseTag,
    /// Timestamps.
    pub times: Times,
    /// File ID if the scanner read one. Stored only when the table has the `fs_id` column.
    pub fs_id: Option<FsId>,
    /// Hardlink count if known (MFT only). Stored only with the `link_count` column.
    pub link_count: Option<u32>,
    /// Alternate data streams if known (MFT only). Stored only with the `streams` column.
    pub streams: Option<StreamInfo>,
    /// `Some` if this directory will be enumerated; its contents arrive in batches with
    /// [`DirBatch::dir`] equal to this value. `None` for files and for directories that are
    /// not enumerated (links, unknown reparse points, `RECALL_ON_OPEN`).
    pub dir_ref: Option<TempDirRef>,
    /// Scanner flags; only [`RawEntry::SCANNER_FLAGS`] are kept. `IS_DIR` and `ONLINE_ONLY`
    /// are derived by the builder from `is_dir` and `attrs`.
    pub flags: NodeFlags,
}

impl RawEntry {
    /// Flags a scanner may set: `UNEXPANDED`, `NOT_FOLLOWED`, `INCOMPLETE`.
    pub const SCANNER_FLAGS: NodeFlags =
        NodeFlags(NodeFlags::UNEXPANDED.0 | NodeFlags::NOT_FOLLOWED.0 | NodeFlags::INCOMPLETE.0);

    /// A file entry with equal logical and allocated size.
    pub fn file(size: u64) -> Self {
        Self {
            logical: size,
            allocated: size,
            ..Self::default()
        }
    }

    /// A directory entry (not enumerated unless `dir_ref` is set).
    pub fn dir() -> Self {
        Self {
            is_dir: true,
            attrs: FileAttrs::DIRECTORY,
            ..Self::default()
        }
    }
}

/// Entries of one directory (or a chunk of them). Names are packed into one WTF-8 buffer to
/// avoid an allocation per entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirBatch {
    /// The directory these entries belong to.
    pub dir: TempDirRef,
    /// Marks the directory [`NodeFlags::INCOMPLETE`] (enumeration failed part-way or entirely;
    /// the failure itself is counted as a skip by the scanner).
    pub incomplete: bool,
    /// Marks the directory [`NodeFlags::UNEXPANDED`] after the fact: its listing turned out not
    /// to be local (used by the MFT scanner for cloud directories that had no child records).
    /// The scanner counts it in the outcome itself.
    pub unexpanded: bool,
    names: Vec<u8>,
    entries: Vec<(u32, u32, RawEntry)>,
}

impl DirBatch {
    /// An empty batch for `dir`.
    pub fn new(dir: TempDirRef) -> Self {
        Self {
            dir,
            ..Self::default()
        }
    }

    /// An empty batch for `dir` with room for `entries` entries.
    pub fn with_capacity(dir: TempDirRef, entries: usize) -> Self {
        Self {
            dir,
            incomplete: false,
            unexpanded: false,
            names: Vec::with_capacity(entries * 16),
            entries: Vec::with_capacity(entries),
        }
    }

    /// Appends an entry with a WTF-8 (or UTF-8) name.
    pub fn push_wtf8(&mut self, name: &[u8], entry: RawEntry) {
        debug_assert!(wtf8::is_valid(name), "name is not WTF-8: {name:x?}");
        let start = self.names.len();
        self.names.extend_from_slice(name);
        self.push_span(start, entry);
    }

    /// Appends an entry with a UTF-8 name.
    pub fn push_str(&mut self, name: &str, entry: RawEntry) {
        self.push_wtf8(name.as_bytes(), entry);
    }

    /// Appends an entry with a UTF-16 name (unpaired surrogates are preserved).
    pub fn push_utf16(&mut self, name: &[u16], entry: RawEntry) {
        let start = self.names.len();
        wtf8::encode_utf16_into(name, &mut self.names);
        self.push_span(start, entry);
    }

    fn push_span(&mut self, start: usize, entry: RawEntry) {
        // A single batch never holds 4 GiB of names; saturate rather than panic.
        let s = u32::try_from(start).unwrap_or(u32::MAX);
        let len = u32::try_from(self.names.len() - start).unwrap_or(u32::MAX);
        self.entries.push((s, len, entry));
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` if the batch has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Entries with their WTF-8 names, in insertion order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&[u8], &RawEntry)> + '_ {
        self.entries.iter().map(|(s, len, e)| {
            let s = *s as usize;
            (&self.names[s..s + *len as usize], e)
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Progress and cancellation
// ---------------------------------------------------------------------------------------------

/// Live scan counters shared between scanner threads and the UI poller (relaxed atomics).
#[derive(Debug, Default)]
pub struct ScanProgress {
    files: AtomicU64,
    dirs: AtomicU64,
    bytes_logical: AtomicU64,
    bytes_allocated: AtomicU64,
    skipped: AtomicU64,
}

/// Point-in-time copy of [`ScanProgress`].
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressSnapshot {
    /// Files seen.
    pub files: u64,
    /// Directories seen.
    pub dirs: u64,
    /// Sum of logical sizes of files seen (hardlinks counted per name).
    pub bytes_logical: u64,
    /// Sum of allocated sizes of files seen (hardlinks counted per name).
    pub bytes_allocated: u64,
    /// Entries skipped because of errors.
    pub skipped: u64,
}

impl ScanProgress {
    /// Fresh counters.
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts one entry.
    pub fn add_entry(&self, e: &RawEntry) {
        if e.is_dir {
            self.dirs.fetch_add(1, Ordering::Relaxed);
        } else {
            self.files.fetch_add(1, Ordering::Relaxed);
            self.bytes_logical.fetch_add(e.logical, Ordering::Relaxed);
            self.bytes_allocated
                .fetch_add(e.allocated, Ordering::Relaxed);
        }
    }

    /// Counts every entry of a batch (call before sending it).
    pub fn add_batch(&self, b: &DirBatch) {
        let (mut files, mut dirs, mut logical, mut allocated) = (0u64, 0u64, 0u64, 0u64);
        for (_, e) in b.iter() {
            if e.is_dir {
                dirs += 1;
            } else {
                files += 1;
                logical = logical.saturating_add(e.logical);
                allocated = allocated.saturating_add(e.allocated);
            }
        }
        self.files.fetch_add(files, Ordering::Relaxed);
        self.dirs.fetch_add(dirs, Ordering::Relaxed);
        self.bytes_logical.fetch_add(logical, Ordering::Relaxed);
        self.bytes_allocated.fetch_add(allocated, Ordering::Relaxed);
    }

    /// Counts `n` skipped entries (prefer [`OutcomeTally::skip`], which also calls this).
    pub fn add_skipped(&self, n: u64) {
        self.skipped.fetch_add(n, Ordering::Relaxed);
    }

    /// Current values.
    pub fn snapshot(&self) -> ProgressSnapshot {
        ProgressSnapshot {
            files: self.files.load(Ordering::Relaxed),
            dirs: self.dirs.load(Ordering::Relaxed),
            bytes_logical: self.bytes_logical.load(Ordering::Relaxed),
            bytes_allocated: self.bytes_allocated.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
        }
    }
}

/// Cooperative cancellation flag; clones share the flag.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    /// A token that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// `true` once cancellation was requested.
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// `Err(ScanError::Cancelled)` once cancellation was requested.
    pub fn check(&self) -> Result<(), ScanError> {
        if self.is_cancelled() {
            Err(ScanError::Cancelled)
        } else {
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Outcome and errors
// ---------------------------------------------------------------------------------------------

/// Why an entry or directory was skipped (spec §6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipReason {
    /// Access denied.
    AccessDenied,
    /// Sharing or lock violation (file in use).
    SharingViolation,
    /// Vanished between listing and reading.
    NotFound,
    /// Path or name too long.
    PathTooLong,
    /// Any other OS error code (Win32 code on Windows, errno elsewhere, 0 if unknown).
    Other(u32),
}

impl SkipReason {
    /// Classifies a Win32 error code.
    pub const fn from_win32(code: u32) -> Self {
        match code {
            5 => Self::AccessDenied,               // ERROR_ACCESS_DENIED
            32 | 33 => Self::SharingViolation,     // ERROR_SHARING/LOCK_VIOLATION
            2 | 3 | 1392 => Self::NotFound,        // FILE/PATH_NOT_FOUND, FILE_CORRUPT
            206 | 111 | 1450 => Self::PathTooLong, // FILENAME_EXCED_RANGE, BUFFER_OVERFLOW
            c => Self::Other(c),
        }
    }

    /// Classifies an I/O error (Win32 code on Windows, error kind elsewhere).
    pub fn from_io_error(e: &io::Error) -> Self {
        let code = e.raw_os_error().map_or(0, |c| c as u32);
        if cfg!(windows) && code != 0 {
            return Self::from_win32(code);
        }
        match e.kind() {
            io::ErrorKind::PermissionDenied => Self::AccessDenied,
            io::ErrorKind::NotFound => Self::NotFound,
            io::ErrorKind::InvalidFilename => Self::PathTooLong,
            _ => Self::Other(code),
        }
    }
}

/// Number of skips for one reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkipCount {
    /// The reason.
    pub reason: SkipReason,
    /// How many entries were skipped for it.
    pub count: u64,
}

/// Summary of a finished scan (spec §6.4: "N items skipped", links not followed, …).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanOutcome {
    /// Skips per reason, sorted by reason, zero counts omitted.
    pub skipped: Vec<SkipCount>,
    /// Links (junctions, mount points, symlinks, app-exec links) not followed.
    pub not_followed_links: u64,
    /// Directories with an unknown reparse tag that were not followed.
    pub unknown_reparse: u64,
    /// Cloud directories not enumerated (`RECALL_ON_OPEN`).
    pub unexpanded_dirs: u64,
    /// Entries dropped because their directory never appeared (set by the builder).
    pub orphaned: u64,
    /// The tree is folder-only (spec §5.2 degraded mode): per-file nodes were dropped and each
    /// directory's files are folded into one [`NodeFlags::FOLDED_FILES`] leaf (set by the
    /// builder).
    pub folder_only: bool,
}

impl ScanOutcome {
    /// Total skipped entries.
    pub fn skipped_total(&self) -> u64 {
        self.skipped.iter().map(|s| s.count).sum()
    }

    /// Skips for one reason.
    pub fn skipped_for(&self, reason: SkipReason) -> u64 {
        self.skipped
            .iter()
            .find(|s| s.reason == reason)
            .map_or(0, |s| s.count)
    }
}

/// Thread-safe accumulator for a [`ScanOutcome`], shared by a scanner's worker threads.
#[derive(Debug, Default)]
pub struct OutcomeTally {
    skipped: Mutex<BTreeMap<SkipReason, u64>>,
    not_followed_links: AtomicU64,
    unknown_reparse: AtomicU64,
    unexpanded_dirs: AtomicU64,
}

impl OutcomeTally {
    /// Empty tally.
    pub fn new() -> Self {
        Self::default()
    }

    /// Counts a skipped entry here and in `progress`.
    pub fn skip(&self, reason: SkipReason, progress: &ScanProgress) {
        *self
            .skipped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(reason)
            .or_default() += 1;
        progress.add_skipped(1);
    }

    /// Counts a link that was not followed.
    pub fn not_followed_link(&self) {
        self.not_followed_links.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts a directory with an unknown reparse tag that was not followed.
    pub fn unknown_reparse(&self) {
        self.unknown_reparse.fetch_add(1, Ordering::Relaxed);
    }

    /// Counts an unexpanded (`RECALL_ON_OPEN`) directory.
    pub fn unexpanded_dir(&self) {
        self.unexpanded_dirs.fetch_add(1, Ordering::Relaxed);
    }

    /// The accumulated outcome.
    pub fn outcome(&self) -> ScanOutcome {
        let skipped = self
            .skipped
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(_, c)| **c > 0)
            .map(|(&reason, &count)| SkipCount { reason, count })
            .collect();
        ScanOutcome {
            skipped,
            not_followed_links: self.not_followed_links.load(Ordering::Relaxed),
            unknown_reparse: self.unknown_reparse.load(Ordering::Relaxed),
            unexpanded_dirs: self.unexpanded_dirs.load(Ordering::Relaxed),
            orphaned: 0,
            folder_only: false,
        }
    }
}

/// Fatal scan errors. Per-entry failures are skips, not errors.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    /// The scan was cancelled.
    #[error("scan cancelled")]
    Cancelled,
    /// The scan root itself could not be read.
    #[error("scan root is not accessible: {0:?}")]
    RootInaccessible(SkipReason),
    /// The volume is locked (BitLocker).
    #[error("volume is locked")]
    VolumeLocked,
    /// The consumer of the scan results stopped.
    #[error("scan sink closed")]
    SinkClosed,
    /// The scanner violated the batch protocol (bug).
    #[error("scan protocol violation: {0}")]
    Protocol(String),
    /// Building the node table failed (too many nodes, arena full, …).
    #[error(transparent)]
    Model(#[from] ModelError),
    /// Other I/O failure of the scanner as a whole (e.g. MFT helper connection lost).
    #[error("scan failed: {0}")]
    Io(#[from] io::Error),
}

// ---------------------------------------------------------------------------------------------
// Running a scan
// ---------------------------------------------------------------------------------------------

/// Result of [`run_scan`]: the raw tree (not yet aggregated) and the outcome.
#[derive(Debug, Clone)]
pub struct ScanTree {
    /// The volume that was scanned.
    pub volume: VolumeInfo,
    /// All nodes; parents precede children. Sizes are per entry (not aggregated) and hardlinks
    /// are not merged yet.
    pub table: NodeTable,
    /// The scan root (always `NodeId(0)`).
    pub root: NodeId,
    /// Skips and not-followed counts.
    pub outcome: ScanOutcome,
}

/// Bound of the scanner → builder channel, in batches (back-pressure keeps memory flat).
pub const CHANNEL_BOUND: usize = 256;

/// Runs `scanner` on the calling thread while a helper thread builds the node table, with the
/// default [`BuildLimits`].
pub fn run_scan(
    scanner: &dyn Scanner,
    root: &ScanRoot,
    progress: &ScanProgress,
    cancel: &CancelToken,
) -> Result<ScanTree, ScanError> {
    run_scan_with(scanner, root, progress, cancel, BuildLimits::default())
}

/// [`run_scan`] with explicit limits (folder-only switch-over point).
pub fn run_scan_with(
    scanner: &dyn Scanner,
    root: &ScanRoot,
    progress: &ScanProgress,
    cancel: &CancelToken,
    limits: BuildLimits,
) -> Result<ScanTree, ScanError> {
    let (tx, rx) = mpsc::sync_channel(CHANNEL_BOUND);
    let builder = TreeBuilder::with_limits(scanner.columns(), limits);
    std::thread::scope(|s| {
        let handle = s.spawn(move || builder.consume(rx));
        let sink = ChannelSink::new(tx);
        let scanned = scanner.scan(root, &sink, progress, cancel);
        drop(sink); // closes the channel so the builder finishes
        let built = handle
            .join()
            .unwrap_or_else(|p| std::panic::resume_unwind(p));
        let (mut outcome, built) = match (scanned, built) {
            // A builder error explains a scanner's SinkClosed; report the root cause.
            (Err(ScanError::SinkClosed), Err(e)) | (Ok(_), Err(e)) => return Err(e),
            (Err(e), _) => return Err(e),
            (Ok(o), Ok(b)) => (o, b),
        };
        outcome.orphaned += built.orphaned;
        outcome.folder_only = built.folder_only;
        Ok(ScanTree {
            volume: scanner.volume().clone(),
            table: built.table,
            root: built.root,
            outcome,
        })
    })
}

#[cfg(test)]
mod tests;
