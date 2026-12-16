//! Aggregation of a raw scan tree (plan M1-04, spec §6.4).
//!
//! [`aggregate`] turns a [`ScanTree`] into an [`AggregatedTree`]:
//!
//! 1. **Hardlink merging** (only when the volume has stable file ids *and* the table carries the
//!    `fs_id` column): nodes that are not directories and share an `fs_id` are names of one
//!    entity (ids 0 and all-ones are invalid and never merged). The **owner** is the name with
//!    the smallest `(parent path, name)`, comparing WTF-8 bytes component by component from the
//!    root (node id as a last resort). Node ids follow the nondeterministic arrival order of a
//!    parallel scan, so ordering by path keeps the owner stable across scans. The owner's folder
//!    is charged with the entity's size: the maximum logical and allocated size over all names
//!    (directory entries of other names can be stale). Every other name keeps its row but is
//!    flagged [`NodeFlags::LINK_EXTRA`] and contributes 0 bytes and 0 files; it is also recorded
//!    as an extra name of the owner ([`NodeTable::push_extra_name`], which sets
//!    [`NodeFlags::HAS_EXTRA_NAMES`]), so [`NodeTable::names_of`] lists all names of the owner.
//!    On volumes without stable ids nothing is merged (every name counts).
//!
//!    Note for the spec: §6.4 says "smallest parent id"; this refines it to the parent *path*
//!    for determinism (TODO(spec): update §6.4 accordingly).
//! 2. **Bottom-up totals** per directory ([`DirStats`]): logical and allocated bytes, cloud
//!    placeholder bytes, online-only bytes, file and directory counts. Ids are visited in
//!    reverse, which is a valid post-order because parents always have smaller ids than their
//!    children. Unexpanded (`RECALL_ON_OPEN`) and not-followed directories contribute 0 bytes
//!    but are counted as directories.
//! 3. **Children index** (CSR) with two orders per directory, one per [`SizeMode`], each sorted
//!    by size descending, then name bytes ascending, then node id. A page of children is a
//!    sub-slice of [`AggregatedTree::children`] (O(1)).
//!
//! # Memory
//!
//! On top of the node table: 12 B per node (`dir_index` u32 + two child orders of `NodeId`)
//! plus 44 B per directory ([`DirStats`] 40 B + `child_start` u32) plus 8 B per link-extra row
//! (owner lookup) and 16 B per extra name in the table. With ~10 % directories that is about
//! 16–17 B per node. The raw per-entry sizes in the table are left untouched, except that a
//! hardlink owner's sizes are raised to the maximum over its names.

use std::mem::size_of;

use serde::{Deserialize, Serialize};

use crate::model::{FsId, NodeFlags, NodeId, NodeTable, VolumeInfo};
use crate::scan::{ScanOutcome, ScanTree};

#[cfg(test)]
mod tests;

/// Which size to show and sort by.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SizeMode {
    /// Logical size (end of file).
    Logical,
    /// Allocated (on-disk) size.
    Allocated,
}

/// Totals of a directory subtree (the directory's own bytes included, itself not counted).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirStats {
    /// Sum of logical sizes (each hardlinked entity once).
    pub logical: u64,
    /// Sum of allocated sizes (each hardlinked entity once).
    pub allocated: u64,
    /// Logical bytes of cloud placeholder files (cloud reparse tag, hydrated or not).
    pub cloud_bytes: u64,
    /// Logical bytes of online-only files (`RECALL_ON_DATA_ACCESS`).
    pub online_only_bytes: u64,
    /// Files below this directory (each hardlinked entity once; link-extra rows not counted).
    pub file_count: u32,
    /// Directories below this directory, including unexpanded and not-followed ones.
    pub dir_count: u32,
}

impl DirStats {
    /// Bytes in the given mode.
    pub const fn size(&self, mode: SizeMode) -> u64 {
        match mode {
            SizeMode::Logical => self.logical,
            SizeMode::Allocated => self.allocated,
        }
    }

    fn add(&mut self, o: &Self) {
        self.logical = self.logical.saturating_add(o.logical);
        self.allocated = self.allocated.saturating_add(o.allocated);
        self.cloud_bytes = self.cloud_bytes.saturating_add(o.cloud_bytes);
        self.online_only_bytes = self.online_only_bytes.saturating_add(o.online_only_bytes);
        self.file_count = self.file_count.saturating_add(o.file_count);
        self.dir_count = self.dir_count.saturating_add(o.dir_count);
    }
}

/// "No directory slot" in `dir_index`.
const NO_DIR: u32 = u32::MAX;
/// Temporary marker during construction: node has children but is not flagged as a directory.
const NEEDS_SLOT: u32 = u32::MAX - 1;

/// A scan tree with merged hardlinks, directory totals and size-sorted children.
///
/// Built once per scan by [`aggregate`]; read-only afterwards (the query layer pages it).
#[derive(Debug, Clone)]
pub struct AggregatedTree {
    volume: VolumeInfo,
    table: NodeTable,
    root: NodeId,
    outcome: ScanOutcome,
    hardlinks_merged: bool,
    /// Per node: slot in `dir_stats` / `child_start`, or [`NO_DIR`].
    dir_index: Vec<u32>,
    /// Per directory slot.
    dir_stats: Vec<DirStats>,
    /// Per directory slot, plus one: children of slot `d` are `[child_start[d], child_start[d+1])`
    /// in both orders.
    child_start: Vec<u32>,
    by_logical: Vec<NodeId>,
    by_allocated: Vec<NodeId>,
    /// `(link-extra row, owner)`, sorted by row.
    link_owner: Vec<(NodeId, NodeId)>,
}

/// Aggregates a raw scan tree (see the [module docs](self)).
///
/// Requires the [`ScanTree`] invariant `parent id < child id` (guaranteed by the tree builder).
pub fn aggregate(tree: ScanTree) -> AggregatedTree {
    let ScanTree {
        volume,
        mut table,
        root,
        outcome,
    } = tree;
    let hardlinks_merged = volume.fs_id_stable && table.columns().fs_id;
    let link_owner = if hardlinks_merged {
        merge_hardlinks(&mut table)
    } else {
        Vec::new()
    };

    let n = table.len();
    let (dir_index, dirs) = assign_dir_slots(&table);
    let dir_stats = bottom_up(&table, &dir_index, dirs);

    let mut t = AggregatedTree {
        volume,
        table,
        root,
        outcome,
        hardlinks_merged,
        dir_index,
        dir_stats,
        child_start: Vec::new(),
        by_logical: Vec::new(),
        by_allocated: Vec::new(),
        link_owner,
    };
    t.build_children(n, dirs);
    t
}

/// Names (WTF-8) of the directories from the root (excluded) down to `dir` (included).
fn dir_path(table: &NodeTable, dir: NodeId) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    let mut cur = dir;
    while cur.is_some() {
        let p = table.parent(cur);
        if !p.is_some() {
            break; // the root's own name is the same for every node
        }
        parts.push(table.name_bytes(cur));
        cur = p;
    }
    parts.reverse();
    parts
}

/// Valid file id for hardlink merging: present and not 0 / all ones (invalid ids reported by
/// some file systems would otherwise merge unrelated files).
fn merge_key(table: &NodeTable, id: NodeId) -> Option<FsId> {
    table.fs_id(id).filter(|f| f.0 != 0 && f.0 != u128::MAX)
}

/// Marks every non-owner name of a multi-name entity as `LINK_EXTRA`, charges the owner with
/// the largest sizes of the group and returns `(row, owner)` pairs sorted by row.
fn merge_hardlinks(table: &mut NodeTable) -> Vec<(NodeId, NodeId)> {
    // Sorting 4-byte ids by their fs_id keeps the temporary memory at 4 B per file.
    let mut ids: Vec<NodeId> = (0..table.len())
        .map(|i| NodeId(i as u32))
        .filter(|&id| {
            !table.flags(id).contains(NodeFlags::IS_DIR) && merge_key(table, id).is_some()
        })
        .collect();
    ids.sort_unstable_by_key(|&id| (table.fs_id(id), id));

    let mut link_owner = Vec::new();
    let mut owner_sizes = Vec::new();
    for group in ids.chunk_by(|&a, &b| table.fs_id(a) == table.fs_id(b)) {
        if group.len() < 2 {
            continue;
        }
        // Paths are computed only for multi-name groups (rare), not for every file.
        let owner = group
            .iter()
            .map(|&id| (dir_path(table, table.parent(id)), table.name_bytes(id), id))
            .min()
            .expect("group is non-empty")
            .2;
        let logical = group.iter().map(|&id| table.logical(id)).max().unwrap_or(0);
        let allocated = group
            .iter()
            .map(|&id| table.allocated(id))
            .max()
            .unwrap_or(0);
        owner_sizes.push((owner, logical, allocated));
        link_owner.extend(
            group
                .iter()
                .filter(|&&id| id != owner)
                .map(|&id| (id, owner)),
        );
    }
    drop(ids);
    for (owner, logical, allocated) in owner_sizes {
        table.set_sizes(owner, logical, allocated);
    }
    for &(id, owner) in &link_owner {
        table.flags_mut(id).insert(NodeFlags::LINK_EXTRA);
        let (parent, name) = (table.parent(id), table.name(id));
        table.push_extra_name(owner, parent, name);
    }
    link_owner.sort_unstable();
    link_owner.shrink_to_fit();
    link_owner
}

/// Gives a slot to every directory and to any other node that has children.
fn assign_dir_slots(table: &NodeTable) -> (Vec<u32>, usize) {
    let flags = table.all_flags();
    let mut dir_index: Vec<u32> = flags
        .iter()
        .map(|f| {
            if f.contains(NodeFlags::IS_DIR) {
                NEEDS_SLOT
            } else {
                NO_DIR
            }
        })
        .collect();
    for &p in table.parents() {
        if p.is_some() {
            dir_index[p.index()] = NEEDS_SLOT;
        }
    }
    let mut dirs = 0u32;
    for slot in &mut dir_index {
        if *slot == NEEDS_SLOT {
            *slot = dirs;
            dirs += 1;
        }
    }
    (dir_index, dirs as usize)
}

/// Bytes and counts a node itself adds to its parent (excluding its subtree).
fn own_contribution(table: &NodeTable, id: NodeId) -> DirStats {
    let f = table.flags(id);
    let is_dir = f.contains(NodeFlags::IS_DIR);
    if f.contains(NodeFlags::LINK_EXTRA) {
        return DirStats::default();
    }
    if is_dir {
        let mut s = DirStats {
            dir_count: 1,
            ..DirStats::default()
        };
        if !f.contains(NodeFlags::UNEXPANDED) && !f.contains(NodeFlags::NOT_FOLLOWED) {
            s.logical = table.logical(id);
            s.allocated = table.allocated(id);
        }
        return s;
    }
    let logical = table.logical(id);
    if f.contains(NodeFlags::FOLDED_FILES) {
        let info = table.folded(id).copied().unwrap_or_default();
        return DirStats {
            logical,
            allocated: table.allocated(id),
            cloud_bytes: info.cloud_bytes,
            online_only_bytes: info.online_only_bytes,
            file_count: info.file_count,
            dir_count: 0,
        };
    }
    DirStats {
        logical,
        allocated: table.allocated(id),
        cloud_bytes: if table.reparse_tag(id).is_cloud() {
            logical
        } else {
            0
        },
        online_only_bytes: if f.contains(NodeFlags::ONLINE_ONLY) {
            logical
        } else {
            0
        },
        file_count: 1,
        dir_count: 0,
    }
}

/// Computes [`DirStats`] for every slot. A slotted node keeps its own bytes in its stats; its
/// own count (as a file or directory) is only added to the parent.
fn bottom_up(table: &NodeTable, dir_index: &[u32], dirs: usize) -> Vec<DirStats> {
    let mut stats = vec![DirStats::default(); dirs];
    let parents = table.parents();
    for i in (0..table.len()).rev() {
        let id = NodeId(i as u32);
        let own = own_contribution(table, id);
        let contribution = match dir_index[i] {
            NO_DIR => own,
            d => {
                let s = &mut stats[d as usize];
                // Own bytes stay in the node's totals; own counts do not (itself not counted).
                s.add(&DirStats {
                    file_count: 0,
                    dir_count: 0,
                    ..own
                });
                DirStats {
                    file_count: s.file_count.saturating_add(own.file_count),
                    dir_count: s.dir_count.saturating_add(own.dir_count),
                    ..*s
                }
            }
        };
        let p = parents[i];
        if p.is_some() {
            debug_assert!(p.0 < id.0, "parent {p:?} must precede child {id:?}");
            let pd = dir_index[p.index()];
            stats[pd as usize].add(&contribution);
        }
    }
    stats
}

impl AggregatedTree {
    fn build_children(&mut self, n: usize, dirs: usize) {
        let parents = self.table.parents();
        let mut child_start = vec![0u32; dirs + 1];
        for &p in parents {
            if p.is_some() {
                child_start[self.dir_index[p.index()] as usize + 1] += 1;
            }
        }
        for d in 0..dirs {
            child_start[d + 1] += child_start[d];
        }
        let total = child_start[dirs] as usize;
        let mut cursor = child_start.clone();
        let mut by_logical = vec![NodeId::NONE; total];
        for (i, &p) in parents.iter().enumerate().take(n) {
            if p.is_some() {
                let c = &mut cursor[self.dir_index[p.index()] as usize];
                by_logical[*c as usize] = NodeId(i as u32);
                *c += 1;
            }
        }
        let mut by_allocated = by_logical.clone();
        for d in 0..dirs {
            let r = child_start[d] as usize..child_start[d + 1] as usize;
            self.sort_children(&mut by_logical[r.clone()], SizeMode::Logical);
            self.sort_children(&mut by_allocated[r], SizeMode::Allocated);
        }
        self.child_start = child_start;
        self.by_logical = by_logical;
        self.by_allocated = by_allocated;
    }

    fn sort_children(&self, children: &mut [NodeId], mode: SizeMode) {
        if children.len() < 2 {
            return;
        }
        children.sort_unstable_by(|&a, &b| {
            self.size(b, mode)
                .cmp(&self.size(a, mode))
                .then_with(|| self.table.name_bytes(a).cmp(self.table.name_bytes(b)))
                .then(a.cmp(&b))
        });
    }

    /// The scanned volume.
    pub fn volume(&self) -> &VolumeInfo {
        &self.volume
    }

    /// The node table (flags include `LINK_EXTRA` / `HAS_EXTRA_NAMES`; sizes are per entry).
    pub fn table(&self) -> &NodeTable {
        &self.table
    }

    /// The scan root (`NodeId(0)`).
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Skips and not-followed counts of the scan.
    pub fn outcome(&self) -> &ScanOutcome {
        &self.outcome
    }

    /// Number of nodes (rows), link-extra rows included.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    /// `true` if there are no nodes.
    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// `true` in folder-only (degraded) mode: per-file nodes were dropped to save memory and
    /// each directory's files are folded into one [`NodeFlags::FOLDED_FILES`] leaf. Totals are
    /// still complete, but features that need individual files (classification, duplicates,
    /// actions on files) must not run on such a tree.
    pub fn is_folder_only(&self) -> bool {
        self.outcome.folder_only
    }

    /// `true` if hardlinks were merged by `fs_id` (volume with stable ids).
    pub fn hardlinks_merged(&self) -> bool {
        self.hardlinks_merged
    }

    /// Size a node contributes to its parent: subtree total for directories, own size for
    /// files, 0 for link-extra rows and for unexpanded / not-followed directories.
    pub fn size(&self, id: NodeId, mode: SizeMode) -> u64 {
        match self.dir_index[id.index()] {
            NO_DIR => own_contribution(&self.table, id).size(mode),
            d => self.dir_stats[d as usize].size(mode),
        }
    }

    /// Subtree totals of a directory (`None` for files).
    pub fn stats(&self, id: NodeId) -> Option<&DirStats> {
        match self.dir_index[id.index()] {
            NO_DIR => None,
            d => Some(&self.dir_stats[d as usize]),
        }
    }

    /// Children of `id` sorted by `mode` size descending, then name bytes, then id (empty for
    /// files). Page with `children(..).get(offset..).take(limit)`; for ascending order iterate
    /// in reverse.
    pub fn children(&self, id: NodeId, mode: SizeMode) -> &[NodeId] {
        match self.dir_index[id.index()] {
            NO_DIR => &[],
            d => {
                let r = self.child_start[d as usize] as usize
                    ..self.child_start[d as usize + 1] as usize;
                match mode {
                    SizeMode::Logical => &self.by_logical[r],
                    SizeMode::Allocated => &self.by_allocated[r],
                }
            }
        }
    }

    /// Number of children of `id`.
    pub fn child_count(&self, id: NodeId) -> usize {
        self.children(id, SizeMode::Allocated).len()
    }

    /// For a link-extra row, the node that owns the entity (and is charged with its size).
    pub fn link_owner(&self, id: NodeId) -> Option<NodeId> {
        self.link_owner
            .binary_search_by_key(&id, |&(row, _)| row)
            .ok()
            .map(|i| self.link_owner[i].1)
    }

    /// Heap bytes of the aggregation structures (excluding the node table).
    pub fn heap_bytes(&self) -> usize {
        fn cap<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }
        cap(&self.dir_index)
            + cap(&self.dir_stats)
            + cap(&self.child_start)
            + cap(&self.by_logical)
            + cap(&self.by_allocated)
            + cap(&self.link_owner)
    }
}
