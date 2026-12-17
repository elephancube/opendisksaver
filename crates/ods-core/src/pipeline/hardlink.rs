//! Hardlink replacement of duplicates through the action pipeline (§8.3, §10.1): select →
//! preview → re-validate → batched execute (with per-step write-ahead lines) → journal →
//! re-measure, plus undo from history and the recovery of interrupted items. The per-pair
//! procedure, the recovery table, the undo semantics and the security comparison are
//! documented in [`crate::hardlink`].
//!
//! # Selection ([`select_hardlink`])
//!
//! Input: groups of `(keep, [replace…])` node ids of one scan (from duplicate detection or a
//! manual pick; this module does not depend on how groups were found). Every `(keep,
//! replace)` pair is one item. The first failing gate excludes a pair ([`HardlinkExclude`];
//! `on_keep` says whether the kept file failed it):
//!
//! - nodes of this scan, files, not already acted on; the same node is never both kept and
//!   replaced in one operation (§8.2: a selection that would also replace a kept file is
//!   refused for every pair involved), and a file is replaced at most once;
//! - per file (both): not a synthetic row; verdict not `Keep` (denylist, sync folders, cloud
//!   files …) and not `OnlineOnlyCandidate`; no cloud markers; not a link or reparse point;
//!   no name on the denylist and none inside a sync folder (every name known to the tree);
//!   valid Unicode path without names Win32 would alter; not encrypted; no alternate data
//!   streams (when the scan recorded them);
//! - per pair: an NTFS scan with stable file ids, both file ids known and different
//!   (`alreadyLinked`), equal sizes, not empty, B with a single name (`replaceHasLinks`), A
//!   below the link limit counting the links this operation adds;
//! - B's temporary copy must fit into the Recycle Bin ([`assess`]): otherwise it is excluded
//!   (`notRecyclable`; hardlink replacement never deletes permanently).
//!
//! # Preview ([`preview_hardlink`])
//!
//! Pairs, logical bytes and **bytes freed once the Recycle Bin is emptied** (B's allocated
//! size; B has one name), the four warnings of §8.3 (always shown) plus unknown link counts
//! (Walk scans) and incomplete sync-folder discovery (then only dry runs execute), and the
//! bulk confirmation (pair count / bytes over the thresholds).
//!
//! # Execution ([`execute_hardlink`])
//!
//! Batches of [`HARDLINK_BATCH`] pairs. Per batch: cancel check → re-validation of A and B
//! (attribute-only: identity, final path, denylist and sync folders on every name; see
//! [`revalidate_item`]) → Recycle Bin re-assessment → intents (flushed; each with its
//! [`HardlinkRecord`] and the temporary name chosen now) → per pair
//! [`replace_one`](crate::hardlink::replace_one) with its step lines → results (flushed).
//! Dry runs re-validate, journal `simulated` and change nothing. Replaced files are not
//! "removed" nodes (the name still exists, now as a link); re-selecting one is refused by
//! re-validation (its file id changed).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::execute::{
    ExecProgress, ExecStatus, ExecuteError, ExecuteOptions, ExecutionReport, ItemResult,
    SpaceChange, StopCause, canonical_string, check_bulk, finish_items, with_failure_message,
};
use super::preview::{BulkConfirmation, page};
use super::revalidate::{
    FreeSpace, RevalidationFailure, Revalidator, SkipCode, revalidate_item,
    revalidate_item_observed,
};
use super::select::{ActionItem, Expected, has_unsupported_name, representable};
use super::{ActionJournal, ScanContext};
use crate::aggregate::SizeMode;
use crate::attrs::FileAttrs;
use crate::canon::{CanonicalPath, node_path, node_paths};
use crate::cloud::{SyncRoots, has_cloud_markers};
use crate::denylist::{DenyDecision, DenyReason, Denylist};
use crate::hardlink::{
    FileExpect, HardlinkOps, HardlinkRecord, HardlinkRefusal, HardlinkStep, MAX_LINKS, PairExpect,
    RecoveryState, ReplaceJob, ReplaceStop, random_suffix, recover, replace_one, temp_name,
    undo_one,
};
use crate::journal::{
    ActionKind, EndStatus, HardlinkRecoveryCandidate, IntentItem, JournalIndex, NotRunReason,
    OperationId, Outcome, item_ref,
};
use crate::model::{NodeFlags, NodeId};
use crate::query::{Page, path_of};
use crate::recycle::{RecycleBin, RecycleCandidate, RestoreCheck, assess};
use crate::scan::CancelToken;
use crate::settings::BulkThresholds;
use crate::verdict::{Reason, Verdict};

/// Pairs per batch: each pair reads both files completely, so batches stay small enough that
/// re-validation happens shortly before each pair runs.
pub const HARDLINK_BATCH: usize = 50;

/// One duplicate group as selected: the file to keep and the files to replace by links to it.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkGroup {
    /// Node id of the file to keep (A).
    pub keep: u32,
    /// Node ids of the files to replace (B).
    #[serde(default)]
    pub replace: Vec<u32>,
    /// Content hash from duplicate detection (journaled for reference only; never trusted
    /// instead of the byte comparison).
    #[serde(default)]
    pub content_hash: Option<String>,
}

/// What the user selected for hardlink replacement in one scan.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkSelection {
    /// The groups.
    #[serde(default)]
    pub groups: Vec<HardlinkGroup>,
}

/// Why a selected pair is not replaced (UI key `hardlink.exclude.<reason>`).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HardlinkExclude {
    /// Not a node of this scan.
    InvalidNode,
    /// A folder.
    NotAFile,
    /// Already acted on.
    AlreadyRemoved,
    /// The same node as kept and replaced.
    SameNode,
    /// A kept file is also selected for replacement in this operation (§8.2).
    KeepAlsoReplaced,
    /// Selected for replacement more than once.
    DuplicatePick,
    /// Synthetic row of a folder-only scan.
    NotIndividuallyScanned,
    /// Verdict `Keep` (or `OnlineOnlyCandidate`).
    Keep,
    /// On the system denylist (any name).
    Denied,
    /// Inside a sync folder (registered or not; any name).
    SyncFolder,
    /// Cloud placeholder markers.
    CloudPlaceholder,
    /// A link (junction, symbolic link) or another reparse point.
    ReparsePoint,
    /// The path is not valid Unicode.
    UnrepresentablePath,
    /// A name Win32 would alter.
    UnsupportedName,
    /// Encrypted (EFS).
    Encrypted,
    /// Alternate data streams.
    AlternateStreams,
    /// Not an NTFS scan with stable file ids.
    NotNtfs,
    /// A file id is unknown.
    FileIdUnknown,
    /// Already the same file.
    AlreadyLinked,
    /// Different sizes.
    SizeDiffers,
    /// Empty files (nothing to free).
    Empty,
    /// B has several names (nothing would be freed).
    ReplaceHasLinks,
    /// A would exceed the link limit.
    LinkLimit,
    /// B's temporary copy would not go to the Recycle Bin.
    NotRecyclable,
}

/// A selected pair that is not replaced.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkExcluded {
    /// Node of the kept file.
    pub keep: u32,
    /// Node of the file to replace.
    pub node: u32,
    /// Display path of the kept file (empty for invalid nodes).
    pub keep_path: String,
    /// Display path of the file to replace (empty for invalid nodes).
    pub path: String,
    /// Why.
    pub reason: HardlinkExclude,
    /// The kept file (not the one to replace) failed the gate.
    pub on_keep: bool,
    /// Denylist reason for `denied`.
    pub deny: Option<DenyReason>,
}

/// One pair to replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardlinkItem {
    /// A.
    pub keep: NodeId,
    /// B.
    pub node: NodeId,
    /// A's display path.
    pub keep_path: String,
    /// B's display path.
    pub path: String,
    /// A's canonical path.
    pub keep_canonical: CanonicalPath,
    /// B's canonical path.
    pub canonical: CanonicalPath,
    /// A's scan-time state.
    pub keep_expected: Expected,
    /// B's scan-time state.
    pub expected: Expected,
    /// Logical bytes of B.
    pub logical: u64,
    /// Allocated bytes of B: freed once the Recycle Bin is emptied.
    pub allocated: u64,
    /// Content hash, if given.
    pub content_hash: Option<String>,
}

/// One row of a preview.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkRow {
    /// Node of the kept file.
    pub keep: u32,
    /// Node of the file to replace.
    pub node: u32,
    /// Kept file.
    pub keep_path: String,
    /// File to replace.
    pub path: String,
    /// Logical bytes.
    pub logical: u64,
    /// Bytes freed once the Recycle Bin is emptied.
    pub freed: u64,
}

/// A warning shown before executing (§8.3; UI key `hardlink.warning.<warning>`).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HardlinkWarning {
    /// "After replacing, editing any one of them changes the contents at every location."
    EditsChangeAll,
    /// "Apps that save by writing a new file break the link when you edit; the space is used
    /// again."
    SaveBreaksLink,
    /// "Some backup software may store the same content several times."
    BackupDuplicates,
    /// "Space is freed only after the Recycle Bin is emptied."
    FreedAfterEmptying,
    /// Link counts were not recorded by the scan (re-checked before each pair).
    LinkCountsUnknown,
    /// Sync-folder discovery was incomplete: only a dry run can execute.
    SyncDiscoveryIncomplete,
    /// "Each replaced file takes on the kept file's attributes (such as read-only or hidden)
    /// and dates." (Always shown after the four of §8.3.)
    AttributesReplaced,
}

/// The four warnings §8.3 requires before every hardlink replacement.
pub const REQUIRED_WARNINGS: [HardlinkWarning; 4] = [
    HardlinkWarning::EditsChangeAll,
    HardlinkWarning::SaveBreaksLink,
    HardlinkWarning::BackupDuplicates,
    HardlinkWarning::FreedAfterEmptying,
];

/// Excluded pairs for one reason.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkExcludeCount {
    /// Reason.
    pub reason: HardlinkExclude,
    /// Pairs.
    pub items: u32,
}

/// Aggregates of a hardlink preview.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkSummary {
    /// Pairs to replace.
    pub items: u32,
    /// Logical bytes of the files to replace.
    pub logical: u64,
    /// Bytes freed once the Recycle Bin is emptied.
    pub freed: u64,
    /// Excluded pairs by reason.
    pub excluded: Vec<HardlinkExcludeCount>,
    /// Warnings, the four of §8.3 first.
    pub warnings: Vec<HardlinkWarning>,
    /// Typed confirmation required (§10.3).
    pub bulk: Option<BulkConfirmation>,
    /// Dry run.
    pub dry_run: bool,
    /// Sync-folder discovery was incomplete: only a dry run may execute.
    pub sync_discovery_incomplete: bool,
}

/// A hardlink preview: the pairs stay here, the UI pages them.
#[derive(Debug, Clone)]
pub struct HardlinkPreview {
    tree_nodes: usize,
    volume_guid: String,
    /// Pairs to replace, in selection order.
    pub items: Vec<HardlinkItem>,
    /// Excluded pairs.
    pub excluded: Vec<HardlinkExcluded>,
    /// Aggregates.
    pub summary: HardlinkSummary,
}

impl HardlinkPreview {
    /// `true` if `ctx` is the scan this preview was computed for.
    pub fn matches(&self, ctx: &ScanContext<'_>) -> bool {
        self.tree_nodes == ctx.tree.len() && self.volume_guid == ctx.tree.volume().guid
    }

    /// A page of pairs.
    pub fn rows(&self, offset: u32, limit: u32) -> Page<HardlinkRow> {
        page(
            self.items.iter().map(|i| HardlinkRow {
                keep: i.keep.0,
                node: i.node.0,
                keep_path: i.keep_path.clone(),
                path: i.path.clone(),
                logical: i.logical,
                freed: i.allocated,
            }),
            offset,
            limit,
        )
    }

    /// A page of excluded pairs.
    pub fn excluded_page(&self, offset: u32, limit: u32) -> Page<HardlinkExcluded> {
        page(self.excluded.iter().cloned(), offset, limit)
    }
}

// ---------------------------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------------------------

type Gate = (HardlinkExclude, Option<DenyReason>);

/// Gates of one file (kept or replaced).
fn file_gate(ctx: &ScanContext<'_>, id: NodeId) -> Option<Gate> {
    let tree = ctx.tree;
    let table = tree.table();
    if id.0 as usize >= tree.len() {
        return Some((HardlinkExclude::InvalidNode, None));
    }
    let flags = table.flags(id);
    if flags.contains(NodeFlags::FOLDED_FILES) {
        return Some((HardlinkExclude::NotIndividuallyScanned, None));
    }
    if flags.contains(NodeFlags::IS_DIR) || !table.parent(id).is_some() {
        return Some((HardlinkExclude::NotAFile, None));
    }
    if ctx.removed.is_removed(table, id) {
        return Some((HardlinkExclude::AlreadyRemoved, None));
    }
    match ctx.classification.verdict(id) {
        Verdict::Keep => {
            return Some(match ctx.classification.reason(id) {
                Reason::Denied(r) => (HardlinkExclude::Denied, Some(r)),
                Reason::SyncFolder(_)
                | Reason::CloudFile { .. }
                | Reason::UnregisteredSyncFolder(_) => (HardlinkExclude::SyncFolder, None),
                Reason::CloudPlaceholder => (HardlinkExclude::CloudPlaceholder, None),
                Reason::NotIndividuallyScanned => (HardlinkExclude::NotIndividuallyScanned, None),
                _ => (HardlinkExclude::Keep, None),
            });
        }
        Verdict::OnlineOnlyCandidate => return Some((HardlinkExclude::SyncFolder, None)),
        _ => {}
    }
    let attrs = table.attrs(id);
    let tag = table.reparse_tag(id);
    if flags.contains(NodeFlags::UNEXPANDED)
        || flags.contains(NodeFlags::ONLINE_ONLY)
        || has_cloud_markers(attrs, tag)
        || attrs.contains(FileAttrs::OFFLINE)
    {
        return Some((HardlinkExclude::CloudPlaceholder, None));
    }
    if flags.contains(NodeFlags::NOT_FOLLOWED)
        || tag.is_some()
        || attrs.contains(FileAttrs::REPARSE_POINT)
    {
        return Some((HardlinkExclude::ReparsePoint, None));
    }
    let owner = tree.link_owner(id).unwrap_or(id);
    let names = node_paths(table, ctx.root, owner);
    if let DenyDecision::Denied(r) = ctx.denylist.decide_names(&names) {
        return Some((HardlinkExclude::Denied, Some(r)));
    }
    if names
        .iter()
        .any(|p| ctx.sync_roots.containing(&p.folded()).is_some())
    {
        return Some((HardlinkExclude::SyncFolder, None));
    }
    if !representable(table, id) {
        return Some((HardlinkExclude::UnrepresentablePath, None));
    }
    if has_unsupported_name(table, id) {
        return Some((HardlinkExclude::UnsupportedName, None));
    }
    if attrs.contains(FileAttrs::ENCRYPTED) {
        return Some((HardlinkExclude::Encrypted, None));
    }
    if table.streams(id).is_some_and(|s| s.count > 0) {
        return Some((HardlinkExclude::AlternateStreams, None));
    }
    None
}

fn display(ctx: &ScanContext<'_>, id: NodeId) -> String {
    if (id.0 as usize) < ctx.tree.len() {
        path_of(ctx.tree, id).unwrap_or_default()
    } else {
        String::new()
    }
}

fn names_of(table: &crate::model::NodeTable, id: NodeId) -> u32 {
    let f = table.flags(id);
    if f.contains(NodeFlags::LINK_EXTRA) || f.contains(NodeFlags::HAS_EXTRA_NAMES) {
        return table.link_count(id).unwrap_or(2).max(2);
    }
    table.link_count(id).unwrap_or(1)
}

/// Resolves a selection into pairs and exclusions (see the [module docs](self)). Recycle Bin
/// fit is decided by [`preview_hardlink`].
pub fn select_hardlink(
    ctx: &ScanContext<'_>,
    sel: &HardlinkSelection,
) -> (Vec<HardlinkItem>, Vec<HardlinkExcluded>) {
    let tree = ctx.tree;
    let table = tree.table();
    let volume = tree.volume();
    let ntfs = volume.fs_id_stable && volume.fs_kind == crate::model::FsKind::Ntfs;
    let keeps: HashSet<u32> = sel.groups.iter().map(|g| g.keep).collect();
    let replaced: HashSet<u32> = sel
        .groups
        .iter()
        .flat_map(|g| g.replace.iter().copied())
        .collect();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut added_links: HashMap<NodeId, u32> = HashMap::new();
    let mut items = Vec::new();
    let mut excluded = Vec::new();

    for g in &sel.groups {
        let keep = NodeId(g.keep);
        for &r in &g.replace {
            let node = NodeId(r);
            let ex = |reason: HardlinkExclude, on_keep: bool, deny: Option<DenyReason>| {
                HardlinkExcluded {
                    keep: g.keep,
                    node: r,
                    keep_path: display(ctx, keep),
                    path: display(ctx, node),
                    reason,
                    on_keep,
                    deny,
                }
            };
            if r == g.keep {
                excluded.push(ex(HardlinkExclude::SameNode, false, None));
                continue;
            }
            if keeps.contains(&r) || replaced.contains(&g.keep) {
                excluded.push(ex(HardlinkExclude::KeepAlsoReplaced, false, None));
                continue;
            }
            if !seen.insert(r) {
                excluded.push(ex(HardlinkExclude::DuplicatePick, false, None));
                continue;
            }
            if let Some((reason, deny)) = file_gate(ctx, keep) {
                excluded.push(ex(reason, true, deny));
                continue;
            }
            if let Some((reason, deny)) = file_gate(ctx, node) {
                excluded.push(ex(reason, false, deny));
                continue;
            }
            if !ntfs {
                excluded.push(ex(HardlinkExclude::NotNtfs, false, None));
                continue;
            }
            let (ke, be) = (Expected::of(table, keep), Expected::of(table, node));
            let (Some(kid), Some(bid)) = (ke.fs_id, be.fs_id) else {
                excluded.push(ex(HardlinkExclude::FileIdUnknown, false, None));
                continue;
            };
            if kid == bid
                || tree.link_owner(node) == Some(keep)
                || tree.link_owner(keep) == Some(node)
            {
                excluded.push(ex(HardlinkExclude::AlreadyLinked, false, None));
                continue;
            }
            if ke.size != be.size {
                excluded.push(ex(HardlinkExclude::SizeDiffers, false, None));
                continue;
            }
            if be.size == 0 {
                excluded.push(ex(HardlinkExclude::Empty, false, None));
                continue;
            }
            if names_of(table, node) >= 2 {
                excluded.push(ex(HardlinkExclude::ReplaceHasLinks, false, None));
                continue;
            }
            let adding = added_links.entry(keep).or_insert(0);
            if names_of(table, keep).saturating_add(*adding) >= MAX_LINKS {
                excluded.push(ex(HardlinkExclude::LinkLimit, true, None));
                continue;
            }
            *adding += 1;
            items.push(HardlinkItem {
                keep,
                node,
                keep_path: display(ctx, keep),
                path: display(ctx, node),
                keep_canonical: node_path(table, ctx.root, keep),
                canonical: node_path(table, ctx.root, node),
                keep_expected: ke,
                expected: be,
                logical: tree.size(node, SizeMode::Logical),
                allocated: tree.size(node, SizeMode::Allocated),
                content_hash: g.content_hash.clone(),
            });
        }
    }
    (items, excluded)
}

// ---------------------------------------------------------------------------------------------
// Preview
// ---------------------------------------------------------------------------------------------

fn candidate(it: &HardlinkItem) -> RecycleCandidate {
    RecycleCandidate {
        volume: it.canonical.volume().to_owned(),
        size: it.logical,
        allocated: it.allocated,
        files: 1,
        subtree_rel_len: None,
    }
}

/// Computes the preview of `sel` (see the [module docs](self#preview-preview_hardlink)).
pub fn preview_hardlink(
    ctx: &ScanContext<'_>,
    sel: &HardlinkSelection,
    bin: &dyn RecycleBin,
    bulk: &BulkThresholds,
    dry_run: bool,
) -> HardlinkPreview {
    let (mut items, mut excluded) = select_hardlink(ctx, sel);
    if !items.is_empty() {
        let cands: Vec<RecycleCandidate> = items.iter().map(candidate).collect();
        let a = assess(bin, &cands);
        let mut keep_items = Vec::with_capacity(items.len());
        for (it, r) in items.into_iter().zip(a.items) {
            if r.is_recyclable() {
                keep_items.push(it);
            } else {
                excluded.push(HardlinkExcluded {
                    keep: it.keep.0,
                    node: it.node.0,
                    keep_path: it.keep_path,
                    path: it.path,
                    reason: HardlinkExclude::NotRecyclable,
                    on_keep: false,
                    deny: None,
                });
            }
        }
        items = keep_items;
    }
    let mut by_reason: BTreeMap<HardlinkExclude, u32> = BTreeMap::new();
    for e in &excluded {
        *by_reason.entry(e.reason).or_default() += 1;
    }
    let count = u32::try_from(items.len()).unwrap_or(u32::MAX);
    let logical = items.iter().fold(0u64, |a, i| a.saturating_add(i.logical));
    let freed = items
        .iter()
        .fold(0u64, |a, i| a.saturating_add(i.allocated));
    let sync_discovery_incomplete = !ctx.classification.discovery_warnings().is_empty();
    let mut warnings = Vec::new();
    if sync_discovery_incomplete {
        warnings.push(HardlinkWarning::SyncDiscoveryIncomplete);
    }
    if !items.is_empty() {
        warnings.extend(REQUIRED_WARNINGS);
        warnings.push(HardlinkWarning::AttributesReplaced);
        let table = ctx.tree.table();
        if items
            .iter()
            .any(|i| table.link_count(i.node).is_none() || table.link_count(i.keep).is_none())
        {
            warnings.push(HardlinkWarning::LinkCountsUnknown);
        }
    }
    let exceeded_count = u64::from(count) > bulk.count;
    let exceeded_bytes = logical > bulk.bytes;
    let bulk_c = (count > 0 && (exceeded_count || exceeded_bytes)).then(|| BulkConfirmation {
        expected: count.to_string(),
        files: count,
        logical,
        count_threshold: bulk.count,
        bytes_threshold: bulk.bytes,
        count_exceeded: exceeded_count,
        bytes_exceeded: exceeded_bytes,
    });
    HardlinkPreview {
        tree_nodes: ctx.tree.len(),
        volume_guid: ctx.tree.volume().guid.clone(),
        summary: HardlinkSummary {
            items: count,
            logical,
            freed,
            excluded: by_reason
                .into_iter()
                .map(|(reason, items)| HardlinkExcludeCount { reason, items })
                .collect(),
            warnings,
            bulk: bulk_c,
            dry_run,
            sync_discovery_incomplete,
        },
        items,
        excluded,
    }
}

// ---------------------------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------------------------

/// The platform hooks used by [`execute_hardlink`].
#[derive(Clone, Copy)]
pub struct HardlinkPlatform<'a> {
    /// Hardlink primitives.
    pub ops: &'a dyn HardlinkOps,
    /// The Recycle Bin (temporary copies; assessment).
    pub bin: &'a dyn RecycleBin,
    /// Attribute-only re-validation.
    pub fs: &'a dyn Revalidator,
    /// Free-space measurement.
    pub space: &'a dyn FreeSpace,
}

/// Checks the confirmations without doing anything (also enforced by [`execute_hardlink`]).
pub fn check_execute_hardlink(
    preview: &HardlinkPreview,
    opts: &ExecuteOptions,
) -> Result<(), ExecuteError> {
    check_bulk(
        preview.summary.bulk.as_ref(),
        opts.typed_confirmation.as_deref(),
    )?;
    if opts.permanent_delete.is_some() {
        return Err(ExecuteError::PermanentDeleteNotOffered);
    }
    if preview.summary.sync_discovery_incomplete && !(opts.dry_run || preview.summary.dry_run) {
        return Err(ExecuteError::SyncDiscoveryIncomplete);
    }
    Ok(())
}

fn action_item(
    id: NodeId,
    path: &str,
    canonical: &CanonicalPath,
    expected: Expected,
    verdict: Verdict,
) -> ActionItem {
    ActionItem {
        node: id,
        is_dir: false,
        path: path.to_owned(),
        canonical: canonical.clone(),
        verdict,
        logical: expected.size,
        allocated: 0,
        freed: 0,
        files: 1,
        dirs: 0,
        hardlinked: false,
        link_count_unknown: expected.link_count.is_none(),
        subtree_rel_len: None,
        expected,
    }
}

/// Maps a failed re-validation of the kept file to a skip reason.
fn keep_skip(c: SkipCode) -> String {
    match c {
        SkipCode::Missing => HardlinkRefusal::KeepMissing.code().to_owned(),
        SkipCode::Denied | SkipCode::HardlinkDenied | SkipCode::SyncFolder => c.code().to_owned(),
        _ => HardlinkRefusal::KeepChanged.code().to_owned(),
    }
}

enum Check {
    /// Passed; A's link count when re-validation checked all of its names.
    Pass(Option<u32>),
    Skip(String),
}

/// Re-validates A and B of one pair.
fn revalidate_pair(
    ctx: &ScanContext<'_>,
    it: &HardlinkItem,
    fs: &dyn Revalidator,
    cancel: &CancelToken,
) -> Result<Check, StopCause> {
    let cl = ctx.classification;
    let b = action_item(
        it.node,
        &it.path,
        &it.canonical,
        it.expected,
        cl.verdict(it.node),
    );
    let a = action_item(
        it.keep,
        &it.keep_path,
        &it.keep_canonical,
        it.keep_expected,
        cl.verdict(it.keep),
    );
    match revalidate_item(ctx, &b, fs, cancel) {
        Ok(()) => {}
        Err(RevalidationFailure::Skip(c)) => return Ok(Check::Skip(c.code().to_owned())),
        Err(RevalidationFailure::VolumeGone) => return Err(StopCause::VolumeGone),
        Err(RevalidationFailure::Cancelled) => return Err(StopCause::Cancelled),
    }
    match revalidate_item_observed(ctx, &a, fs, cancel) {
        Ok(o) => Ok(Check::Pass(o.link_count)),
        Err(RevalidationFailure::Skip(c)) => Ok(Check::Skip(keep_skip(c))),
        Err(RevalidationFailure::VolumeGone) => Err(StopCause::VolumeGone),
        Err(RevalidationFailure::Cancelled) => Err(StopCause::Cancelled),
    }
}

/// The display path of `name` in the folder of `path`.
fn sibling(path: &str, name: &str) -> String {
    match path.rfind(['\\', '/']) {
        Some(i) => format!("{}{name}", &path[..=i]),
        None => name.to_owned(),
    }
}

fn record_of(it: &HardlinkItem, serial: u64) -> Option<(HardlinkRecord, CanonicalPath)> {
    let name = it.canonical.file_name()?;
    let tname = temp_name(name, random_suffix());
    let temp_canonical = it.canonical.parent()?.join(&tname);
    Some((
        HardlinkRecord {
            keep_path: it.keep_path.clone(),
            keep_canonical: Some(canonical_string(&it.keep_canonical)),
            keep_fs_id: it.keep_expected.fs_id?,
            replace_fs_id: it.expected.fs_id?,
            volume_serial: serial,
            temp_path: sibling(&it.path, &tname),
            temp_canonical: Some(canonical_string(&temp_canonical)),
            size: it.logical,
            replace_modified: it.expected.modified,
            keep_modified: it.keep_expected.modified,
            content_hash: it.content_hash.clone(),
        },
        temp_canonical,
    ))
}

/// `true` if a replacement left B as a new name of A (A's link count grew by one).
fn links_added(o: &Outcome) -> bool {
    match o {
        Outcome::Succeeded { .. } => true,
        Outcome::Failed { message, .. } => {
            message.as_deref() == Some(crate::hardlink::failure::RECYCLE_UNCONFIRMED)
        }
        _ => false,
    }
}

fn progress_add(p: &mut ExecProgress, o: &Outcome) {
    match o {
        Outcome::Succeeded { .. } => p.succeeded += 1,
        Outcome::Simulated => p.simulated += 1,
        Outcome::Skipped { .. } => p.skipped += 1,
        Outcome::Failed { .. } => p.failed += 1,
        Outcome::NotRun { .. } => {}
    }
    p.done += 1;
}

fn result(it: &HardlinkItem, outcome: Outcome, journaled: bool) -> ItemResult {
    ItemResult {
        node: it.node.0,
        path: it.path.clone(),
        is_dir: false,
        action: ActionKind::HardlinkReplace,
        outcome,
        journaled,
        logical: it.logical,
        freed: it.allocated,
    }
}

/// Executes a hardlink preview (see the [module docs](self#execution-execute_hardlink)).
///
/// Returns `Err` only if nothing was executed (confirmations, stale preview, or the journal
/// could not record the operation start). `progress` is called before the first and after
/// every batch.
pub fn execute_hardlink(
    ctx: &ScanContext<'_>,
    preview: &HardlinkPreview,
    opts: &ExecuteOptions,
    platform: HardlinkPlatform<'_>,
    journal: &dyn ActionJournal,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(&ExecProgress),
) -> Result<ExecutionReport, ExecuteError> {
    if !preview.matches(ctx) {
        return Err(ExecuteError::StalePreview);
    }
    check_execute_hardlink(preview, opts)?;
    let dry_run = opts.dry_run || preview.summary.dry_run;
    if !dry_run && !ctx.classification.discovery_warnings().is_empty() {
        return Err(ExecuteError::SyncDiscoveryIncomplete);
    }
    let volume = ctx.tree.volume();
    let serial = volume.serial;
    let total = preview.items.len();
    let mut p = ExecProgress {
        batch: 0,
        batches: u32::try_from(total.div_ceil(HARDLINK_BATCH)).unwrap_or(u32::MAX),
        done: 0,
        total: u32::try_from(total).unwrap_or(u32::MAX),
        succeeded: 0,
        simulated: 0,
        skipped: 0,
        failed: 0,
    };
    if total == 0 {
        return Ok(finish_items(
            Vec::new(),
            ActionKind::HardlinkReplace,
            None,
            dry_run,
            None,
            true,
            ExecStatus::NothingToDo,
            Vec::new(),
        ));
    }

    let root_path = path_of(ctx.tree, ctx.tree.root()).unwrap_or_default();
    let before = platform.space.free_bytes(Path::new(&root_path));
    let mut op = journal.begin(ActionKind::HardlinkReplace, dry_run)?;
    progress(&p);

    let mut results: Vec<ItemResult> = Vec::with_capacity(total);
    let mut stop: Option<StopCause> = None;
    let mut outstanding = false;
    for batch in preview.items.chunks(HARDLINK_BATCH) {
        let not_run = |results: &mut Vec<ItemResult>, p: &mut ExecProgress, s: StopCause| {
            for it in batch {
                let o = Outcome::NotRun {
                    reason: s.not_run(),
                };
                progress_add(p, &o);
                results.push(result(it, o, false));
            }
        };
        if stop.is_none() && cancel.is_cancelled() {
            stop = Some(StopCause::Cancelled);
        }
        if let Some(s) = stop {
            not_run(&mut results, &mut p, s);
            continue;
        }

        // 1. Re-validation of both files of every pair, right before the batch.
        let mut checks: Vec<Check> = Vec::with_capacity(batch.len());
        for it in batch {
            match revalidate_pair(ctx, it, platform.fs, cancel) {
                Ok(c) => checks.push(c),
                Err(s) => {
                    stop = Some(s);
                    break;
                }
            }
        }
        if let Some(s) = stop {
            not_run(&mut results, &mut p, s);
            continue;
        }
        // The Recycle Bin may have filled up since the preview.
        let pass: Vec<usize> = (0..batch.len())
            .filter(|&k| matches!(checks[k], Check::Pass(_)))
            .collect();
        if !pass.is_empty() {
            let cands: Vec<RecycleCandidate> = pass.iter().map(|&k| candidate(&batch[k])).collect();
            for (&k, r) in pass.iter().zip(assess(platform.bin, &cands).items) {
                if !r.is_recyclable() {
                    checks[k] = Check::Skip(SkipCode::NotRecyclable.code().to_owned());
                }
            }
        }

        // 2. Write-ahead intents with the records (temporary names chosen here).
        let mut temps: Vec<Option<CanonicalPath>> = Vec::with_capacity(batch.len());
        let intents: Vec<IntentItem> = batch
            .iter()
            .zip(checks.iter_mut())
            .map(|(it, check)| {
                let rec = record_of(it, serial);
                if rec.is_none() && matches!(check, Check::Pass(_)) {
                    *check = Check::Skip(SkipCode::IdentityUnknown.code().to_owned());
                }
                let (record, temp) = match rec {
                    Some((r, t)) => (Some(r), Some(t)),
                    None => (None, None),
                };
                temps.push(temp);
                IntentItem {
                    action: ActionKind::HardlinkReplace,
                    path: it.path.clone(),
                    canonical: Some(canonical_string(&it.canonical)),
                    size: it.logical,
                    fs_id: it.expected.fs_id,
                    volume_serial: Some(serial),
                    related: Some(it.keep_path.clone()),
                    unpin: None,
                    hardlink: record,
                }
            })
            .collect();
        let pending = match journal.write_intents(&mut op, intents) {
            Ok(b) => b,
            Err(_) => {
                stop = Some(StopCause::JournalFailed);
                not_run(&mut results, &mut p, StopCause::JournalFailed);
                continue;
            }
        };

        // 3. Replace what passed, with the durable records.
        let first = pending.first_item();
        let mut outcomes: Vec<Outcome> = Vec::with_capacity(batch.len());
        // Links added to each kept file in this batch (after its names were re-validated).
        let mut added: HashMap<NodeId, u32> = HashMap::new();
        for (k, (it, check)) in batch.iter().zip(&checks).enumerate() {
            let o = match check {
                Check::Skip(code) => Outcome::Skipped {
                    reason: code.clone(),
                },
                Check::Pass(_) if dry_run => Outcome::Simulated,
                Check::Pass(_) if stop.is_some() || cancel.is_cancelled() => {
                    let s = stop.unwrap_or(StopCause::Cancelled);
                    stop = Some(s);
                    Outcome::NotRun {
                        reason: s.not_run(),
                    }
                }
                Check::Pass(keep_links) => {
                    let item = &pending.items()[k];
                    let keep_links = keep_links
                        .map(|n| n.saturating_add(added.get(&it.keep).copied().unwrap_or(0)));
                    match (&item.hardlink, &temps[k]) {
                        (Some(record), Some(temp_canonical)) => {
                            let expect = PairExpect {
                                keep: FileExpect {
                                    path: record.keep_path.clone(),
                                    canonical: it.keep_canonical.clone(),
                                    expected: it.keep_expected,
                                },
                                replace: FileExpect {
                                    path: item.path.clone(),
                                    canonical: it.canonical.clone(),
                                    expected: it.expected,
                                },
                                volume_serial: serial,
                                keep_links,
                            };
                            let job = ReplaceJob {
                                expect: &expect,
                                record,
                                temp_canonical: temp_canonical.clone(),
                            };
                            let index = first + u32::try_from(k).unwrap_or(u32::MAX);
                            let mut step =
                                |s: HardlinkStep| journal.hardlink_step(&op, index, s).is_ok();
                            let r =
                                replace_one(platform.ops, platform.bin, &job, &mut step, cancel);
                            if links_added(&r.outcome) {
                                *added.entry(it.keep).or_insert(0) += 1;
                            }
                            if let Some(s) = r.stop {
                                stop = Some(match s {
                                    ReplaceStop::Journal => StopCause::JournalFailed,
                                    ReplaceStop::VolumeGone => StopCause::VolumeGone,
                                    ReplaceStop::Refused => StopCause::Refused,
                                    ReplaceStop::Executor(code) => {
                                        StopCause::ExecutorFailed { code }
                                    }
                                });
                            }
                            with_failure_message(r.outcome)
                        }
                        _ => Outcome::Skipped {
                            reason: SkipCode::IdentityUnknown.code().into(),
                        },
                    }
                }
            };
            outcomes.push(o);
        }

        // 4. Results.
        let journaled = match journal.write_results(&mut op, pending, outcomes.clone()) {
            Ok(()) => true,
            Err(_) => {
                outstanding = true;
                stop = Some(StopCause::JournalFailed);
                false
            }
        };
        for (it, o) in batch.iter().zip(outcomes) {
            progress_add(&mut p, &o);
            results.push(result(it, o, journaled));
        }
        p.batch += 1;
        progress(&p);
    }

    let status = stop.map_or(ExecStatus::Completed, |s| match s {
        StopCause::Cancelled => ExecStatus::Cancelled,
        _ => ExecStatus::Aborted,
    });
    let id = op.id().clone();
    let journal_complete = if outstanding {
        drop(op);
        false
    } else {
        journal
            .end(op, stop.map_or(EndStatus::Completed, StopCause::end_status))
            .is_ok()
    };
    let after = platform.space.free_bytes(Path::new(&root_path));
    let space = vec![SpaceChange {
        volume: ctx.root.volume().to_owned(),
        mount_path: (!root_path.is_empty()).then_some(root_path),
        before,
        after,
    }];
    Ok(finish_items(
        results,
        ActionKind::HardlinkReplace,
        Some(id),
        dry_run,
        stop,
        journal_complete,
        status,
        space,
    ))
}

// ---------------------------------------------------------------------------------------------
// Undo
// ---------------------------------------------------------------------------------------------

/// Undo items per journal batch.
const UNDO_BATCH: usize = 50;

/// Result of undoing one replacement.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum HardlinkUndoStatus {
    /// B is an independent file again, with its content from before the replacement.
    Undone,
    /// Dry run: would have been undone (nothing changed).
    Simulated,
    /// Left unchanged (`reason`: `notInRecycleBin`, `linkedFileChanged`, `replaceChanged`,
    /// `missing`, `tempOccupied`, `lastLink`, …; UI key `hardlink.undo.<reason>`).
    Refused {
        /// Skip code.
        reason: String,
    },
    /// An OS call failed (anything half-done is completed by the recovery).
    Failed {
        /// OS error code.
        code: u32,
    },
    /// Not a replaced item of this operation, or already undone.
    NotUndoable,
    /// Not attempted: the journal failed before it.
    NotRun,
}

/// Per-item result of [`undo_hardlinks`].
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkUndoItem {
    /// Index of the item in the replacement operation.
    pub index: u32,
    /// Path of the replaced file.
    pub path: String,
    /// Size.
    pub size: u64,
    /// What happened.
    pub status: HardlinkUndoStatus,
}

/// Result of [`undo_hardlinks`].
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkUndoReport {
    /// The `hardlinkUndo` operation written to the journal (`None` if nothing was attempted).
    pub undo_operation: Option<OperationId>,
    /// Dry run.
    pub dry_run: bool,
    /// One entry per requested item, in item order.
    pub items: Vec<HardlinkUndoItem>,
    /// Writing the journal failed part-way; later items were not attempted.
    pub journal_error: bool,
}

/// Why [`undo_hardlinks`] did not start.
#[derive(Debug, thiserror::Error)]
pub enum HardlinkUndoError {
    /// Unknown operation.
    #[error("unknown operation")]
    UnknownOperation,
    /// A real run needs the platform primitives.
    #[error("platform unavailable")]
    Unavailable,
    /// The journal could not record the undo operation.
    #[error("journal: {0}")]
    Journal(#[from] crate::journal::JournalError),
}

/// Where restored temporary files may not land.
#[derive(Clone, Copy)]
pub struct UndoGuards<'a> {
    /// The system denylist.
    pub denylist: &'a Denylist,
    /// Detected sync folders.
    pub sync_roots: &'a SyncRoots,
}

/// Undoes replacements of operation `op` (`selection`: item indices; `None`: every undoable
/// item); see [`undo_one`](crate::hardlink::undo_one). Write-ahead: a `hardlinkUndo`
/// operation, intents (with the record and `related` = `<op>#<item>`) flushed per batch, step
/// lines before each step, results. Dry runs journal `simulated` and change nothing. `ops`
/// and `bin` may be `None` only for a dry run.
#[allow(clippy::too_many_arguments)]
pub fn undo_hardlinks(
    index: &JournalIndex,
    journal: &dyn ActionJournal,
    ops: Option<&dyn HardlinkOps>,
    bin: Option<&dyn RecycleBin>,
    op: &OperationId,
    selection: Option<&[u32]>,
    dry_run: bool,
    guards: UndoGuards<'_>,
) -> Result<HardlinkUndoReport, HardlinkUndoError> {
    let entry = index
        .operation(op)
        .ok_or(HardlinkUndoError::UnknownOperation)?;
    let candidates = index.hardlink_undo_candidates(op);
    let wanted: Vec<u32> = match selection {
        Some(ids) => {
            let mut v = ids.to_vec();
            v.sort_unstable();
            v.dedup();
            v
        }
        None => candidates.iter().map(|c| c.index).collect(),
    };
    let mut items: Vec<HardlinkUndoItem> = Vec::new();
    let mut runnable = Vec::new();
    for idx in wanted {
        if let Some(c) = candidates.iter().find(|c| c.index == idx) {
            runnable.push(c);
        } else if let Some(i) = entry.items.iter().find(|i| i.index == idx) {
            items.push(HardlinkUndoItem {
                index: idx,
                path: i.intent.path.clone(),
                size: i.intent.size,
                status: HardlinkUndoStatus::NotUndoable,
            });
        }
    }
    let mut report = HardlinkUndoReport {
        undo_operation: None,
        dry_run,
        items: Vec::new(),
        journal_error: false,
    };
    if !runnable.is_empty() {
        let platform = match (ops, bin) {
            (Some(o), Some(b)) => Some((o, b)),
            _ if dry_run => None,
            _ => return Err(HardlinkUndoError::Unavailable),
        };
        let mut handle = journal.begin(ActionKind::HardlinkUndo, dry_run)?;
        report.undo_operation = Some(handle.id().clone());
        let mut stopped = false;
        for chunk in runnable.chunks(UNDO_BATCH) {
            let row = |c: &crate::journal::HardlinkUndoCandidate, status| HardlinkUndoItem {
                index: c.index,
                path: c.path.clone(),
                size: c.size,
                status,
            };
            if stopped {
                items.extend(chunk.iter().map(|c| row(c, HardlinkUndoStatus::NotRun)));
                continue;
            }
            let intents: Vec<IntentItem> = chunk
                .iter()
                .map(|c| IntentItem {
                    action: ActionKind::HardlinkUndo,
                    path: c.path.clone(),
                    canonical: c.canonical.clone(),
                    size: c.size,
                    fs_id: Some(c.record.replace_fs_id),
                    volume_serial: Some(c.record.volume_serial),
                    related: Some(item_ref(&c.op, c.index)),
                    unpin: None,
                    hardlink: Some(c.record.clone()),
                })
                .collect();
            let batch = match journal.write_intents(&mut handle, intents) {
                Ok(b) => b,
                Err(_) => {
                    stopped = true;
                    report.journal_error = true;
                    items.extend(chunk.iter().map(|c| row(c, HardlinkUndoStatus::NotRun)));
                    continue;
                }
            };
            let first = batch.first_item();
            let mut outcomes = Vec::with_capacity(chunk.len());
            for (k, c) in chunk.iter().enumerate() {
                let (o, status) = match platform {
                    None => (Outcome::Simulated, HardlinkUndoStatus::Simulated),
                    Some(_) if stopped => (
                        Outcome::NotRun {
                            reason: NotRunReason::Aborted,
                        },
                        HardlinkUndoStatus::NotRun,
                    ),
                    Some((ops, bin)) => {
                        let temp_canonical = c.record.temp_canonical.clone();
                        let check = RestoreCheck {
                            canonical: temp_canonical.as_deref(),
                            denylist: guards.denylist,
                            sync_roots: guards.sync_roots,
                        };
                        let index = first + u32::try_from(k).unwrap_or(u32::MAX);
                        let mut journal_ok = true;
                        let mut step = |s: HardlinkStep| {
                            let ok = journal.hardlink_step(&handle, index, s).is_ok();
                            journal_ok &= ok;
                            ok
                        };
                        let o = undo_one(
                            ops,
                            bin,
                            &c.record,
                            Path::new(&batch.items()[k].path),
                            &c.recycle_id,
                            &check,
                            &mut step,
                        );
                        if !journal_ok {
                            stopped = true;
                            report.journal_error = true;
                        }
                        let status = match &o {
                            Outcome::Succeeded { .. } => HardlinkUndoStatus::Undone,
                            Outcome::Skipped { reason } => HardlinkUndoStatus::Refused {
                                reason: reason.clone(),
                            },
                            Outcome::Failed { code, .. } => {
                                HardlinkUndoStatus::Failed { code: *code }
                            }
                            Outcome::NotRun { .. } => HardlinkUndoStatus::NotRun,
                            Outcome::Simulated => HardlinkUndoStatus::Simulated,
                        };
                        (o, status)
                    }
                };
                outcomes.push(o);
                items.push(row(c, status));
            }
            if journal.write_results(&mut handle, batch, outcomes).is_err() {
                stopped = true;
                report.journal_error = true;
            }
        }
        let status = if stopped {
            EndStatus::Aborted
        } else {
            EndStatus::Completed
        };
        if journal.end(handle, status).is_err() {
            report.journal_error = true;
        }
    }
    items.sort_by_key(|i| i.index);
    report.items = items;
    Ok(report)
}

// ---------------------------------------------------------------------------------------------
// Recovery
// ---------------------------------------------------------------------------------------------

/// What the recovery did for one item.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardlinkRecoveryResult {
    /// Operation of the item.
    pub op: OperationId,
    /// Item index.
    pub index: u32,
    /// `hardlinkReplace` or `hardlinkUndo`.
    pub action: ActionKind,
    /// The replaced file's path.
    pub path: String,
    /// The temporary name that holds (or held) the replaced file's original data: where to
    /// look for it by hand when the state is unresolved.
    pub temp_path: String,
    /// What was found and done.
    pub state: RecoveryState,
    /// The state was recorded in the journal.
    pub journaled: bool,
}

/// Recovers every interrupted hardlink item of `index`
/// ([`JournalIndex::hardlink_recovery_candidates`]) with
/// [`recover`](crate::hardlink::recover) and journals each final state. Never deletes data.
/// Must not run while a hardlink operation or undo is running (the app holds its execution
/// gate).
pub fn recover_hardlinks(
    index: &JournalIndex,
    journal: &dyn ActionJournal,
    ops: &dyn HardlinkOps,
) -> Vec<HardlinkRecoveryResult> {
    index
        .hardlink_recovery_candidates()
        .into_iter()
        .map(|c: HardlinkRecoveryCandidate| {
            let state = recover(ops, &c.record, &PathBuf::from(&c.path));
            let journaled = journal.hardlink_recovery(&c.op, c.index, &state).is_ok();
            HardlinkRecoveryResult {
                op: c.op,
                index: c.index,
                action: c.action,
                path: c.path,
                temp_path: c.record.temp_path,
                state,
                journaled,
            }
        })
        .collect()
}
