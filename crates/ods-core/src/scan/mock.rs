//! Deterministic in-memory [`Scanner`] and a small tree DSL for tests.
//!
//! ```
//! use ods_core::scan::mock::*;
//! use ods_core::scan::{run_scan, CancelToken, ScanProgress, ScanRoot};
//!
//! let tree = dir("", [
//!     dir("a", [file("x", 10), hardlink("y", 7, 5)]),
//!     hardlink("y2", 7, 5),
//!     junction("j"),
//! ]);
//! let scanner = MockScanner::new(mock_volume(true), tree);
//! let t = run_scan(&scanner, &ScanRoot::new("/"), &ScanProgress::new(), &CancelToken::new())
//!     .unwrap();
//! assert_eq!(t.table.len(), 6);
//! assert_eq!(t.outcome.not_followed_links, 1);
//! ```
//!
//! Traversal here is a simplified stand-in for the real decision function: link tags are not
//! followed, other non-cloud directory tags are counted as unknown reparse points,
//! `RECALL_ON_OPEN` directories are unexpanded, everything else is enumerated.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::{
    CancelToken, DirBatch, OutcomeTally, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanRoot,
    ScanSink, Scanner, SkipReason, TempDirRef, TempDirRefAlloc,
};
use crate::attrs::{FileAttrs, ReparseTag};
use crate::model::{
    FsId, FsKind, NodeFlags, NodeId, NodeTable, OptionalColumns, StreamInfo, Times, VolumeInfo,
};
use crate::wtf8;

/// Name of a mock node, stored as WTF-8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockName(pub Vec<u8>);

impl From<&str> for MockName {
    fn from(s: &str) -> Self {
        Self(s.as_bytes().to_vec())
    }
}

impl From<String> for MockName {
    fn from(s: String) -> Self {
        Self(s.into_bytes())
    }
}

/// UTF-16 names may contain unpaired surrogates.
impl From<&[u16]> for MockName {
    fn from(u: &[u16]) -> Self {
        Self(wtf8::encode_utf16(u))
    }
}

impl<const N: usize> From<[u16; N]> for MockName {
    fn from(u: [u16; N]) -> Self {
        Self(wtf8::encode_utf16(&u))
    }
}

/// A file or directory in a mock tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockNode {
    name: Vec<u8>,
    entry: RawEntry,
    children: Vec<MockNode>,
    skip: Option<SkipReason>,
}

/// A directory with children.
pub fn dir(name: impl Into<MockName>, children: impl IntoIterator<Item = MockNode>) -> MockNode {
    MockNode {
        name: name.into().0,
        entry: RawEntry::dir(),
        children: children.into_iter().collect(),
        skip: None,
    }
}

/// A file with logical = allocated = `size`.
pub fn file(name: impl Into<MockName>, size: u64) -> MockNode {
    MockNode {
        name: name.into().0,
        entry: RawEntry::file(size),
        children: Vec::new(),
        skip: None,
    }
}

/// A hardlink name: a file carrying file ID `id`. Give every name of one file the same `id`
/// and `size`.
pub fn hardlink(name: impl Into<MockName>, id: u128, size: u64) -> MockNode {
    file(name, size).fs_id(id)
}

/// A junction (mount-point reparse directory); not followed.
pub fn junction(name: impl Into<MockName>) -> MockNode {
    dir(name, []).reparse(ReparseTag::MOUNT_POINT)
}

/// A directory symlink; not followed.
pub fn symlink_dir(name: impl Into<MockName>) -> MockNode {
    dir(name, []).reparse(ReparseTag::SYMLINK)
}

/// A cloud directory whose listing is not local (`RECALL_ON_OPEN`); not enumerated.
pub fn unexpanded(name: impl Into<MockName>) -> MockNode {
    dir(name, [])
        .reparse(ReparseTag::CLOUD)
        .attrs(FileAttrs::RECALL_ON_OPEN)
}

/// An online-only cloud file: logical `size`, allocated 0.
pub fn online_only(name: impl Into<MockName>, size: u64) -> MockNode {
    file(name, size)
        .allocated(0)
        .reparse(ReparseTag::CLOUD)
        .attrs(FileAttrs::RECALL_ON_DATA_ACCESS)
}

impl MockNode {
    /// Sets the allocated size.
    pub fn allocated(mut self, n: u64) -> Self {
        self.entry.allocated = n;
        self
    }

    /// Adds attributes.
    pub fn attrs(mut self, a: FileAttrs) -> Self {
        self.entry.attrs |= a;
        self
    }

    /// Sets a reparse tag (and the `REPARSE_POINT` attribute).
    pub fn reparse(mut self, tag: ReparseTag) -> Self {
        self.entry.reparse_tag = tag;
        self.entry.attrs |= FileAttrs::REPARSE_POINT;
        self
    }

    /// Sets the file ID.
    pub fn fs_id(mut self, id: u128) -> Self {
        self.entry.fs_id = Some(FsId(id));
        self
    }

    /// Sets the hardlink count.
    pub fn link_count(mut self, n: u32) -> Self {
        self.entry.link_count = Some(n);
        self
    }

    /// Sets the alternate data streams.
    pub fn streams(mut self, s: StreamInfo) -> Self {
        self.entry.streams = Some(s);
        self
    }

    /// Sets the timestamps.
    pub fn times(mut self, t: Times) -> Self {
        self.entry.times = t;
        self
    }

    /// Sets the timestamps of the first node called `name` below (or at) this one. Returns
    /// whether one was found.
    pub fn set_times(&mut self, name: &str, t: Times) -> bool {
        if self.name == name.as_bytes() {
            self.entry.times = t;
            return true;
        }
        self.children.iter_mut().any(|c| c.set_times(name, t))
    }

    /// Simulates an error: a skipped file is not reported at all; a skipped directory is
    /// reported but its enumeration fails (empty, `INCOMPLETE`). Either way one skip is counted.
    pub fn skip(mut self, reason: SkipReason) -> Self {
        self.skip = Some(reason);
        self
    }

    fn is_dir(&self) -> bool {
        self.entry.is_dir
    }

    /// Mock traversal decision: flags to set, whether to enumerate, and which counter to bump.
    fn classify(&self, tally: &OutcomeTally) -> (NodeFlags, bool) {
        let tag = self.entry.reparse_tag;
        if tag.is_link() {
            tally.not_followed_link();
            return (NodeFlags::NOT_FOLLOWED, false);
        }
        if !self.is_dir() {
            return (NodeFlags::NONE, false);
        }
        if self.entry.attrs.contains(FileAttrs::RECALL_ON_OPEN) {
            tally.unexpanded_dir();
            return (NodeFlags::UNEXPANDED, false);
        }
        if tag.is_some() && !tag.is_cloud() {
            tally.unknown_reparse();
            return (NodeFlags::NOT_FOLLOWED, false);
        }
        (NodeFlags::NONE, true)
    }

    /// Whether the mock enumerates this directory (no counters touched).
    fn enumerable(&self) -> bool {
        self.classify(&OutcomeTally::new()).1
    }
}

/// Order in which a [`MockScanner`] emits directories.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum EmitOrder {
    /// Root first, then directories in pre-order (parents before children).
    #[default]
    DepthFirst,
    /// Directories in reverse pre-order, root last (every child before its parent).
    Reverse,
}

/// A volume description for tests; `stable` selects NTFS (stable ids) or exFAT.
pub fn mock_volume(stable: bool) -> VolumeInfo {
    VolumeInfo {
        guid: r"\\?\Volume{00000000-0000-0000-0000-00000000mock}\".into(),
        serial: 0x1234,
        fs_kind: if stable { FsKind::Ntfs } else { FsKind::ExFat },
        fs_id_stable: stable,
        label: "MOCK".into(),
        total: 1 << 40,
        free: 1 << 39,
    }
}

/// Deterministic scanner over a [`MockNode`] tree.
#[derive(Debug, Clone)]
pub struct MockScanner {
    volume: VolumeInfo,
    root: MockNode,
    order: EmitOrder,
    threads: usize,
    chunk: usize,
    cancel_after_dirs: Option<usize>,
    columns: Option<OptionalColumns>,
}

struct Job<'a> {
    dir: TempDirRef,
    node: &'a MockNode,
    child_refs: Vec<Option<TempDirRef>>,
}

impl MockScanner {
    /// A single-threaded, depth-first scanner of `root` (which should be a directory).
    pub fn new(volume: VolumeInfo, root: MockNode) -> Self {
        Self {
            volume,
            root,
            order: EmitOrder::DepthFirst,
            threads: 1,
            chunk: usize::MAX,
            cancel_after_dirs: None,
            columns: None,
        }
    }

    /// Sets the emission order.
    pub fn order(mut self, order: EmitOrder) -> Self {
        self.order = order;
        self
    }

    /// Emits from `n` producer threads (directories distributed round-robin).
    pub fn threads(mut self, n: usize) -> Self {
        self.threads = n.max(1);
        self
    }

    /// Splits directory listings into batches of at most `n` entries.
    pub fn chunk(mut self, n: usize) -> Self {
        self.chunk = n.max(1);
        self
    }

    /// Requests cancellation (on the token passed to `scan`) after `n` directories.
    pub fn cancel_after_dirs(mut self, n: usize) -> Self {
        self.cancel_after_dirs = Some(n);
        self
    }

    /// Overrides the optional columns (default: `fs_id` iff the volume is stable).
    pub fn columns(mut self, c: OptionalColumns) -> Self {
        self.columns = Some(c);
        self
    }

    fn flatten<'a>(
        node: &'a MockNode,
        r: TempDirRef,
        alloc: &TempDirRefAlloc,
        jobs: &mut Vec<Job<'a>>,
    ) {
        let child_refs: Vec<_> = node
            .children
            .iter()
            .map(|c| c.enumerable().then(|| alloc.next()))
            .collect();
        let refs = child_refs.clone();
        jobs.push(Job {
            dir: r,
            node,
            child_refs,
        });
        for (c, cr) in node.children.iter().zip(refs) {
            if let Some(cr) = cr {
                Self::flatten(c, cr, alloc, jobs);
            }
        }
    }

    fn emit_job(
        &self,
        job: &Job<'_>,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
        tally: &OutcomeTally,
        done: &AtomicUsize,
    ) -> Result<(), ScanError> {
        cancel.check()?;
        let mut batch = DirBatch::new(job.dir);
        if let Some(reason) = job.node.skip {
            tally.skip(reason, progress);
            batch.incomplete = true;
        } else {
            for (c, cr) in job.node.children.iter().zip(&job.child_refs) {
                if let (Some(reason), false) = (c.skip, c.is_dir()) {
                    tally.skip(reason, progress);
                    continue;
                }
                let (flags, _) = c.classify(tally);
                let mut e = c.entry;
                e.flags = flags;
                e.dir_ref = *cr;
                batch.push_wtf8(&c.name, e);
                if batch.len() >= self.chunk {
                    let full = std::mem::replace(&mut batch, DirBatch::new(job.dir));
                    progress.add_batch(&full);
                    sink.batch(full)?;
                }
            }
        }
        if !batch.is_empty() || batch.incomplete {
            progress.add_batch(&batch);
            sink.batch(batch)?;
        }
        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
        if self.cancel_after_dirs.is_some_and(|limit| n >= limit) {
            cancel.cancel();
        }
        Ok(())
    }
}

impl Scanner for MockScanner {
    fn volume(&self) -> &VolumeInfo {
        &self.volume
    }

    fn columns(&self) -> OptionalColumns {
        self.columns.unwrap_or(OptionalColumns {
            fs_id: self.volume.fs_id_stable,
            ..OptionalColumns::default()
        })
    }

    fn scan(
        &self,
        _root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError> {
        let tally = OutcomeTally::new();
        let alloc = TempDirRefAlloc::new();
        let root_ref = alloc.next();
        let mut jobs = Vec::new();
        Self::flatten(&self.root, root_ref, &alloc, &mut jobs);
        if self.order == EmitOrder::Reverse {
            jobs.reverse();
        }
        let mut root_entry = self.root.entry;
        root_entry.dir_ref = Some(root_ref);
        let emit_root = || sink.root(&self.root.name, root_entry);
        let done = AtomicUsize::new(0);

        if self.order == EmitOrder::DepthFirst {
            emit_root()?;
        }
        let jobs = &jobs;
        let (tally_ref, done_ref) = (&tally, &done);
        let results: Vec<Result<(), ScanError>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..self.threads)
                .map(|t| {
                    s.spawn(move || {
                        jobs.iter().skip(t).step_by(self.threads).try_for_each(|j| {
                            self.emit_job(j, sink, progress, cancel, tally_ref, done_ref)
                        })
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
                .collect()
        });
        results.into_iter().collect::<Result<(), _>>()?;
        if self.order == EmitOrder::Reverse {
            emit_root()?;
        }
        Ok(tally.outcome())
    }
}

/// Canonical, order-independent dump of a tree for assertions: one line per node,
/// `path logical/allocated [flags] [#fs_id]`, sorted. Flags: `d` dir, `u` unexpanded,
/// `n` not followed, `o` online-only, `i` incomplete, `l` link-extra. The root is `/`.
pub fn tree_lines(table: &NodeTable, root: NodeId) -> Vec<String> {
    let mut lines: Vec<String> = (0..table.len())
        .map(|i| {
            let id = NodeId(i as u32);
            let mut parts = Vec::new();
            let mut cur = id;
            while cur != root && cur.is_some() {
                parts.push(table.display_name(cur).into_owned());
                cur = table.parent(cur);
            }
            parts.reverse();
            let path = format!("/{}", parts.join("/"));
            let f = table.flags(id);
            let flags: String = [
                (NodeFlags::IS_DIR, 'd'),
                (NodeFlags::UNEXPANDED, 'u'),
                (NodeFlags::NOT_FOLLOWED, 'n'),
                (NodeFlags::ONLINE_ONLY, 'o'),
                (NodeFlags::INCOMPLETE, 'i'),
                (NodeFlags::LINK_EXTRA, 'l'),
            ]
            .iter()
            .filter(|(b, _)| f.contains(*b))
            .map(|(_, c)| *c)
            .collect();
            let mut fields = vec![
                path,
                format!("{}/{}", table.logical(id), table.allocated(id)),
            ];
            if !flags.is_empty() {
                fields.push(flags);
            }
            if let Some(fid) = table.fs_id(id) {
                fields.push(format!("#{}", fid.0));
            }
            fields.join(" ")
        })
        .collect();
    lines.sort();
    lines
}
