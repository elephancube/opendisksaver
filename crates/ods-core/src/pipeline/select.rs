//! Selection (§10.1 step 1): resolves the user's picks into action items, applying the gates
//! of the [module docs](super#1-selection-selection).

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::ScanContext;
use crate::aggregate::SizeMode;
use crate::attrs::{FileAttrs, ReparseTag};
use crate::canon::{CanonicalPath, node_path, node_paths, win32_alters_name};
use crate::cloud::has_cloud_markers;
use crate::denylist::{DenyDecision, DenyReason};
use crate::model::{FileTime, FsId, NodeFlags, NodeId, NodeTable};
use crate::query::path_of;
use crate::verdict::{Reason, Verdict};

/// What the user selected in one scan.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    /// Nodes picked by hand (files or folders). Manual picks may be `Review` or
    /// `Unclassified` (§10.3).
    #[serde(default)]
    pub nodes: Vec<u32>,
    /// Convenience "select all" by rule id: every file the rule decided. Only `SafeToDelete`
    /// files are taken this way; `Review` files of such a rule need a manual pick.
    #[serde(default)]
    pub rules: Vec<String>,
}

/// Why a selected node is not acted on.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExcludeReason {
    /// Not a node of this scan.
    InvalidNode,
    /// The scan root (a volume root) itself.
    ScanRoot,
    /// Already removed by an earlier action (itself or a folder above it).
    AlreadyRemoved,
    /// Verdict `Keep` for a reason not listed separately.
    Keep,
    /// On the system denylist (any of its names); see [`Excluded::deny`].
    Denied,
    /// Inside a sync folder (registered or not).
    SyncFolder,
    /// Cloud placeholder markers on it (or on a folder above it).
    CloudPlaceholder,
    /// Synthetic row of a folder-only scan.
    NotIndividuallyScanned,
    /// A link (junction, symbolic link, mount point) or a reparse point that is not followed.
    Link,
    /// `OnlineOnlyCandidate`: handled by "make online-only", not by this action.
    OnlineOnlyCandidate,
    /// `Review` / `Unclassified` reached only through a rule selection: pick it by hand.
    NeedsManualSelection,
    /// The path is not valid Unicode and cannot be recorded faithfully.
    UnrepresentablePath,
    /// A name on the path (or below a folder) that Win32 paths and the shell would read as
    /// something else: trailing `.` or space, reserved device names (`CON`, `NUL`, `COM1`, …),
    /// `:` or other characters Win32 paths cannot carry
    /// ([`win32_alters_name`](crate::canon::win32_alters_name)). Acting on it through the
    /// shell could hit a different item.
    UnsupportedName,
    /// A folder with something below it that must not be acted on; see [`Excluded::blocker`].
    FolderNotActionable,
    /// Make online-only: not inside a sync folder registered with the Cloud Files API whose
    /// service supports it (§9.4).
    NotInSupportedSyncRoot,
    /// Make online-only: inside a sync folder that is not registered with the Cloud Files API
    /// (§9.5: never touched).
    UnregisteredSyncFolder,
    /// Make online-only: pinned ("always keep on this device") and the user did not opt in
    /// (§9.2).
    Pinned,
    /// Make online-only: excluded from sync.
    CloudExcluded,
    /// Make online-only: local changes not uploaded yet.
    CloudNotInSync,
    /// Make online-only: the sync state is unknown (treated as not in sync).
    CloudStateUnknown,
    /// Make online-only: already online-only (nothing to free).
    AlreadyOnlineOnly,
    /// Make online-only: the service of this sync folder is not supported yet.
    ProviderNotSupported,
    /// Make online-only: the service frees space only through its own command (Dropbox
    /// undoes another app's unpin); its files are shown as freeable but never acted on.
    ProviderManaged,
    /// Make online-only: a file with several names (hardlinks).
    Hardlinked,
    /// Make online-only: a folder with no file that can be made online-only.
    NoCandidates,
    /// Make online-only: used more recently than the age the user asked for (§9.2), or with
    /// no known time.
    TooRecent,
}

/// The first node below a rejected folder that blocked it.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Blocker {
    /// Node id.
    pub node: u32,
    /// Display path.
    pub path: String,
    /// Why it blocks.
    pub reason: ExcludeReason,
    /// Denylist reason when `reason` is `denied`.
    pub deny: Option<DenyReason>,
    /// Number of blocking nodes below the folder (only the first one is detailed).
    pub count: u32,
}

/// A selected node that is not acted on.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Excluded {
    /// Node id as selected.
    pub node: u32,
    /// Display path (empty for invalid nodes).
    pub path: String,
    /// Why.
    pub reason: ExcludeReason,
    /// Denylist reason when `reason` is `denied`.
    pub deny: Option<DenyReason>,
    /// For `folderNotActionable`: the first blocking node below the folder.
    pub blocker: Option<Blocker>,
}

/// What a node looked like at scan time, for re-validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Expected {
    /// Directory.
    pub is_dir: bool,
    /// Attributes.
    pub attrs: FileAttrs,
    /// Reparse tag.
    pub reparse_tag: ReparseTag,
    /// Logical size (files; 0 for directories).
    pub size: u64,
    /// Last write time (0 = unknown, not compared).
    pub modified: FileTime,
    /// File id, when recorded and valid.
    pub fs_id: Option<FsId>,
    /// Link count, when recorded.
    pub link_count: Option<u32>,
}

impl Expected {
    /// The scan-time state of `id`.
    pub fn of(table: &NodeTable, id: NodeId) -> Self {
        let is_dir = table.flags(id).contains(NodeFlags::IS_DIR);
        Self {
            is_dir,
            attrs: table.attrs(id),
            reparse_tag: table.reparse_tag(id),
            size: if is_dir { 0 } else { table.logical(id) },
            modified: table.times(id).modified,
            fs_id: table.fs_id(id).filter(|f| *f != FsId::UNKNOWN && f.0 != 0),
            link_count: table.link_count(id),
        }
    }
}

/// One accepted item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionItem {
    /// Node id.
    pub node: NodeId,
    /// A folder (acted on as a whole).
    pub is_dir: bool,
    /// OS / display path (valid Unicode by construction); what the journal records.
    pub path: String,
    /// Canonical path.
    pub canonical: CanonicalPath,
    /// The node's verdict.
    pub verdict: Verdict,
    /// Logical bytes (folders: the subtree).
    pub logical: u64,
    /// Allocated bytes (folders: the subtree).
    pub allocated: u64,
    /// Allocated bytes freed once the Recycle Bin is emptied: files with several names count 0.
    pub freed: u64,
    /// Files (1 for a file item; the files below a folder).
    pub files: u32,
    /// Folders below a folder item.
    pub dirs: u32,
    /// The item is, or contains, a file with several names (its bytes are not freed).
    pub hardlinked: bool,
    /// The item is, or contains, a file whose link count the scan did not record.
    pub link_count_unknown: bool,
    /// Folders: longest path below the folder, relative to it (UTF-16 units).
    pub subtree_rel_len: Option<u32>,
    /// Scan-time state.
    pub expected: Expected,
}

/// Result of [`select`].
#[derive(Debug, Clone, Default)]
pub struct SelectionOutcome {
    /// Accepted items, in node order.
    pub items: Vec<ActionItem>,
    /// Rejected selections, in node order.
    pub excluded: Vec<Excluded>,
    /// Selections covered by an accepted folder above them (or picked twice).
    pub merged: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    Manual,
    Rule,
}

type Block = (ExcludeReason, Option<DenyReason>);

/// Resolves a selection (see the [module docs](super#1-selection-selection)).
pub fn select(ctx: &ScanContext<'_>, sel: &Selection) -> SelectionOutcome {
    let tree = ctx.tree;
    let table = tree.table();
    let n = tree.len();
    let mut out = SelectionOutcome::default();

    let mut picked: HashMap<NodeId, Origin> = HashMap::new();
    for &raw in &sel.nodes {
        let id = NodeId(raw);
        if !id.is_some() || id.index() >= n {
            out.excluded.push(Excluded {
                node: raw,
                path: String::new(),
                reason: ExcludeReason::InvalidNode,
                deny: None,
                blocker: None,
            });
            continue;
        }
        if picked.insert(id, Origin::Manual).is_some() {
            out.merged += 1;
        }
    }
    if !sel.rules.is_empty() {
        let wanted: HashSet<&str> = sel.rules.iter().map(String::as_str).collect();
        let rules = ctx.classification.rules();
        for (i, code) in ctx.classification.codes().iter().enumerate() {
            let id = NodeId(i as u32);
            if let Reason::Rule(r) = code.reason()
                && rules.get(r).is_some_and(|r| wanted.contains(r.id.as_str()))
                && !table.flags(id).contains(NodeFlags::IS_DIR)
            {
                match picked.entry(id) {
                    Entry::Occupied(_) => out.merged += 1,
                    Entry::Vacant(e) => {
                        e.insert(Origin::Rule);
                    }
                }
            }
        }
    }

    // Ancestors before descendants, so accepted folders are known when their contents come.
    let mut order: Vec<(usize, NodeId, Origin)> = picked
        .into_iter()
        .map(|(id, o)| (depth(table, id), id, o))
        .collect();
    order.sort_unstable_by_key(|&(d, id, _)| (d, id));

    let mut accepted_dirs: HashSet<NodeId> = HashSet::new();
    for (_, id, origin) in order {
        if has_ancestor_in(table, id, &accepted_dirs) {
            out.merged += 1;
            continue;
        }
        match evaluate(ctx, id, origin) {
            Ok(item) => {
                if item.is_dir {
                    accepted_dirs.insert(id);
                }
                out.items.push(item);
            }
            Err(e) => out.excluded.push(e),
        }
    }
    out.items.sort_unstable_by_key(|i| i.node);
    out.excluded.sort_by_key(|e| e.node);
    out
}

pub(super) fn depth(table: &NodeTable, mut id: NodeId) -> usize {
    let mut d = 0;
    while table.parent(id).is_some() {
        d += 1;
        id = table.parent(id);
    }
    d
}

pub(super) fn has_ancestor_in(table: &NodeTable, id: NodeId, set: &HashSet<NodeId>) -> bool {
    if set.is_empty() {
        return false;
    }
    let mut cur = table.parent(id);
    while cur.is_some() {
        if set.contains(&cur) {
            return true;
        }
        cur = table.parent(cur);
    }
    false
}

/// `true` if every name from the root down to `id` is valid UTF-8.
pub(crate) fn representable(table: &NodeTable, mut id: NodeId) -> bool {
    loop {
        if std::str::from_utf8(table.name_bytes(id)).is_err() {
            return false;
        }
        if !table.parent(id).is_some() {
            return true;
        }
        id = table.parent(id);
    }
}

/// `true` if a name from the scan root (exclusive: its name is the mount path) down to `id`
/// would be altered by Win32 path normalization or the shell.
pub(crate) fn has_unsupported_name(table: &NodeTable, mut id: NodeId) -> bool {
    while table.parent(id).is_some() {
        if win32_alters_name(&table.display_name(id)) {
            return true;
        }
        id = table.parent(id);
    }
    false
}

pub(super) fn display(ctx: &ScanContext<'_>, id: NodeId) -> String {
    path_of(ctx.tree, id).unwrap_or_default()
}

/// The gates shared by items and the nodes below a folder item (origin aside).
fn node_block(ctx: &ScanContext<'_>, id: NodeId) -> Option<Block> {
    let table = ctx.tree.table();
    let flags = table.flags(id);
    if flags.contains(NodeFlags::FOLDED_FILES) {
        return Some((ExcludeReason::NotIndividuallyScanned, None));
    }
    match ctx.classification.verdict(id) {
        Verdict::Keep => {
            return Some(match ctx.classification.reason(id) {
                Reason::Denied(r) => (ExcludeReason::Denied, Some(r)),
                Reason::SyncFolder(_)
                | Reason::CloudFile { .. }
                | Reason::UnregisteredSyncFolder(_) => (ExcludeReason::SyncFolder, None),
                Reason::CloudPlaceholder => (ExcludeReason::CloudPlaceholder, None),
                Reason::NotIndividuallyScanned => (ExcludeReason::NotIndividuallyScanned, None),
                _ => (ExcludeReason::Keep, None),
            });
        }
        Verdict::OnlineOnlyCandidate => return Some((ExcludeReason::OnlineOnlyCandidate, None)),
        _ => {}
    }
    let tag = table.reparse_tag(id);
    if flags.contains(NodeFlags::UNEXPANDED)
        || flags.contains(NodeFlags::ONLINE_ONLY)
        || has_cloud_markers(table.attrs(id), tag)
    {
        return Some((ExcludeReason::CloudPlaceholder, None));
    }
    if flags.contains(NodeFlags::NOT_FOLLOWED) || tag.is_link() {
        return Some((ExcludeReason::Link, None));
    }
    // Defence in depth, independent of the classification: every name of the file known in
    // the tree (an extra hardlink row knows only its own name; its owner row knows all).
    let owner = ctx.tree.link_owner(id).unwrap_or(id);
    let names = node_paths(table, ctx.root, owner);
    if let DenyDecision::Denied(r) = ctx.denylist.decide_names(&names) {
        return Some((ExcludeReason::Denied, Some(r)));
    }
    if names
        .iter()
        .any(|p| ctx.sync_roots.containing(&p.folded()).is_some())
    {
        return Some((ExcludeReason::SyncFolder, None));
    }
    None
}

fn excluded(ctx: &ScanContext<'_>, id: NodeId, (reason, deny): Block) -> Excluded {
    Excluded {
        node: id.0,
        path: display(ctx, id),
        reason,
        deny,
        blocker: None,
    }
}

pub(super) fn is_multi_name(table: &NodeTable, id: NodeId) -> bool {
    let f = table.flags(id);
    f.contains(NodeFlags::LINK_EXTRA)
        || f.contains(NodeFlags::HAS_EXTRA_NAMES)
        || table.link_count(id).is_some_and(|n| n >= 2)
}

#[derive(Default)]
struct Walk {
    logical: u64,
    allocated: u64,
    freed: u64,
    files: u32,
    dirs: u32,
    max_rel: u32,
    hardlinked: bool,
    link_unknown: bool,
    blocker: Option<(NodeId, Block)>,
    blockers: u32,
}

impl Walk {
    fn block(&mut self, id: NodeId, b: Block) {
        self.blockers += 1;
        if self.blocker.is_none() {
            self.blocker = Some((id, b));
        }
    }
}

fn walk_subtree(ctx: &ScanContext<'_>, root: NodeId) -> Walk {
    let tree = ctx.tree;
    let table = tree.table();
    let mut w = Walk::default();
    let mut stack = vec![(root, 0u32)];
    while let Some((d, rel)) = stack.pop() {
        for &c in tree.children(d, SizeMode::Allocated) {
            let Ok(name) = std::str::from_utf8(table.name_bytes(c)) else {
                w.block(c, (ExcludeReason::UnrepresentablePath, None));
                continue;
            };
            if win32_alters_name(name) {
                w.block(c, (ExcludeReason::UnsupportedName, None));
                continue;
            }
            let len = u32::try_from(name.encode_utf16().count()).unwrap_or(u32::MAX);
            let crel = if rel == 0 {
                len
            } else {
                rel.saturating_add(1).saturating_add(len)
            };
            w.max_rel = w.max_rel.max(crel);
            if ctx.removed.contains(c) {
                w.block(c, (ExcludeReason::AlreadyRemoved, None));
                continue;
            }
            if let Some(b) = node_block(ctx, c) {
                w.block(c, b);
                continue;
            }
            if table.flags(c).contains(NodeFlags::IS_DIR) {
                w.dirs += 1;
                stack.push((c, crel));
            } else {
                let allocated = tree.size(c, SizeMode::Allocated);
                w.logical = w.logical.saturating_add(tree.size(c, SizeMode::Logical));
                w.allocated = w.allocated.saturating_add(allocated);
                if is_multi_name(table, c) {
                    w.hardlinked = true;
                } else {
                    w.freed = w.freed.saturating_add(allocated);
                }
                if table.link_count(c).is_none() {
                    w.link_unknown = true;
                }
                w.files = w.files.saturating_add(1);
            }
        }
    }
    w
}

fn evaluate(ctx: &ScanContext<'_>, id: NodeId, origin: Origin) -> Result<ActionItem, Excluded> {
    let tree = ctx.tree;
    let table = tree.table();
    if !table.parent(id).is_some() {
        return Err(excluded(ctx, id, (ExcludeReason::ScanRoot, None)));
    }
    if ctx.removed.is_removed(table, id) {
        return Err(excluded(ctx, id, (ExcludeReason::AlreadyRemoved, None)));
    }
    if let Some(b) = node_block(ctx, id) {
        return Err(excluded(ctx, id, b));
    }
    let verdict = ctx.classification.verdict(id);
    if origin == Origin::Rule && matches!(verdict, Verdict::Review | Verdict::Unclassified) {
        return Err(excluded(
            ctx,
            id,
            (ExcludeReason::NeedsManualSelection, None),
        ));
    }
    if !representable(table, id) {
        return Err(excluded(
            ctx,
            id,
            (ExcludeReason::UnrepresentablePath, None),
        ));
    }
    if has_unsupported_name(table, id) {
        return Err(excluded(ctx, id, (ExcludeReason::UnsupportedName, None)));
    }
    let path = display(ctx, id);
    let canonical = node_path(table, ctx.root, id);
    let expected = Expected::of(table, id);

    if expected.is_dir {
        let w = walk_subtree(ctx, id);
        if let Some((b, (reason, deny))) = w.blocker {
            let mut e = excluded(ctx, id, (ExcludeReason::FolderNotActionable, None));
            e.blocker = Some(Blocker {
                node: b.0,
                path: display(ctx, b),
                reason,
                deny,
                count: w.blockers,
            });
            return Err(e);
        }
        return Ok(ActionItem {
            node: id,
            is_dir: true,
            path,
            canonical,
            verdict,
            logical: w.logical,
            allocated: w.allocated,
            freed: w.freed,
            files: w.files,
            dirs: w.dirs,
            hardlinked: w.hardlinked,
            link_count_unknown: w.link_unknown,
            subtree_rel_len: (w.max_rel > 0).then_some(w.max_rel),
            expected,
        });
    }

    let allocated = tree.size(id, SizeMode::Allocated);
    let multi = is_multi_name(table, id);
    Ok(ActionItem {
        node: id,
        is_dir: false,
        path,
        canonical,
        verdict,
        logical: tree.size(id, SizeMode::Logical),
        allocated,
        freed: if multi { 0 } else { allocated },
        files: 1,
        dirs: 0,
        hardlinked: multi,
        link_count_unknown: table.link_count(id).is_none(),
        subtree_rel_len: None,
        expected,
    })
}
