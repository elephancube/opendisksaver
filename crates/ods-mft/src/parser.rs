//! Streaming parser: turns a sequence of FILE records into [`MftEntry`]s, merging extension
//! records into their base records.
//!
//! # Merging
//!
//! A file whose attributes do not fit into one record has an `$ATTRIBUTE_LIST` in its base
//! record and keeps the overflow in *extension records* whose header points back to the base
//! (record number + sequence number). The parser handles them as follows:
//!
//! - A base record **without** an attribute list is emitted immediately (the common case).
//! - A base record with a **resident** attribute list knows exactly which extension records
//!   (`record`, `sequence`) to expect. It is held until all of them were merged, then emitted;
//!   usually that is a few records later.
//! - A base record with a **non-resident** (or unparsable) attribute list does not know its
//!   extensions; it accepts every in-use extension record that points to it (matching
//!   sequence number) and is emitted at [`MftParser::finish`].
//! - An extension record that arrives **before** its base (lower record number) is parked
//!   with its parsed attributes and checked against the base when it arrives.
//! - Extension records whose base is missing, not in use, has another sequence number, or does
//!   not list them are dropped and counted as orphans. Bases still waiting for extensions at
//!   the end are emitted and counted as incomplete.
//!
//! Only parsed attributes are kept per pending file (names, a few sizes), never record bytes.
//!
//! # Memory bounds
//!
//! A crafted `$MFT` must not make the (elevated) parser hold unbounded state:
//!
//! - every entry keeps at most [`MAX_NAMES_PER_ENTRY`] names; further names are dropped and
//!   counted in [`MftStats::names_dropped`];
//! - at most [`MAX_PENDING_BASES`] base records wait for extension records at a time; a
//!   base that would exceed the cap is emitted at once and counted as incomplete;
//! - at most [`MAX_EARLY_EXTENSIONS`] early extension records are parked at a time; further
//!   ones are dropped and counted as orphans.

use std::collections::{BTreeMap, HashSet};
use std::ops::ControlFlow;

use crate::entry::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FRN_RECORD_MASK,
    IO_REPARSE_TAG_WOF, MftEntry, MftStats, NAMELESS_RESERVED_RECORDS, make_frn,
};
use crate::error::MftError;
use crate::record::{self, Accum, AttrList, RecordError, RecordInfo};

/// Most names kept per entry. Equal to the IPC per-record cap (`ods_ipc::MAX_NAMES_PER_RECORD`)
/// and to NTFS's hard-link limit, so real volumes never hit it.
pub const MAX_NAMES_PER_ENTRY: usize = 1024;

/// Most base records held back at once while they wait for extension records.
pub const MAX_PENDING_BASES: usize = 65_536;

/// Most extension records parked at once because they arrived before their base record.
pub const MAX_EARLY_EXTENSIONS: usize = 65_536;

/// NTFS-internal bits stored in `$STANDARD_INFORMATION` that are not Win32 attributes
/// (`DUP_FILE_NAME_INDEX_PRESENT`, `DUP_VIEW_INDEX_PRESENT`).
const INTERNAL_ATTRS: u32 = 0x1000_0000 | 0x2000_0000;

/// `FILE_ATTRIBUTE_EA`: NTFS sets this bit in `$STANDARD_INFORMATION` of files and
/// directories that have extended attributes (e.g. `$KERNEL.PURGE.ESBCACHE`, WSL metadata).
/// Directory enumeration and `GetFileAttributes` do not report it. It has the same value as
/// `FILE_ATTRIBUTE_RECALL_ON_OPEN`, which only cloud / projected-file-system placeholders
/// carry, and placeholders always have a reparse point, while NTFS never lets a file have both
/// extended attributes and a reparse point. So without a reparse point the bit means "has
/// EAs" and is cleared; with one it is kept as `RECALL_ON_OPEN`. (Reading it as
/// `RECALL_ON_OPEN` made scans skip every directory with EAs, e.g. `Windows\System32`.)
const FILE_ATTRIBUTE_EA: u32 = 0x0004_0000;

/// Consumer of parsed entries.
///
/// Returning [`ControlFlow::Break`] from any method stops the scan with
/// [`MftError::Aborted`] (use it for cancellation or a closed pipe).
pub trait MftSink {
    /// Receives one complete entry. Entries arrive roughly in record order; entries merged
    /// from extension records may arrive later.
    fn entry(&mut self, entry: MftEntry) -> ControlFlow<()>;

    /// Progress of [`crate::MftReader::scan`], called after every read chunk.
    fn progress(&mut self, records_done: u64, records_total: u64) -> ControlFlow<()> {
        let _ = (records_done, records_total);
        ControlFlow::Continue(())
    }
}

impl<F: FnMut(MftEntry) -> ControlFlow<()>> MftSink for F {
    fn entry(&mut self, entry: MftEntry) -> ControlFlow<()> {
        self(entry)
    }
}

/// A base record that waits for its extension records.
#[derive(Debug)]
struct Base {
    seq: u16,
    is_dir: bool,
    accum: Accum,
    /// Expected extension records `(record, sequence)` not merged yet; `None` = unknown
    /// (accept any).
    expected: Option<HashSet<(u64, u16)>>,
}

impl Base {
    fn complete(&self) -> bool {
        self.expected.as_ref().is_some_and(HashSet::is_empty)
    }

    /// Merges an extension record if it belongs to this base. Returns `false` for orphans.
    fn accept(&mut self, record: u64, rec_seq: u16, base_seq: u16, accum: Accum) -> bool {
        if base_seq != self.seq {
            return false;
        }
        match &mut self.expected {
            None => {}
            Some(missing) => {
                if !missing.remove(&(record, rec_seq)) {
                    return false;
                }
            }
        }
        self.accum.merge(accum);
        true
    }
}

/// An extension record seen before its base record.
#[derive(Debug)]
struct Early {
    record: u64,
    rec_seq: u16,
    base_seq: u16,
    accum: Accum,
}

#[derive(Debug, Default)]
struct Pending {
    base: Option<Base>,
    early: Vec<Early>,
}

/// Streaming MFT record parser.
///
/// Feed records in increasing record-number order with [`MftParser::feed`], then call
/// [`MftParser::finish`]. [`crate::MftReader`] does this for a volume; use the parser
/// directly for MFT bytes from other sources (e.g. a `$MFT` file fixture).
#[derive(Debug, Default)]
pub struct MftParser {
    info: RecordInfo,
    pending: BTreeMap<u64, Pending>,
    stats: MftStats,
    last: Option<u64>,
    /// Entries of `pending` that hold a base record.
    pending_bases: usize,
    /// Early extension records parked in `pending`.
    early_count: usize,
    limits: Limits,
}

/// Caps on the parser's held-back state (see the module docs).
#[derive(Debug, Clone, Copy)]
struct Limits {
    pending_bases: usize,
    early: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            pending_bases: MAX_PENDING_BASES,
            early: MAX_EARLY_EXTENSIONS,
        }
    }
}

impl MftParser {
    /// A new parser.
    pub fn new() -> Self {
        Self::default()
    }

    /// A parser with smaller caps (tests).
    #[cfg(test)]
    pub(crate) fn with_limits(pending_bases: usize, early: usize) -> Self {
        Self {
            limits: Limits {
                pending_bases,
                early,
            },
            ..Self::default()
        }
    }

    /// Statistics so far.
    pub fn stats(&self) -> &MftStats {
        &self.stats
    }

    /// Mutable statistics (lets a reader count records it could not feed).
    pub(crate) fn stats_mut(&mut self) -> &mut MftStats {
        &mut self.stats
    }

    /// Parses one record. `record` is modified in place (fixups). Record numbers must be
    /// strictly increasing; others are skipped and counted.
    pub fn feed<S: MftSink + ?Sized>(
        &mut self,
        record_number: u64,
        record: &mut [u8],
        sink: &mut S,
    ) -> Result<(), MftError> {
        self.stats.records_read += 1;
        if self.last.is_some_and(|l| record_number <= l) || record_number > FRN_RECORD_MASK {
            self.stats.skipped_out_of_order += 1;
            return Ok(());
        }
        self.last = Some(record_number);
        match record::parse(record, record_number, &mut self.info) {
            Ok(()) => {}
            Err(e) => {
                let s = &mut self.stats;
                match e {
                    RecordError::Empty => s.free += 1,
                    RecordError::BadMagic => s.skipped_bad_magic += 1,
                    RecordError::BadFixup => s.skipped_bad_fixup += 1,
                    RecordError::BadHeader => s.skipped_bad_header += 1,
                    RecordError::CorruptAttribute => s.skipped_corrupt_attribute += 1,
                }
                return Ok(());
            }
        }
        let h = self.info.header;
        if !h.in_use() {
            self.stats.free += 1;
            return Ok(());
        }
        self.stats.in_use += 1;
        if h.base_ref == 0 {
            self.base_record(record_number, sink)
        } else {
            self.stats.extension_records += 1;
            self.extension_record(record_number, sink)
        }
    }

    fn base_record<S: MftSink + ?Sized>(
        &mut self,
        record: u64,
        sink: &mut S,
    ) -> Result<(), MftError> {
        let h = self.info.header;
        let accum = std::mem::take(&mut self.info.accum);
        let list = std::mem::take(&mut self.info.list);
        let early = match self.pending.remove(&record) {
            Some(p) => {
                // A base record is fed only once, so this entry held early records only.
                debug_assert!(p.base.is_none());
                self.early_count -= p.early.len();
                p.early
            }
            None => Vec::new(),
        };
        let expected = match list {
            AttrList::Absent => {
                self.stats.skipped_orphan_extension += early.len() as u64;
                return self.emit(record, h.seq, h.is_dir(), accum, sink);
            }
            AttrList::Resident(segs) => {
                if segs.is_empty() && early.is_empty() {
                    return self.emit(record, h.seq, h.is_dir(), accum, sink);
                }
                Some(segs.into_iter().collect())
            }
            AttrList::Unknown => None,
        };
        let mut base = Base {
            seq: h.seq,
            is_dir: h.is_dir(),
            accum,
            expected,
        };
        for e in early {
            if !base.accept(e.record, e.rec_seq, e.base_seq, e.accum) {
                self.stats.skipped_orphan_extension += 1;
            }
        }
        if base.complete() {
            self.emit(record, base.seq, base.is_dir, base.accum, sink)
        } else if self.pending_bases >= self.limits.pending_bases {
            // Too many files wait for extensions: emit this one with what it has.
            self.stats.incomplete_entries += 1;
            self.emit(record, base.seq, base.is_dir, base.accum, sink)
        } else {
            self.pending_bases += 1;
            self.pending.insert(
                record,
                Pending {
                    base: Some(base),
                    early: Vec::new(),
                },
            );
            Ok(())
        }
    }

    fn extension_record<S: MftSink + ?Sized>(
        &mut self,
        record: u64,
        sink: &mut S,
    ) -> Result<(), MftError> {
        let h = self.info.header;
        let base_record = h.base_ref & FRN_RECORD_MASK;
        let base_seq = (h.base_ref >> 48) as u16;
        let accum = std::mem::take(&mut self.info.accum);
        if base_record == record {
            self.stats.skipped_orphan_extension += 1;
            return Ok(());
        }
        match self.pending.get_mut(&base_record) {
            Some(Pending {
                base: Some(base), ..
            }) => {
                if !base.accept(record, h.seq, base_seq, accum) {
                    self.stats.skipped_orphan_extension += 1;
                } else if base.complete()
                    && let Some(Pending { base: Some(b), .. }) = self.pending.remove(&base_record)
                {
                    self.pending_bases -= 1;
                    return self.emit(base_record, b.seq, b.is_dir, b.accum, sink);
                }
            }
            // Too many early extension records parked: drop this one.
            Some(_) | None if base_record > record && self.early_count >= self.limits.early => {
                self.stats.skipped_orphan_extension += 1;
            }
            Some(p) => {
                self.early_count += 1;
                p.early.push(Early {
                    record,
                    rec_seq: h.seq,
                    base_seq,
                    accum,
                });
            }
            // The base was already parsed and does not expect extensions (or is not in use).
            None if base_record < record => self.stats.skipped_orphan_extension += 1,
            None => {
                self.early_count += 1;
                self.pending.insert(
                    base_record,
                    Pending {
                        base: None,
                        early: vec![Early {
                            record,
                            rec_seq: h.seq,
                            base_seq,
                            accum,
                        }],
                    },
                );
            }
        }
        Ok(())
    }

    /// Emits everything still pending and returns the statistics.
    pub fn finish<S: MftSink + ?Sized>(mut self, sink: &mut S) -> Result<MftStats, MftError> {
        let pending = std::mem::take(&mut self.pending);
        self.pending_bases = 0;
        self.early_count = 0;
        for (record, p) in pending {
            self.stats.skipped_orphan_extension += p.early.len() as u64;
            if let Some(b) = p.base {
                if b.expected.is_some() {
                    self.stats.incomplete_entries += 1;
                }
                self.emit(record, b.seq, b.is_dir, b.accum, sink)?;
            }
        }
        if self.stats.records_total == 0 {
            self.stats.records_total = self.stats.records_read;
        }
        Ok(self.stats)
    }

    fn emit<S: MftSink + ?Sized>(
        &mut self,
        record: u64,
        seq: u16,
        is_dir: bool,
        accum: Accum,
        sink: &mut S,
    ) -> Result<(), MftError> {
        let nonresident_reparse = accum.has_reparse_attr && accum.reparse_tag.is_none();
        self.stats.names_dropped += accum.names_dropped;
        match finalize(record, seq, is_dir, accum) {
            Some(entry) => {
                self.stats.entries += 1;
                self.stats.nonresident_reparse += u64::from(nonresident_reparse);
                match sink.entry(entry) {
                    ControlFlow::Continue(()) => Ok(()),
                    ControlFlow::Break(()) => Err(MftError::Aborted),
                }
            }
            None => {
                if !NAMELESS_RESERVED_RECORDS.contains(&record) {
                    self.stats.skipped_no_name += 1;
                }
                Ok(())
            }
        }
    }
}

/// Builds the output entry from the merged attributes (`None` if the file has no name).
fn finalize(record: u64, seq: u16, is_dir: bool, a: Accum) -> Option<MftEntry> {
    if a.names.is_empty() {
        return None;
    }
    let si = a.si.unwrap_or_default();
    let reparse_tag = match a.reparse_tag {
        Some(t) => t,
        // Non-resident (or unseen) $REPARSE_POINT: $FILE_NAME carries the tag in its
        // "EA size / reparse tag" field. Without a reparse point that field is the EA size.
        None if a.has_reparse_attr || si.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 => a.fn_reparse,
        None => 0,
    };
    let mut attrs = si.attrs & !INTERNAL_ATTRS;
    if reparse_tag == 0 {
        attrs &= !FILE_ATTRIBUTE_EA;
    }
    if is_dir {
        attrs |= FILE_ATTRIBUTE_DIRECTORY;
    }
    if reparse_tag != 0 {
        attrs |= FILE_ATTRIBUTE_REPARSE_POINT;
    }
    if attrs == 0 {
        attrs = FILE_ATTRIBUTE_NORMAL;
    }
    let (created, modified, accessed) = match (a.si, a.fn_times) {
        (Some(s), _) => (s.created, s.modified, s.accessed),
        (None, Some([c, m, x])) => (c, m, x),
        (None, None) => (0, 0, 0),
    };
    let data = a.data.unwrap_or_default();
    let (mut ads_count, mut ads_logical, mut ads_allocated) =
        (a.ads_count, a.ads_logical, a.ads_allocated);
    let mut allocated = data.allocated;
    if let Some(w) = a.wof {
        if reparse_tag == IO_REPARSE_TAG_WOF {
            allocated = allocated.saturating_add(w.allocated);
        } else {
            // Not a WOF-compressed file: an ordinary stream that happens to have this name.
            ads_count = ads_count.saturating_add(1);
            ads_logical = ads_logical.saturating_add(w.logical);
            ads_allocated = ads_allocated.saturating_add(w.allocated);
        }
    }
    let (logical, allocated) = if is_dir {
        (0, 0)
    } else {
        (data.logical, allocated)
    };
    Some(MftEntry {
        frn: make_frn(record, seq),
        is_dir,
        attrs,
        reparse_tag,
        logical,
        allocated,
        created,
        modified,
        accessed,
        link_count: u32::try_from(a.names.len()).unwrap_or(u32::MAX),
        ads_count,
        ads_logical,
        ads_allocated,
        names: a.names,
    })
}

/// Parses a raw `$MFT` image (the concatenated records, e.g. the `$MFT` file's data).
///
/// The record size is taken from record 0's header. Records are fixed up in place.
pub fn parse_mft_bytes<S: MftSink + ?Sized>(
    bytes: &mut [u8],
    sink: &mut S,
) -> Result<MftStats, MftError> {
    let size = crate::bytes::u32_at(bytes, 0x1C)
        .map(|s| s as usize)
        .filter(|s| s.is_power_of_two() && (512..=65536).contains(s))
        .filter(|_| bytes.get(0..4) == Some(b"FILE".as_slice()))
        .ok_or(MftError::InvalidData("record 0 is not a FILE record"))?;
    let mut parser = MftParser::new();
    for (i, rec) in bytes.chunks_exact_mut(size).enumerate() {
        parser.feed(i as u64, rec, sink)?;
    }
    parser.finish(sink)
}
