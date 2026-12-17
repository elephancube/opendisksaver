//! Re-validation right before each batch (§10.1 step 3); see the
//! [module docs](super#3-re-validation-revalidator-right-before-each-batch).

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::ScanContext;
use super::select::{ActionItem, Expected};
use crate::aggregate::SizeMode;
use crate::attrs::{FileAttrs, ReparseTag};
use crate::canon::CanonicalPath;
use crate::cloud::has_cloud_markers;
use crate::denylist::DenyDecision;
use crate::model::{FileTime, FsId, NodeFlags, NodeId, VolumeInfo};
use crate::scan::CancelToken;

/// What an attribute-only open of a path reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// Attributes.
    pub attrs: FileAttrs,
    /// Reparse tag (`NONE` if not a reparse point).
    pub reparse_tag: ReparseTag,
    /// Logical size (end of file); 0 for directories.
    pub size: u64,
    /// Last write time.
    pub modified: FileTime,
    /// File id (`FILE_ID_INFO`), if available.
    pub fs_id: Option<FsId>,
    /// Volume serial number in the convention of
    /// [`VolumeInfo::serial`](crate::model::VolumeInfo::serial) (on Windows the 32-bit serial,
    /// zero-extended).
    pub volume_serial: Option<u64>,
    /// Number of hardlinks, if available.
    pub link_count: Option<u32>,
    /// Canonical path of the opened handle (`GetFinalPathNameByHandleW`, the last component
    /// not followed), if available.
    pub final_path: Option<CanonicalPath>,
}

/// Why a path could not be observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObserveError {
    /// The path (or a folder on it) no longer exists.
    NotFound,
    /// Access denied.
    AccessDenied,
    /// The volume is not available (removed, dismounted, not ready).
    VolumeGone,
    /// Any other OS error.
    Other(u32),
}

/// Platform hook: looks at the file system without reading or recalling any data.
///
/// Implementations open with attribute-read access only (`FILE_READ_ATTRIBUTES`, sharing all,
/// `FILE_FLAG_OPEN_REPARSE_POINT`, `FILE_FLAG_BACKUP_SEMANTICS` for folders), never follow the
/// last component, and never enumerate a folder with `RECALL_ON_OPEN` (the pipeline checks the
/// observed attributes of a folder before listing it).
pub trait Revalidator: Send + Sync {
    /// Observes one path.
    fn observe(&self, path: &Path) -> Result<Observed, ObserveError>;
    /// Names in a folder (without `.` / `..`), exactly as stored; not opening the entries.
    fn list_dir(&self, path: &Path) -> Result<Vec<String>, ObserveError>;
    /// All hardlink names of a file as canonical paths (`FindFirstFileNameW`).
    fn hardlink_names(&self, path: &Path) -> Result<Vec<CanonicalPath>, ObserveError>;
}

/// Platform hook: free space of the volume holding a path (bytes available to the user).
pub trait FreeSpace: Send + Sync {
    /// Free bytes, or `None` if unknown.
    fn free_bytes(&self, path: &Path) -> Option<u64>;
}

/// Why an item was skipped. The journal stores [`SkipCode::code`].
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipCode {
    /// The item no longer exists.
    Missing,
    /// Access denied while checking.
    AccessDenied,
    /// The check failed with another OS error.
    ObserveFailed,
    /// A file became a folder or vice versa.
    TypeChanged,
    /// Cloud placeholder markers appeared.
    CloudPlaceholder,
    /// A reparse point appeared, disappeared or changed (e.g. a folder replaced by a junction).
    ReparseChanged,
    /// The item is a link.
    Link,
    /// The volume serial number differs (another volume is mounted there).
    VolumeChanged,
    /// The file id differs: another file now has this name.
    IdentityChanged,
    /// The file id or volume serial could not be read, so identity cannot be confirmed.
    IdentityUnknown,
    /// The size changed.
    SizeChanged,
    /// The last write time changed.
    ModifiedChanged,
    /// The path now leads somewhere else (a folder on the way was replaced by a link).
    PathChanged,
    /// The final path could not be determined.
    PathUnverified,
    /// The path is on the system denylist.
    Denied,
    /// Another hardlink name of the file is on the system denylist.
    HardlinkDenied,
    /// The hardlink names could not be read.
    HardlinkNamesUnavailable,
    /// The link count could not be read.
    LinkCountUnknown,
    /// The item (or a hardlink name of it) is inside a sync folder.
    SyncFolder,
    /// A folder's contents differ from the scan (entries added, removed or renamed).
    ContentsChanged,
    /// The item would not go to the Recycle Bin (any more).
    NotRecyclable,
}

impl SkipCode {
    /// The stable code written to the journal (camelCase).
    pub fn code(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::AccessDenied => "accessDenied",
            Self::ObserveFailed => "observeFailed",
            Self::TypeChanged => "typeChanged",
            Self::CloudPlaceholder => "cloudPlaceholder",
            Self::ReparseChanged => "reparseChanged",
            Self::Link => "link",
            Self::VolumeChanged => "volumeChanged",
            Self::IdentityChanged => "identityChanged",
            Self::IdentityUnknown => "identityUnknown",
            Self::SizeChanged => "sizeChanged",
            Self::ModifiedChanged => "modifiedChanged",
            Self::PathChanged => "pathChanged",
            Self::PathUnverified => "pathUnverified",
            Self::Denied => "denied",
            Self::HardlinkDenied => "hardlinkDenied",
            Self::HardlinkNamesUnavailable => "hardlinkNamesUnavailable",
            Self::LinkCountUnknown => "linkCountUnknown",
            Self::SyncFolder => "syncFolder",
            Self::ContentsChanged => "contentsChanged",
            Self::NotRecyclable => crate::recycle::SKIP_NOT_RECYCLABLE,
        }
    }
}

/// Re-validation did not pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevalidationFailure {
    /// Skip this item.
    Skip(SkipCode),
    /// The volume is gone: stop the operation.
    VolumeGone,
    /// The cancel token was set during a long folder check.
    Cancelled,
}

impl From<SkipCode> for RevalidationFailure {
    fn from(c: SkipCode) -> Self {
        Self::Skip(c)
    }
}

/// Compares one observation with the scan-time state (pure). See the
/// [module docs](super#3-re-validation-revalidator-right-before-each-batch).
pub fn check_observed(e: &Expected, o: &Observed, volume: &VolumeInfo) -> Result<(), SkipCode> {
    check_observed_with(e, o, volume.serial, volume.fs_id_stable)
}

/// [`check_observed`] with the volume facts given separately (executors re-check identities
/// without a [`VolumeInfo`]).
pub fn check_observed_with(
    e: &Expected,
    o: &Observed,
    volume_serial: u64,
    fs_id_stable: bool,
) -> Result<(), SkipCode> {
    if o.attrs.is_dir() != e.is_dir {
        return Err(SkipCode::TypeChanged);
    }
    if has_cloud_markers(o.attrs, o.reparse_tag) {
        return Err(SkipCode::CloudPlaceholder);
    }
    if o.reparse_tag != e.reparse_tag
        || o.attrs.contains(FileAttrs::REPARSE_POINT) != e.attrs.contains(FileAttrs::REPARSE_POINT)
    {
        return Err(SkipCode::ReparseChanged);
    }
    if o.reparse_tag.is_link() {
        return Err(SkipCode::Link);
    }
    match o.volume_serial {
        None => return Err(SkipCode::IdentityUnknown),
        Some(s) if s != volume_serial => return Err(SkipCode::VolumeChanged),
        Some(_) => {}
    }
    if fs_id_stable && let Some(want) = e.fs_id {
        match o.fs_id {
            None => return Err(SkipCode::IdentityUnknown),
            Some(got) if got != want => return Err(SkipCode::IdentityChanged),
            Some(_) => {}
        }
    }
    if !e.is_dir {
        if o.size != e.size {
            return Err(SkipCode::SizeChanged);
        }
        if e.modified != 0 && o.modified != e.modified {
            return Err(SkipCode::ModifiedChanged);
        }
    }
    Ok(())
}

/// The skip reason for an item that could not be observed (`None`: the volume is gone).
pub fn observe_skip_code(e: ObserveError) -> Option<SkipCode> {
    match e {
        ObserveError::NotFound => Some(SkipCode::Missing),
        ObserveError::AccessDenied => Some(SkipCode::AccessDenied),
        ObserveError::VolumeGone => None,
        ObserveError::Other(_) => Some(SkipCode::ObserveFailed),
    }
}

fn item_observe_error(e: ObserveError) -> RevalidationFailure {
    match e {
        ObserveError::NotFound => SkipCode::Missing.into(),
        ObserveError::AccessDenied => SkipCode::AccessDenied.into(),
        ObserveError::VolumeGone => RevalidationFailure::VolumeGone,
        ObserveError::Other(_) => SkipCode::ObserveFailed.into(),
    }
}

/// Errors below a folder: anything missing means the contents changed.
fn inner_observe_error(e: ObserveError) -> RevalidationFailure {
    match e {
        ObserveError::NotFound => SkipCode::ContentsChanged.into(),
        other => item_observe_error(other),
    }
}

/// Joins a display path and a name the way [`query::path_of`](crate::query::path_of) does.
pub(crate) fn join_display(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else if parent.ends_with(['\\', '/']) {
        format!("{parent}{name}")
    } else {
        format!("{parent}\\{name}")
    }
}

/// For files with two or more links: every name must be allowed and outside sync folders.
fn check_links(
    ctx: &ScanContext<'_>,
    fs: &dyn Revalidator,
    path: &str,
    o: &Observed,
) -> Result<(), RevalidationFailure> {
    match o.link_count {
        None => Err(SkipCode::LinkCountUnknown.into()),
        Some(n) if n >= 2 => {
            let names = fs.hardlink_names(Path::new(path)).map_err(|e| match e {
                ObserveError::VolumeGone => RevalidationFailure::VolumeGone,
                _ => SkipCode::HardlinkNamesUnavailable.into(),
            })?;
            if names.is_empty() {
                return Err(SkipCode::HardlinkNamesUnavailable.into());
            }
            if let DenyDecision::Denied(_) = ctx.denylist.decide_names(&names) {
                return Err(SkipCode::HardlinkDenied.into());
            }
            if names
                .iter()
                .any(|p| ctx.sync_roots.containing(&p.folded()).is_some())
            {
                return Err(SkipCode::SyncFolder.into());
            }
            Ok(())
        }
        Some(_) => Ok(()),
    }
}

/// Re-validates one item right before its batch runs.
pub fn revalidate_item(
    ctx: &ScanContext<'_>,
    item: &ActionItem,
    fs: &dyn Revalidator,
    cancel: &CancelToken,
) -> Result<(), RevalidationFailure> {
    revalidate_item_observed(ctx, item, fs, cancel).map(drop)
}

/// [`revalidate_item`], returning what the check observed (e.g. the link count whose names
/// were all checked).
pub(crate) fn revalidate_item_observed(
    ctx: &ScanContext<'_>,
    item: &ActionItem,
    fs: &dyn Revalidator,
    cancel: &CancelToken,
) -> Result<Observed, RevalidationFailure> {
    let volume = ctx.tree.volume();
    let o = fs
        .observe(Path::new(&item.path))
        .map_err(item_observe_error)?;
    check_observed(&item.expected, &o, volume)?;
    let Some(fin) = &o.final_path else {
        return Err(SkipCode::PathUnverified.into());
    };
    if fin.folded() != item.canonical.folded() {
        return Err(SkipCode::PathChanged.into());
    }
    if ctx.denylist.decide(fin).is_denied() {
        return Err(SkipCode::Denied.into());
    }
    if ctx.sync_roots.containing(&fin.folded()).is_some() {
        return Err(SkipCode::SyncFolder.into());
    }
    if item.is_dir {
        check_tree(ctx, fs, item.node, &item.path, cancel)?;
    } else {
        check_links(ctx, fs, &item.path, &o)?;
    }
    Ok(o)
}

/// Compares a folder's subtree on disk with the scan.
fn check_tree(
    ctx: &ScanContext<'_>,
    fs: &dyn Revalidator,
    root: NodeId,
    root_path: &str,
    cancel: &CancelToken,
) -> Result<(), RevalidationFailure> {
    let tree = ctx.tree;
    let table = tree.table();
    let volume = tree.volume();
    let mut stack = vec![(root, root_path.to_owned())];
    while let Some((dir, path)) = stack.pop() {
        if cancel.is_cancelled() {
            return Err(RevalidationFailure::Cancelled);
        }
        let listing = fs.list_dir(Path::new(&path)).map_err(inner_observe_error)?;
        let children = tree.children(dir, SizeMode::Allocated);
        if listing.len() != children.len() {
            return Err(SkipCode::ContentsChanged.into());
        }
        let on_disk: HashSet<&str> = listing.iter().map(String::as_str).collect();
        for &c in children {
            let Ok(name) = std::str::from_utf8(table.name_bytes(c)) else {
                return Err(SkipCode::ContentsChanged.into());
            };
            if !on_disk.contains(name) {
                return Err(SkipCode::ContentsChanged.into());
            }
            let cpath = join_display(&path, name);
            let o = fs.observe(Path::new(&cpath)).map_err(inner_observe_error)?;
            check_observed(&Expected::of(table, c), &o, volume)?;
            if table.flags(c).contains(NodeFlags::IS_DIR) {
                stack.push((c, cpath));
            } else {
                check_links(ctx, fs, &cpath, &o)?;
            }
        }
    }
    Ok(())
}
