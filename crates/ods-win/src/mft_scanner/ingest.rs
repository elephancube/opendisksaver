//! Maps MFT records onto the scan sink protocol.
//!
//! # Memory and batching
//!
//! Records arrive in MFT order, so a file often precedes its parent directory. Entries are
//! therefore collected per parent record (`buffers`, keyed by the parent's record number, which
//! is also the [`TempDirRef`] of that directory - record numbers are unique per volume, so refs
//! cannot collide) and handed to the sink when a buffer reaches [`FLUSH_ENTRIES`] or the total
//! buffered entry count reaches [`MAX_BUFFERED`]. The tree builder parks batches whose
//! directory is not declared yet, so flushing early never breaks the batch protocol.
//!
//! The only per-volume state kept is one `HashMap` entry per *directory* seen (record number to
//! "followed?"); files are forgotten as soon as they are flushed.
//!
//! # Traversal and unreachable records
//!
//! The same [`traversal_decision`] as the walk scanner decides whether a directory gets a
//! `dir_ref`. Children of directories that are not followed (links, unknown reparse points,
//! `RECALL_ON_OPEN`) are dropped here when the directory is known, and children whose parent
//! record never shows up as a directory are dropped when the stream ends. Whatever else cannot
//! be reached from the root (dangling parents that were already flushed, parent cycles) stays
//! parked in the builder and is counted there as orphaned. Every drop is counted in
//! [`Ingest::dropped`], which the scanner reports through `ScanOutcome::orphaned`.

use std::collections::{BTreeMap, HashMap};

use ods_core::attrs::{FileAttrs, ReparseTag};
use ods_core::model::{FsId, NodeFlags, StreamInfo, Times};
use ods_core::scan::{
    DirBatch, OutcomeTally, RawEntry, ScanError, ScanOutcome, ScanProgress, ScanSink, SkipCount,
    SkipReason, TempDirRef,
};
use ods_core::traversal::{Traversal, traversal_decision};
use ods_ipc::{WarningKind, WireRecord};
use ods_mft::{FRN_RECORD_MASK, ROOT_RECORD, frn_record};

/// A directory's buffer is sent once it holds this many entries.
pub(super) const FLUSH_ENTRIES: usize = 4096;
/// Upper bound of entries buffered across all directories before buffers are flushed.
pub(super) const MAX_BUFFERED: usize = 262_144;

/// Whether the children of a directory are reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirState {
    Followed,
    NotFollowed,
}

/// Converts [`WireRecord`]s into sink calls.
pub(super) struct Ingest<'a> {
    sink: &'a dyn ScanSink,
    progress: &'a ScanProgress,
    with_fs_id: bool,
    tally: OutcomeTally,
    dirs: HashMap<u64, DirState>,
    buffers: HashMap<u64, DirBatch>,
    buffered: usize,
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
        let rec = frn_record(r.frn);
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
            fs_id: self.with_fs_id.then_some(FsId(u128::from(r.frn))),
            link_count: Some(r.link_count),
            streams: Some(StreamInfo {
                count: r.ads_count,
                bytes: r.ads_allocated,
            }),
            ..RawEntry::default()
        };

        if rec == ROOT_RECORD {
            return self.root(&raw);
        }

        let state = if r.is_dir {
            if self.dirs.contains_key(&rec) {
                // A second record with the same number: never declare a directory twice.
                self.dropped = self.dropped.saturating_add(r.names.len().max(1) as u64);
                return Ok(());
            }
            let state = self.decide(&mut raw, rec);
            self.dirs.insert(rec, state);
            if state == DirState::NotFollowed {
                self.drop_buffer(rec);
            }
            Some(state)
        } else {
            self.decide(&mut raw, rec);
            None
        };

        if r.names.is_empty() {
            self.dropped = self.dropped.saturating_add(1);
            return Ok(());
        }
        let mut dir_ref = raw.dir_ref;
        for (i, n) in r.names.iter().enumerate() {
            let parent = n.parent_frn & FRN_RECORD_MASK;
            // A directory has exactly one parent; further names would declare it twice.
            if state.is_some() && i > 0 {
                self.dropped = self.dropped.saturating_add(1);
                continue;
            }
            let mut entry = raw;
            entry.dir_ref = dir_ref.take();
            self.add(parent, &n.name, entry)?;
        }
        Ok(())
    }

    fn root(&mut self, raw: &RawEntry) -> Result<(), ScanError> {
        if self.root_seen || !raw.is_dir {
            // A second or non-directory record 5 cannot be the root.
            self.dropped = self.dropped.saturating_add(1);
            return Ok(());
        }
        self.root_seen = true;
        let mut entry = *raw;
        let state = self.decide(&mut entry, ROOT_RECORD);
        self.dirs.insert(ROOT_RECORD, state);
        self.sink.root(&[], entry)?;
        if state == DirState::NotFollowed {
            self.drop_buffer(ROOT_RECORD);
        }
        Ok(())
    }

    /// Applies the walk scanner's traversal rules to `raw` and returns the directory state.
    fn decide(&mut self, raw: &mut RawEntry, rec: u64) -> DirState {
        match traversal_decision(raw.is_dir, raw.attrs, raw.reparse_tag) {
            Traversal::File => DirState::NotFollowed,
            Traversal::Follow => {
                raw.dir_ref = Some(TempDirRef(rec));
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
            Traversal::Unexpanded => {
                raw.flags = NodeFlags::UNEXPANDED;
                self.tally.unexpanded_dir();
                DirState::NotFollowed
            }
        }
    }

    fn add(&mut self, parent: u64, name: &[u16], entry: RawEntry) -> Result<(), ScanError> {
        if self.dirs.get(&parent) == Some(&DirState::NotFollowed) {
            self.dropped = self.dropped.saturating_add(1);
            return Ok(());
        }
        self.progress.add_entry(&entry);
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
        Ok(())
    }

    fn drop_buffer(&mut self, parent: u64) {
        if let Some(b) = self.buffers.remove(&parent) {
            self.buffered -= b.len();
            self.dropped = self.dropped.saturating_add(b.len() as u64);
        }
    }

    fn flush_one(&mut self, parent: u64) -> Result<(), ScanError> {
        if let Some(b) = self.buffers.remove(&parent) {
            self.buffered -= b.len();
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
    /// directory (or is not followed) are dropped instead of sent.
    pub(super) fn finish(mut self) -> Result<ScanOutcome, ScanError> {
        let parents: Vec<u64> = self.buffers.keys().copied().collect();
        for p in parents {
            if self.dirs.get(&p) == Some(&DirState::Followed) {
                self.flush_one(p)?;
            } else {
                self.drop_buffer(p);
            }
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
