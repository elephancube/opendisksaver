//! Column-oriented node table (plan §3.1).
//!
//! One row per file-system object; each field is its own `Vec` so hot columns (sizes, parents)
//! stay dense. Optional per-volume columns are allocated only when the scanner can fill them;
//! inside an allocated column a sentinel marks "unknown" for individual nodes.
//!
//! Children lists (CSR) and size aggregation are built by later stages, not here.

use std::collections::HashMap;
use std::mem::size_of;

use super::{FsId, ModelError, NameArena, NameRef, NodeFlags, NodeId, Times};
use crate::attrs::{FileAttrs, ReparseTag};

/// Sentinel in the link-count column: count unknown.
pub const LINK_COUNT_UNKNOWN: u32 = u32::MAX;
/// Sentinel in the stream-count column: alternate data streams unknown.
pub const STREAM_COUNT_UNKNOWN: u32 = u32::MAX;

/// Optional columns of a [`NodeTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    /// File system ID (only for volumes with stable IDs).
    FsId,
    /// Hardlink count (MFT scans only).
    LinkCount,
    /// Alternate data stream count and size (MFT scans only).
    Streams,
}

/// Which optional columns to allocate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OptionalColumns {
    /// Allocate the `fs_id` column (set when the volume's `fs_id_stable` is true).
    pub fs_id: bool,
    /// Allocate the `link_count` column (unknown in Walk mode).
    pub link_count: bool,
    /// Allocate the stream columns (unknown in Walk mode).
    pub streams: bool,
}

/// Alternate data streams of a node (unnamed `$DATA` excluded).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamInfo {
    /// Number of named data streams.
    pub count: u32,
    /// Total allocated bytes of those streams.
    pub bytes: u64,
}

/// A secondary hardlink name of a node: `(node, parent, name)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtraName {
    /// Node that carries the name.
    pub node: NodeId,
    /// Directory containing this name.
    pub parent: NodeId,
    /// The name.
    pub name: NameRef,
}

/// What a [`NodeFlags::FOLDED_FILES`] node stands for (folder-only mode).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FoldedFiles {
    /// Number of files folded into the node.
    pub file_count: u32,
    /// Logical bytes of cloud placeholder files among them.
    pub cloud_bytes: u64,
    /// Logical bytes of online-only files among them.
    pub online_only_bytes: u64,
}

/// OS-specific per-node data (macOS APFS clones, dataless files, …). Empty in v1.0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PlatformExtra {}

/// Values for the always-present columns of a new node.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NewNode {
    /// Parent directory, or [`NodeId::NONE`] for the scan root.
    pub parent: NodeId,
    /// Primary name, stored in the table's arena (see [`NodeTable::names_mut`]).
    pub name: NameRef,
    /// Logical size (end of file) in bytes.
    pub logical: u64,
    /// Allocated (on-disk) size in bytes.
    pub allocated: u64,
    /// File attributes.
    pub attrs: FileAttrs,
    /// Reparse tag ([`ReparseTag::NONE`] if none).
    pub reparse_tag: ReparseTag,
    /// Timestamps.
    pub times: Times,
    /// Flags.
    pub flags: NodeFlags,
}

#[derive(Debug, Clone, Default)]
struct StreamColumns {
    count: Vec<u32>,
    bytes: Vec<u64>,
}

/// Column-oriented table of all nodes of one scan.
#[derive(Debug, Clone, Default)]
pub struct NodeTable {
    names: NameArena,
    parent: Vec<NodeId>,
    name: Vec<NameRef>,
    logical: Vec<u64>,
    allocated: Vec<u64>,
    attrs: Vec<FileAttrs>,
    reparse_tag: Vec<ReparseTag>,
    times: Vec<Times>,
    flags: Vec<NodeFlags>,
    fs_id: Option<Vec<FsId>>,
    link_count: Option<Vec<u32>>,
    streams: Option<StreamColumns>,
    extra_names: Vec<ExtraName>,
    platform_extra: HashMap<NodeId, PlatformExtra>,
    folded: HashMap<NodeId, FoldedFiles>,
}

// Memory budget (spec §5.2, plan §3.1): ~70 B of fixed columns + 20–30 B of names + 8 B CSR
// ≈ 100 B per node; with every optional column (MFT scan on NTFS) stay within ~160 B.
const _MEMORY_BUDGET_CHECK: () = {
    assert!(NodeTable::BASE_BYTES_PER_NODE <= 72);
    assert!(NodeTable::BASE_BYTES_PER_NODE + NodeTable::OPTIONAL_BYTES_PER_NODE + 30 + 8 <= 160);
};

impl NodeTable {
    /// Bytes per node of the always-present columns.
    pub const BASE_BYTES_PER_NODE: usize = size_of::<NodeId>()
        + size_of::<NameRef>()
        + 2 * size_of::<u64>()
        + size_of::<FileAttrs>()
        + size_of::<ReparseTag>()
        + size_of::<Times>()
        + size_of::<NodeFlags>();

    /// Bytes per node of all optional columns together.
    pub const OPTIONAL_BYTES_PER_NODE: usize =
        size_of::<FsId>() + size_of::<u32>() + size_of::<u32>() + size_of::<u64>();

    /// Creates an empty table with the given optional columns.
    pub fn new(columns: OptionalColumns) -> Self {
        Self::with_capacity(columns, 0, 0)
    }

    /// Creates an empty table with room for `nodes` nodes and `name_bytes` bytes of names.
    pub fn with_capacity(columns: OptionalColumns, nodes: usize, name_bytes: usize) -> Self {
        Self {
            names: NameArena::with_capacity(name_bytes),
            parent: Vec::with_capacity(nodes),
            name: Vec::with_capacity(nodes),
            logical: Vec::with_capacity(nodes),
            allocated: Vec::with_capacity(nodes),
            attrs: Vec::with_capacity(nodes),
            reparse_tag: Vec::with_capacity(nodes),
            times: Vec::with_capacity(nodes),
            flags: Vec::with_capacity(nodes),
            fs_id: columns.fs_id.then(|| Vec::with_capacity(nodes)),
            link_count: columns.link_count.then(|| Vec::with_capacity(nodes)),
            streams: columns.streams.then(|| StreamColumns {
                count: Vec::with_capacity(nodes),
                bytes: Vec::with_capacity(nodes),
            }),
            extra_names: Vec::new(),
            platform_extra: HashMap::new(),
            folded: HashMap::new(),
        }
    }

    /// Which optional columns are allocated.
    pub fn columns(&self) -> OptionalColumns {
        OptionalColumns {
            fs_id: self.fs_id.is_some(),
            link_count: self.link_count.is_some(),
            streams: self.streams.is_some(),
        }
    }

    /// Number of nodes.
    pub fn len(&self) -> usize {
        self.parent.len()
    }

    /// `true` if the table has no nodes.
    pub fn is_empty(&self) -> bool {
        self.parent.is_empty()
    }

    /// The name arena.
    pub fn names(&self) -> &NameArena {
        &self.names
    }

    /// The name arena, for storing names before [`Self::push`].
    pub fn names_mut(&mut self) -> &mut NameArena {
        &mut self.names
    }

    /// Appends a node; optional columns start as unknown.
    pub fn push(&mut self, n: NewNode) -> Result<NodeId, ModelError> {
        let id = u32::try_from(self.len())
            .ok()
            .filter(|&i| i != NodeId::NONE.0)
            .map(NodeId)
            .ok_or(ModelError::TooManyNodes)?;
        self.parent.push(n.parent);
        self.name.push(n.name);
        self.logical.push(n.logical);
        self.allocated.push(n.allocated);
        self.attrs.push(n.attrs);
        self.reparse_tag.push(n.reparse_tag);
        self.times.push(n.times);
        self.flags.push(n.flags);
        if let Some(c) = &mut self.fs_id {
            c.push(FsId::UNKNOWN);
        }
        if let Some(c) = &mut self.link_count {
            c.push(LINK_COUNT_UNKNOWN);
        }
        if let Some(c) = &mut self.streams {
            c.count.push(STREAM_COUNT_UNKNOWN);
            c.bytes.push(0);
        }
        Ok(id)
    }

    /// Adds a secondary hardlink name and marks the node with [`NodeFlags::HAS_EXTRA_NAMES`].
    pub fn push_extra_name(&mut self, node: NodeId, parent: NodeId, name: NameRef) {
        self.flags[node.index()].insert(NodeFlags::HAS_EXTRA_NAMES);
        self.extra_names.push(ExtraName { node, parent, name });
    }

    /// All secondary hardlink names.
    pub fn extra_names(&self) -> &[ExtraName] {
        &self.extra_names
    }

    /// All `(parent, name)` pairs of a node, primary first.
    ///
    /// Extra names are found by a linear scan, skipped entirely for nodes without
    /// [`NodeFlags::HAS_EXTRA_NAMES`].
    pub fn names_of(&self, id: NodeId) -> impl Iterator<Item = (NodeId, NameRef)> + '_ {
        let extras: &[ExtraName] = if self.flags(id).contains(NodeFlags::HAS_EXTRA_NAMES) {
            &self.extra_names
        } else {
            &[]
        };
        std::iter::once((self.parent(id), self.name(id))).chain(
            extras
                .iter()
                .filter(move |e| e.node == id)
                .map(|e| (e.parent, e.name)),
        )
    }

    // ----- always-present columns (panic on out-of-range ids) -----

    /// Parent directory ([`NodeId::NONE`] for the root).
    pub fn parent(&self, id: NodeId) -> NodeId {
        self.parent[id.index()]
    }
    /// Primary name reference.
    pub fn name(&self, id: NodeId) -> NameRef {
        self.name[id.index()]
    }
    /// Primary name as WTF-8 bytes.
    pub fn name_bytes(&self, id: NodeId) -> &[u8] {
        self.names.get(self.name(id))
    }
    /// Primary name for display (unpaired surrogates become U+FFFD).
    pub fn display_name(&self, id: NodeId) -> std::borrow::Cow<'_, str> {
        self.names.display(self.name(id))
    }
    /// Logical size.
    pub fn logical(&self, id: NodeId) -> u64 {
        self.logical[id.index()]
    }
    /// Allocated (on-disk) size.
    pub fn allocated(&self, id: NodeId) -> u64 {
        self.allocated[id.index()]
    }
    /// File attributes.
    pub fn attrs(&self, id: NodeId) -> FileAttrs {
        self.attrs[id.index()]
    }
    /// Reparse tag.
    pub fn reparse_tag(&self, id: NodeId) -> ReparseTag {
        self.reparse_tag[id.index()]
    }
    /// Timestamps.
    pub fn times(&self, id: NodeId) -> Times {
        self.times[id.index()]
    }
    /// Flags.
    pub fn flags(&self, id: NodeId) -> NodeFlags {
        self.flags[id.index()]
    }

    /// Sets the parent.
    pub fn set_parent(&mut self, id: NodeId, parent: NodeId) {
        self.parent[id.index()] = parent;
    }
    /// Sets both sizes.
    pub fn set_sizes(&mut self, id: NodeId, logical: u64, allocated: u64) {
        self.logical[id.index()] = logical;
        self.allocated[id.index()] = allocated;
    }
    /// Sets the attributes.
    pub fn set_attrs(&mut self, id: NodeId, attrs: FileAttrs) {
        self.attrs[id.index()] = attrs;
    }
    /// Sets the reparse tag.
    pub fn set_reparse_tag(&mut self, id: NodeId, tag: ReparseTag) {
        self.reparse_tag[id.index()] = tag;
    }
    /// Sets the timestamps.
    pub fn set_times(&mut self, id: NodeId, times: Times) {
        self.times[id.index()] = times;
    }
    /// Mutable access to the flags.
    pub fn flags_mut(&mut self, id: NodeId) -> &mut NodeFlags {
        &mut self.flags[id.index()]
    }

    /// Whole-column read access for aggregation passes.
    pub fn parents(&self) -> &[NodeId] {
        &self.parent
    }
    /// Logical sizes of all nodes.
    pub fn logical_sizes(&self) -> &[u64] {
        &self.logical
    }
    /// Allocated sizes of all nodes.
    pub fn allocated_sizes(&self) -> &[u64] {
        &self.allocated
    }
    /// Flags of all nodes.
    pub fn all_flags(&self) -> &[NodeFlags] {
        &self.flags
    }

    // ----- optional columns -----

    /// File ID, or `None` if the column is absent or the value unknown.
    pub fn fs_id(&self, id: NodeId) -> Option<FsId> {
        let v = *self.fs_id.as_ref()?.get(id.index())?;
        (v != FsId::UNKNOWN).then_some(v)
    }

    /// Hardlink count, or `None` if unknown.
    pub fn link_count(&self, id: NodeId) -> Option<u32> {
        let v = *self.link_count.as_ref()?.get(id.index())?;
        (v != LINK_COUNT_UNKNOWN).then_some(v)
    }

    /// Alternate data streams, or `None` if unknown.
    pub fn streams(&self, id: NodeId) -> Option<StreamInfo> {
        let c = self.streams.as_ref()?;
        let count = *c.count.get(id.index())?;
        (count != STREAM_COUNT_UNKNOWN).then(|| StreamInfo {
            count,
            bytes: c.bytes[id.index()],
        })
    }

    /// Sets (or with `None`, clears to unknown) the file ID.
    pub fn set_fs_id(&mut self, id: NodeId, v: Option<FsId>) -> Result<(), ModelError> {
        let c = self
            .fs_id
            .as_mut()
            .ok_or(ModelError::ColumnAbsent(Column::FsId))?;
        c[id.index()] = v.unwrap_or(FsId::UNKNOWN);
        Ok(())
    }

    /// Sets (or clears) the hardlink count. A count of [`LINK_COUNT_UNKNOWN`] reads back as
    /// unknown.
    pub fn set_link_count(&mut self, id: NodeId, v: Option<u32>) -> Result<(), ModelError> {
        let c = self
            .link_count
            .as_mut()
            .ok_or(ModelError::ColumnAbsent(Column::LinkCount))?;
        c[id.index()] = v.unwrap_or(LINK_COUNT_UNKNOWN);
        Ok(())
    }

    /// Sets (or clears) the alternate data stream info.
    pub fn set_streams(&mut self, id: NodeId, v: Option<StreamInfo>) -> Result<(), ModelError> {
        let c = self
            .streams
            .as_mut()
            .ok_or(ModelError::ColumnAbsent(Column::Streams))?;
        let s = v.unwrap_or(StreamInfo {
            count: STREAM_COUNT_UNKNOWN,
            bytes: 0,
        });
        c.count[id.index()] = s.count;
        c.bytes[id.index()] = s.bytes;
        Ok(())
    }

    /// Platform-specific data of a node.
    pub fn platform_extra(&self, id: NodeId) -> Option<&PlatformExtra> {
        self.platform_extra.get(&id)
    }

    /// Attaches platform-specific data to a node.
    pub fn set_platform_extra(&mut self, id: NodeId, extra: PlatformExtra) {
        self.platform_extra.insert(id, extra);
    }

    /// What a [`NodeFlags::FOLDED_FILES`] node stands for (`None` for every other node).
    pub fn folded(&self, id: NodeId) -> Option<&FoldedFiles> {
        self.folded.get(&id)
    }

    /// Records what a [`NodeFlags::FOLDED_FILES`] node stands for.
    pub fn set_folded(&mut self, id: NodeId, info: FoldedFiles) {
        self.folded.insert(id, info);
    }

    // ----- memory -----

    /// Approximate heap bytes held by the table (capacities, not lengths).
    pub fn heap_bytes(&self) -> usize {
        fn cap<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }
        let mut total = self.names.heap_bytes()
            + cap(&self.parent)
            + cap(&self.name)
            + cap(&self.logical)
            + cap(&self.allocated)
            + cap(&self.attrs)
            + cap(&self.reparse_tag)
            + cap(&self.times)
            + cap(&self.flags)
            + cap(&self.extra_names)
            + self.platform_extra.capacity() * size_of::<(NodeId, PlatformExtra)>()
            + self.folded.capacity() * size_of::<(NodeId, FoldedFiles)>();
        if let Some(c) = &self.fs_id {
            total += cap(c);
        }
        if let Some(c) = &self.link_count {
            total += cap(c);
        }
        if let Some(c) = &self.streams {
            total += cap(&c.count) + cap(&c.bytes);
        }
        total
    }

    /// Releases spare capacity in all columns (call once the scan is complete).
    pub fn shrink_to_fit(&mut self) {
        self.names.shrink_to_fit();
        self.parent.shrink_to_fit();
        self.name.shrink_to_fit();
        self.logical.shrink_to_fit();
        self.allocated.shrink_to_fit();
        self.attrs.shrink_to_fit();
        self.reparse_tag.shrink_to_fit();
        self.times.shrink_to_fit();
        self.flags.shrink_to_fit();
        self.extra_names.shrink_to_fit();
        self.platform_extra.shrink_to_fit();
        if let Some(c) = &mut self.fs_id {
            c.shrink_to_fit();
        }
        if let Some(c) = &mut self.link_count {
            c.shrink_to_fit();
        }
        if let Some(c) = &mut self.streams {
            c.count.shrink_to_fit();
            c.bytes.shrink_to_fit();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: OptionalColumns = OptionalColumns {
        fs_id: true,
        link_count: true,
        streams: true,
    };

    fn file(t: &mut NodeTable, parent: NodeId, name: &str, size: u64) -> NodeId {
        let name = t.names_mut().push_str(name).unwrap();
        t.push(NewNode {
            parent,
            name,
            logical: size,
            allocated: size,
            ..NewNode::default()
        })
        .unwrap()
    }

    #[test]
    fn fixed_column_sizes() {
        assert_eq!(size_of::<NodeId>(), 4);
        assert_eq!(size_of::<NameRef>(), 8);
        assert_eq!(size_of::<FileAttrs>(), 4);
        assert_eq!(size_of::<ReparseTag>(), 4);
        assert_eq!(size_of::<Times>(), 24);
        assert_eq!(size_of::<NodeFlags>(), 2);
        assert_eq!(size_of::<FsId>(), 16);
        assert_eq!(NodeTable::BASE_BYTES_PER_NODE, 62);
        assert_eq!(NodeTable::OPTIONAL_BYTES_PER_NODE, 32);
        // Plan §3.1 budget: ~70 B fixed (62 B here) + 20–30 B names + 8 B CSR ≈ 100 B;
        // with every optional column (MFT scan on NTFS) stay within ~160 B.
        // Upper bounds are enforced at compile time; see `_MEMORY_BUDGET_CHECK`.
    }

    #[test]
    fn heap_bytes_per_node_within_budget() {
        let n = 10_000;
        let mut t = NodeTable::with_capacity(ALL, n, n * 25);
        let root = file(&mut t, NodeId::NONE, "", 0);
        for i in 1..n {
            file(&mut t, root, &format!("document_{i:010}.txt"), 1); // 25 bytes
        }
        t.shrink_to_fit();
        let per_node = t.heap_bytes() / n;
        assert!(per_node <= 130, "{per_node} B/node");
    }

    #[test]
    fn push_and_read_back() {
        let mut t = NodeTable::new(OptionalColumns::default());
        assert!(t.is_empty());
        let root = file(&mut t, NodeId::NONE, "", 0);
        let dir = file(&mut t, root, "dir", 0);
        t.flags_mut(dir).insert(NodeFlags::IS_DIR);
        t.set_attrs(dir, FileAttrs::DIRECTORY);
        let f = file(&mut t, dir, "a.txt", 5);
        t.set_sizes(f, 5, 4096);
        t.set_reparse_tag(f, ReparseTag::cloud(0));
        let times = Times {
            created: 1,
            modified: 2,
            accessed: 3,
        };
        t.set_times(f, times);

        assert_eq!((root, dir, f), (NodeId(0), NodeId(1), NodeId(2)));
        assert_eq!(t.len(), 3);
        assert_eq!(t.parent(root), NodeId::NONE);
        assert_eq!(t.parent(f), dir);
        assert_eq!(t.name_bytes(f), b"a.txt");
        assert_eq!(t.display_name(dir), "dir");
        assert_eq!((t.logical(f), t.allocated(f)), (5, 4096));
        assert!(t.reparse_tag(f).is_cloud());
        assert_eq!(t.times(f), times);
        assert!(t.flags(dir).contains(NodeFlags::IS_DIR));
        assert!(t.attrs(dir).is_dir());
        assert_eq!(t.allocated_sizes(), &[0, 0, 4096]);
    }

    #[test]
    fn absent_optional_columns_read_as_unknown_and_reject_writes() {
        let mut t = NodeTable::new(OptionalColumns::default());
        let a = file(&mut t, NodeId::NONE, "a", 1);
        assert_eq!(t.fs_id(a), None);
        assert_eq!(t.link_count(a), None);
        assert_eq!(t.streams(a), None);
        assert_eq!(
            t.set_fs_id(a, Some(FsId(1))),
            Err(ModelError::ColumnAbsent(Column::FsId))
        );
        assert_eq!(
            t.set_link_count(a, Some(1)),
            Err(ModelError::ColumnAbsent(Column::LinkCount))
        );
        assert_eq!(
            t.set_streams(a, None),
            Err(ModelError::ColumnAbsent(Column::Streams))
        );
    }

    #[test]
    fn sentinel_semantics_of_optional_columns() {
        let mut t = NodeTable::new(ALL);
        assert_eq!(t.columns(), ALL);
        let a = file(&mut t, NodeId::NONE, "a", 1);
        // Freshly pushed nodes are unknown.
        assert_eq!(t.fs_id(a), None);
        assert_eq!(t.link_count(a), None);
        assert_eq!(t.streams(a), None);

        t.set_fs_id(a, Some(FsId(0x0001_0000_0000_0005))).unwrap();
        t.set_link_count(a, Some(2)).unwrap();
        let s = StreamInfo {
            count: 1,
            bytes: 26,
        };
        t.set_streams(a, Some(s)).unwrap();
        assert_eq!(t.fs_id(a), Some(FsId(0x0001_0000_0000_0005)));
        assert_eq!(t.link_count(a), Some(2));
        assert_eq!(t.streams(a), Some(s));
        // Zero is a real value, not "unknown".
        t.set_link_count(a, Some(0)).unwrap();
        t.set_streams(a, Some(StreamInfo::default())).unwrap();
        t.set_fs_id(a, Some(FsId(0))).unwrap();
        assert_eq!(t.link_count(a), Some(0));
        assert_eq!(t.streams(a), Some(StreamInfo::default()));
        assert_eq!(t.fs_id(a), Some(FsId(0)));

        t.set_fs_id(a, None).unwrap();
        t.set_link_count(a, None).unwrap();
        t.set_streams(a, None).unwrap();
        assert_eq!(t.fs_id(a), None);
        assert_eq!(t.link_count(a), None);
        assert_eq!(t.streams(a), None);
    }

    #[test]
    fn extra_names() {
        let mut t = NodeTable::new(ALL);
        let root = file(&mut t, NodeId::NONE, "", 0);
        let d1 = file(&mut t, root, "d1", 0);
        let d2 = file(&mut t, root, "d2", 0);
        let f = file(&mut t, d1, "x", 10);
        let other = file(&mut t, d1, "y", 10);
        let alias = t.names_mut().push_str("x-link").unwrap();
        t.push_extra_name(f, d2, alias);

        assert!(t.flags(f).contains(NodeFlags::HAS_EXTRA_NAMES));
        assert!(!t.flags(other).contains(NodeFlags::HAS_EXTRA_NAMES));
        let names: Vec<_> = t
            .names_of(f)
            .map(|(p, n)| (p, t.names().get(n).to_vec()))
            .collect();
        assert_eq!(names, [(d1, b"x".to_vec()), (d2, b"x-link".to_vec())]);
        assert_eq!(t.names_of(other).count(), 1);
        assert_eq!(t.extra_names().len(), 1);
    }

    #[test]
    fn platform_extra_is_sparse() {
        let mut t = NodeTable::new(OptionalColumns::default());
        let a = file(&mut t, NodeId::NONE, "a", 1);
        assert!(t.platform_extra(a).is_none());
        t.set_platform_extra(a, PlatformExtra::default());
        assert!(t.platform_extra(a).is_some());
    }
}
