//! Nodes of a scan that an action removed (see the [module docs](super#removed-nodes)).

use std::collections::HashSet;
use std::sync::{PoisonError, RwLock};

use crate::model::{NodeId, NodeTable};

/// Nodes of one scan that were successfully acted on (recycled or deleted). A folder in the
/// set stands for its whole subtree. Shared between the action worker (writes) and queries
/// (reads).
#[derive(Debug, Default)]
pub struct RemovedNodes {
    set: RwLock<HashSet<NodeId>>,
}

impl RemovedNodes {
    /// An empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records removed nodes.
    pub fn insert_all(&self, ids: impl IntoIterator<Item = NodeId>) {
        let mut s = self.set.write().unwrap_or_else(PoisonError::into_inner);
        s.extend(ids);
    }

    /// `true` if `id` itself was recorded.
    pub fn contains(&self, id: NodeId) -> bool {
        self.set
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&id)
    }

    /// `true` if `id` or any folder above it was recorded (out-of-range ids: `false`).
    pub fn is_removed(&self, table: &NodeTable, id: NodeId) -> bool {
        let s = self.set.read().unwrap_or_else(PoisonError::into_inner);
        if s.is_empty() || id.index() >= table.len() {
            return false;
        }
        let mut cur = id;
        while cur.is_some() {
            if s.contains(&cur) {
                return true;
            }
            cur = table.parent(cur);
        }
        false
    }

    /// Number of recorded nodes.
    pub fn len(&self) -> usize {
        self.set
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// `true` if nothing was recorded.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
