//! File attribute bits and reparse tags.
//!
//! The numeric values are the Windows ones (`FILE_ATTRIBUTE_*` and `IO_REPARSE_TAG_*` in
//! `winnt.h`), defined here as OS-independent constants so the core can be compiled and tested
//! on any platform. Other platforms map their native flags onto these bits.

use serde::{Deserialize, Serialize};

/// File attribute bitset (`FILE_ATTRIBUTE_*` values).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
#[repr(transparent)]
pub struct FileAttrs(pub u32);

impl FileAttrs {
    /// No attributes.
    pub const NONE: Self = Self(0);
    /// `FILE_ATTRIBUTE_READONLY`.
    pub const READONLY: Self = Self(0x0000_0001);
    /// `FILE_ATTRIBUTE_HIDDEN`.
    pub const HIDDEN: Self = Self(0x0000_0002);
    /// `FILE_ATTRIBUTE_SYSTEM`.
    pub const SYSTEM: Self = Self(0x0000_0004);
    /// `FILE_ATTRIBUTE_DIRECTORY`.
    pub const DIRECTORY: Self = Self(0x0000_0010);
    /// `FILE_ATTRIBUTE_ARCHIVE`.
    pub const ARCHIVE: Self = Self(0x0000_0020);
    /// `FILE_ATTRIBUTE_TEMPORARY`.
    pub const TEMPORARY: Self = Self(0x0000_0100);
    /// `FILE_ATTRIBUTE_SPARSE_FILE`.
    pub const SPARSE: Self = Self(0x0000_0200);
    /// `FILE_ATTRIBUTE_REPARSE_POINT`.
    pub const REPARSE_POINT: Self = Self(0x0000_0400);
    /// `FILE_ATTRIBUTE_COMPRESSED`.
    pub const COMPRESSED: Self = Self(0x0000_0800);
    /// `FILE_ATTRIBUTE_OFFLINE`. Not the cloud "online-only" marker; see
    /// [`Self::RECALL_ON_DATA_ACCESS`].
    pub const OFFLINE: Self = Self(0x0000_1000);
    /// `FILE_ATTRIBUTE_NOT_CONTENT_INDEXED`.
    pub const NOT_CONTENT_INDEXED: Self = Self(0x0000_2000);
    /// `FILE_ATTRIBUTE_ENCRYPTED` (EFS).
    pub const ENCRYPTED: Self = Self(0x0000_4000);
    /// `FILE_ATTRIBUTE_INTEGRITY_STREAM` (ReFS).
    pub const INTEGRITY_STREAM: Self = Self(0x0000_8000);
    /// `FILE_ATTRIBUTE_RECALL_ON_OPEN`: directory listing not available locally. Never enumerate.
    pub const RECALL_ON_OPEN: Self = Self(0x0004_0000);
    /// `FILE_ATTRIBUTE_PINNED`: user asked to keep the file available offline.
    pub const PINNED: Self = Self(0x0008_0000);
    /// `FILE_ATTRIBUTE_UNPINNED`: user asked to free the local copy.
    pub const UNPINNED: Self = Self(0x0010_0000);
    /// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`: content is not local (online-only placeholder).
    pub const RECALL_ON_DATA_ACCESS: Self = Self(0x0040_0000);

    /// Raw bits.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// `true` if every bit of `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// `true` if any bit of `other` is set.
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Union of both sets.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// `true` for directories.
    pub const fn is_dir(self) -> bool {
        self.contains(Self::DIRECTORY)
    }

    /// `true` if the content is not stored locally (online-only cloud file).
    pub const fn is_online_only(self) -> bool {
        self.contains(Self::RECALL_ON_DATA_ACCESS)
    }
}

impl std::ops::BitOr for FileAttrs {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

impl std::ops::BitOrAssign for FileAttrs {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Reparse point tag (`IO_REPARSE_TAG_*` values). `ReparseTag::NONE` (0) means no reparse point.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
#[repr(transparent)]
pub struct ReparseTag(pub u32);

impl ReparseTag {
    /// No reparse point.
    pub const NONE: Self = Self(0);
    /// `IO_REPARSE_TAG_MOUNT_POINT`: junction or volume mount point.
    pub const MOUNT_POINT: Self = Self(0xA000_0003);
    /// `IO_REPARSE_TAG_SYMLINK`.
    pub const SYMLINK: Self = Self(0xA000_000C);
    /// `IO_REPARSE_TAG_APPEXECLINK`: app execution alias.
    pub const APPEXECLINK: Self = Self(0x8000_001B);
    /// `IO_REPARSE_TAG_WOF`: Windows Overlay Filter (CompactOS) compressed file.
    pub const WOF: Self = Self(0x8000_0017);
    /// `IO_REPARSE_TAG_CLOUD`: Cloud Files placeholder. `CLOUD_1..CLOUD_F` differ only in
    /// [`Self::CLOUD_MASK`] bits; use [`Self::is_cloud`].
    pub const CLOUD: Self = Self(0x9000_001A);
    /// `IO_REPARSE_TAG_CLOUD_MASK`: bits that distinguish `CLOUD` from `CLOUD_1..CLOUD_F`.
    pub const CLOUD_MASK: u32 = 0x0000_F000;
    /// Name-surrogate bit of a reparse tag: the reparse point names another file or folder
    /// (junctions, symlinks, mount points, WSL symlinks, WCI links, …).
    pub const NAME_SURROGATE_BIT: u32 = 0x2000_0000;
    /// `IO_REPARSE_TAG_PROJFS`: Projected File System placeholder (VFS for Git, …).
    pub const PROJFS: Self = Self(0x9000_001C);
    /// `IO_REPARSE_TAG_PROJFS_TOMBSTONE`.
    pub const PROJFS_TOMBSTONE: Self = Self(0xA000_0022);
    /// `IO_REPARSE_TAG_HSM`: hierarchical storage management (data may be offline).
    pub const HSM: Self = Self(0xC000_0004);
    /// `IO_REPARSE_TAG_HSM2`.
    pub const HSM2: Self = Self(0x8000_0006);
    /// `IO_REPARSE_TAG_FILE_PLACEHOLDER`: Windows 8.1 OneDrive placeholder.
    pub const FILE_PLACEHOLDER: Self = Self(0x8000_0015);
    /// `IO_REPARSE_TAG_WCI`: Windows Container Isolation placeholder.
    pub const WCI: Self = Self(0x8000_0018);
    /// `IO_REPARSE_TAG_WCI_1`.
    pub const WCI_1: Self = Self(0x9000_1018);
    /// `IO_REPARSE_TAG_WCI_TOMBSTONE`.
    pub const WCI_TOMBSTONE: Self = Self(0xA000_001F);
    /// `IO_REPARSE_TAG_STORAGE_SYNC`: Azure File Sync tiered file.
    pub const STORAGE_SYNC: Self = Self(0x8000_001E);
    /// `IO_REPARSE_TAG_STORAGE_SYNC_FOLDER`.
    pub const STORAGE_SYNC_FOLDER: Self = Self(0x9000_0027);
    /// `IO_REPARSE_TAG_ONEDRIVE`.
    pub const ONEDRIVE: Self = Self(0x8000_0021);
    /// `IO_REPARSE_TAG_APPXSTRM`: streamed app package file.
    pub const APPXSTRM: Self = Self(0xC000_0014);

    /// `IO_REPARSE_TAG_CLOUD_n` for `n` in `0..=0xF` (`n == 0` is [`Self::CLOUD`]).
    ///
    /// # Panics
    /// If `n > 0xF`.
    pub const fn cloud(n: u32) -> Self {
        assert!(n <= 0xF, "cloud tag index out of range");
        Self(Self::CLOUD.0 | (n << 12))
    }

    /// Raw tag value.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// `true` for any reparse point (non-zero tag).
    pub const fn is_some(self) -> bool {
        self.0 != 0
    }

    /// `true` for `IO_REPARSE_TAG_CLOUD` and `IO_REPARSE_TAG_CLOUD_1..F`.
    pub const fn is_cloud(self) -> bool {
        self.0 & !Self::CLOUD_MASK == Self::CLOUD.0
    }

    /// `true` for link tags that must never be followed and are never acted on as "a folder
    /// of files": every name-surrogate tag ([`Self::NAME_SURROGATE_BIT`]: mount point /
    /// junction, symlink, WSL symlink, WCI link, …) and the app execution alias (a link that
    /// lacks the bit).
    pub const fn is_link(self) -> bool {
        self.0 & Self::NAME_SURROGATE_BIT != 0 || self.0 == Self::APPEXECLINK.0
    }

    /// `true` for placeholder tags whose data (or folder listing) may be fetched on access
    /// by a filter driver: cloud files ([`Self::is_cloud`]), ProjFS, HSM, Windows Container
    /// Isolation, Azure File Sync, legacy OneDrive placeholders and streamed app packages.
    /// Such items are never acted on and never enumerated (no hydration, §9).
    pub const fn is_placeholder(self) -> bool {
        self.is_cloud()
            || matches!(
                self,
                Self::PROJFS
                    | Self::PROJFS_TOMBSTONE
                    | Self::HSM
                    | Self::HSM2
                    | Self::FILE_PLACEHOLDER
                    | Self::WCI
                    | Self::WCI_1
                    | Self::WCI_TOMBSTONE
                    | Self::STORAGE_SYNC
                    | Self::STORAGE_SYNC_FOLDER
                    | Self::ONEDRIVE
                    | Self::APPXSTRM
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_match_winnt_h() {
        assert_eq!(ReparseTag::cloud(0), ReparseTag::CLOUD);
        assert_eq!(ReparseTag::cloud(1).0, 0x9000_101A);
        assert_eq!(ReparseTag::cloud(0xF).0, 0x9000_F01A);
        assert_eq!(FileAttrs::RECALL_ON_OPEN.0, 0x40000);
        assert_eq!(FileAttrs::PINNED.0, 0x80000);
        assert_eq!(FileAttrs::UNPINNED.0, 0x100000);
        assert_eq!(FileAttrs::RECALL_ON_DATA_ACCESS.0, 0x400000);
    }

    #[test]
    fn cloud_family() {
        for n in 0..=0xF {
            assert!(ReparseTag::cloud(n).is_cloud());
            assert!(!ReparseTag::cloud(n).is_link());
        }
        for t in [
            ReparseTag::NONE,
            ReparseTag::MOUNT_POINT,
            ReparseTag::SYMLINK,
            ReparseTag::APPEXECLINK,
            ReparseTag::WOF,
            ReparseTag(0x9000_001B),
            ReparseTag(0x9001_001A),
        ] {
            assert!(!t.is_cloud(), "{t:?}");
        }
        assert!(ReparseTag::SYMLINK.is_link());
    }

    #[test]
    fn links_and_placeholders() {
        // Every name surrogate is a link (WSL symlink, WCI link, global reparse), plus the
        // app execution alias, which lacks the bit.
        for t in [
            0xA000_0003,
            0xA000_000C,
            0xA000_001D,
            0xA000_0027,
            0xA000_0019,
            0x8000_001B,
        ] {
            assert!(ReparseTag(t).is_link(), "{t:#x}");
        }
        for t in [
            0,
            0x8000_0017,
            0x8000_0013,
            0x9000_001A,
            0x9000_001C,
            0x8000_0099,
        ] {
            assert!(!ReparseTag(t).is_link(), "{t:#x}");
        }
        for t in [
            ReparseTag::CLOUD,
            ReparseTag::cloud(3),
            ReparseTag::PROJFS,
            ReparseTag::HSM,
            ReparseTag::WCI,
            ReparseTag::STORAGE_SYNC,
            ReparseTag::APPXSTRM,
        ] {
            assert!(t.is_placeholder(), "{t:?}");
        }
        // WOF compression and data deduplication keep their data local.
        for t in [ReparseTag::NONE, ReparseTag::WOF, ReparseTag(0x8000_0013)] {
            assert!(!t.is_placeholder(), "{t:?}");
        }
    }

    #[test]
    fn attr_ops() {
        let a = FileAttrs::HIDDEN | FileAttrs::SYSTEM;
        assert!(a.contains(FileAttrs::HIDDEN));
        assert!(!a.contains(FileAttrs::HIDDEN | FileAttrs::DIRECTORY));
        assert!(a.intersects(FileAttrs::HIDDEN | FileAttrs::DIRECTORY));
        assert!(!a.is_dir());
        assert!(FileAttrs::RECALL_ON_DATA_ACCESS.is_online_only());
        assert!(!FileAttrs::OFFLINE.is_online_only());
    }
}
