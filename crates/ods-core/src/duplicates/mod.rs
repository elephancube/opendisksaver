//! Duplicate file detection (spec §8.1, plan M5-01).
//!
//! [`find_duplicates`] works on a classified scan ([`ScanContext`](crate::pipeline::ScanContext)) in three stages:
//!
//! 1. **Size** (no file is read): candidate files are grouped by logical size; sizes with a
//!    single physical file are dropped.
//! 2. **Partial hash**: the first and last [`PARTIAL_BLOCK`] bytes of every remaining file are
//!    hashed (BLAKE3). A file of at most `2 × PARTIAL_BLOCK` bytes is read whole here, so its
//!    partial hash already is its full hash and it skips stage 3.
//! 3. **Full hash**: the files that still share `(size, partial hash)` are hashed whole.
//!
//! Files that share `(size, full hash)` and are at least two **physical** files form a
//! [`DuplicateGroup`].
//!
//! # What is never read (candidates)
//!
//! A file is a candidate only if all of these hold; otherwise it is counted under a
//! [`DuplicateExclusion`] and never handed to the [`ContentReader`]:
//!
//! - not a directory, not a folder-only synthetic row, not a secondary hardlink row
//!   ([`NodeFlags::LINK_EXTRA`](crate::model::NodeFlags::LINK_EXTRA): the owner row stands for the physical file);
//! - logical size > 0 and ≥ the minimum size ([`DuplicateOptions::min_size`], default
//!   [`DEFAULT_MIN_SIZE`] = 1 MiB, the `duplicate_min_size_bytes` setting);
//! - not removed by an earlier action of this scan;
//! - verdict neither `Keep` (system denylist on any name, unregistered or registered sync
//!   folder, cloud placeholder markers on the file or a folder above it, …) nor
//!   `OnlineOnlyCandidate` (a file inside a registered sync root: deleting or relinking it
//!   would change the cloud copy, §8.1), and no per-file cloud state at all;
//! - no cloud placeholder marker of its own ([`has_cloud_markers`](crate::cloud::has_cloud_markers): `RECALL_ON_DATA_ACCESS`,
//!   `RECALL_ON_OPEN`, `PINNED`, `UNPINNED`, any placeholder reparse tag), not
//!   `FILE_ATTRIBUTE_OFFLINE`, not flagged online-only / unexpanded (fail-safe in addition to
//!   the classification);
//! - not a reparse point of any kind: links, placeholders, unknown tags, and also
//!   WOF-compressed files (CompactOS; their data lives in a side stream that a handle opened
//!   without following reparse points would not show, so same-size files could hash alike);
//! - a path that is valid Unicode and that Win32 does not alter (the same gates as the action
//!   pipeline, so every reported file can be acted on later).
//!
//! The platform reader re-checks right before reading (on the opened handle) that the file is
//! still not a cloud placeholder or reparse point and still has the scanned size and last
//! write time, and after reading that nothing changed; a file that fails is dropped from its
//! group ([`ReadError`]).
//!
//! # Hardlinks
//!
//! Names of one physical file are never reported as duplicates of each other, and space is
//! counted per physical file (§8.3):
//!
//! - on trees where the aggregation merged hardlinks (stable file ids), the owner row stands
//!   for all its names ([`NodeTable::names_of`](crate::model::NodeTable::names_of)); other rows are skipped;
//! - additionally, on volumes with stable file ids, files whose opened handles report the
//!   same `(volume serial, file id)` ([`ContentFile::identity`]) are merged into one physical
//!   file (this covers walk scans, which carry no file ids).
//!
//! [`DuplicateFile::freeable`] is the file's allocated size, or 0 when its link count says
//! that names outside the scanned tree keep the data alive. [`DuplicateGroup::reclaimable`]
//! is the most that keeping one copy can free: the sum over the group minus the smallest
//! [`DuplicateFile::freeable`] (at least one copy is always kept). The keep policy (M5-02)
//! computes the exact figure for the user's choice (see [`plan_keep`]).
//!
//! # Concurrency, progress, cancellation
//!
//! Files are read on a dedicated pool of [`DuplicateOptions::concurrency`] threads (the
//! platform picks 1 for hard disks, more for SSDs). [`DuplicateProgress`] counts files and
//! bytes per stage; the [`CancelToken`](crate::scan::CancelToken) is checked before every file and every read chunk.

mod detect;
pub mod mock;
mod policy;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

use serde::Serialize;

use crate::model::{FileTime, FsId, NodeId, StreamInfo};
use crate::query::{MAX_PAGE, Page};
use crate::verdict::Verdict;

pub use detect::find_duplicates;
pub use policy::{
    GroupPick, KeepPlan, KeepPlanSummary, KeepPolicy, KeepRequest, ManualKeep, PickError,
    PlannedGroup, SkipReason, SkippedGroup, ValidPick, plan_keep, validate_picks,
};

/// Default minimum size of a candidate (1 MiB, spec §8.1): smaller duplicates free little
/// space but dominate the number of files to open.
pub const DEFAULT_MIN_SIZE: u64 = 1 << 20;
/// Bytes hashed at the head and at the tail of a file in the partial stage.
pub const PARTIAL_BLOCK: u64 = 64 * 1024;
/// Read buffer size of the full stage.
pub const READ_CHUNK: usize = 1 << 20;
/// Upper bound of [`DuplicateOptions::concurrency`].
pub const MAX_CONCURRENCY: usize = 16;

/// A BLAKE3 hash.
pub type Hash = [u8; 32];

/// Identity of a physical file: `(volume serial, file id)`. Only meaningful on volumes with
/// stable file ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileIdentity {
    /// Volume serial number (convention of [`VolumeInfo::serial`](crate::model::VolumeInfo)).
    pub volume_serial: u64,
    /// File id.
    pub fs_id: FsId,
}

/// What the scan (or an earlier stage) recorded about a file; the reader refuses a file that
/// no longer matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpectedFile {
    /// Logical size.
    pub size: u64,
    /// Last write time (0 = unknown: not compared).
    pub modified: FileTime,
    /// File id, if known (compared when the reader can read one).
    pub fs_id: Option<FsId>,
}

/// Why a file could not be read; the file is dropped from its group.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReadError {
    /// Size, last write time or file id differ from the scan, or changed while reading.
    #[error("the file changed since the scan")]
    Changed,
    /// The file is (now) a cloud placeholder or carries cloud attributes: never read.
    #[error("the file is a cloud placeholder")]
    CloudFile,
    /// The file is (now) a directory or a reparse point.
    #[error("not a regular file")]
    NotRegular,
    /// The file no longer exists.
    #[error("the file was not found")]
    NotFound,
    /// Access denied (or a sharing violation).
    #[error("access denied")]
    AccessDenied,
    /// Any other OS error.
    #[error("OS error {0}")]
    Os(u32),
    /// The reader cannot guarantee that no cloud data is fetched (for example, cloud
    /// placeholders could not be exposed to this process): nothing is read.
    #[error("reading is not safe on this system")]
    Unsafe,
}

/// Platform hook: opens files for hashing.
///
/// Implementations must never cause cloud traffic: check on the opened handle, before the
/// first read, that the file carries no cloud placeholder attribute or tag
/// ([`ReadError::CloudFile`]), is not a reparse point ([`ReadError::NotRegular`]) and still matches `expect` ([`ReadError::Changed`]). Files are
/// opened for reading only, sharing read, write and delete (other programs are not blocked).
pub trait ContentReader: Send + Sync {
    /// Opens `path` after the checks above.
    fn open(&self, path: &Path, expect: &ExpectedFile) -> Result<Box<dyn ContentFile>, ReadError>;
}

/// An opened file.
pub trait ContentFile: Send {
    /// `(volume serial, file id)` of the opened handle, if available.
    fn identity(&self) -> Option<FileIdentity>;
    /// Reads at `offset` into `buf`; returns the number of bytes read (0 at end of file).
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError>;
    /// Checks after reading that the file still matches what was expected (size and last
    /// write time); [`ReadError::Changed`] otherwise.
    fn verify_unchanged(&mut self) -> Result<(), ReadError>;
}

/// Options of [`find_duplicates`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DuplicateOptions {
    /// Files smaller than this are ignored (clamped to at least 1).
    pub min_size: u64,
    /// Files read at the same time (clamped to `1..=MAX_CONCURRENCY`).
    pub concurrency: usize,
}

impl Default for DuplicateOptions {
    fn default() -> Self {
        Self {
            min_size: DEFAULT_MIN_SIZE,
            concurrency: 2,
        }
    }
}

/// Storage under a volume, as far as the platform can tell (seek penalty).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageKind {
    /// No seek penalty (SSD, NVMe).
    SolidState,
    /// Seek penalty (hard disk): parallel reads would make the head jump between files.
    Rotational,
    /// Not known (network, virtual, spanned volumes, query failed).
    Unknown,
}

impl StorageKind {
    /// Files to read at the same time: 1 on hard disks, 2 when unknown (conservative), and
    /// up to 8 (bounded by `cpus`, at least 2) on solid-state storage.
    pub fn read_concurrency(self, cpus: usize) -> usize {
        match self {
            Self::Rotational => 1,
            Self::Unknown => 2,
            Self::SolidState => cpus.clamp(2, 8),
        }
    }
}

/// Errors of [`find_duplicates`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DuplicateError {
    /// Cancelled through the [`CancelToken`](crate::scan::CancelToken).
    #[error("duplicate detection was cancelled")]
    Cancelled,
    /// The scan is folder-only (no individual files).
    #[error("the scan has no individual files (folder-only mode)")]
    FolderOnly,
}

/// Stage of a running detection.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DuplicateStage {
    /// Selecting candidates and grouping them by size (nothing is read).
    Grouping,
    /// Hashing the head and tail of files.
    Partial,
    /// Hashing whole files.
    Full,
    /// Finished.
    Done,
}

impl DuplicateStage {
    const fn to_u8(self) -> u8 {
        match self {
            Self::Grouping => 0,
            Self::Partial => 1,
            Self::Full => 2,
            Self::Done => 3,
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Grouping,
            1 => Self::Partial,
            2 => Self::Full,
            _ => Self::Done,
        }
    }
}

/// Live counters of a detection (shared with a progress reporter).
#[derive(Debug, Default)]
pub struct DuplicateProgress {
    stage: AtomicU8,
    files_total: AtomicU64,
    files_done: AtomicU64,
    bytes_total: AtomicU64,
    bytes_done: AtomicU64,
}

/// A snapshot of [`DuplicateProgress`]. Counters restart at each stage.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateProgressSnapshot {
    /// Current stage.
    pub stage: DuplicateStage,
    /// Files to read in this stage.
    pub files_total: u64,
    /// Files done in this stage (read or dropped).
    pub files_done: u64,
    /// Bytes to read in this stage.
    pub bytes_total: u64,
    /// Bytes read in this stage.
    pub bytes_done: u64,
}

impl DuplicateProgress {
    /// Counters at zero, stage `Grouping`.
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn begin(&self, stage: DuplicateStage, files: u64, bytes: u64) {
        self.files_done.store(0, Ordering::Relaxed);
        self.bytes_done.store(0, Ordering::Relaxed);
        self.files_total.store(files, Ordering::Relaxed);
        self.bytes_total.store(bytes, Ordering::Relaxed);
        self.stage.store(stage.to_u8(), Ordering::Relaxed);
    }

    pub(crate) fn file_done(&self) {
        self.files_done.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn add_bytes(&self, n: u64) {
        self.bytes_done.fetch_add(n, Ordering::Relaxed);
    }

    /// Current counters.
    pub fn snapshot(&self) -> DuplicateProgressSnapshot {
        DuplicateProgressSnapshot {
            stage: DuplicateStage::from_u8(self.stage.load(Ordering::Relaxed)),
            files_total: self.files_total.load(Ordering::Relaxed),
            files_done: self.files_done.load(Ordering::Relaxed),
            bytes_total: self.bytes_total.load(Ordering::Relaxed),
            bytes_done: self.bytes_done.load(Ordering::Relaxed),
        }
    }
}

/// Why a file is not a candidate (never read).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DuplicateExclusion {
    /// Empty file.
    Empty,
    /// Smaller than the minimum size.
    TooSmall,
    /// Removed by an earlier action of this scan.
    AlreadyRemoved,
    /// On the system denylist (any of its names).
    Denied,
    /// Inside a sync folder (registered or not): deleting or relinking would affect the cloud.
    SyncFolder,
    /// Cloud placeholder markers (on the file or a folder above it), or offline.
    CloudPlaceholder,
    /// A reparse point (link, WOF-compressed file, unknown tag).
    ReparsePoint,
    /// `Keep` for another reason.
    Keep,
    /// The path is not valid Unicode.
    UnrepresentablePath,
    /// A name on the path that Win32 would alter (trailing dot, reserved device name, …).
    UnsupportedName,
}

impl DuplicateExclusion {
    /// All reasons in display order.
    pub const ALL: [Self; 10] = [
        Self::Empty,
        Self::TooSmall,
        Self::AlreadyRemoved,
        Self::Denied,
        Self::SyncFolder,
        Self::CloudPlaceholder,
        Self::ReparsePoint,
        Self::Keep,
        Self::UnrepresentablePath,
        Self::UnsupportedName,
    ];
}

/// Files excluded for one reason.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExclusionCount {
    /// The reason.
    pub reason: DuplicateExclusion,
    /// Files.
    pub files: u64,
    /// Their logical bytes.
    pub bytes: u64,
}

/// Totals of a finished detection.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateSummary {
    /// Duplicate groups.
    pub groups: u32,
    /// Physical files in all groups.
    pub files: u32,
    /// Estimated bytes freed by keeping one file per group (see [`DuplicateGroup::reclaimable`]).
    pub reclaimable: u64,
    /// Minimum size used.
    pub min_size: u64,
    /// Files that passed the filters.
    pub candidates: u64,
    /// Their logical bytes.
    pub candidate_bytes: u64,
    /// Secondary hardlink names (counted once with their physical file).
    pub hardlink_names: u64,
    /// Files handed to the reader (partial stage; each file at most twice in all).
    pub files_read: u64,
    /// Bytes read.
    pub bytes_read: u64,
    /// Dropped: changed since the scan or while being read.
    pub changed: u64,
    /// Dropped: found to be a cloud placeholder when opened (never read).
    pub cloud_at_read: u64,
    /// Dropped: could not be opened or read.
    pub read_failed: u64,
    /// Files that are not candidates, by reason (non-zero reasons only, in display order).
    pub excluded: Vec<ExclusionCount>,
}

/// One physical file of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateFile {
    /// The node standing for the file (hardlink owner).
    pub node: NodeId,
    /// Other rows of the tree that are names of the same physical file (merged by identity).
    pub merged: Vec<NodeId>,
    /// Display (OS) path of `node`.
    pub path: String,
    /// Display paths of the other names known in the tree.
    pub other_paths: Vec<String>,
    /// Allocated bytes.
    pub allocated: u64,
    /// Bytes freed by removing every name of the file in the tree (see the module docs).
    pub freeable: u64,
    /// Last write time.
    pub modified: FileTime,
    /// Hardlink count, if known.
    pub link_count: Option<u32>,
    /// Alternate data streams, if known (they are not compared; removing a copy loses them).
    pub streams: Option<StreamInfo>,
    /// `(volume serial, file id)` read from the handle, if available.
    pub identity: Option<FileIdentity>,
    /// Verdict of `node`.
    pub verdict: Verdict,
}

/// Files with the same size and content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    /// Logical size of each file.
    pub size: u64,
    /// BLAKE3 of the content.
    pub hash: Hash,
    /// At least two physical files, sorted by path.
    pub files: Vec<DuplicateFile>,
    /// Sum of [`DuplicateFile::freeable`] minus the smallest one (keep that copy).
    pub reclaimable: u64,
}

/// A group as shown in a list.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateGroupRow {
    /// Index for [`DuplicateReport::file_rows`].
    pub index: u32,
    /// Logical size of each file.
    pub size: u64,
    /// BLAKE3 hash, 64 lowercase hex digits.
    pub hash: String,
    /// Physical files.
    pub copies: u32,
    /// Estimated bytes freed by keeping one.
    pub reclaimable: u64,
    /// Allocated bytes of all files.
    pub allocated: u64,
    /// Path of the first file (sorted by path), for display.
    pub first_path: String,
}

/// A file of a group as shown in a list.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DuplicateFileRow {
    /// Node id.
    pub node: u32,
    /// Display path.
    pub path: String,
    /// Other names of the same physical file known in the scan.
    pub other_paths: Vec<String>,
    /// Allocated bytes.
    pub allocated: u64,
    /// Bytes freed by removing it (0 if names outside the scan keep the data).
    pub freeable: u64,
    /// Last write time, Unix milliseconds.
    pub modified: Option<i64>,
    /// Hardlink count, if known.
    pub link_count: Option<u32>,
    /// Number of alternate data streams, if known.
    pub stream_count: Option<u32>,
    /// Verdict.
    pub verdict: Verdict,
}

/// Result of [`find_duplicates`]. Groups are sorted by reclaimable bytes (descending), then
/// size (descending), then hash.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuplicateReport {
    groups: Vec<DuplicateGroup>,
    summary: DuplicateSummary,
}

fn hex(h: &Hash) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(64);
    for b in h {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn filetime_to_unix_ms(ft: FileTime) -> Option<i64> {
    (ft > 0).then(|| (ft - crate::model::UNIX_EPOCH_FILETIME).div_euclid(10_000))
}

fn page_of<T, R>(all: &[T], offset: u32, limit: u32, mut f: impl FnMut(usize, &T) -> R) -> Page<R> {
    let total = all.len();
    let start = (offset as usize).min(total);
    let end = start
        .saturating_add(limit.min(MAX_PAGE) as usize)
        .min(total);
    Page {
        items: (start..end).map(|i| f(i, &all[i])).collect(),
        total: u32::try_from(total).unwrap_or(u32::MAX),
        offset,
    }
}

impl DuplicateReport {
    /// The totals.
    pub fn summary(&self) -> &DuplicateSummary {
        &self.summary
    }

    /// All groups.
    pub fn groups(&self) -> &[DuplicateGroup] {
        &self.groups
    }

    /// A page of groups (`limit` clamped to [`MAX_PAGE`]).
    pub fn group_rows(&self, offset: u32, limit: u32) -> Page<DuplicateGroupRow> {
        page_of(&self.groups, offset, limit, |i, g| DuplicateGroupRow {
            index: u32::try_from(i).unwrap_or(u32::MAX),
            size: g.size,
            hash: hex(&g.hash),
            copies: u32::try_from(g.files.len()).unwrap_or(u32::MAX),
            reclaimable: g.reclaimable,
            allocated: g.files.iter().map(|f| f.allocated).sum(),
            first_path: g.files.first().map(|f| f.path.clone()).unwrap_or_default(),
        })
    }

    /// A page of the files of group `index`; `None` for an unknown group.
    pub fn file_rows(&self, index: u32, offset: u32, limit: u32) -> Option<Page<DuplicateFileRow>> {
        let g = self.groups.get(index as usize)?;
        Some(page_of(&g.files, offset, limit, |_, f| DuplicateFileRow {
            node: f.node.0,
            path: f.path.clone(),
            other_paths: f.other_paths.clone(),
            allocated: f.allocated,
            freeable: f.freeable,
            modified: filetime_to_unix_ms(f.modified),
            link_count: f.link_count,
            stream_count: f.streams.map(|s| s.count),
            verdict: f.verdict,
        }))
    }
}
