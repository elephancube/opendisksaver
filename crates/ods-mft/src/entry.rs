//! Output types: one [`MftEntry`] per file or directory, plus [`MftStats`].

/// Mask of the record-number part of a file reference (the low 48 bits).
pub const FRN_RECORD_MASK: u64 = 0x0000_FFFF_FFFF_FFFF;

/// Record number of the root directory (`.`).
pub const ROOT_RECORD: u64 = 5;

/// Record number of `$Extend` (the parent of `$UsnJrnl`, `$ObjId`, `$Quota`, `$Reparse`, …).
pub const EXTEND_RECORD: u64 = 11;

/// Records below this number are reserved for NTFS metafiles.
pub const FIRST_USER_RECORD: u64 = 16;
/// Metafile records that NTFS marks as in use although they hold no file and have no name.
pub(crate) const NAMELESS_RESERVED_RECORDS: std::ops::RangeInclusive<u64> = 12..=15;

/// `IO_REPARSE_TAG_WOF`: Windows Overlay Filter (CompactOS / `compact /exe`) compression.
pub const IO_REPARSE_TAG_WOF: u32 = 0x8000_0017;

/// `FILE_ATTRIBUTE_DIRECTORY`.
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
/// `FILE_ATTRIBUTE_NORMAL` (reported when no other attribute is set, like NTFS does).
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
/// `FILE_ATTRIBUTE_REPARSE_POINT`.
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

/// Record number (low 48 bits) of a file reference.
pub const fn frn_record(frn: u64) -> u64 {
    frn & FRN_RECORD_MASK
}

/// Sequence number (high 16 bits) of a file reference.
pub const fn frn_sequence(frn: u64) -> u16 {
    (frn >> 48) as u16
}

/// Builds a file reference from a record number and a sequence number.
pub const fn make_frn(record: u64, sequence: u16) -> u64 {
    (record & FRN_RECORD_MASK) | ((sequence as u64) << 48)
}

/// One name (hard link) of a file: its parent directory and its UTF-16 name.
///
/// DOS 8.3 names (namespace 2) are excluded; POSIX, Win32 and Win32&DOS names are kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct MftName {
    /// File reference of the parent directory (record number | sequence << 48), as stored
    /// in `$FILE_NAME`. The root directory's parent is the root itself.
    pub parent_frn: u64,
    /// Name in UTF-16 code units (not necessarily valid UTF-16).
    pub name: Vec<u16>,
}

/// One in-use file or directory (a base record merged with its extension records).
///
/// All fields are primitives so that the IPC layer can map the struct 1:1.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MftEntry {
    /// File reference number: record number | sequence number << 48.
    pub frn: u64,
    /// `true` for directories (record flag `FILE_NAME_INDEX_PRESENT`).
    pub is_dir: bool,
    /// `FILE_ATTRIBUTE_*` bits from `$STANDARD_INFORMATION`, with `DIRECTORY` set for
    /// directories, `REPARSE_POINT` set when a reparse tag is reported, the NTFS-internal bits
    /// 0x1000_0000 / 0x2000_0000 cleared, 0x4_0000 cleared unless there is a reparse point
    /// (without one it is `FILE_ATTRIBUTE_EA`, with one `RECALL_ON_OPEN`), and `NORMAL` (0x80)
    /// when nothing else is set.
    pub attrs: u32,
    /// Reparse tag, 0 if none.
    pub reparse_tag: u32,
    /// Logical size of the unnamed `$DATA` stream (0 for directories).
    pub logical: u64,
    /// On-disk size of the unnamed stream: 0 if resident or for directories; the compressed
    /// (total allocated) size for compressed/sparse streams; plus the `WofCompressedData`
    /// stream's on-disk size for WOF-compressed files.
    pub allocated: u64,
    /// Creation time (raw FILETIME from `$STANDARD_INFORMATION`).
    pub created: u64,
    /// Last write time (raw FILETIME).
    pub modified: u64,
    /// Last access time (raw FILETIME).
    pub accessed: u64,
    /// Number of names, i.e. hard links excluding DOS-only names (= `names.len()`).
    pub link_count: u32,
    /// Number of named `$DATA` streams (alternate data streams), excluding WOF's
    /// `WofCompressedData` of WOF-compressed files.
    pub ads_count: u32,
    /// Total logical size of the alternate data streams.
    pub ads_logical: u64,
    /// Total on-disk size of the alternate data streams (same rules as `allocated`).
    pub ads_allocated: u64,
    /// Names (hard links). Never empty: records without a name are skipped.
    pub names: Vec<MftName>,
}

impl MftEntry {
    /// Record number of this entry.
    pub fn record(&self) -> u64 {
        frn_record(self.frn)
    }

    /// `true` for NTFS metafiles: records 0–15 and the contents of `$Extend`.
    ///
    /// Metafiles are reported as ordinary entries (like WizTree does); the root directory
    /// (record 5) is not counted as a metafile.
    pub fn is_metafile(&self) -> bool {
        let r = self.record();
        (r < FIRST_USER_RECORD && r != ROOT_RECORD)
            || self
                .names
                .iter()
                .any(|n| frn_record(n.parent_frn) == EXTEND_RECORD)
    }
}

/// Counters of one MFT pass. "Skipped" records produce no entry and are not errors.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct MftStats {
    /// Records in the `$MFT` (data size / record size); for standalone parsing, the records fed.
    pub records_total: u64,
    /// Records passed to the parser.
    pub records_read: u64,
    /// Records with the in-use flag (base and extension records).
    pub in_use: u64,
    /// Records that are not in use or were never initialized.
    pub free: u64,
    /// In-use extension records (attributes of another record).
    pub extension_records: u64,
    /// Entries emitted.
    pub entries: u64,
    /// Entries emitted although some extension records listed in their `$ATTRIBUTE_LIST`
    /// were never seen (sizes or names may be missing).
    pub incomplete_entries: u64,
    /// Entries whose `$REPARSE_POINT` is non-resident; the tag was taken from `$FILE_NAME`.
    pub nonresident_reparse: u64,
    /// Skipped: neither `FILE` nor empty (e.g. `BAAD`).
    pub skipped_bad_magic: u64,
    /// Skipped: update-sequence (fixup) mismatch, e.g. a torn write.
    pub skipped_bad_fixup: u64,
    /// Skipped: inconsistent record header.
    pub skipped_bad_header: u64,
    /// Skipped: malformed attribute (out-of-bounds length, offset or value).
    pub skipped_corrupt_attribute: u64,
    /// Skipped: extension record whose base record is missing, stale or does not list it.
    pub skipped_orphan_extension: u64,
    /// Skipped: in-use base record without any (non-DOS) `$FILE_NAME`. The reserved records
    /// 12–15, which never have one, are not counted.
    pub skipped_no_name: u64,
    /// Skipped: records in a sparse or unmapped part of the `$MFT`.
    pub skipped_unmapped: u64,
    /// Skipped: record numbers fed out of increasing order (standalone parser misuse).
    pub skipped_out_of_order: u64,
    /// Names dropped because an entry already had [`crate::MAX_NAMES_PER_ENTRY`] names (only
    /// on corrupt or crafted volumes; not a record skip).
    pub names_dropped: u64,
}

impl MftStats {
    /// Total of all `skipped_*` counters.
    pub fn skipped(&self) -> u64 {
        self.skipped_bad_magic
            + self.skipped_bad_fixup
            + self.skipped_bad_header
            + self.skipped_corrupt_attribute
            + self.skipped_orphan_extension
            + self.skipped_no_name
            + self.skipped_unmapped
            + self.skipped_out_of_order
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frn_helpers() {
        let f = make_frn(0x1234_5678_9ABC, 0xDEF0);
        assert_eq!(frn_record(f), 0x1234_5678_9ABC);
        assert_eq!(frn_sequence(f), 0xDEF0);
        assert_eq!(make_frn(u64::MAX, 1), FRN_RECORD_MASK | 1 << 48);
    }

    #[test]
    fn metafile_detection() {
        let mut e = MftEntry {
            frn: make_frn(0, 1),
            ..MftEntry::default()
        };
        assert!(e.is_metafile());
        e.frn = make_frn(ROOT_RECORD, 5);
        assert!(!e.is_metafile());
        e.frn = make_frn(40, 1);
        assert!(!e.is_metafile());
        e.names.push(MftName {
            parent_frn: make_frn(EXTEND_RECORD, 11),
            name: vec![],
        });
        assert!(e.is_metafile());
    }
}
