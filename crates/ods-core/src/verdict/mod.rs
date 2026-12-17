//! Verdicts (spec §7, §7.1): one of five verdicts per node of a scan tree, with the reason.
//!
//! # Precedence (§7.1)
//!
//! For every node, the first step that applies decides:
//!
//! 1. **System denylist** (§7.2, [`Denylist`](crate::denylist::Denylist)) → `Keep`. A file
//!    with several hardlink names is denied if **any** name known in the tree is denied. A
//!    denylist *exception* only lifts the denial, so that rules may classify the path.
//! 2. **Unregistered sync folder** (§9.5) → `Keep`.
//! 3. **Cloud state.** A file inside a registered sync root is classified by its scan-time
//!    state ([`cloud_file_state`](crate::cloud::cloud_file_state), attributes and reparse tag
//!    only) and the service's capability ([`SyncRoot::supports_online_only`]): local, in sync
//!    and not pinned → `OnlineOnlyCandidate`; pinned, excluded, not in sync, unknown, already
//!    online-only or an unsupported service → `Keep`, each with its own [`CloudReason`]. Never
//!    `SafeToDelete` (deleting would delete in the cloud too). Directories and folder-only
//!    rows there are `Keep` ([`Reason::SyncFolder`]); a hardlinked file there is `Keep`
//!    ([`CloudReason::Unknown`]). As a fail-safe for sync folders that were not detected, any
//!    node with a cloud placeholder marker
//!    ([`has_cloud_markers`](crate::cloud::has_cloud_markers), the online-only and
//!    unexpanded flags), and everything below a directory with such a marker, is `Keep` too.
//!    Inside sync folders, steps 4 and 5 never run.
//! 4. **Rule DB** (§7.3): `SafeToDelete` or `Review`, the winning rule recorded.
//! 5. **Review condition** (settings, default: not modified for 365 days and ≥ 1 GiB) →
//!    `Review`. Files only; see below for the size used.
//! 6. Otherwise `Unclassified`.
//!
//! Synthetic nodes of folder-only (degraded) scans ([`NodeFlags::FOLDED_FILES`]) stand for
//! many files and name nothing on disk: they are `Keep` with
//! [`Reason::NotIndividuallyScanned`] (unless a denylist or sync-folder reason applies),
//! i.e. never actionable. Directories of such scans are still classified by path.
//!
//! # Review condition: which size
//!
//! The size is the **allocated** size (actual disk usage), because the condition exists to
//! surface what frees space: a sparse VM disk or a compressed archive of 1 GB logical size that
//! occupies a few MB is not worth reviewing, and an online-only file occupies nothing. For a
//! hardlinked file merged by the aggregation, the owner carries the largest size over its
//! names. The age is measured from the last-write time; an unknown time (0) or one in the
//! future never matches. Both bounds are inclusive (`age ≥ min_age_days`,
//! `allocated ≥ min_size_bytes`). Directories never get the condition themselves.
//!
//! # Directories
//!
//! Directories are classified by their own path (denylist, sync folders, cloud markers,
//! rules), which is what the folder tree shows and what groups rule hits by folder. A
//! directory's verdict says nothing about its contents: actions act on file verdicts.
//!
//! # Hardlinks
//!
//! When the aggregation merged hardlinks (stable file ids, `fs_id` column), the owner row is
//! classified over all its names in the tree: `Keep` if any name is `Keep` (the
//! highest-precedence reason wins), a rule only if **every** name matches some rule (deleting
//! one name of several frees nothing, and the other name may be user data), then the review
//! condition. Link-extra rows copy the owner's verdict. Walk scans have no link counts and
//! do not merge hardlinks; names outside the scanned tree are unknown in any scan. The action
//! pipeline's re-validation (M3-05, §10.1) reads the link count and all names from the OS
//! before acting.
//!
//! # Memory
//!
//! One [`VerdictCode`] (2 bytes) per node: verdict, reason kind and a 10-bit payload (deny
//! reason, sync root or rule index). Rule and sync-root details live in small side tables
//! inside [`Classification`]. Classification itself needs a path buffer per worker and no
//! per-node strings.

mod classify;
mod code;
mod summary;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

use crate::cloud::{SyncRoot, SyncRootIndex};
use crate::denylist::DenyReason;
use crate::model::FileTime;
use crate::model::NodeId;
use crate::rules::{Risk, Rule, RuleCategory};

pub use classify::{ClassifyError, ClassifyInput, classify};
pub use code::{CloudReason, MAX_RULES, Reason, VerdictCode};
pub use summary::{
    AgeBuckets, CloudRootTally, KeepBreakdown, RuleFolder, RuleFolderHit, RuleGroup, RuleGroups,
    SizeTally, SyncRootSummary, VerdictSummary, VerdictTotals, rule_groups, summarize,
    unused_for_days,
};

/// The verdict of a node (§7).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Verdict {
    /// Inside a registered sync root, downloaded, in sync and not pinned (from M4).
    OnlineOnlyCandidate,
    /// Regenerable data, safe to move to the Recycle Bin.
    SafeToDelete,
    /// Probably deletable; the user decides.
    Review,
    /// Must not be touched.
    Keep,
    /// No verdict (only shown in the tree; the user may still select it by hand).
    Unclassified,
}

impl Verdict {
    /// All verdicts in display order.
    pub const ALL: [Verdict; 5] = [
        Self::OnlineOnlyCandidate,
        Self::SafeToDelete,
        Self::Review,
        Self::Keep,
        Self::Unclassified,
    ];

    /// Verdict of a rule category.
    pub const fn of_category(c: RuleCategory) -> Self {
        match c {
            RuleCategory::SafeToDelete => Self::SafeToDelete,
            RuleCategory::Review => Self::Review,
        }
    }
}

/// Rule data kept by a [`Classification`] (rule details for display without the rule set).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleInfo {
    /// Rule id.
    pub id: String,
    /// Verdict the rule gives.
    pub verdict: Verdict,
    /// Risk.
    pub risk: Risk,
    /// Whether deleted data is regenerated.
    pub regenerable: bool,
    /// English description.
    pub description_en: String,
    /// Japanese description, if any.
    pub description_ja: Option<String>,
}

impl From<&Rule> for RuleInfo {
    fn from(r: &Rule) -> Self {
        Self {
            id: r.id.to_string(),
            verdict: Verdict::of_category(r.category),
            risk: r.risk,
            regenerable: r.regenerable,
            description_en: r.description.en.clone(),
            description_ja: r.description.ja.clone(),
        }
    }
}

/// Why a node got its verdict, for display.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ReasonInfo {
    /// No rule or condition applies.
    None,
    /// On the system denylist.
    #[serde(rename_all = "camelCase")]
    Denied {
        /// The denylist reason.
        reason: DenyReason,
    },
    /// Inside a sync folder not registered with the Cloud Files API (never touched in v1.0).
    #[serde(rename_all = "camelCase")]
    UnregisteredSyncFolder {
        /// Service, if the folder is known.
        provider: Option<String>,
        /// Display name of the folder.
        name: Option<String>,
    },
    /// Inside a registered sync root, without a per-file state (directories, …).
    #[serde(rename_all = "camelCase")]
    SyncFolder {
        /// Service, if the folder is known.
        provider: Option<String>,
        /// Display name of the folder.
        name: Option<String>,
    },
    /// A file inside a registered sync root, by its cloud state.
    #[serde(rename_all = "camelCase")]
    CloudFile {
        /// The cloud state.
        state: CloudReason,
        /// Service, if the folder is known.
        provider: Option<String>,
        /// Display name of the folder.
        name: Option<String>,
    },
    /// Carries cloud placeholder attributes (or lies below a folder that does).
    CloudPlaceholder,
    /// Classified by a rule.
    #[serde(rename_all = "camelCase")]
    Rule {
        /// Rule id.
        rule_id: String,
        /// English description.
        description_en: String,
        /// Japanese description, if any.
        description_ja: Option<String>,
    },
    /// Matches the review condition (old and large).
    ReviewCondition,
    /// Folder-only scan: a synthetic row standing for many files.
    NotIndividuallyScanned,
}

/// Verdict and reason of one node, for display.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerdictInfo {
    /// The verdict.
    pub verdict: Verdict,
    /// Why.
    pub reason: ReasonInfo,
}

/// Verdicts of every node of one scan tree, produced by [`classify`].
#[derive(Debug, Clone)]
pub struct Classification {
    codes: Vec<VerdictCode>,
    rules: Vec<RuleInfo>,
    sync_roots: Vec<SyncRoot>,
    /// Sync roots found as directories of the tree (or containing the scan root).
    sync_root_nodes: Vec<(SyncRootIndex, NodeId)>,
    warnings: Vec<crate::cloud::DiscoveryWarning>,
    disabled_rules: usize,
    folder_only: bool,
    /// The classification's "now" (for age buckets).
    now: FileTime,
}

impl Classification {
    /// Number of nodes.
    pub fn len(&self) -> usize {
        self.codes.len()
    }

    /// `true` if there are no nodes.
    pub fn is_empty(&self) -> bool {
        self.codes.is_empty()
    }

    /// Packed verdict of a node.
    pub fn code(&self, id: NodeId) -> VerdictCode {
        self.codes[id.index()]
    }

    /// All packed verdicts, indexed by node id.
    pub fn codes(&self) -> &[VerdictCode] {
        &self.codes
    }

    /// Verdict of a node.
    pub fn verdict(&self, id: NodeId) -> Verdict {
        self.code(id).verdict()
    }

    /// Reason of a node's verdict.
    pub fn reason(&self, id: NodeId) -> Reason {
        self.code(id).reason()
    }

    /// Verdict of a node, `None` for an id outside the tree.
    pub fn get(&self, id: NodeId) -> Option<Verdict> {
        self.codes.get(id.index()).map(|c| c.verdict())
    }

    /// Rules referenced by [`Reason::Rule`] indices.
    pub fn rules(&self) -> &[RuleInfo] {
        &self.rules
    }

    /// Sync roots referenced by sync-folder reasons.
    pub fn sync_roots(&self) -> &[SyncRoot] {
        &self.sync_roots
    }

    /// Sync roots found in the tree, with their directory node.
    pub fn sync_root_nodes(&self) -> &[(SyncRootIndex, NodeId)] {
        &self.sync_root_nodes
    }

    /// Sync-folder discovery problems passed in by the caller.
    pub fn discovery_warnings(&self) -> &[crate::cloud::DiscoveryWarning] {
        &self.warnings
    }

    /// Number of rules disabled because a variable could not be resolved.
    pub fn disabled_rules(&self) -> usize {
        self.disabled_rules
    }

    /// The current time the classification used.
    pub fn now(&self) -> FileTime {
        self.now
    }

    /// `true` for a folder-only (degraded) scan.
    pub fn is_folder_only(&self) -> bool {
        self.folder_only
    }

    /// Display form of a node's verdict and reason; `None` for an id outside the tree.
    pub fn info(&self, id: NodeId) -> Option<VerdictInfo> {
        let code = *self.codes.get(id.index())?;
        let root = |i: Option<SyncRootIndex>| {
            let r = i.and_then(|i| self.sync_roots.get(usize::from(i)));
            (
                r.map(|r| r.provider.clone()),
                r.map(|r| r.display_name.clone()),
            )
        };
        let reason = match code.reason() {
            Reason::None => ReasonInfo::None,
            Reason::Denied(reason) => ReasonInfo::Denied { reason },
            Reason::UnregisteredSyncFolder(i) => {
                let (provider, name) = root(i);
                ReasonInfo::UnregisteredSyncFolder { provider, name }
            }
            Reason::SyncFolder(i) => {
                let (provider, name) = root(i);
                ReasonInfo::SyncFolder { provider, name }
            }
            Reason::CloudFile { root: i, reason } => {
                let (provider, name) = root(i);
                ReasonInfo::CloudFile {
                    state: reason,
                    provider,
                    name,
                }
            }
            Reason::CloudPlaceholder => ReasonInfo::CloudPlaceholder,
            Reason::Rule(i) => match self.rules.get(i) {
                Some(r) => ReasonInfo::Rule {
                    rule_id: r.id.clone(),
                    description_en: r.description_en.clone(),
                    description_ja: r.description_ja.clone(),
                },
                None => ReasonInfo::None,
            },
            Reason::ReviewCondition => ReasonInfo::ReviewCondition,
            Reason::NotIndividuallyScanned => ReasonInfo::NotIndividuallyScanned,
        };
        Some(VerdictInfo {
            verdict: code.verdict(),
            reason,
        })
    }

    /// Heap bytes held (codes plus side tables, approximately).
    pub fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.codes.capacity() * size_of::<VerdictCode>()
            + self.rules.capacity() * size_of::<RuleInfo>()
            + self
                .rules
                .iter()
                .map(|r| {
                    r.id.len()
                        + r.description_en.len()
                        + r.description_ja.as_ref().map_or(0, String::len)
                })
                .sum::<usize>()
            + self.sync_roots.capacity() * size_of::<SyncRoot>()
            + self.sync_root_nodes.capacity() * size_of::<(SyncRootIndex, NodeId)>()
    }
}
