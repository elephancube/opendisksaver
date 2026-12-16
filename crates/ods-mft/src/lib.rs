//! OS-independent parser for raw NTFS `$MFT` data (spec §6.2).
//!
//! This crate never opens a volume. The elevated helper implements [`VolumeRead`] over a raw
//! volume handle; tests use [`MemVolume`] or feed record bytes to [`MftParser`] directly.
//!
//! # Pipeline
//!
//! 1. [`MftReader::open`] reads the boot sector ([`BootSector`]), `$MFT` record 0 and — for a
//!    fragmented `$MFT` with an `$ATTRIBUTE_LIST` — its extension records, and resolves the
//!    `$MFT` data runs.
//! 2. [`MftReader::scan`] reads the whole `$MFT` sequentially in large, cluster-aligned
//!    chunks ([`DEFAULT_CHUNK_SIZE`]) and feeds every record to an [`MftParser`].
//! 3. The parser verifies the update sequence (fixups), interprets the attributes, merges
//!    extension records into their base records (see [`MftParser`]) and hands one
//!    [`MftEntry`] per in-use file or directory to an [`MftSink`].
//!
//! Malformed records are skipped and counted in [`MftStats`]; nothing panics on bad input.
//!
//! # Conventions (shared with the Walk scanner)
//!
//! - Directories report `logical = allocated = 0`.
//! - `logical` / `allocated` describe the unnamed `$DATA` stream only; alternate data
//!   streams are reported separately (`ads_*`).
//! - Resident data has `allocated = 0`; compressed or sparse streams report the clusters
//!   actually allocated; WOF-compressed files add their `WofCompressedData` stream.
//! - DOS 8.3 names are dropped; `link_count` is the number of remaining names.
//! - NTFS metafiles (records 0–15, `$Extend` contents) are reported like ordinary entries
//!   under the root; see [`MftEntry::is_metafile`].

#![forbid(unsafe_code)]

mod boot;
mod bytes;
mod entry;
mod error;
mod fixup;
mod parser;
mod record;
mod runlist;
mod volume;

#[cfg(feature = "test-util")]
pub mod fixture;
#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "test-util"))]
#[cfg_attr(not(test), allow(dead_code))]
mod testutil;

pub use boot::{BOOT_READ_SIZE, BootSector};
pub use entry::{
    EXTEND_RECORD, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
    FIRST_USER_RECORD, FRN_RECORD_MASK, IO_REPARSE_TAG_WOF, MftEntry, MftName, MftStats,
    ROOT_RECORD, frn_record, frn_sequence, make_frn,
};
pub use error::MftError;
pub use parser::{
    MAX_EARLY_EXTENSIONS, MAX_NAMES_PER_ENTRY, MAX_PENDING_BASES, MftParser, MftSink,
    parse_mft_bytes,
};
pub use runlist::DataRun;
pub use volume::{DEFAULT_CHUNK_SIZE, MAX_MFT_EXTENSIONS, MemVolume, MftReader, VolumeRead};
