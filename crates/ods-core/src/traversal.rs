//! Traversal decision for a directory entry during a scan (spec section 6.4).
//!
//! Pure function of the entry's attributes and reparse tag; no I/O.

use crate::attrs::{FileAttrs, ReparseTag};

/// What a scanner does with an entry (spec section 6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Traversal {
    /// Regular file (including files carrying WOF / cloud / dedup reparse tags). Never read its
    /// content; attributes and sizes only.
    File,
    /// Directory to enumerate normally.
    Follow,
    /// Junction, mount point, symlink or app execution alias: counted as a link, not followed.
    NotFollowedLink,
    /// Directory with a reparse tag not covered by the spec table: not followed, reported in the
    /// skipped count.
    NotFollowedUnknownReparse,
    /// Directory flagged `RECALL_ON_OPEN`: never enumerated; shown as "online (not expanded)".
    Unexpanded,
}

/// Decide how to treat an entry, following the spec section 6.4 table.
///
/// Rules, in precedence order:
/// 1. Directory with `RECALL_ON_OPEN` -> [`Traversal::Unexpanded`] (spec 6.4, "no cloud traffic";
///    wins even over cloud tags, since enumerating would make the sync provider hit the network).
/// 2. Link tag (`MOUNT_POINT`, `SYMLINK`, `APPEXECLINK`) -> [`Traversal::NotFollowedLink`]
///    (spec 6.4 table rows 1-3). Interpretation: applies to files as well as directories, so a
///    symlink file is counted as a link rather than as a regular file.
/// 3. Cloud tag (`CLOUD`, `CLOUD_1..F`) -> directories are followed (spec 6.4: otherwise all of
///    OneDrive would be missing); files are plain files.
/// 4. Any other tag: files are plain files (WOF etc., spec 6.4 row 5); directories are
///    [`Traversal::NotFollowedUnknownReparse`] (spec 6.4 last row).
/// 5. No tag: files are [`Traversal::File`], directories [`Traversal::Follow`].
pub fn traversal_decision(is_dir: bool, attrs: FileAttrs, reparse_tag: ReparseTag) -> Traversal {
    if is_dir && attrs.contains(FileAttrs::RECALL_ON_OPEN) {
        return Traversal::Unexpanded;
    }
    if reparse_tag.is_link() {
        return Traversal::NotFollowedLink;
    }
    if !is_dir {
        return Traversal::File;
    }
    if reparse_tag.is_cloud() || !reparse_tag.is_some() {
        Traversal::Follow
    } else {
        Traversal::NotFollowedUnknownReparse
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Traversal::*;

    const RP: FileAttrs = FileAttrs::REPARSE_POINT;

    #[test]
    fn decision_table() {
        let cloud_f = ReparseTag::cloud(0xF);
        let unknown = ReparseTag(0x8000_0099);
        let cases: Vec<(&str, bool, FileAttrs, ReparseTag, Traversal)> = vec![
            (
                "plain file",
                false,
                FileAttrs::ARCHIVE,
                ReparseTag::NONE,
                File,
            ),
            (
                "plain dir",
                true,
                FileAttrs::DIRECTORY,
                ReparseTag::NONE,
                Follow,
            ),
            (
                "junction",
                true,
                FileAttrs::DIRECTORY | RP,
                ReparseTag::MOUNT_POINT,
                NotFollowedLink,
            ),
            (
                "dir symlink",
                true,
                FileAttrs::DIRECTORY | RP,
                ReparseTag::SYMLINK,
                NotFollowedLink,
            ),
            (
                "symlink file",
                false,
                RP,
                ReparseTag::SYMLINK,
                NotFollowedLink,
            ),
            (
                "appexeclink file",
                false,
                RP,
                ReparseTag::APPEXECLINK,
                NotFollowedLink,
            ),
            (
                "appexeclink dir",
                true,
                FileAttrs::DIRECTORY | RP,
                ReparseTag::APPEXECLINK,
                NotFollowedLink,
            ),
            ("WOF file", false, RP, ReparseTag::WOF, File),
            ("cloud file", false, RP, ReparseTag::CLOUD, File),
            ("cloud_f file", false, RP, cloud_f, File),
            ("unknown tag file", false, RP, unknown, File),
            (
                "unknown tag dir",
                true,
                FileAttrs::DIRECTORY | RP,
                unknown,
                NotFollowedUnknownReparse,
            ),
            (
                "WOF tag dir",
                true,
                FileAttrs::DIRECTORY | RP,
                ReparseTag::WOF,
                NotFollowedUnknownReparse,
            ),
            (
                "recall-on-open dir",
                true,
                FileAttrs::DIRECTORY | FileAttrs::RECALL_ON_OPEN,
                ReparseTag::NONE,
                Unexpanded,
            ),
            (
                "recall-on-open cloud dir",
                true,
                FileAttrs::DIRECTORY | RP | FileAttrs::RECALL_ON_OPEN,
                ReparseTag::CLOUD,
                Unexpanded,
            ),
            (
                "recall-on-open file is still a file",
                false,
                FileAttrs::RECALL_ON_OPEN,
                ReparseTag::NONE,
                File,
            ),
            (
                "online-only cloud file",
                false,
                RP | FileAttrs::RECALL_ON_DATA_ACCESS,
                ReparseTag::CLOUD,
                File,
            ),
        ];
        for (name, is_dir, attrs, tag, want) in cases {
            assert_eq!(traversal_decision(is_dir, attrs, tag), want, "{name}");
        }
    }

    #[test]
    fn all_cloud_tags_follow_as_dirs() {
        for n in 0..=0xF {
            let t = ReparseTag::cloud(n);
            assert_eq!(
                traversal_decision(true, FileAttrs::DIRECTORY | RP, t),
                Follow,
                "cloud {n}"
            );
            assert_eq!(traversal_decision(false, RP, t), File, "cloud {n}");
        }
    }
}
