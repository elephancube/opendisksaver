//! Preview (§10.1 step 2); see the [module docs](super#2-preview-preview-preview).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::ScanContext;
use super::select::{ActionItem, ExcludeReason, Excluded, Selection, select};
use crate::cloud::SyncRootSource;
use crate::query::{MAX_PAGE, Page};
use crate::recycle::{
    NotRecyclableReason, Recyclability, RecycleBin, RecycleCandidate, VolumeSummary, assess,
};
use crate::settings::BulkThresholds;
use crate::verdict::Verdict;

/// Preview inputs besides the selection.
#[derive(Debug, Clone, Copy)]
pub struct PreviewOptions<'a> {
    /// Typed-confirmation thresholds (settings).
    pub bulk: &'a BulkThresholds,
    /// Effective dry-run at preview time.
    pub dry_run: bool,
}

/// One accepted item with its Recycle Bin assessment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedItem {
    /// The item.
    pub item: ActionItem,
    /// Whether it would go to the Recycle Bin (assessed at preview time; re-assessed per batch).
    pub recyclability: Recyclability,
}

/// Non-recyclable items for one reason.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotRecyclableCount {
    /// Reason.
    pub reason: NotRecyclableReason,
    /// Items.
    pub items: u32,
    /// Logical bytes.
    pub logical: u64,
}

/// Excluded selections for one reason.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExcludeCount {
    /// Reason.
    pub reason: ExcludeReason,
    /// Selections.
    pub items: u32,
}

/// The operation exceeds a bulk threshold: the user must type [`Self::expected`].
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkConfirmation {
    /// The text to type: the file count, in plain digits.
    pub expected: String,
    /// Files of the operation (folders count their files).
    pub files: u32,
    /// Logical bytes of the operation.
    pub logical: u64,
    /// Count threshold from the settings.
    pub count_threshold: u64,
    /// Byte threshold from the settings.
    pub bytes_threshold: u64,
    /// `files > count_threshold`.
    pub count_exceeded: bool,
    /// `logical > bytes_threshold`.
    pub bytes_exceeded: bool,
}

/// Something the user must know before executing.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum PreviewWarning {
    /// Dry run: nothing will be changed, outcomes are only recorded.
    DryRun,
    /// Space is freed only when the Recycle Bin is emptied.
    RecycleFreesAfterEmptying,
    /// Items that would not go to the Recycle Bin (not counting overflow): skipped unless the
    /// user allows permanent deletion.
    NotRecyclable {
        /// Items.
        items: u32,
        /// Logical bytes.
        logical: u64,
    },
    /// Items that would overflow the Recycle Bin (older bin items would be purged): skipped
    /// unless the user allows permanent deletion.
    Overflow {
        /// Items.
        items: u32,
        /// Logical bytes.
        logical: u64,
    },
    /// Permanent deletion is offered; it cannot be undone.
    PermanentDeleteIrreversible,
    /// Items that are (or contain) files with several hardlink names: removing one name frees
    /// nothing.
    Hardlinks {
        /// Items.
        items: u32,
    },
    /// The scan did not record link counts (standard scan): hardlinks are checked right
    /// before execution, and freed bytes may be lower.
    LinkCountsUnknown,
    /// Folder-only scan: individual files cannot be acted on.
    FolderOnlyScan,
    /// Selections inside sync folders were excluded (deleting there deletes from the cloud).
    SyncItemsExcluded {
        /// Selections.
        items: u32,
    },
    /// `Review` / `Unclassified` items picked by hand are included.
    ManualPicks {
        /// Items.
        items: u32,
    },
    /// Nothing of the selection can be acted on.
    NothingToAct,
    /// Some sync-folder sources could not be read, so a sync folder may have been missed
    /// (deleting there would delete from the cloud): execution is blocked; only a dry run is
    /// possible.
    SyncDiscoveryIncomplete {
        /// The sources that could not be read.
        sources: Vec<SyncRootSource>,
    },
    /// Make online-only: nothing of the selection can be made online-only.
    NothingToMakeOnlineOnly,
    /// Make online-only: the cloud service frees the space after unpinning, which can take a
    /// while; files open in another program are freed after they are closed. Nothing is
    /// deleted: opening a file downloads it again.
    ProviderFreesLater,
    /// Make online-only: files already unpinned before (Dropbox marks every file so by
    /// default). Unpinning changes nothing for them; the cloud service frees them on its own
    /// schedule, so they are not counted in the expected space.
    AlreadyUnpinned {
        /// Files.
        items: u32,
        /// Allocated bytes.
        allocated: u64,
    },
    /// Make online-only: pinned files ("always keep on this device") are included because
    /// the user opted in; they will no longer be kept on this device.
    PinnedIncluded {
        /// Files.
        items: u32,
        /// Allocated bytes.
        allocated: u64,
    },
}

/// Aggregates of a preview for the UI.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSummary {
    /// Effective dry-run at preview time.
    pub dry_run: bool,
    /// Accepted items.
    pub items: u32,
    /// Files in them (folders count their files).
    pub files: u32,
    /// Folders in them (folder items and the folders below them).
    pub dirs: u32,
    /// Logical bytes.
    pub logical: u64,
    /// Allocated bytes.
    pub allocated: u64,
    /// Items that would go to the Recycle Bin.
    pub recyclable_items: u32,
    /// Their logical bytes.
    pub recyclable_logical: u64,
    /// Bytes freed once the Recycle Bin is emptied (allocated; files with several names count
    /// 0).
    pub freed_when_emptied: u64,
    /// Items that would not go to the Recycle Bin (overflow included).
    pub not_recyclable_items: u32,
    /// Their logical bytes.
    pub not_recyclable_logical: u64,
    /// Bytes those would free if deleted permanently.
    pub freed_if_deleted_permanently: u64,
    /// Non-recyclable items by reason.
    pub not_recyclable_by_reason: Vec<NotRecyclableCount>,
    /// Selections covered by a selected folder or picked twice.
    pub merged: u32,
    /// Selections excluded.
    pub excluded: u32,
    /// Excluded selections by reason.
    pub excluded_by_reason: Vec<ExcludeCount>,
    /// Per-volume Recycle Bin summary.
    pub volumes: Vec<VolumeSummary>,
    /// Warnings, most important first.
    pub warnings: Vec<PreviewWarning>,
    /// Set when a typed confirmation is required.
    pub bulk: Option<BulkConfirmation>,
    /// "Delete permanently" may be chosen (some items are not recyclable).
    pub permanent_delete_offered: bool,
    /// Items that are or contain multi-name files.
    pub hardlinked_items: u32,
    /// `Review` / `Unclassified` items picked by hand.
    pub manual_review_items: u32,
    /// Sync-folder discovery was incomplete: only a dry run may execute
    /// ([`PreviewWarning::SyncDiscoveryIncomplete`]).
    pub sync_discovery_incomplete: bool,
}

/// One accepted item for the UI.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRow {
    /// Node id.
    pub node: u32,
    /// Display path.
    pub path: String,
    /// Folder item.
    pub is_dir: bool,
    /// Verdict of the node.
    pub verdict: Verdict,
    /// Logical bytes.
    pub logical: u64,
    /// Allocated bytes.
    pub allocated: u64,
    /// Bytes freed once the bin is emptied.
    pub freed: u64,
    /// Files.
    pub files: u32,
    /// Recycle Bin assessment.
    pub recyclability: Recyclability,
    /// Is or contains a multi-name file.
    pub hardlinked: bool,
}

/// Which accepted items to page.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PreviewFilter {
    /// All accepted items.
    All,
    /// Items that would go to the Recycle Bin.
    Recyclable,
    /// Items that would not.
    NotRecyclable,
}

/// A computed preview: the full item list (kept in Rust) and its summary.
#[derive(Debug, Clone)]
pub struct Preview {
    pub(super) tree_nodes: usize,
    pub(super) volume_guid: String,
    /// Accepted items in node order.
    pub items: Vec<PlannedItem>,
    /// Excluded selections in node order.
    pub excluded: Vec<Excluded>,
    /// Aggregates.
    pub summary: PreviewSummary,
}

pub(super) fn page<T: Clone>(all: impl Iterator<Item = T>, offset: u32, limit: u32) -> Page<T> {
    let all: Vec<T> = all.collect();
    let total = all.len();
    let start = (offset as usize).min(total);
    let end = start
        .saturating_add(limit.min(MAX_PAGE) as usize)
        .min(total);
    Page {
        items: all[start..end].to_vec(),
        total: u32::try_from(total).unwrap_or(u32::MAX),
        offset,
    }
}

impl Preview {
    /// A page of accepted items (`limit` clamped to [`MAX_PAGE`]).
    pub fn rows(&self, filter: PreviewFilter, offset: u32, limit: u32) -> Page<PreviewRow> {
        let it = self
            .items
            .iter()
            .filter(|p| match filter {
                PreviewFilter::All => true,
                PreviewFilter::Recyclable => p.recyclability.is_recyclable(),
                PreviewFilter::NotRecyclable => !p.recyclability.is_recyclable(),
            })
            .map(|p| PreviewRow {
                node: p.item.node.0,
                path: p.item.path.clone(),
                is_dir: p.item.is_dir,
                verdict: p.item.verdict,
                logical: p.item.logical,
                allocated: p.item.allocated,
                freed: p.item.freed,
                files: p.item.files,
                recyclability: p.recyclability,
                hardlinked: p.item.hardlinked,
            });
        page(it, offset, limit)
    }

    /// A page of excluded selections (`limit` clamped to [`MAX_PAGE`]).
    pub fn excluded_page(&self, offset: u32, limit: u32) -> Page<Excluded> {
        page(self.excluded.iter().cloned(), offset, limit)
    }

    /// `true` if `ctx` is the scan this preview was computed for (same node count and volume).
    pub fn matches(&self, ctx: &ScanContext<'_>) -> bool {
        self.tree_nodes == ctx.tree.len() && self.volume_guid == ctx.tree.volume().guid
    }
}

/// Normalizes a typed confirmation for comparison: whitespace and digit-group separators
/// (`,` `.` `_` `'`) removed, full-width digits mapped to ASCII.
pub fn normalize_confirmation(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, ',' | '.' | '_' | '\'' | '，' | '．'))
        .map(|c| match c {
            '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
            other => other,
        })
        .collect()
}

/// Computes the preview of `sel`: selection gates, sizes, Recycle Bin assessment, warnings
/// and the bulk-confirmation requirement.
pub fn preview(
    ctx: &ScanContext<'_>,
    sel: &Selection,
    bin: &dyn RecycleBin,
    opts: PreviewOptions<'_>,
) -> Preview {
    let chosen = select(ctx, sel);
    let candidates: Vec<RecycleCandidate> =
        chosen.items.iter().map(super::execute::candidate).collect();
    let assessment = assess(bin, &candidates);

    let mut s = PreviewSummary {
        dry_run: opts.dry_run,
        items: 0,
        files: 0,
        dirs: 0,
        logical: 0,
        allocated: 0,
        recyclable_items: 0,
        recyclable_logical: 0,
        freed_when_emptied: 0,
        not_recyclable_items: 0,
        not_recyclable_logical: 0,
        freed_if_deleted_permanently: 0,
        not_recyclable_by_reason: Vec::new(),
        merged: chosen.merged,
        excluded: u32::try_from(chosen.excluded.len()).unwrap_or(u32::MAX),
        excluded_by_reason: Vec::new(),
        volumes: assessment.volumes,
        warnings: Vec::new(),
        bulk: None,
        permanent_delete_offered: false,
        hardlinked_items: 0,
        manual_review_items: 0,
        sync_discovery_incomplete: !ctx.classification.discovery_warnings().is_empty(),
    };
    let mut by_reason: BTreeMap<NotRecyclableReasonKey, (u32, u64)> = BTreeMap::new();
    let mut link_unknown = false;
    let items: Vec<PlannedItem> = chosen
        .items
        .into_iter()
        .zip(assessment.items)
        .map(|(item, recyclability)| {
            s.items += 1;
            s.files = s.files.saturating_add(item.files);
            s.dirs = s
                .dirs
                .saturating_add(item.dirs)
                .saturating_add(u32::from(item.is_dir));
            s.logical = s.logical.saturating_add(item.logical);
            s.allocated = s.allocated.saturating_add(item.allocated);
            match recyclability {
                Recyclability::Recyclable => {
                    s.recyclable_items += 1;
                    s.recyclable_logical = s.recyclable_logical.saturating_add(item.logical);
                    s.freed_when_emptied = s.freed_when_emptied.saturating_add(item.freed);
                }
                Recyclability::NotRecyclable(r) => {
                    s.not_recyclable_items += 1;
                    s.not_recyclable_logical =
                        s.not_recyclable_logical.saturating_add(item.logical);
                    s.freed_if_deleted_permanently =
                        s.freed_if_deleted_permanently.saturating_add(item.freed);
                    let e = by_reason.entry(NotRecyclableReasonKey(r)).or_default();
                    e.0 += 1;
                    e.1 = e.1.saturating_add(item.logical);
                }
            }
            if item.hardlinked {
                s.hardlinked_items += 1;
            }
            if matches!(item.verdict, Verdict::Review | Verdict::Unclassified) {
                s.manual_review_items += 1;
            }
            link_unknown |= item.link_count_unknown;
            PlannedItem {
                item,
                recyclability,
            }
        })
        .collect();
    s.not_recyclable_by_reason = by_reason
        .into_iter()
        .map(|(k, (items, logical))| NotRecyclableCount {
            reason: k.0,
            items,
            logical,
        })
        .collect();
    let mut excl: BTreeMap<ExcludeReason, u32> = BTreeMap::new();
    let mut sync_excluded = 0u32;
    for e in &chosen.excluded {
        *excl.entry(e.reason).or_default() += 1;
        let sync = e.reason == ExcludeReason::SyncFolder
            || e.blocker
                .as_ref()
                .is_some_and(|b| b.reason == ExcludeReason::SyncFolder);
        if sync {
            sync_excluded += 1;
        }
    }
    s.excluded_by_reason = excl
        .into_iter()
        .map(|(reason, items)| ExcludeCount { reason, items })
        .collect();
    s.permanent_delete_offered = s.not_recyclable_items > 0;

    let exceeded_count = u64::from(s.files) > opts.bulk.count;
    let exceeded_bytes = s.logical > opts.bulk.bytes;
    if s.items > 0 && (exceeded_count || exceeded_bytes) {
        s.bulk = Some(BulkConfirmation {
            expected: s.files.to_string(),
            files: s.files,
            logical: s.logical,
            count_threshold: opts.bulk.count,
            bytes_threshold: opts.bulk.bytes,
            count_exceeded: exceeded_count,
            bytes_exceeded: exceeded_bytes,
        });
    }

    let w = &mut s.warnings;
    if s.sync_discovery_incomplete {
        let mut sources: Vec<SyncRootSource> = Vec::new();
        for d in ctx.classification.discovery_warnings() {
            if !sources.contains(&d.source) {
                sources.push(d.source);
            }
        }
        w.push(PreviewWarning::SyncDiscoveryIncomplete { sources });
    }
    if opts.dry_run {
        w.push(PreviewWarning::DryRun);
    }
    if s.items == 0 {
        w.push(PreviewWarning::NothingToAct);
    }
    let (mut over_items, mut over_bytes, mut other_items, mut other_bytes) =
        (0u32, 0u64, 0u32, 0u64);
    for c in &s.not_recyclable_by_reason {
        if c.reason == NotRecyclableReason::Overflow {
            over_items += c.items;
            over_bytes = over_bytes.saturating_add(c.logical);
        } else {
            other_items += c.items;
            other_bytes = other_bytes.saturating_add(c.logical);
        }
    }
    if other_items > 0 {
        w.push(PreviewWarning::NotRecyclable {
            items: other_items,
            logical: other_bytes,
        });
    }
    if over_items > 0 {
        w.push(PreviewWarning::Overflow {
            items: over_items,
            logical: over_bytes,
        });
    }
    if s.permanent_delete_offered {
        w.push(PreviewWarning::PermanentDeleteIrreversible);
    }
    if sync_excluded > 0 {
        w.push(PreviewWarning::SyncItemsExcluded {
            items: sync_excluded,
        });
    }
    if s.hardlinked_items > 0 {
        w.push(PreviewWarning::Hardlinks {
            items: s.hardlinked_items,
        });
    }
    if link_unknown {
        w.push(PreviewWarning::LinkCountsUnknown);
    }
    if s.manual_review_items > 0 {
        w.push(PreviewWarning::ManualPicks {
            items: s.manual_review_items,
        });
    }
    if ctx.tree.is_folder_only() {
        w.push(PreviewWarning::FolderOnlyScan);
    }
    if s.recyclable_items > 0 {
        w.push(PreviewWarning::RecycleFreesAfterEmptying);
    }

    Preview {
        tree_nodes: ctx.tree.len(),
        volume_guid: ctx.tree.volume().guid.clone(),
        items,
        excluded: chosen.excluded,
        summary: s,
    }
}

/// Orders [`NotRecyclableReason`]s by declaration order for stable output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NotRecyclableReasonKey(NotRecyclableReason);

impl NotRecyclableReasonKey {
    fn rank(self) -> u8 {
        use NotRecyclableReason as R;
        match self.0 {
            R::Network => 0,
            R::Removable => 1,
            R::UnsupportedDrive => 2,
            R::NukeOnDelete => 3,
            R::PathTooLong => 4,
            R::CapacityUnknown => 5,
            R::TooLarge => 6,
            R::UsageUnknown => 7,
            R::Overflow => 8,
        }
    }
}

impl PartialOrd for NotRecyclableReasonKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for NotRecyclableReasonKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank().cmp(&other.rank())
    }
}
