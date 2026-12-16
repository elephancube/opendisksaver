//! Maps MFT records onto the scan sink protocol.
//!
//! # Directory keys
//!
//! Directories are keyed by their full 64-bit file reference number (record number **and**
//! sequence number), which is also their [`TempDirRef`]. A `$FILE_NAME` refers to its parent
//! by full reference too, so a name whose parent record has since been reused (sequence number
//! changed; possible for records read while the live volume changes) never attaches to the
//! unrelated directory that now occupies the record: it is dropped like a name whose parent is
//! missing.
//!
//! # Memory and batching
//!
//! Records arrive in MFT order, so a file often precedes its parent directory. Entries are
//! therefore collected per parent (`buffers`) and handed to the sink when a buffer reaches
//! [`FLUSH_ENTRIES`] or the total buffered entry count reaches [`MAX_BUFFERED`]. The tree
//! builder parks batches whose directory is not declared yet, so flushing early never breaks
//! the batch protocol.
//!
//! The only per-volume state kept is one `HashMap` entry per *directory* seen (reference to
//! [`DirState`]); files are forgotten as soon as they are flushed.
//!
//! # Traversal and unreachable records
//!
//! The same [`traversal_decision`] as the walk scanner decides whether a directory gets a
//! `dir_ref`, with one MFT-specific exception: a *cloud* directory (cloud reparse tag) marked
//! `RECALL_ON_OPEN` is expanded, because child records read from the raw MFT never touch the
//! sync provider (enumerating the folder would). Such a directory keeps its attributes and tag;
//! if the stream has no child record for it at all, `finish` flags it `UNEXPANDED` with an empty
//! batch (`DirBatch::unexpanded`) and counts it as unexpanded. Children of directories that are
//! not followed (links, unknown reparse points, other `RECALL_ON_OPEN`) are dropped here, and so is everything below a directory whose own entry
//! was dropped (its subtree is hidden, transitively, also for entries that were buffered
//! before the reason became known). Children whose parent never shows up as a directory are
//! dropped when the stream ends. Whatever else cannot be reached from the root (entries that
//! were already flushed when their directory turned out to be unreachable, parent cycles) stays
//! parked in the builder and is counted there as orphaned. Every drop here is counted in
//! [`Ingest::dropped`], which the scanner reports through `ScanOutcome::orphaned`.
//! `super::diag` explains drops of a real volume by reason.

use std::collections::{BTreeMap, HashMap, HashSet};

use ods_core::attrs::{FileAttrs, ReparseTag};
use ods_core::model::{FsId, NodeFlags, StreamInfo, Times};
use ods_core::scan::{
    DirBatch, OutcomeTally, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanSink, SkipCount,
    SkipReason, TempDirRef,
};
use ods_core::traversal::{Traversal, traversal_decision};
use ods_ipc::{WarningKind, WireRecord};
use ods_mft::{ROOT_RECORD, frn_record};

/// A directory's buffer is sent once it holds this many entries.
pub(super) const FLUSH_ENTRIES: usize = 4096;
/// Upper bound of entries buffered across all directories before buffers are flushed.
pub(super) const MAX_BUFFERED: usize = 262_144;

/// Whether the children of a directory are reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirState {
    /// Declared (or about to be): children are reported.
    Followed,
    /// Shown, but not traversed: children are dropped.
    NotFollowed,
    /// The directory's own entry was dropped: its whole subtree is dropped.
    Hidden,
}

/// Converts [`WireRecord`]s into sink calls.
pub(super) struct Ingest<'a> {
    sink: &'a dyn ScanSink,
    progress: &'a ScanProgress,
    with_fs_id: bool,
    tally: OutcomeTally,
    /// Directories by full file reference number.
    dirs: HashMap<u64, DirState>,
    /// Pending entries by the full reference number of their parent.
    buffers: HashMap<u64, DirBatch>,
    buffered: usize,
    /// Cloud directories marked `RECALL_ON_OPEN` that are expanded for now, by reference;
    /// the value is whether a child was placed below them.
    tentative: HashMap<u64, bool>,
    /// Parents whose entries were flushed before the parent was declared (so a later
    /// `tentative` declaration still knows it has children).
    flushed_early: HashSet<u64>,
    root_seen: bool,
    /// Entries dropped because they cannot be shown (see the module docs).
    pub(super) dropped: u64,
    warnings: BTreeMap<SkipReason, u64>,
}

impl<'a> Ingest<'a> {
    pub(super) fn new(
        sink: &'a dyn ScanSink,
        progress: &'a ScanProgress,
        with_fs_id: bool,
    ) -> Self {
        Self {
            sink,
            progress,
            with_fs_id,
            tally: OutcomeTally::new(),
            dirs: HashMap::new(),
            buffers: HashMap::new(),
            buffered: 0,
            tentative: HashMap::new(),
            flushed_early: HashSet::new(),
            root_seen: false,
            dropped: 0,
            warnings: BTreeMap::new(),
        }
    }

    /// `true` once the root record (record 5) has been reported.
    pub(super) fn root_seen(&self) -> bool {
        self.root_seen
    }

    /// Handles one record. All fields are untrusted; nothing here can panic or overflow.
    pub(super) fn record(&mut self, r: &WireRecord) -> Result<(), ScanError> {
        let frn = r.frn;
        let mut attrs = FileAttrs(r.attrs);
        // The directory flag is authoritative from the record header, not from the attributes.
        if r.is_dir {
            attrs |= FileAttrs::DIRECTORY;
        } else {
            attrs = FileAttrs(attrs.0 & !FileAttrs::DIRECTORY.0);
        }
        let mut raw = RawEntry {
            is_dir: r.is_dir,
            logical: if r.is_dir { 0 } else { r.logical },
            allocated: if r.is_dir { 0 } else { r.allocated },
            attrs,
            reparse_tag: ReparseTag(r.reparse_tag),
            times: Times {
                created: filetime(r.created),
                modified: filetime(r.modified),
                accessed: filetime(r.accessed),
            },
            fs_id: self.with_fs_id.then_some(FsId(u128::from(frn))),
            link_count: Some(r.link_count),
            streams: Some(StreamInfo {
                count: r.ads_count,
                bytes: r.ads_allocated,
            }),
            ..RawEntry::default()
        };

        if frn_record(frn) == ROOT_RECORD {
            return self.root(&raw, frn);
        }

        let is_dir = if r.is_dir {
            if self.dirs.contains_key(&frn) {
                // A second record with the same reference: never declare a directory twice.
                self.drop_n(r.names.len().max(1));
                return Ok(());
            }
            let state = self.decide(&mut raw, frn);
            self.dirs.insert(frn, state);
            if state == DirState::NotFollowed {
                self.drop_subtree(frn);
            }
            true
        } else {
            self.decide(&mut raw, frn);
            false
        };

        if r.names.is_empty() {
            self.drop_n(1);
            if is_dir {
                self.hide(frn);
            }
            return Ok(());
        }
        let mut dir_ref = raw.dir_ref;
        for (i, n) in r.names.iter().enumerate() {
            // A directory has exactly one parent; further names would declare it twice.
            if is_dir && i > 0 {
                self.drop_n(1);
                continue;
            }
            let mut entry = raw;
            entry.dir_ref = dir_ref.take();
            if !self.add(n.parent_frn, &n.name, entry)? && is_dir {
                self.hide(frn);
            }
        }
        Ok(())
    }

    fn root(&mut self, raw: &RawEntry, frn: u64) -> Result<(), ScanError> {
        if self.root_seen || !raw.is_dir || self.dirs.contains_key(&frn) {
            // A second or non-directory record 5 cannot be the root.
            self.drop_n(1);
            return Ok(());
        }
        self.root_seen = true;
        let mut entry = *raw;
        let state = self.decide(&mut entry, frn);
        self.dirs.insert(frn, state);
        self.sink.root(&[], entry)?;
        if state == DirState::NotFollowed {
            self.drop_subtree(frn);
        }
        Ok(())
    }

    /// Applies the walk scanner's traversal rules to `raw` and returns the directory state.
    fn decide(&mut self, raw: &mut RawEntry, frn: u64) -> DirState {
        match traversal_decision(raw.is_dir, raw.attrs, raw.reparse_tag) {
            Traversal::File => DirState::NotFollowed,
            Traversal::Follow => {
                raw.dir_ref = Some(TempDirRef(frn));
                DirState::Followed
            }
            Traversal::NotFollowedLink => {
                raw.flags = NodeFlags::NOT_FOLLOWED;
                self.tally.not_followed_link();
                DirState::NotFollowed
            }
            Traversal::NotFollowedUnknownReparse => {
                raw.flags = NodeFlags::NOT_FOLLOWED;
                self.tally.unknown_reparse();
                DirState::NotFollowed
            }
            Traversal::Unexpanded if raw.reparse_tag.is_cloud() => {
                // Child records come from the raw MFT, which never goes through the sync
                // provider, so they are local metadata: expand with whatever the MFT has.
                // Whether any child exists is only known after the stream; `finish` flags the
                // directories that got none as unexpanded.
                raw.dir_ref = Some(TempDirRef(frn));
                let early = self.buffers.contains_key(&frn) || self.flushed_early.remove(&frn);
                self.tentative.insert(frn, early);
                DirState::Followed
            }
            Traversal::Unexpanded => {
                raw.flags = NodeFlags::UNEXPANDED;
                self.tally.unexpanded_dir();
                DirState::NotFollowed
            }
        }
    }

    /// Buffers one entry below `parent` (a full reference number). Returns `false` if the
    /// entry was dropped because the parent is known not to show its children.
    fn add(&mut self, parent: u64, name: &[u16], entry: RawEntry) -> Result<bool, ScanError> {
        if matches!(
            self.dirs.get(&parent),
            Some(DirState::NotFollowed | DirState::Hidden)
        ) {
            self.drop_n(1);
            return Ok(false);
        }
        self.progress.add_entry(&entry);
        if let Some(has_children) = self.tentative.get_mut(&parent) {
            *has_children = true;
        }
        let buf = self
            .buffers
            .entry(parent)
            .or_insert_with(|| DirBatch::with_capacity(TempDirRef(parent), 8));
        buf.push_utf16(name, entry);
        self.buffered += 1;
        if buf.len() >= FLUSH_ENTRIES {
            self.flush_one(parent)?;
        } else if self.buffered >= MAX_BUFFERED {
            self.flush_pressure()?;
        }
        Ok(true)
    }

    fn drop_n(&mut self, n: usize) {
        self.dropped = self.dropped.saturating_add(n as u64);
    }

    /// The entry of directory `frn` was dropped: hide its subtree.
    fn hide(&mut self, frn: u64) {
        self.dirs.insert(frn, DirState::Hidden);
        self.drop_subtree(frn);
    }

    /// Drops the entries buffered below `dir` and, transitively, below every directory among
    /// them (those directories become [`DirState::Hidden`]).
    fn drop_subtree(&mut self, dir: u64) {
        let mut work = vec![dir];
        while let Some(p) = work.pop() {
            let Some(b) = self.buffers.remove(&p) else {
                continue;
            };
            self.buffered -= b.len();
            self.drop_n(b.len());
            for (_, e) in b.iter() {
                if let Some(TempDirRef(child)) = e.dir_ref {
                    self.dirs.insert(child, DirState::Hidden);
                    work.push(child);
                }
            }
        }
    }

    fn flush_one(&mut self, parent: u64) -> Result<(), ScanError> {
        if let Some(b) = self.buffers.remove(&parent) {
            self.buffered -= b.len();
            if !self.dirs.contains_key(&parent) {
                self.flushed_early.insert(parent);
            }
            self.sink.batch(b)?;
        }
        Ok(())
    }

    /// Too many buffered entries: send buffers of known directories first, then, if that did
    /// not help, everything (the builder parks what it cannot place yet).
    fn flush_pressure(&mut self) -> Result<(), ScanError> {
        let known: Vec<u64> = self
            .buffers
            .keys()
            .copied()
            .filter(|p| self.dirs.get(p) == Some(&DirState::Followed))
            .collect();
        for p in known {
            self.flush_one(p)?;
        }
        if self.buffered >= MAX_BUFFERED / 2 {
            let all: Vec<u64> = self.buffers.keys().copied().collect();
            for p in all {
                self.flush_one(p)?;
            }
        }
        Ok(())
    }

    /// Counts non-fatal MFT problems reported by the helper.
    pub(super) fn warning(&mut self, kind: WarningKind, count: u64, records_total: u64) {
        // The count is untrusted: cap each report at the number of MFT slots.
        let n = count.min(records_total);
        if n == 0 {
            return;
        }
        let e = self.warnings.entry(warning_reason(kind)).or_default();
        *e = e.saturating_add(n);
        self.progress.add_skipped(n);
    }

    /// Sends what is left and returns the outcome. Buffers whose parent never appeared as a
    /// directory (or is not followed) are dropped with their subtrees first, so nothing below
    /// them is sent; then the remaining buffers are flushed.
    pub(super) fn finish(mut self) -> Result<ScanOutcome, ScanError> {
        let doomed: Vec<u64> = self
            .buffers
            .keys()
            .copied()
            .filter(|p| self.dirs.get(p) != Some(&DirState::Followed))
            .collect();
        for p in doomed {
            self.drop_subtree(p);
        }
        // Cloud directories without a single child record: their listing is not local.
        let mut childless: Vec<u64> = self
            .tentative
            .iter()
            .filter(|&(f, &has)| !has && self.dirs.get(f) == Some(&DirState::Followed))
            .map(|(&f, _)| f)
            .collect();
        childless.sort_unstable();
        for f in childless {
            let mut b = DirBatch::new(TempDirRef(f));
            b.unexpanded = true;
            self.sink.batch(b)?;
            self.tally.unexpanded_dir();
        }
        let rest: Vec<u64> = self.buffers.keys().copied().collect();
        for p in rest {
            self.flush_one(p)?;
        }
        let mut outcome = self.tally.outcome();
        for (reason, count) in self.warnings {
            match outcome.skipped.iter_mut().find(|s| s.reason == reason) {
                Some(s) => s.count = s.count.saturating_add(count),
                None => outcome.skipped.push(SkipCount { reason, count }),
            }
        }
        outcome.skipped.sort_by_key(|s| s.reason);
        outcome.orphaned = self.dropped;
        Ok(outcome)
    }
}

/// FILETIME as stored in the table; values beyond `i64::MAX` are treated as unknown (0).
fn filetime(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(0)
}

/// `SkipReason::Other` codes for MFT-level problems (the UI groups them under "other").
pub(super) const OTHER_BASE: u32 = 0x4D46_0000;

fn warning_reason(kind: WarningKind) -> SkipReason {
    let n = match kind {
        WarningKind::BadFixup => 1,
        WarningKind::CorruptRecord => 2,
        WarningKind::OrphanExtension => 3,
        WarningKind::InvalidName => 4,
        WarningKind::ReadError => 5,
        WarningKind::Other => 6,
    };
    SkipReason::Other(OTHER_BASE | n)
}
