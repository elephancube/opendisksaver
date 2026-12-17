//! In-memory data model for scan results (spec §5, plan §3.1).
//!
//! The full record set lives only in Rust as a column-oriented [`NodeTable`]; the WebView
//! receives aggregates and pages built from it. Small value types ([`VolumeInfo`],
//! [`FsKind`], [`NodeId`]) are serializable for IPC.

mod names;
mod table;
mod volume;

use std::fmt;

use serde::{Deserialize, Serialize};

pub use names::{NameArena, NameRef};
pub use table::{
    Column, ExtraName, FoldedFiles, LINK_COUNT_UNKNOWN, NewNode, NodeTable, OptionalColumns,
    PlatformExtra, STREAM_COUNT_UNKNOWN, StreamInfo,
};
pub use volume::{FsKind, VolumeInfo};

/// Internal node number, assigned per scan in scan order. Only meaningful together with the
/// scan that produced it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
#[repr(transparent)]
pub struct NodeId(pub u32);

impl NodeId {
    /// "No node": the parent of a scan root.
    pub const NONE: Self = Self(u32::MAX);

    /// Index into the node table columns.
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    /// `true` unless this is [`Self::NONE`].
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }
}

impl Default for NodeId {
    /// [`NodeId::NONE`].
    fn default() -> Self {
        Self::NONE
    }
}

/// File system file ID: NTFS FRN (64-bit, zero-extended) or ReFS `FILE_ID_128`.
///
/// Only trusted on volumes with [`VolumeInfo::fs_id_stable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(transparent)]
pub struct FsId(pub u128);

impl FsId {
    /// Sentinel for "unknown" (all ones, like `FILE_INVALID_FILE_ID`).
    pub const UNKNOWN: Self = Self(u128::MAX);

    /// 32 lowercase hex digits: the journal's text form (the same as the `fsId` field of
    /// intent lines).
    pub fn to_hex(self) -> String {
        format!("{:032x}", self.0)
    }

    /// Parses [`Self::to_hex`] (1 to 32 hex digits, either case).
    pub fn from_hex(s: &str) -> Option<Self> {
        if s.is_empty() || s.len() > 32 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        u128::from_str_radix(s, 16).ok().map(Self)
    }
}

/// Serialized as [`FsId::to_hex`] (a string: JSON numbers cannot hold 128 bits, and the
/// journal already writes file ids this way).
impl Serialize for FsId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for FsId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = std::borrow::Cow::<'de, str>::deserialize(d)?;
        Self::from_hex(&s).ok_or_else(|| serde::de::Error::custom("invalid file id"))
    }
}

/// Per-node flags derived during scanning and aggregation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct NodeFlags(pub u16);

impl NodeFlags {
    /// No flags.
    pub const NONE: Self = Self(0);
    /// Node is a directory.
    pub const IS_DIR: Self = Self(1 << 0);
    /// Directory not enumerated because its listing is not local (`RECALL_ON_OPEN`).
    pub const UNEXPANDED: Self = Self(1 << 1);
    /// Secondary hardlink name shown as a 0-byte "link" row; its size counts elsewhere.
    pub const LINK_EXTRA: Self = Self(1 << 2);
    /// Online-only cloud file (`RECALL_ON_DATA_ACCESS`).
    pub const ONLINE_ONLY: Self = Self(1 << 3);
    /// Reparse point that was deliberately not followed (link or unknown directory tag).
    pub const NOT_FOLLOWED: Self = Self(1 << 4);
    /// Node has additional names in the extra-names side table.
    pub const HAS_EXTRA_NAMES: Self = Self(1 << 5);
    /// Directory could only be partially enumerated (errors were skipped).
    pub const INCOMPLETE: Self = Self(1 << 6);
    /// Synthetic leaf standing for all files directly inside its parent directory (folder-only
    /// mode, spec §5.2). Its sizes are the sums over those files; the file count and cloud
    /// bytes are in [`NodeTable::folded`].
    pub const FOLDED_FILES: Self = Self(1 << 7);

    /// `true` if every bit of `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Sets the bits of `other`.
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clears the bits of `other`.
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }

    /// Sets or clears the bits of `other`.
    pub fn set(&mut self, other: Self, on: bool) {
        if on {
            self.insert(other);
        } else {
            self.remove(other);
        }
    }
}

impl std::ops::BitOr for NodeFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// FILETIME-style timestamp: 100 ns intervals since 1601-01-01 UTC. `0` means unknown.
pub type FileTime = i64;

/// FILETIME of the Unix epoch (1970-01-01 UTC).
pub const UNIX_EPOCH_FILETIME: FileTime = 116_444_736_000_000_000;

/// Converts Unix time (seconds + nanoseconds) to [`FileTime`], saturating on overflow.
pub const fn filetime_from_unix(secs: i64, nanos: u32) -> FileTime {
    secs.saturating_mul(10_000_000)
        .saturating_add((nanos / 100) as i64)
        .saturating_add(UNIX_EPOCH_FILETIME)
}

/// Creation, last-write and last-access times of a node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(C)]
pub struct Times {
    /// Creation time.
    pub created: FileTime,
    /// Last write time.
    pub modified: FileTime,
    /// Last access time (may not be maintained by Windows; judge together with `modified`).
    pub accessed: FileTime,
}

/// Errors from building the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelError {
    /// A name is longer than 65535 WTF-8 bytes.
    NameTooLong(usize),
    /// The name arena exceeded 4 GiB.
    ArenaFull,
    /// More than `u32::MAX - 1` nodes.
    TooManyNodes,
    /// An optional column was written but not allocated for this table.
    ColumnAbsent(Column),
}

impl fmt::Display for ModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NameTooLong(n) => write!(f, "name too long ({n} bytes)"),
            Self::ArenaFull => f.write_str("name arena is full"),
            Self::TooManyNodes => f.write_str("too many nodes"),
            Self::ColumnAbsent(c) => write!(f, "optional column {c:?} is not allocated"),
        }
    }
}

impl std::error::Error for ModelError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags() {
        let mut f = NodeFlags::IS_DIR | NodeFlags::UNEXPANDED;
        assert!(f.contains(NodeFlags::IS_DIR));
        assert!(!f.contains(NodeFlags::LINK_EXTRA));
        f.remove(NodeFlags::UNEXPANDED);
        assert_eq!(f, NodeFlags::IS_DIR);
        f.set(NodeFlags::ONLINE_ONLY, true);
        assert!(f.contains(NodeFlags::ONLINE_ONLY | NodeFlags::IS_DIR));
        f.set(NodeFlags::ONLINE_ONLY, false);
        assert_eq!(f, NodeFlags::IS_DIR);
    }

    #[test]
    fn node_id_serde_is_a_plain_number() {
        assert_eq!(serde_json::to_string(&NodeId(42)).unwrap(), "42");
        assert_eq!(serde_json::from_str::<NodeId>("7").unwrap(), NodeId(7));
        assert!(!NodeId::NONE.is_some());
    }

    #[test]
    fn unix_to_filetime() {
        assert_eq!(filetime_from_unix(0, 0), UNIX_EPOCH_FILETIME);
        assert_eq!(filetime_from_unix(1, 500), UNIX_EPOCH_FILETIME + 10_000_005);
    }
}
