//! Builds a [`NodeTable`] from scan batches arriving in any order.
//!
//! Concurrency: producers send [`ScanMessage`]s through a bounded `mpsc` channel
//! ([`ChannelSink`]) and one consumer thread owns the [`TreeBuilder`]. Pushing to the SoA table
//! needs `&mut` and is cheap compared with directory enumeration, so a single consumer never
//! becomes the bottleneck, producers never contend on a lock, and the bound applies
//! back-pressure instead of buffering a whole volume in the channel.
//!
//! Ordering: a batch whose directory is not known yet is parked until the entry declaring that
//! directory arrives. Nodes are therefore only ever pushed below an existing parent, which
//! guarantees `parent id < child id` (bottom-up aggregation can iterate ids in reverse).

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, SyncSender};

use super::{DirBatch, RawEntry, ScanError, ScanSink, TempDirRef};
use crate::model::{FoldedFiles, NewNode, NodeFlags, NodeId, NodeTable, OptionalColumns};

/// A message from a scanner to the builder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanMessage {
    /// The scan root (see [`ScanSink::root`]).
    Root {
        /// WTF-8 name of the root.
        name: Vec<u8>,
        /// Its metadata.
        entry: RawEntry,
    },
    /// Contents of a directory.
    Batch(DirBatch),
}

/// [`ScanSink`] that forwards to a builder thread over a bounded channel.
#[derive(Debug, Clone)]
pub struct ChannelSink {
    tx: SyncSender<ScanMessage>,
}

impl ChannelSink {
    /// Wraps the sending half of a channel whose receiver feeds [`TreeBuilder::consume`].
    pub fn new(tx: SyncSender<ScanMessage>) -> Self {
        Self { tx }
    }

    fn send(&self, m: ScanMessage) -> Result<(), ScanError> {
        self.tx.send(m).map_err(|_| ScanError::SinkClosed)
    }
}

impl ScanSink for ChannelSink {
    fn root(&self, name: &[u8], entry: RawEntry) -> Result<(), ScanError> {
        self.send(ScanMessage::Root {
            name: name.to_vec(),
            entry,
        })
    }

    fn batch(&self, batch: DirBatch) -> Result<(), ScanError> {
        self.send(ScanMessage::Batch(batch))
    }
}

/// A finished, unaggregated tree.
#[derive(Debug, Clone)]
pub struct BuiltTree {
    /// All nodes (parents precede children).
    pub table: NodeTable,
    /// The root (`NodeId(0)`).
    pub root: NodeId,
    /// Entries dropped because their directory was never declared.
    pub orphaned: u64,
    /// The table is folder-only (see [`BuildLimits`]).
    pub folder_only: bool,
}

/// Memory limits of the tree builder (spec §5.2 degraded mode).
///
/// Rule: once the table holds more than `max_nodes` nodes (files and directories together), the
/// builder switches to **folder-only** mode: all file nodes collected so far are dropped, and
/// from then on files are not stored either. Directories keep their nodes; the files directly
/// inside a directory are summed into one synthetic leaf flagged [`NodeFlags::FOLDED_FILES`]
/// (with a file count, cloud and online-only bytes in [`NodeTable::folded`]). Totals therefore
/// stay equal to a full build, with one exception: hardlinks of dropped files cannot be merged
/// any more, so every name of a hardlinked file is counted. The switch is checked between
/// batches, so the table may overshoot the limit by one batch plus any parked subtrees.
///
/// The default keeps the spec target "5M files in at most 1 GB" also at the peak: while
/// switching, the old table and the new one exist together, which at 5.0 million nodes took
/// 1040 MiB (about 130 B per node plus the maps of the new table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildLimits {
    /// Node count above which the builder goes folder-only. `usize::MAX` disables the switch.
    pub max_nodes: usize,
}

impl BuildLimits {
    /// Default [`Self::max_nodes`].
    pub const DEFAULT_MAX_NODES: usize = 4_750_000;
}

impl Default for BuildLimits {
    fn default() -> Self {
        Self {
            max_nodes: Self::DEFAULT_MAX_NODES,
        }
    }
}

/// Name of the synthetic [`NodeFlags::FOLDED_FILES`] leaf (the UI shows a localized label).
pub const FOLDED_FILES_NAME: &str = "(files)";

/// Turns [`ScanMessage`]s into a [`NodeTable`].
///
/// Records per node what aggregation needs: `fs_id` (if the column exists), link count and
/// streams (if their columns exist), `IS_DIR`, `ONLINE_ONLY` (files with
/// `RECALL_ON_DATA_ACCESS`) and the scanner flags `UNEXPANDED` / `NOT_FOLLOWED` /
/// `INCOMPLETE`. It neither merges hardlinks nor sums sizes.
#[derive(Debug)]
pub struct TreeBuilder {
    table: NodeTable,
    columns: OptionalColumns,
    root: Option<NodeId>,
    dirs: HashMap<TempDirRef, NodeId>,
    pending: HashMap<TempDirRef, Vec<DirBatch>>,
    pending_entries: u64,
    limits: BuildLimits,
    /// `Some` once folder-only: files directly inside each directory, summed.
    folded: Option<HashMap<NodeId, FoldedFiles>>,
    folded_sizes: HashMap<NodeId, (u64, u64)>,
}

impl TreeBuilder {
    /// A builder producing a table with the given optional columns and the default limits.
    pub fn new(columns: OptionalColumns) -> Self {
        Self::with_limits(columns, BuildLimits::default())
    }

    /// A builder with explicit [`BuildLimits`].
    pub fn with_limits(columns: OptionalColumns, limits: BuildLimits) -> Self {
        Self {
            limits,
            folded: None,
            folded_sizes: HashMap::new(),
            table: NodeTable::new(columns),
            columns,
            root: None,
            dirs: HashMap::new(),
            pending: HashMap::new(),
            pending_entries: 0,
        }
    }

    /// Applies one message.
    pub fn add(&mut self, msg: ScanMessage) -> Result<(), ScanError> {
        match msg {
            ScanMessage::Root { name, entry } => self.add_root(&name, entry).map(drop),
            ScanMessage::Batch(b) => self.add_batch(b),
        }?;
        self.maybe_fold();
        Ok(())
    }

    /// Adds the root node. Must be called exactly once; batches may come before it.
    pub fn add_root(&mut self, name: &[u8], entry: RawEntry) -> Result<NodeId, ScanError> {
        if self.root.is_some() {
            return Err(ScanError::Protocol("root reported twice".into()));
        }
        // Nothing is pushed before the root (earlier batches are parked), so this is NodeId(0).
        let mut work = Vec::new();
        let id = self.push(NodeId::NONE, name, &entry, &mut work)?;
        self.root = Some(id);
        self.drain(work)?;
        Ok(id)
    }

    /// Adds a batch, now if its directory is known or later when it is declared.
    pub fn add_batch(&mut self, batch: DirBatch) -> Result<(), ScanError> {
        match self.dirs.get(&batch.dir) {
            Some(&parent) => self.drain(vec![(parent, batch)]),
            None => {
                self.pending_entries += batch.len() as u64;
                self.pending.entry(batch.dir).or_default().push(batch);
                Ok(())
            }
        }
    }

    /// Receives messages until all senders are dropped, then [`Self::finish`]es. Returns early
    /// (dropping the receiver, so senders see [`ScanError::SinkClosed`]) on the first error.
    pub fn consume(mut self, rx: Receiver<ScanMessage>) -> Result<BuiltTree, ScanError> {
        for msg in rx {
            self.add(msg)?;
        }
        self.finish()
    }

    /// Completes the tree. Batches whose directory never appeared are dropped and counted.
    pub fn finish(mut self) -> Result<BuiltTree, ScanError> {
        let root = self
            .root
            .ok_or_else(|| ScanError::Protocol("no root reported".into()))?;
        let folder_only = self.folded.is_some();
        self.materialize_folded()?;
        self.table.shrink_to_fit();
        Ok(BuiltTree {
            table: self.table,
            root,
            orphaned: self.pending_entries,
            folder_only,
        })
    }

    fn drain(&mut self, mut work: Vec<(NodeId, DirBatch)>) -> Result<(), ScanError> {
        while let Some((parent, batch)) = work.pop() {
            if batch.incomplete {
                self.table.flags_mut(parent).insert(NodeFlags::INCOMPLETE);
            }
            if batch.unexpanded {
                self.table.flags_mut(parent).insert(NodeFlags::UNEXPANDED);
            }
            for (name, entry) in batch.iter() {
                self.push(parent, name, entry, &mut work)?;
            }
        }
        Ok(())
    }

    /// Switches to folder-only mode when the table outgrew the limit. Runs between batches, so
    /// no node id is in flight (ids of directories change here).
    fn maybe_fold(&mut self) {
        if self.folded.is_some() || self.table.len() <= self.limits.max_nodes {
            return;
        }
        let old = std::mem::take(&mut self.table);
        let mut folded: HashMap<NodeId, FoldedFiles> = HashMap::new();
        let mut sizes: HashMap<NodeId, (u64, u64)> = HashMap::new();
        let mut table = NodeTable::new(OptionalColumns::default());
        let mut remap = vec![NodeId::NONE; old.len()];
        for i in 0..old.len() {
            let id = NodeId(i as u32);
            let is_dir = old.flags(id).contains(NodeFlags::IS_DIR);
            let parent = old.parent(id);
            if is_dir || !parent.is_some() {
                let name = table
                    .names_mut()
                    .push_wtf8(old.name_bytes(id))
                    .expect("name was valid in the old arena");
                let new_parent = if parent.is_some() {
                    remap[parent.index()]
                } else {
                    NodeId::NONE
                };
                remap[i] = table
                    .push(NewNode {
                        parent: new_parent,
                        name,
                        logical: old.logical(id),
                        allocated: old.allocated(id),
                        attrs: old.attrs(id),
                        reparse_tag: old.reparse_tag(id),
                        times: old.times(id),
                        flags: old.flags(id),
                    })
                    .expect("fewer nodes than before");
            } else {
                let dir = remap[parent.index()];
                fold_file(
                    &mut folded,
                    &mut sizes,
                    dir,
                    old.logical(id),
                    old.allocated(id),
                    old.reparse_tag(id).is_cloud(),
                    old.flags(id).contains(NodeFlags::ONLINE_ONLY),
                );
            }
        }
        for v in self.dirs.values_mut() {
            *v = remap[v.index()];
        }
        if let Some(r) = self.root {
            self.root = Some(remap[r.index()]);
        }
        self.table = table;
        self.columns = OptionalColumns::default();
        self.folded = Some(folded);
        self.folded_sizes = sizes;
    }

    /// Pushes one [`NodeFlags::FOLDED_FILES`] leaf per directory that had files (ascending
    /// directory id, so the result is deterministic).
    fn materialize_folded(&mut self) -> Result<(), ScanError> {
        let Some(folded) = self.folded.take() else {
            return Ok(());
        };
        let mut dirs: Vec<NodeId> = folded.keys().copied().collect();
        dirs.sort_unstable();
        for dir in dirs {
            let info = folded[&dir];
            let (logical, allocated) = self.folded_sizes[&dir];
            let name = self.table.names_mut().push_str(FOLDED_FILES_NAME)?;
            let id = self.table.push(NewNode {
                parent: dir,
                name,
                logical,
                allocated,
                flags: NodeFlags::FOLDED_FILES,
                ..NewNode::default()
            })?;
            self.table.set_folded(id, info);
        }
        Ok(())
    }

    fn push(
        &mut self,
        parent: NodeId,
        name: &[u8],
        e: &RawEntry,
        work: &mut Vec<(NodeId, DirBatch)>,
    ) -> Result<NodeId, ScanError> {
        if !e.is_dir
            && let Some(folded) = &mut self.folded
        {
            fold_file(
                folded,
                &mut self.folded_sizes,
                parent,
                e.logical,
                e.allocated,
                e.reparse_tag.is_cloud(),
                e.attrs.is_online_only(),
            );
            return Ok(NodeId::NONE);
        }
        let name = self.table.names_mut().push_wtf8(name)?;
        let mut flags = NodeFlags(e.flags.0 & RawEntry::SCANNER_FLAGS.0);
        flags.set(NodeFlags::IS_DIR, e.is_dir);
        flags.set(
            NodeFlags::ONLINE_ONLY,
            !e.is_dir && e.attrs.is_online_only(),
        );
        let id = self.table.push(NewNode {
            parent,
            name,
            logical: e.logical,
            allocated: e.allocated,
            attrs: e.attrs,
            reparse_tag: e.reparse_tag,
            times: e.times,
            flags,
        })?;
        if self.columns.fs_id && e.fs_id.is_some() {
            self.table.set_fs_id(id, e.fs_id)?;
        }
        if self.columns.link_count && e.link_count.is_some() {
            self.table.set_link_count(id, e.link_count)?;
        }
        if self.columns.streams && e.streams.is_some() {
            self.table.set_streams(id, e.streams)?;
        }
        if let Some(r) = e.dir_ref {
            if !e.is_dir {
                return Err(ScanError::Protocol(format!("dir_ref {r:?} on a file")));
            }
            if self.dirs.insert(r, id).is_some() {
                return Err(ScanError::Protocol(format!("dir_ref {r:?} declared twice")));
            }
            if let Some(batches) = self.pending.remove(&r) {
                for b in batches.into_iter().rev() {
                    self.pending_entries -= b.len() as u64;
                    work.push((id, b));
                }
            }
        }
        Ok(id)
    }
}

fn fold_file(
    folded: &mut HashMap<NodeId, FoldedFiles>,
    sizes: &mut HashMap<NodeId, (u64, u64)>,
    dir: NodeId,
    logical: u64,
    allocated: u64,
    cloud: bool,
    online_only: bool,
) {
    let f = folded.entry(dir).or_default();
    f.file_count = f.file_count.saturating_add(1);
    if cloud {
        f.cloud_bytes = f.cloud_bytes.saturating_add(logical);
    }
    if online_only {
        f.online_only_bytes = f.online_only_bytes.saturating_add(logical);
    }
    let s = sizes.entry(dir).or_default();
    s.0 = s.0.saturating_add(logical);
    s.1 = s.1.saturating_add(allocated);
}
