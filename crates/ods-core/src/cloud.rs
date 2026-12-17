//! Cloud sync state (spec §9): the [`CloudState`] trait, discovered sync folders and the
//! attribute markers of cloud placeholder files.
//!
//! # Scope in M3
//!
//! M3 only needs a **minimal sync-folder detection** (plan M3-04): every file inside a detected
//! sync folder is `Keep` until M4 adds the per-file sync state (`OnlineOnlyCandidate`, pinned,
//! not in sync, …). Deleting a file there by a rule would also delete it from the cloud.
//!
//! The platform layer implements [`CloudState::discover_sync_roots`] (Windows: the
//! `SyncRootManager` registry key, the `OneDrive*` environment variables and Dropbox's
//! `info.json`; Google Drive mirroring is M4-05). Discovery never fails as a whole: what could
//! not be read is reported as a [`DiscoveryWarning`] so the UI can say that some sync folders
//! may have been missed.
//!
//! Because a sync folder may still be missed, classification adds a conservative fail-safe on
//! top of the detected folders: any node carrying a cloud placeholder marker
//! ([`has_cloud_markers`]) is `Keep` wherever it is.
//!
//! # M4
//!
//! M4 extends the trait with the per-file state derived from attributes and the reparse tag
//! (read with `PHCM_EXPOSE_PLACEHOLDERS`, spec §9.1) and with `CfGetSyncRootInfoByPath` for
//! the provider of a path; [`SyncRoot::registered`] already separates Cloud Files roots
//! (§7.1 step 3) from unregistered ones (§9.5, always `Keep`).

use std::collections::HashMap;

use serde::Serialize;

use crate::attrs::{FileAttrs, ReparseTag};
use crate::canon::CanonicalPath;

/// Where a sync folder was found.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SyncRootSource {
    /// Registered with the Cloud Files API (`SyncRootManager` registry key).
    CloudFiles,
    /// `OneDrive`, `OneDriveConsumer` or `OneDriveCommercial` environment variable.
    OneDriveEnvironment,
    /// Dropbox `info.json` (`personal` / `business` path).
    DropboxInfo,
    /// Google Drive (DriveFS) mirroring settings (M4-05).
    GoogleDriveMirror,
}

/// A sync folder found on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRoot {
    /// Canonical path of the folder (junctions resolved to the real folder, since scans do not
    /// follow junctions and find the files under their real path).
    pub path: CanonicalPath,
    /// The path as the OS reported it, for display.
    pub display_path: String,
    /// Service (`OneDrive`, `Dropbox`, …), from the sync root id prefix or the source.
    pub provider: String,
    /// Display name (e.g. `OneDrive - Personal`); may equal `provider`.
    pub display_name: String,
    /// Registered with the Cloud Files API (§9.1). Unregistered sync folders (§9.5) are never
    /// touched in v1.0.
    pub registered: bool,
    /// Where it was found (the first source if several found it).
    pub source: SyncRootSource,
}

/// Something that could not be read during discovery; some sync folders may be missing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ts_rs::TS)]
#[ts(export)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryWarning {
    /// The source that failed.
    pub source: SyncRootSource,
    /// Technical detail (no file contents; may contain a path of the current user).
    pub message: String,
}

/// Result of sync-folder discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncRootDiscovery {
    /// Sync folders found (may contain duplicates from several sources; see [`SyncRoots`]).
    pub roots: Vec<SyncRoot>,
    /// Sources that could not be read.
    pub warnings: Vec<DiscoveryWarning>,
}

/// Cloud sync state of the machine. Implemented by the platform layer; mockable for tests.
pub trait CloudState: Send + Sync {
    /// Finds the current user's sync folders. Never fails as a whole; problems are reported
    /// as warnings.
    fn discover_sync_roots(&self) -> SyncRootDiscovery;
}

/// A fixed set of sync folders, for tests and platforms without discovery.
#[derive(Debug, Clone, Default)]
pub struct MockCloudState(pub SyncRootDiscovery);

impl CloudState for MockCloudState {
    fn discover_sync_roots(&self) -> SyncRootDiscovery {
        self.0.clone()
    }
}

/// `true` if a node carries any cloud placeholder marker: a cloud or other placeholder
/// reparse tag (`IO_REPARSE_TAG_CLOUD*`, ProjFS, HSM, …; [`ReparseTag::is_placeholder`]) or
/// one of `RECALL_ON_OPEN`, `RECALL_ON_DATA_ACCESS`, `PINNED`, `UNPINNED`. Such a node belongs
/// to some sync engine or placeholder provider even if its folder was not detected, so it is
/// `Keep` (M4 reads the real state of Cloud Files placeholders).
pub const fn has_cloud_markers(attrs: FileAttrs, tag: ReparseTag) -> bool {
    tag.is_placeholder()
        || attrs.intersects(
            FileAttrs::RECALL_ON_OPEN
                .union(FileAttrs::RECALL_ON_DATA_ACCESS)
                .union(FileAttrs::PINNED)
                .union(FileAttrs::UNPINNED),
        )
}

/// Index of a sync root in [`SyncRoots::roots`].
pub type SyncRootIndex = u16;

/// Deduplicated sync folders with lookups on folded canonical paths.
#[derive(Debug, Clone, Default)]
pub struct SyncRoots {
    roots: Vec<SyncRoot>,
    folded: Vec<String>,
    exact: HashMap<String, SyncRootIndex>,
}

impl SyncRoots {
    /// Merges discovered roots: one entry per canonical path (case-insensitive), registered if
    /// any source says so; the first source's names are kept. At most `u16::MAX` roots.
    pub fn new(roots: impl IntoIterator<Item = SyncRoot>) -> Self {
        let mut out = Self::default();
        for r in roots {
            let key = r.path.folded();
            if let Some(&i) = out.exact.get(&key) {
                let existing = &mut out.roots[usize::from(i)];
                if r.registered && !existing.registered {
                    existing.registered = true;
                    existing.source = r.source;
                    existing.provider = r.provider;
                    existing.display_name = r.display_name;
                }
                continue;
            }
            let Ok(i) = SyncRootIndex::try_from(out.roots.len()) else {
                break;
            };
            out.exact.insert(key.clone(), i);
            out.folded.push(key);
            out.roots.push(r);
        }
        out
    }

    /// All roots.
    pub fn roots(&self) -> &[SyncRoot] {
        &self.roots
    }

    /// `true` if there are none.
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// The root whose folded path is exactly `folded`.
    pub fn exact(&self, folded: &str) -> Option<SyncRootIndex> {
        if self.exact.is_empty() {
            return None;
        }
        self.exact.get(folded).copied()
    }

    /// The root containing `folded` (or equal to it). Unregistered roots win over registered
    /// ones (§7.1: step 2 before step 3); otherwise the deepest root wins.
    pub fn containing(&self, folded: &str) -> Option<SyncRootIndex> {
        let mut best: Option<(bool, usize, usize)> = None;
        for (i, r) in self.folded.iter().enumerate() {
            if under(folded, r) {
                let key = (!self.roots[i].registered, r.len(), i);
                if best.is_none_or(|b| (key.0, key.1) > (b.0, b.1)) {
                    best = Some(key);
                }
            }
        }
        best.map(|(_, _, i)| i as SyncRootIndex)
    }
}

/// `true` if folded path `f` is `prefix` or below it.
fn under(f: &str, prefix: &str) -> bool {
    f.starts_with(prefix) && (f.len() == prefix.len() || f.as_bytes()[prefix.len()] == b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: &str = "{0000000a-0000-0000-0000-000000000000}";

    fn root(rel: &str, registered: bool) -> SyncRoot {
        SyncRoot {
            path: CanonicalPath::new(V, rel),
            display_path: format!("C:\\{rel}"),
            provider: "P".into(),
            display_name: "P".into(),
            registered,
            source: if registered {
                SyncRootSource::CloudFiles
            } else {
                SyncRootSource::DropboxInfo
            },
        }
    }

    #[test]
    fn markers() {
        assert!(!has_cloud_markers(FileAttrs::ARCHIVE, ReparseTag::NONE));
        assert!(has_cloud_markers(FileAttrs::NONE, ReparseTag::cloud(3)));
        for a in [
            FileAttrs::RECALL_ON_OPEN,
            FileAttrs::RECALL_ON_DATA_ACCESS,
            FileAttrs::PINNED,
            FileAttrs::UNPINNED,
        ] {
            assert!(has_cloud_markers(a, ReparseTag::NONE));
        }
        // `OFFLINE` is not a cloud marker (§9.1).
        assert!(!has_cloud_markers(FileAttrs::OFFLINE, ReparseTag::NONE));
        assert!(!has_cloud_markers(FileAttrs::NONE, ReparseTag::SYMLINK));
    }

    #[test]
    fn dedup_prefers_registered() {
        let r = SyncRoots::new([
            root("Users/Me/Dropbox", false),
            root("users/me/DROPBOX", true),
            root("Users/Me/OneDrive", true),
        ]);
        assert_eq!(r.roots().len(), 2);
        assert!(r.roots()[0].registered);
        assert_eq!(r.roots()[0].source, SyncRootSource::CloudFiles);
    }

    #[test]
    fn lookups() {
        let r = SyncRoots::new([
            root("Users/Me/Sync", true),
            root("Users/Me/Sync/Inner", true),
            root("Users/Me/Sync/Legacy", false),
        ]);
        let f = |rel: &str| CanonicalPath::new(V, rel).folded();
        assert_eq!(r.exact(&f("Users/Me/Sync")), Some(0));
        assert_eq!(r.exact(&f("Users/Me/Sync/x")), None);
        assert_eq!(r.containing(&f("Users/Me/Sync/x")), Some(0));
        assert_eq!(r.containing(&f("Users/Me/Sync/Inner/x")), Some(1));
        assert_eq!(r.containing(&f("Users/Me/Sync/Legacy/x")), Some(2));
        assert_eq!(r.containing(&f("Users/Me/Syncx")), None);
        assert_eq!(r.containing(&f("Users/Me")), None);
        // Unregistered wins over a deeper registered root.
        let r = SyncRoots::new([root("A", false), root("A/B", true)]);
        assert_eq!(r.containing(&f("A/B/c")), Some(0));
    }

    #[test]
    fn mock_returns_its_discovery() {
        let d = SyncRootDiscovery {
            roots: vec![root("X", true)],
            warnings: vec![DiscoveryWarning {
                source: SyncRootSource::DropboxInfo,
                message: "m".into(),
            }],
        };
        assert_eq!(MockCloudState(d.clone()).discover_sync_roots(), d);
    }
}
