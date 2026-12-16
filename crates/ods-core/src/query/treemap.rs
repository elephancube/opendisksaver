//! Treemap query (plan §1.4): largest children per level, the rest folded into "other".

use serde::Serialize;

use super::{MAX_TREEMAP_DEPTH, MAX_TREEMAP_ITEMS, NodeKind, QueryError, check, kind_of};
use crate::aggregate::{AggregatedTree, SizeMode};
use crate::model::{NodeFlags, NodeId};

/// Kind of a treemap node.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TreemapKind {
    /// File.
    File,
    /// Directory.
    Dir,
    /// Hardlink extra name (never emitted: 0 bytes).
    LinkExtra,
    /// Unexpanded cloud directory (never emitted: 0 bytes).
    Unexpanded,
    /// Not-followed link (never emitted: 0 bytes).
    NotFollowed,
    /// Folder-only mode: all files directly inside the parent folder, summed.
    FolderFiles,
    /// Folded remainder of a directory's children.
    Other,
}

impl From<NodeKind> for TreemapKind {
    fn from(k: NodeKind) -> Self {
        match k {
            NodeKind::File => Self::File,
            NodeKind::Dir => Self::Dir,
            NodeKind::LinkExtra => Self::LinkExtra,
            NodeKind::Unexpanded => Self::Unexpanded,
            NodeKind::NotFollowed => Self::NotFollowed,
            NodeKind::FolderFiles => Self::FolderFiles,
        }
    }
}

/// One rectangle of the treemap.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TreemapNode {
    /// Node id; `None` for the "other" node.
    pub id: Option<u32>,
    /// Display name (empty for "other"; the UI localizes it).
    pub name: String,
    /// Bytes in the requested mode (directories: subtree total).
    pub size: u64,
    /// Kind.
    pub kind: TreemapKind,
    /// Children (empty for leaves and folded directories).
    pub children: Vec<TreemapNode>,
    /// Number of folded items ("other" only).
    pub other_count: Option<u32>,
    /// Cloud placeholder file (false for directories and "other").
    pub cloud: bool,
    /// Online-only cloud file (false for directories and "other").
    pub online_only: bool,
    /// Logical bytes of cloud placeholder files below this node (directories: subtree total;
    /// files: `size` if cloud; "other": sum of the folded items). May exceed `size` in allocated mode; clamp when
    /// computing a ratio.
    pub cloud_bytes: u64,
}

struct Slot {
    node: TreemapNode,
    kids: Vec<usize>,
}

/// Treemap below `node`.
///
/// `max_depth` is clamped to [`MAX_TREEMAP_DEPTH`] (0 = just the node) and `max_items` to
/// [`MAX_TREEMAP_ITEMS`]; the result never has more nodes than `max_items` (at least 1: the
/// root itself). Levels are filled breadth first, and each directory of a level gets a fair
/// share of the remaining budget. Of a directory's children the largest are kept; if not all
/// fit, one slot goes to an "other" node (`id: None`) that sums the folded items and counts
/// them in `other_count`. Zero-size children are omitted and not counted.
///
/// A node's `size` is its true subtree total. A directory's own entry bytes (usually tiny) are
/// part of that total but of none of its children, so `children + other == size - own bytes`;
/// they are not reported as a separate node. Directories that get no budget for their children
/// are leaves carrying their full size.
pub fn treemap(
    tree: &AggregatedTree,
    node: NodeId,
    mode: SizeMode,
    max_depth: u32,
    max_items: u32,
) -> Result<TreemapNode, QueryError> {
    check(tree, node)?;
    let max_depth = max_depth.min(MAX_TREEMAP_DEPTH);
    let mut remaining = max_items.clamp(1, MAX_TREEMAP_ITEMS) as usize - 1;
    let t = tree.table();

    let mut slots = vec![Slot {
        node: TreemapNode {
            id: Some(node.0),
            name: t.display_name(node).into_owned(),
            size: tree.size(node, mode),
            kind: kind_of(tree, node).into(),
            children: Vec::new(),
            other_count: None,
            cloud: cloud_flags(tree, node).0,
            online_only: cloud_flags(tree, node).1,
            cloud_bytes: cloud_bytes(tree, node, mode),
        },
        kids: Vec::new(),
    }];
    let mut level: Vec<(usize, NodeId)> = vec![(0, node)];
    for _ in 0..max_depth {
        let mut next = Vec::new();
        let mut parents_left = level.len();
        for (slot, id) in level {
            let share = (remaining / parents_left.max(1)).max(usize::from(remaining > 0));
            parents_left -= 1;
            // Children are sorted by size descending, so non-zero ones come first.
            let all = tree.children(id, mode);
            let n = all.partition_point(|&c| tree.size(c, mode) > 0);
            if n == 0 || share == 0 {
                continue;
            }
            let (take, fold) = if n <= share {
                (n, false)
            } else if share >= 2 {
                (share - 1, true)
            } else {
                (0, true)
            };
            for &c in &all[..take] {
                let idx = slots.len();
                slots.push(Slot {
                    node: TreemapNode {
                        id: Some(c.0),
                        name: t.display_name(c).into_owned(),
                        size: tree.size(c, mode),
                        kind: kind_of(tree, c).into(),
                        children: Vec::new(),
                        other_count: None,
                        cloud: cloud_flags(tree, c).0,
                        online_only: cloud_flags(tree, c).1,
                        cloud_bytes: cloud_bytes(tree, c, mode),
                    },
                    kids: Vec::new(),
                });
                slots[slot].kids.push(idx);
                next.push((idx, c));
            }
            let mut used = take;
            if fold {
                let rest = &all[take..n];
                let idx = slots.len();
                slots.push(Slot {
                    node: TreemapNode {
                        id: None,
                        name: String::new(),
                        size: rest.iter().map(|&c| tree.size(c, mode)).sum(),
                        kind: TreemapKind::Other,
                        children: Vec::new(),
                        other_count: Some(rest.len() as u32),
                        cloud: false,
                        online_only: false,
                        cloud_bytes: rest.iter().map(|&c| cloud_bytes(tree, c, mode)).sum(),
                    },
                    kids: Vec::new(),
                });
                slots[slot].kids.push(idx);
                used += 1;
            }
            remaining -= used;
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }

    // Children always have larger indices than their parent: assemble back to front.
    for i in (0..slots.len()).rev() {
        let kids = std::mem::take(&mut slots[i].kids);
        let built: Vec<TreemapNode> = kids
            .into_iter()
            .map(|k| std::mem::replace(&mut slots[k].node, placeholder()))
            .collect();
        slots[i].node.children = built;
    }
    Ok(std::mem::replace(&mut slots[0].node, placeholder()))
}

fn placeholder() -> TreemapNode {
    TreemapNode {
        id: None,
        name: String::new(),
        size: 0,
        kind: TreemapKind::Other,
        children: Vec::new(),
        other_count: None,
        cloud: false,
        online_only: false,
        cloud_bytes: 0,
    }
}

/// Cloud bytes of a node: directories use the aggregated subtree stats, files their own size
/// when they are cloud placeholders.
fn cloud_bytes(tree: &AggregatedTree, id: NodeId, mode: SizeMode) -> u64 {
    if let Some(s) = tree.stats(id) {
        return s.cloud_bytes;
    }
    if let Some(f) = tree.table().folded(id) {
        return f.cloud_bytes;
    }
    if cloud_flags(tree, id).0 {
        tree.size(id, mode)
    } else {
        0
    }
}

/// `(cloud, online_only)` of a file node; always false for directories.
fn cloud_flags(tree: &AggregatedTree, id: NodeId) -> (bool, bool) {
    let t = tree.table();
    let f = t.flags(id);
    if f.contains(NodeFlags::IS_DIR) {
        return (false, false);
    }
    (
        t.reparse_tag(id).is_cloud(),
        f.contains(NodeFlags::ONLINE_ONLY),
    )
}
