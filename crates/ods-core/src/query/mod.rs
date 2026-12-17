//! Query API over an [`AggregatedTree`] (plan M1-09): paged children, treemap, node details,
//! paths and breadcrumbs. Pure functions; the WebView only ever receives these bounded results.
//!
//! Limits are enforced here, not by the caller: a page holds at most [`MAX_PAGE`] rows and a
//! treemap at most [`MAX_TREEMAP_ITEMS`] nodes in [`MAX_TREEMAP_DEPTH`] levels.

use serde::Serialize;

use crate::aggregate::{AggregatedTree, SizeMode};
use crate::model::{NodeFlags, NodeId, UNIX_EPOCH_FILETIME};

mod treemap;

pub use treemap::{TreemapKind, TreemapNode, treemap};

#[cfg(test)]
mod tests;

/// Server-side upper bound of a page of children.
pub const MAX_PAGE: u32 = 1000;
/// Server-side upper bound of the number of nodes in a treemap.
pub const MAX_TREEMAP_ITEMS: u32 = 5000;
/// Server-side upper bound of the treemap depth (levels below the requested node).
pub const MAX_TREEMAP_DEPTH: u32 = 4;

/// Query failure, serialized as `{code, params}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "code", content = "params", rename_all = "camelCase")]
pub enum QueryError {
    /// The node id does not exist in this scan.
    #[error("invalid node {node}")]
    InvalidNode {
        /// The offending id.
        node: u32,
    },
}

/// Row order of [`children`].
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SortKey {
    /// Largest first (precomputed order).
    SizeDesc,
    /// Smallest first.
    SizeAsc,
    /// Name A-Z (case-insensitive, then raw bytes).
    NameAsc,
    /// Name Z-A.
    NameDesc,
    /// Newest first; unknown dates last.
    ModifiedDesc,
}

/// What a row is.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum NodeKind {
    /// Regular file (or other non-directory entry).
    File,
    /// Directory.
    Dir,
    /// Secondary hardlink name (0 bytes; the owner carries the size).
    LinkExtra,
    /// Cloud directory whose listing is not local.
    Unexpanded,
    /// Reparse point that was not followed.
    NotFollowed,
    /// Folder-only mode: all files directly inside the parent folder, summed (not a real file).
    FolderFiles,
}

/// One row of the folder tree.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeRow {
    /// Node id.
    pub id: u32,
    /// Display name (WTF-8 converted lossily).
    pub name: String,
    /// Row kind.
    pub kind: NodeKind,
    /// Logical bytes (directories: subtree total).
    pub logical: u64,
    /// Allocated bytes (directories: subtree total).
    pub allocated: u64,
    /// Files below (directories), or files folded into the row (folder-only mode).
    pub file_count: Option<u32>,
    /// Directories below (directories only).
    pub dir_count: Option<u32>,
    /// Last write time, Unix milliseconds.
    pub modified: Option<i64>,
    /// Cloud placeholder (cloud reparse tag).
    pub cloud: bool,
    /// Online-only cloud file.
    pub online_only: bool,
    /// Has at least one child row.
    pub has_children: bool,
    /// Verdict, when the scan has been classified (filled by the caller from a
    /// [`Classification`](crate::verdict::Classification)).
    pub verdict: Option<crate::verdict::Verdict>,
    /// Removed by an action (itself or a folder above it); filled by the caller from the
    /// scan's [`RemovedNodes`](crate::pipeline::RemovedNodes).
    pub removed: bool,
}

/// A page of rows.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    /// Rows of this page.
    pub items: Vec<T>,
    /// Total number of rows.
    pub total: u32,
    /// Offset of the first row (as requested).
    pub offset: u32,
}

/// Breadcrumb entry.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Crumb {
    /// Node id.
    pub id: u32,
    /// Display name.
    pub name: String,
}

/// Details of one node.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeDetails {
    /// The row.
    pub row: NodeRow,
    /// Full display path.
    pub path: String,
    /// Full display paths of all names of the entity (hardlinks), primary first; at least one.
    pub names: Vec<String>,
    /// For a link-extra row, the owning node.
    pub link_owner: Option<u32>,
    /// Win32 file attribute bits.
    pub attrs: u32,
    /// Reparse tag (0 = none).
    pub reparse_tag: u32,
    /// Creation time, Unix ms.
    pub created: Option<i64>,
    /// Last write time, Unix ms.
    pub modified: Option<i64>,
    /// Last access time, Unix ms.
    pub accessed: Option<i64>,
    /// Hardlink count when the scanner recorded it.
    pub link_count: Option<u32>,
    /// Verdict and reason, when the scan has been classified (filled by the caller).
    pub verdict: Option<crate::verdict::VerdictInfo>,
}

fn check(tree: &AggregatedTree, node: NodeId) -> Result<(), QueryError> {
    if node.is_some() && node.index() < tree.len() {
        Ok(())
    } else {
        Err(QueryError::InvalidNode { node: node.0 })
    }
}

fn filetime_to_unix_ms(ft: i64) -> Option<i64> {
    (ft > 0).then(|| (ft - UNIX_EPOCH_FILETIME).div_euclid(10_000))
}

/// Kind of a node.
pub(crate) fn kind_of(tree: &AggregatedTree, id: NodeId) -> NodeKind {
    let f = tree.table().flags(id);
    if f.contains(NodeFlags::FOLDED_FILES) {
        NodeKind::FolderFiles
    } else if f.contains(NodeFlags::LINK_EXTRA) {
        NodeKind::LinkExtra
    } else if f.contains(NodeFlags::UNEXPANDED) {
        NodeKind::Unexpanded
    } else if f.contains(NodeFlags::NOT_FOLLOWED) {
        NodeKind::NotFollowed
    } else if f.contains(NodeFlags::IS_DIR) {
        NodeKind::Dir
    } else {
        NodeKind::File
    }
}

fn row(tree: &AggregatedTree, id: NodeId) -> NodeRow {
    let t = tree.table();
    let f = t.flags(id);
    let stats = tree.stats(id).filter(|_| f.contains(NodeFlags::IS_DIR));
    let folded = t.folded(id).filter(|_| f.contains(NodeFlags::FOLDED_FILES));
    NodeRow {
        id: id.0,
        name: t.display_name(id).into_owned(),
        kind: kind_of(tree, id),
        logical: tree.size(id, SizeMode::Logical),
        allocated: tree.size(id, SizeMode::Allocated),
        file_count: stats
            .map(|s| s.file_count)
            .or_else(|| folded.map(|x| x.file_count)),
        dir_count: stats.map(|s| s.dir_count),
        modified: filetime_to_unix_ms(t.times(id).modified),
        cloud: t.reparse_tag(id).is_cloud() || folded.is_some_and(|x| x.cloud_bytes > 0),
        online_only: f.contains(NodeFlags::ONLINE_ONLY),
        has_children: tree.child_count(id) > 0,
        verdict: None,
        removed: false,
    }
}

/// A page of the children of `node`.
///
/// `limit` is clamped to [`MAX_PAGE`]; an `offset` past the end yields an empty page. Ties are
/// broken by name bytes and then node id, so every order is total and deterministic. A file
/// has no children (empty page).
pub fn children(
    tree: &AggregatedTree,
    node: NodeId,
    mode: SizeMode,
    sort: SortKey,
    offset: u32,
    limit: u32,
) -> Result<Page<NodeRow>, QueryError> {
    check(tree, node)?;
    let limit = limit.min(MAX_PAGE) as usize;
    let slice = tree.children(node, mode);
    let total = slice.len();
    let start = (offset as usize).min(total);
    let end = start.saturating_add(limit).min(total);
    let t = tree.table();

    let ids: Vec<NodeId> = match sort {
        SortKey::SizeDesc => slice[start..end].to_vec(),
        SortKey::SizeAsc => slice
            .iter()
            .rev()
            .skip(start)
            .take(end - start)
            .copied()
            .collect(),
        SortKey::NameAsc | SortKey::NameDesc | SortKey::ModifiedDesc => {
            let mut all = slice.to_vec();
            match sort {
                SortKey::ModifiedDesc => all.sort_by_cached_key(|&i| {
                    (
                        std::cmp::Reverse(t.times(i).modified.max(0)),
                        t.name_bytes(i).to_vec(),
                        i,
                    )
                }),
                _ => {
                    all.sort_by_cached_key(|&i| {
                        (
                            t.display_name(i).to_lowercase(),
                            t.name_bytes(i).to_vec(),
                            i,
                        )
                    });
                    if sort == SortKey::NameDesc {
                        all.reverse();
                    }
                }
            }
            all[start..end].to_vec()
        }
    };
    Ok(Page {
        items: ids.into_iter().map(|i| row(tree, i)).collect(),
        total: total as u32,
        offset,
    })
}

/// Display path of a node: names from the root joined with `\`. The root contributes its own
/// name (the scanner reports the mount path there, e.g. `C:\`); an empty root name is omitted.
pub fn path_of(tree: &AggregatedTree, node: NodeId) -> Result<String, QueryError> {
    check(tree, node)?;
    Ok(path_unchecked(tree, node, node))
}

fn path_unchecked(tree: &AggregatedTree, id: NodeId, leaf: NodeId) -> String {
    let t = tree.table();
    let mut parts = vec![t.display_name(leaf).into_owned()];
    let mut cur = if leaf == id { t.parent(id) } else { id };
    while cur.is_some() {
        parts.push(t.display_name(cur).into_owned());
        cur = t.parent(cur);
    }
    join_parts(parts)
}

fn join_parts(mut parts: Vec<String>) -> String {
    parts.reverse();
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            out.push_str(p);
        } else if !p.is_empty() {
            if !out.is_empty() && !out.ends_with(['\\', '/']) {
                out.push('\\');
            }
            out.push_str(p);
        }
    }
    out
}

fn name_path(tree: &AggregatedTree, parent: NodeId, name: crate::model::NameRef) -> String {
    let t = tree.table();
    let mut parts = vec![t.names().display(name).into_owned()];
    let mut cur = parent;
    while cur.is_some() {
        parts.push(t.display_name(cur).into_owned());
        cur = t.parent(cur);
    }
    join_parts(parts)
}

/// Root-to-node chain (root first, the node itself last).
pub fn breadcrumbs(tree: &AggregatedTree, node: NodeId) -> Result<Vec<Crumb>, QueryError> {
    check(tree, node)?;
    let t = tree.table();
    let mut out = Vec::new();
    let mut cur = node;
    while cur.is_some() {
        out.push(Crumb {
            id: cur.0,
            name: t.display_name(cur).into_owned(),
        });
        cur = t.parent(cur);
    }
    out.reverse();
    Ok(out)
}

/// Row, paths and metadata of one node. For a link-extra row, `names` lists every name of the
/// owning entity.
pub fn node_details(tree: &AggregatedTree, node: NodeId) -> Result<NodeDetails, QueryError> {
    check(tree, node)?;
    let t = tree.table();
    let owner = tree.link_owner(node);
    let names_src = owner.unwrap_or(node);
    let names: Vec<String> = t
        .names_of(names_src)
        .map(|(p, n)| name_path(tree, p, n))
        .collect();
    let times = t.times(node);
    Ok(NodeDetails {
        row: row(tree, node),
        path: path_unchecked(tree, node, node),
        names,
        link_owner: owner.map(|o| o.0),
        attrs: t.attrs(node).bits(),
        reparse_tag: t.reparse_tag(node).bits(),
        created: filetime_to_unix_ms(times.created),
        modified: filetime_to_unix_ms(times.modified),
        accessed: filetime_to_unix_ms(times.accessed),
        link_count: t.link_count(node),
        verdict: None,
    })
}
