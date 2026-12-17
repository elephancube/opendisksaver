//! Aggregates over a [`Classification`] for the results summary (§12 item 2) and the rule
//! groups shown per folder (§7.3). Pure functions.
//!
//! Counting follows the tree aggregation: only files count (directories' own bytes are left
//! out), each hardlinked entity once through its owner row (link-extra rows add nothing; the
//! owner carries the largest size of its names), and a folder-only synthetic row counts the
//! files it stands for.

use std::collections::HashMap;

use serde::Serialize;

use super::{Classification, Reason, Verdict};
use crate::aggregate::AggregatedTree;
use crate::cloud::{DiscoveryWarning, SyncRootSource};
use crate::model::{NodeFlags, NodeId};
use crate::rules::Risk;

/// File count and bytes.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SizeTally {
    /// Files.
    pub files: u64,
    /// Logical bytes.
    pub logical: u64,
    /// Allocated (on-disk) bytes.
    pub allocated: u64,
}

impl SizeTally {
    fn add(&mut self, files: u64, logical: u64, allocated: u64) {
        self.files = self.files.saturating_add(files);
        self.logical = self.logical.saturating_add(logical);
        self.allocated = self.allocated.saturating_add(allocated);
    }
}

/// Totals of one verdict.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerdictTotals {
    /// The verdict.
    pub verdict: Verdict,
    /// Its files and bytes.
    pub tally: SizeTally,
}

/// `Keep` totals split by reason.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeepBreakdown {
    /// System denylist.
    pub denied: SizeTally,
    /// Unregistered sync folders.
    pub unregistered_sync_folder: SizeTally,
    /// Registered sync roots (until M4 reads their state).
    pub sync_folder: SizeTally,
    /// Cloud placeholder markers outside detected sync folders.
    pub cloud_placeholder: SizeTally,
    /// Folder-only synthetic rows.
    pub not_individually_scanned: SizeTally,
}

/// One detected sync folder and what the scan found in it.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRootSummary {
    /// Display name.
    pub name: String,
    /// Service.
    pub provider: String,
    /// Path for display.
    pub path: String,
    /// Registered with the Cloud Files API.
    pub registered: bool,
    /// Where it was found.
    pub source: SyncRootSource,
    /// The folder lies in the scanned tree (otherwise the tally is zero).
    pub found_in_scan: bool,
    /// Files and bytes below it (from the folder totals).
    pub tally: SizeTally,
}

/// The results summary.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerdictSummary {
    /// One entry per verdict in [`Verdict::ALL`] order.
    pub totals: Vec<VerdictTotals>,
    /// The part of `Review` that comes from the review condition (not from rules).
    pub review_condition: SizeTally,
    /// `Keep` by reason.
    pub keep: KeepBreakdown,
    /// Detected sync folders.
    pub sync_roots: Vec<SyncRootSummary>,
    /// Sync-folder discovery problems: some sync folders may be missing.
    pub discovery_warnings: Vec<DiscoveryWarning>,
    /// Rules disabled because a location could not be resolved.
    pub disabled_rules: u32,
    /// Folder-only scan: no file-level verdicts.
    pub folder_only: bool,
}

/// Files, logical and allocated bytes a node counts for (see the module docs).
fn counted(tree: &AggregatedTree, id: NodeId) -> Option<(u64, u64, u64)> {
    let t = tree.table();
    let f = t.flags(id);
    if f.contains(NodeFlags::IS_DIR) || f.contains(NodeFlags::LINK_EXTRA) {
        return None;
    }
    let files = if f.contains(NodeFlags::FOLDED_FILES) {
        u64::from(t.folded(id).map_or(0, |x| x.file_count))
    } else {
        1
    };
    Some((files, t.logical(id), t.allocated(id)))
}

/// Per-verdict totals, the `Keep` breakdown and the sync folders.
pub fn summarize(tree: &AggregatedTree, c: &Classification) -> VerdictSummary {
    let mut totals = [SizeTally::default(); 5];
    let mut review_condition = SizeTally::default();
    let mut keep = KeepBreakdown::default();
    for (i, code) in c.codes().iter().enumerate() {
        let Some((files, logical, allocated)) = counted(tree, NodeId(i as u32)) else {
            continue;
        };
        let v = code.verdict();
        let slot = Verdict::ALL.iter().position(|&x| x == v).unwrap_or(4);
        totals[slot].add(files, logical, allocated);
        let bucket = match code.reason() {
            Reason::ReviewCondition => Some(&mut review_condition),
            Reason::Denied(_) => Some(&mut keep.denied),
            Reason::UnregisteredSyncFolder(_) => Some(&mut keep.unregistered_sync_folder),
            Reason::SyncFolder(_) => Some(&mut keep.sync_folder),
            Reason::CloudPlaceholder => Some(&mut keep.cloud_placeholder),
            Reason::NotIndividuallyScanned => Some(&mut keep.not_individually_scanned),
            Reason::None | Reason::Rule(_) => None,
        };
        if let Some(b) = bucket {
            b.add(files, logical, allocated);
        }
    }
    let sync_roots = c
        .sync_roots()
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let node = c
                .sync_root_nodes()
                .iter()
                .find(|(ri, _)| usize::from(*ri) == i)
                .map(|&(_, n)| n);
            let tally = node
                .and_then(|n| tree.stats(n))
                .map(|s| SizeTally {
                    files: u64::from(s.file_count),
                    logical: s.logical,
                    allocated: s.allocated,
                })
                .unwrap_or_default();
            SyncRootSummary {
                name: r.display_name.clone(),
                provider: r.provider.clone(),
                path: r.display_path.clone(),
                registered: r.registered,
                source: r.source,
                found_in_scan: node.is_some(),
                tally,
            }
        })
        .collect();
    VerdictSummary {
        totals: Verdict::ALL
            .iter()
            .zip(totals)
            .map(|(&verdict, tally)| VerdictTotals { verdict, tally })
            .collect(),
        review_condition,
        keep,
        sync_roots,
        discovery_warnings: c.discovery_warnings().to_vec(),
        disabled_rules: u32::try_from(c.disabled_rules()).unwrap_or(u32::MAX),
        folder_only: c.is_folder_only(),
    }
}

/// One rule with the files it decided.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleGroup {
    /// Rule id.
    pub rule_id: String,
    /// `SafeToDelete` or `Review`.
    pub verdict: Verdict,
    /// Risk.
    pub risk: Risk,
    /// Whether deleted data is regenerated.
    pub regenerable: bool,
    /// English description.
    pub description_en: String,
    /// Japanese description, if any.
    pub description_ja: Option<String>,
    /// Files whose verdict this rule decided.
    pub tally: SizeTally,
    /// Number of folders the hits are grouped into.
    pub folder_count: u32,
}

/// A folder in which a rule decided files: the parent of the topmost directory the rule
/// matched as well (e.g. the `node_modules` folder for `**/node_modules/**`), or the file's
/// own folder when the rule matched only the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleFolderHit {
    /// The folder.
    pub folder: NodeId,
    /// Files below it decided by the rule.
    pub tally: SizeTally,
}

/// A [`RuleFolderHit`] for display.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleFolder {
    /// Folder node id.
    pub node: u32,
    /// Display path.
    pub path: String,
    /// Files below it decided by the rule.
    pub tally: SizeTally,
}

/// Rule groups, largest (allocated) first, each with its folders, largest first.
#[derive(Debug, Clone, Default)]
pub struct RuleGroups {
    groups: Vec<RuleGroup>,
    folders: Vec<Vec<RuleFolderHit>>,
}

impl RuleGroups {
    /// The groups.
    pub fn groups(&self) -> &[RuleGroup] {
        &self.groups
    }

    /// Folders of the group of `rule_id`.
    pub fn folders(&self, rule_id: &str) -> Option<&[RuleFolderHit]> {
        let i = self.groups.iter().position(|g| g.rule_id == rule_id)?;
        Some(&self.folders[i])
    }

    /// Approximate heap bytes.
    pub fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.groups.capacity() * size_of::<RuleGroup>()
            + self
                .folders
                .iter()
                .map(|f| f.capacity() * size_of::<RuleFolderHit>())
                .sum::<usize>()
    }
}

/// Groups the files decided by rules per rule and per hit folder (see [`RuleFolderHit`]).
pub fn rule_groups(tree: &AggregatedTree, c: &Classification) -> RuleGroups {
    let t = tree.table();
    let codes = c.codes();
    let mut per_rule: HashMap<usize, SizeTally> = HashMap::new();
    let mut per_folder: HashMap<(usize, NodeId), SizeTally> = HashMap::new();
    for (i, code) in codes.iter().enumerate() {
        let Some(rule) = code.rule_index() else {
            continue;
        };
        let id = NodeId(i as u32);
        let Some((files, logical, allocated)) = counted(tree, id) else {
            continue;
        };
        // Climb while the parent folder was decided by the same rule.
        let mut top = id;
        let folder = loop {
            let p = t.parent(top);
            if !p.is_some() {
                break top;
            }
            if codes[p.index()].rule_index() == Some(rule) {
                top = p;
            } else {
                break p;
            }
        };
        per_rule
            .entry(rule)
            .or_default()
            .add(files, logical, allocated);
        per_folder
            .entry((rule, folder))
            .or_default()
            .add(files, logical, allocated);
    }

    let mut folders: HashMap<usize, Vec<RuleFolderHit>> = HashMap::new();
    for ((rule, folder), tally) in per_folder {
        folders
            .entry(rule)
            .or_default()
            .push(RuleFolderHit { folder, tally });
    }
    let mut groups: Vec<(RuleGroup, Vec<RuleFolderHit>)> = per_rule
        .into_iter()
        .filter_map(|(rule, tally)| {
            let r = c.rules().get(rule)?;
            let mut f = folders.remove(&rule).unwrap_or_default();
            f.sort_unstable_by(|a, b| {
                b.tally
                    .allocated
                    .cmp(&a.tally.allocated)
                    .then(a.folder.cmp(&b.folder))
            });
            Some((
                RuleGroup {
                    rule_id: r.id.clone(),
                    verdict: r.verdict,
                    risk: r.risk,
                    regenerable: r.regenerable,
                    description_en: r.description_en.clone(),
                    description_ja: r.description_ja.clone(),
                    tally,
                    folder_count: u32::try_from(f.len()).unwrap_or(u32::MAX),
                },
                f,
            ))
        })
        .collect();
    groups.sort_by(|(a, _), (b, _)| {
        b.tally
            .allocated
            .cmp(&a.tally.allocated)
            .then_with(|| a.rule_id.cmp(&b.rule_id))
    });
    let (groups, folders) = groups.into_iter().unzip();
    RuleGroups { groups, folders }
}
