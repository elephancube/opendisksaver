//! Scriptable in-memory [`OnlineOnlyOps`] for tests.
//!
//! Each path has a [`MockNode`]: what `check` returns, folder entries, and optional injected
//! failures. `unpin_file` and `repin` enforce the same rules as a real platform
//! ([`PlaceholderCheck::unpin_refusal`], [`repin_refusal`]) and update the node the way Cloud
//! Files does (`UNPINNED` attribute and pin state). [`MockOnlineOnly::provider_dehydrate`] plays
//! the provider freeing a file. Every call is logged ([`MockCall`]).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::{
    DirEntry, OnlineOnlyError, OnlineOnlyOps, PinRecord, PinState, PlaceholderCheck,
    PlaceholderInfo, PlaceholderStatus, UnpinExpect, UnpinMethod, UnpinPolicy, UnpinnedItem,
    repin_refusal,
};
use crate::attrs::{FileAttrs, ReparseTag};
use crate::model::FsId;
use crate::pipeline::Observed;

/// One logged call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockCall {
    /// `check`.
    Check(PathBuf),
    /// `unpin_file` (logged before any refusal).
    Unpin(PathBuf),
    /// `repin` with the state to restore.
    Repin(PathBuf, PinState),
    /// `list_dir`.
    ListDir(PathBuf),
}

/// A scripted item.
#[derive(Debug, Clone)]
pub struct MockNode {
    /// What `check` returns.
    pub check: Result<PlaceholderCheck, OnlineOnlyError>,
    /// Folder entries for `list_dir` (names; attributes are taken from the child nodes).
    pub children: Vec<String>,
    /// `list_dir` fails with this.
    pub list_error: Option<OnlineOnlyError>,
    /// `unpin_file` fails with this after passing the checks.
    pub unpin_error: Option<OnlineOnlyError>,
    /// `repin` fails with this after passing the checks.
    pub repin_error: Option<OnlineOnlyError>,
    /// The method `unpin_file` reports.
    pub method: UnpinMethod,
}

impl MockNode {
    /// A node with the given check result and no children.
    pub fn new(check: Result<PlaceholderCheck, OnlineOnlyError>) -> Self {
        Self {
            check,
            children: Vec::new(),
            list_error: None,
            unpin_error: None,
            repin_error: None,
            method: UnpinMethod::PinState,
        }
    }
}

/// Builders for typical [`PlaceholderCheck`] values.
pub mod checks {
    use super::*;

    /// Observation of a file or folder with the given attributes and id.
    pub fn observed(attrs: FileAttrs, tag: ReparseTag, size: u64, id: u128) -> Observed {
        Observed {
            attrs,
            reparse_tag: tag,
            size,
            modified: 1,
            fs_id: Some(FsId(id)),
            volume_serial: Some(7),
            link_count: Some(1),
            final_path: None,
        }
    }

    /// A placeholder with the given state.
    pub fn placeholder(
        attrs: FileAttrs,
        size: u64,
        id: u128,
        pin: PinState,
        in_sync: bool,
        on_disk: u64,
    ) -> PlaceholderCheck {
        PlaceholderCheck {
            observed: observed(
                attrs | FileAttrs::REPARSE_POINT,
                ReparseTag::CLOUD,
                size,
                id,
            ),
            placeholder: PlaceholderStatus::Placeholder(PlaceholderInfo {
                pin,
                in_sync,
                on_disk_bytes: on_disk,
                validated_bytes: on_disk,
            }),
            parent_attrs: Some(FileAttrs::DIRECTORY),
        }
    }

    /// A local (hydrated), in-sync, unspecified-pin file: eligible.
    pub fn local_in_sync(size: u64, id: u128) -> PlaceholderCheck {
        placeholder(
            FileAttrs::ARCHIVE,
            size,
            id,
            PinState::Unspecified,
            true,
            size,
        )
    }

    /// A pinned local file.
    pub fn pinned(size: u64, id: u128) -> PlaceholderCheck {
        placeholder(FileAttrs::PINNED, size, id, PinState::Pinned, true, size)
    }

    /// An excluded file (`PINNED|UNPINNED`).
    pub fn excluded(size: u64, id: u128) -> PlaceholderCheck {
        placeholder(
            FileAttrs::PINNED | FileAttrs::UNPINNED,
            size,
            id,
            PinState::Excluded,
            true,
            size,
        )
    }

    /// A local placeholder with changes not uploaded yet.
    pub fn not_in_sync(size: u64, id: u128) -> PlaceholderCheck {
        placeholder(
            FileAttrs::ARCHIVE,
            size,
            id,
            PinState::Unspecified,
            false,
            size,
        )
    }

    /// An online-only file.
    pub fn online_only(size: u64, id: u128) -> PlaceholderCheck {
        placeholder(
            FileAttrs::RECALL_ON_DATA_ACCESS | FileAttrs::OFFLINE,
            size,
            id,
            PinState::Unspecified,
            true,
            0,
        )
    }

    /// A plain file (not a placeholder).
    pub fn plain(size: u64, id: u128) -> PlaceholderCheck {
        PlaceholderCheck {
            observed: observed(FileAttrs::ARCHIVE, ReparseTag::NONE, size, id),
            placeholder: PlaceholderStatus::NotPlaceholder,
            parent_attrs: Some(FileAttrs::DIRECTORY),
        }
    }

    /// A placeholder folder in sync.
    pub fn folder(id: u128) -> PlaceholderCheck {
        placeholder(FileAttrs::DIRECTORY, 0, id, PinState::Unspecified, true, 0)
    }
}

#[derive(Debug, Default)]
struct State {
    nodes: BTreeMap<PathBuf, MockNode>,
    calls: Vec<MockCall>,
}

/// See the [module docs](self).
#[derive(Debug, Default)]
pub struct MockOnlineOnly {
    state: Mutex<State>,
}

impl MockOnlineOnly {
    /// An empty mock.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds or replaces a node; also lists it in its parent's children if the parent exists.
    pub fn insert(&self, path: impl Into<PathBuf>, node: MockNode) {
        let path = path.into();
        let mut s = self.lock();
        if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
            && let Some(p) = s.nodes.get_mut(parent)
        {
            let name = name.to_string_lossy().into_owned();
            if !p.children.contains(&name) {
                p.children.push(name);
            }
        }
        s.nodes.insert(path, node);
    }

    /// Adds a node with only a check result.
    pub fn add(&self, path: impl Into<PathBuf>, check: PlaceholderCheck) {
        self.insert(path, MockNode::new(Ok(check)));
    }

    /// Modifies a node.
    pub fn edit(&self, path: &Path, f: impl FnOnce(&mut MockNode)) {
        if let Some(n) = self.lock().nodes.get_mut(path) {
            f(n);
        }
    }

    /// Calls so far.
    pub fn calls(&self) -> Vec<MockCall> {
        self.lock().calls.clone()
    }

    /// Paths `unpin_file` was called with.
    pub fn unpin_calls(&self) -> Vec<PathBuf> {
        self.calls()
            .into_iter()
            .filter_map(|c| match c {
                MockCall::Unpin(p) => Some(p),
                _ => None,
            })
            .collect()
    }

    /// The provider frees an unpinned, in-sync file: `RECALL_ON_DATA_ACCESS`, no data on disk.
    /// Returns `false` if the node is not such a file.
    pub fn provider_dehydrate(&self, path: &Path) -> bool {
        let mut s = self.lock();
        let Some(Ok(c)) = s.nodes.get_mut(path).map(|n| &mut n.check) else {
            return false;
        };
        let PlaceholderStatus::Placeholder(i) = &mut c.placeholder else {
            return false;
        };
        if i.pin != PinState::Unpinned || !i.in_sync {
            return false;
        }
        i.on_disk_bytes = 0;
        c.observed.attrs |= FileAttrs::RECALL_ON_DATA_ACCESS;
        true
    }

    /// Sets the pin state of a node (as the user would), with matching attributes.
    pub fn set_pin(&self, path: &Path, pin: PinState) {
        if let Some(Ok(c)) = self.lock().nodes.get_mut(path).map(|n| &mut n.check) {
            set_pin_on(c, pin);
        }
    }
}

fn set_pin_on(c: &mut PlaceholderCheck, pin: PinState) {
    if let PlaceholderStatus::Placeholder(i) = &mut c.placeholder {
        i.pin = pin;
    }
    let mut bits = c.observed.attrs.0 & !(FileAttrs::PINNED.0 | FileAttrs::UNPINNED.0);
    bits |= match pin {
        PinState::Pinned => FileAttrs::PINNED.0,
        PinState::Unpinned => FileAttrs::UNPINNED.0,
        PinState::Excluded => FileAttrs::PINNED.0 | FileAttrs::UNPINNED.0,
        _ => 0,
    };
    c.observed.attrs = FileAttrs(bits);
}

fn missing() -> OnlineOnlyError {
    OnlineOnlyError::Observe(crate::pipeline::ObserveError::NotFound)
}

impl OnlineOnlyOps for MockOnlineOnly {
    fn check(&self, path: &Path) -> Result<PlaceholderCheck, OnlineOnlyError> {
        let mut s = self.lock();
        s.calls.push(MockCall::Check(path.to_path_buf()));
        s.nodes
            .get(path)
            .map_or_else(|| Err(missing()), |n| n.check.clone())
    }

    fn unpin_file(
        &self,
        path: &Path,
        policy: UnpinPolicy,
        expect: &UnpinExpect,
    ) -> Result<UnpinnedItem, OnlineOnlyError> {
        let mut s = self.lock();
        s.calls.push(MockCall::Unpin(path.to_path_buf()));
        let node = s.nodes.get_mut(path).ok_or_else(missing)?;
        let c = node.check.as_mut().map_err(|e| *e)?;
        // The platform's in-handle re-check.
        if let Some(e) = expect.refusal(&c.observed) {
            return Err(e);
        }
        if c.observed.attrs.is_dir() {
            return Err(OnlineOnlyError::TypeChanged);
        }
        if let Some(r) = c.unpin_refusal(policy) {
            return Err(OnlineOnlyError::Refused(r));
        }
        if let Some(e) = node.unpin_error {
            return Err(e);
        }
        let previous = c.info().map_or(PinState::Unspecified, |i| i.pin);
        let record = PinRecord {
            previous,
            fs_id: c.observed.fs_id,
            volume_serial: c.observed.volume_serial,
            method: node.method,
            unexpected_file: false,
        };
        set_pin_on(c, PinState::Unpinned);
        Ok(UnpinnedItem {
            path: path.to_path_buf(),
            record,
        })
    }

    fn repin(&self, path: &Path, record: &PinRecord) -> Result<(), OnlineOnlyError> {
        let mut s = self.lock();
        s.calls
            .push(MockCall::Repin(path.to_path_buf(), record.previous));
        let node = s.nodes.get_mut(path).ok_or_else(missing)?;
        let c = node.check.as_mut().map_err(|e| *e)?;
        if let Some(e) = repin_refusal(c, record) {
            return Err(e);
        }
        if let Some(e) = node.repin_error {
            return Err(e);
        }
        set_pin_on(c, record.previous);
        Ok(())
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>, OnlineOnlyError> {
        let mut s = self.lock();
        s.calls.push(MockCall::ListDir(path.to_path_buf()));
        let node = s.nodes.get(path).ok_or_else(missing)?;
        if let Some(e) = node.list_error {
            return Err(e);
        }
        Ok(node
            .children
            .iter()
            .map(|name| {
                let (attrs, reparse_tag) = s
                    .nodes
                    .get(&path.join(name))
                    .and_then(|n| n.check.as_ref().ok())
                    .map_or((FileAttrs::NONE, ReparseTag::NONE), |c| {
                        (c.observed.attrs, c.observed.reparse_tag)
                    });
                DirEntry {
                    name: name.clone(),
                    attrs,
                    reparse_tag,
                }
            })
            .collect())
    }
}
