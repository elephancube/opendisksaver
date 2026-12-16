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
use crate::model::{NewNode, NodeFlags, NodeId, NodeTable, OptionalColumns};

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
}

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
}

impl TreeBuilder {
    /// A builder producing a table with the given optional columns.
    pub fn new(columns: OptionalColumns) -> Self {
        Self {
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
        }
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
        self.table.shrink_to_fit();
        Ok(BuiltTree {
            table: self.table,
            root,
            orphaned: self.pending_entries,
        })
    }

    fn drain(&mut self, mut work: Vec<(NodeId, DirBatch)>) -> Result<(), ScanError> {
        while let Some((parent, batch)) = work.pop() {
            if batch.incomplete {
                self.table.flags_mut(parent).insert(NodeFlags::INCOMPLETE);
            }
            for (name, entry) in batch.iter() {
                self.push(parent, name, entry, &mut work)?;
            }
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
