//! Per-file cloud state at scan time from the attributes and the reparse tag only (spec §9.1
//! step 2, plan M4-02). Pure functions: they work on Walk and MFT data alike and are tested on
//! every platform.
//!
//! # Placeholder state
//!
//! [`placeholder_state`] is an OS-independent equivalent of
//! `CfGetPlaceholderStateFromAttributeTag`. The Cloud Files filter (cldflt) keeps the
//! placeholder state in the four [`ReparseTag::CLOUD_MASK`] bits of the reparse tag
//! (`IO_REPARSE_TAG_CLOUD_0..F`); the function decodes them like this (established by calling
//! the real API over every tag and attribute combination, and re-checked against it by a unit
//! test in `ods-win`):
//!
//! | condition | state bit |
//! | --- | --- |
//! | `REPARSE_POINT` attribute and a `IO_REPARSE_TAG_CLOUD*` tag | `PLACEHOLDER` (otherwise no state at all) |
//! | tag nibble bit 0 (`0x1000`) | `SYNC_ROOT` |
//! | tag nibble bit 1 (`0x2000`) **clear** | `PARTIALLY_ON_DISK` |
//! | tag nibble bit 2 (`0x4000`) | `IN_SYNC` |
//! | tag nibble bit 3 (`0x8000`) | `ESSENTIAL_PROP_PRESENT` |
//! | `RECALL_ON_OPEN` or `RECALL_ON_DATA_ACCESS` attribute | `PARTIAL` |
//!
//! So a fully local, in-sync file carries `IO_REPARSE_TAG_CLOUD_6` (`0x9000601A`): state
//! `PLACEHOLDER | IN_SYNC`; an online-only one (`CLOUD_4` + `RECALL_ON_DATA_ACCESS`) is
//! `PLACEHOLDER | IN_SYNC | PARTIAL | PARTIALLY_ON_DISK`, which matches what M2-07 observed
//! through `CfGetPlaceholderInfo`.
//!
//! **Prerequisite:** the tag and the `REPARSE_POINT` attribute are only visible to a process
//! in `PHCM_EXPOSE_PLACEHOLDERS` mode (the Walk scanner sets it); otherwise cldflt hides them
//! and every file reads as "not a placeholder", which classification treats as unknown
//! (`Keep`). The MFT scan reads the raw `$STANDARD_INFORMATION` attributes and the raw
//! `$REPARSE_POINT` tag; that they equal what an EXPOSE-mode enumeration reports is
//! **not yet verified on a real machine** (the `mftcmp` spike). Every ambiguity therefore
//! falls on the `Keep` side ([`CloudFileState::is_freeable`] needs every condition at once),
//! and the online-only action re-checks each file with `CfGetPlaceholderInfo` before acting.

use serde::Serialize;

use crate::attrs::{FileAttrs, ReparseTag};

/// `CF_PLACEHOLDER_STATE` bit set (values as in `cfapi.h`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct PlaceholderState(pub u32);

impl PlaceholderState {
    /// `CF_PLACEHOLDER_STATE_NO_STATES`: not a cloud placeholder.
    pub const NO_STATES: Self = Self(0);
    /// `CF_PLACEHOLDER_STATE_PLACEHOLDER`.
    pub const PLACEHOLDER: Self = Self(0x01);
    /// `CF_PLACEHOLDER_STATE_SYNC_ROOT`.
    pub const SYNC_ROOT: Self = Self(0x02);
    /// `CF_PLACEHOLDER_STATE_ESSENTIAL_PROP_PRESENT`.
    pub const ESSENTIAL_PROP_PRESENT: Self = Self(0x04);
    /// `CF_PLACEHOLDER_STATE_IN_SYNC`.
    pub const IN_SYNC: Self = Self(0x08);
    /// `CF_PLACEHOLDER_STATE_PARTIAL`: content (or listing) not all local.
    pub const PARTIAL: Self = Self(0x10);
    /// `CF_PLACEHOLDER_STATE_PARTIALLY_ON_DISK`: not fully hydrated.
    pub const PARTIALLY_ON_DISK: Self = Self(0x20);

    /// `true` if every bit of `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// `true` if any bit of `other` is set.
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
}

/// OS-independent `CfGetPlaceholderStateFromAttributeTag` (see the [module docs](self)).
pub const fn placeholder_state(attrs: FileAttrs, tag: ReparseTag) -> PlaceholderState {
    if !attrs.contains(FileAttrs::REPARSE_POINT) || !tag.is_cloud() {
        return PlaceholderState::NO_STATES;
    }
    let nibble = (tag.bits() & ReparseTag::CLOUD_MASK) >> 12;
    let mut s = PlaceholderState::PLACEHOLDER.0;
    if nibble & 0x1 != 0 {
        s |= PlaceholderState::SYNC_ROOT.0;
    }
    if nibble & 0x2 == 0 {
        s |= PlaceholderState::PARTIALLY_ON_DISK.0;
    }
    if nibble & 0x4 != 0 {
        s |= PlaceholderState::IN_SYNC.0;
    }
    if nibble & 0x8 != 0 {
        s |= PlaceholderState::ESSENTIAL_PROP_PRESENT.0;
    }
    if attrs.intersects(FileAttrs::RECALL_ON_OPEN.union(FileAttrs::RECALL_ON_DATA_ACCESS)) {
        s |= PlaceholderState::PARTIAL.0;
    }
    PlaceholderState(s)
}

/// Scan-time state of a file inside a registered sync root (spec §9.1).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum CloudFileState {
    /// Fully local, in sync and not pinned: making it online-only frees its allocated size.
    LocalInSync,
    /// Fully local and in sync but pinned ("always keep on this device"): the user chose to
    /// keep it; unpinning would free it (shown separately, §9.2).
    Pinned,
    /// `PINNED | UNPINNED` together: excluded from sync (`CF_PIN_STATE_EXCLUDED`).
    Excluded,
    /// A placeholder that is not in sync (not uploaded yet, or changed locally).
    NotInSync,
    /// Not a Cloud Files placeholder, partially local, or otherwise ambiguous: the sync
    /// state is unknown.
    Unknown,
    /// Already online-only (`RECALL_ON_DATA_ACCESS`): uses (almost) no disk space.
    OnlineOnly,
}

impl CloudFileState {
    /// `true` only for [`Self::LocalInSync`].
    pub const fn is_freeable(self) -> bool {
        matches!(self, Self::LocalInSync)
    }
}

/// The state of a file from its attributes and reparse tag (spec §9.1). Checked in this order:
///
/// 1. `PINNED` and `UNPINNED` both set → [`CloudFileState::Excluded`] (M2-07: that is
///    `CF_PIN_STATE_EXCLUDED`, not "pinned").
/// 2. `RECALL_ON_DATA_ACCESS` → [`CloudFileState::OnlineOnly`] (never `OFFLINE`).
/// 3. Not a placeholder ([`placeholder_state`] without `PLACEHOLDER`, e.g.
///    `NOT_A_CLOUD_FILE` inside a root, or a scan that could not expose placeholders), or a
///    sync root marker on a file → [`CloudFileState::Unknown`].
/// 4. Not `IN_SYNC` → [`CloudFileState::NotInSync`].
/// 5. `PARTIAL` or `PARTIALLY_ON_DISK` (not fully hydrated) → [`CloudFileState::Unknown`]
///    (the space it would free is not known).
/// 6. `PINNED` → [`CloudFileState::Pinned`].
/// 7. Otherwise (no pin flag, or `UNPINNED` alone: a file waiting to be dehydrated) →
///    [`CloudFileState::LocalInSync`].
pub const fn cloud_file_state(attrs: FileAttrs, tag: ReparseTag) -> CloudFileState {
    let pin = FileAttrs::PINNED.union(FileAttrs::UNPINNED);
    if attrs.contains(pin) {
        return CloudFileState::Excluded;
    }
    if attrs.is_online_only() {
        return CloudFileState::OnlineOnly;
    }
    let s = placeholder_state(attrs, tag);
    if !s.contains(PlaceholderState::PLACEHOLDER) || s.contains(PlaceholderState::SYNC_ROOT) {
        return CloudFileState::Unknown;
    }
    if !s.contains(PlaceholderState::IN_SYNC) {
        return CloudFileState::NotInSync;
    }
    if s.intersects(PlaceholderState(
        PlaceholderState::PARTIAL.0 | PlaceholderState::PARTIALLY_ON_DISK.0,
    )) {
        return CloudFileState::Unknown;
    }
    if attrs.contains(FileAttrs::PINNED) {
        return CloudFileState::Pinned;
    }
    CloudFileState::LocalInSync
}

#[cfg(test)]
mod tests {
    use super::*;

    const RP: FileAttrs = FileAttrs::REPARSE_POINT;

    fn st(a: FileAttrs, n: u32) -> u32 {
        placeholder_state(a, ReparseTag::cloud(n)).0
    }

    #[test]
    fn placeholder_state_matches_the_observed_api_table() {
        // `CfGetPlaceholderStateFromAttributeTag(REPARSE_POINT, CLOUD_n)` for n = 0..=F, as
        // returned by Windows 11 (see the module docs; re-checked in ods-win).
        let expected = [
            0x21, 0x23, 0x01, 0x03, 0x29, 0x2b, 0x09, 0x0b, 0x25, 0x27, 0x05, 0x07, 0x2d, 0x2f,
            0x0d, 0x0f,
        ];
        for (n, &e) in expected.iter().enumerate() {
            let n = n as u32;
            assert_eq!(st(RP, n), e, "CLOUD_{n:X}");
            assert_eq!(st(RP | FileAttrs::RECALL_ON_DATA_ACCESS, n), e | 0x10);
            assert_eq!(st(RP | FileAttrs::RECALL_ON_OPEN, n), e | 0x10);
            // Other attributes change nothing.
            for a in [
                FileAttrs::ARCHIVE,
                FileAttrs::PINNED,
                FileAttrs::UNPINNED,
                FileAttrs::OFFLINE,
                FileAttrs::SPARSE,
                FileAttrs::DIRECTORY,
            ] {
                assert_eq!(st(RP | a, n), e);
            }
            // Without the REPARSE_POINT attribute: no state.
            assert_eq!(st(FileAttrs::RECALL_ON_DATA_ACCESS, n), 0);
        }
        for tag in [
            ReparseTag::NONE,
            ReparseTag::MOUNT_POINT,
            ReparseTag::PROJFS,
            ReparseTag(0x9001_001A),
        ] {
            assert_eq!(placeholder_state(RP, tag), PlaceholderState::NO_STATES);
        }
    }

    #[test]
    fn file_states() {
        use CloudFileState as S;
        let local = ReparseTag::cloud(6); // PLACEHOLDER | IN_SYNC
        let f = cloud_file_state;
        assert_eq!(f(RP, local), S::LocalInSync);
        assert_eq!(
            f(RP | FileAttrs::ARCHIVE, ReparseTag::cloud(0xE)),
            S::LocalInSync
        );
        assert_eq!(f(RP | FileAttrs::UNPINNED, local), S::LocalInSync);
        assert_eq!(f(RP | FileAttrs::PINNED, local), S::Pinned);
        assert_eq!(
            f(RP | FileAttrs::PINNED | FileAttrs::UNPINNED, local),
            S::Excluded
        );
        assert_eq!(
            f(FileAttrs::PINNED | FileAttrs::UNPINNED, ReparseTag::NONE),
            S::Excluded
        );
        // Online-only: RECALL_ON_DATA_ACCESS, never OFFLINE.
        assert_eq!(
            f(RP | FileAttrs::RECALL_ON_DATA_ACCESS, ReparseTag::cloud(4)),
            S::OnlineOnly
        );
        assert_eq!(f(RP | FileAttrs::OFFLINE, local), S::LocalInSync);
        assert_eq!(
            f(FileAttrs::RECALL_ON_DATA_ACCESS, ReparseTag::NONE),
            S::OnlineOnly
        );
        // Not a placeholder / hidden tag.
        assert_eq!(f(FileAttrs::ARCHIVE, ReparseTag::NONE), S::Unknown);
        assert_eq!(f(FileAttrs::NONE, local), S::Unknown);
        assert_eq!(f(RP, ReparseTag::SYMLINK), S::Unknown);
        // Placeholder, not in sync (pinned or not).
        assert_eq!(f(RP, ReparseTag::cloud(2)), S::NotInSync);
        assert_eq!(
            f(RP | FileAttrs::PINNED, ReparseTag::cloud(2)),
            S::NotInSync
        );
        // In sync but partially on disk, or with RECALL_ON_OPEN.
        assert_eq!(f(RP, ReparseTag::cloud(4)), S::Unknown);
        assert_eq!(f(RP | FileAttrs::RECALL_ON_OPEN, local), S::Unknown);
        // A sync root marker on a file is not expected: unknown.
        assert_eq!(f(RP, ReparseTag::cloud(7)), S::Unknown);
        assert!(S::LocalInSync.is_freeable());
        assert!(!S::Pinned.is_freeable());
    }

    #[test]
    fn only_one_combination_is_freeable() {
        // Exhaustive over the relevant attribute bits and all tags of interest: freeable
        // implies a fully local, in-sync, unpinned, non-excluded placeholder.
        let bits = [
            FileAttrs::REPARSE_POINT,
            FileAttrs::RECALL_ON_OPEN,
            FileAttrs::RECALL_ON_DATA_ACCESS,
            FileAttrs::PINNED,
            FileAttrs::UNPINNED,
            FileAttrs::OFFLINE,
        ];
        let tags: Vec<ReparseTag> = (0..16)
            .map(ReparseTag::cloud)
            .chain([ReparseTag::NONE, ReparseTag::MOUNT_POINT])
            .collect();
        for m in 0u32..(1 << bits.len()) {
            let a = bits
                .iter()
                .enumerate()
                .filter(|(i, _)| m & (1 << i) != 0)
                .fold(FileAttrs::NONE, |a, (_, b)| a | *b);
            for &t in &tags {
                if cloud_file_state(a, t).is_freeable() {
                    let s = placeholder_state(a, t);
                    assert!(s.contains(PlaceholderState::IN_SYNC), "{a:?} {t:?}");
                    assert!(!s.intersects(PlaceholderState(0x10 | 0x20 | 0x02)));
                    assert!(!a.intersects(FileAttrs::PINNED | FileAttrs::RECALL_ON_DATA_ACCESS));
                }
            }
        }
    }
}
