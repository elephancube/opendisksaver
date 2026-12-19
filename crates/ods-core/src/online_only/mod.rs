//! Making cloud files online-only (spec §9.3): re-validation right before acting, unpinning,
//! re-pinning (undo) and following the provider's dehydration.
//!
//! The platform supplies the primitives through [`OnlineOnlyOps`] (Windows: Cloud Files API,
//! `ods_win::cloudfiles`); everything else is OS-independent and unit-tested with
//! [`mock::MockOnlineOnly`]:
//!
//! - [`PlaceholderCheck::unpin_refusal`]: the eligibility rules (placeholder, `IN_SYNC`, not
//!   pinned / excluded / inherited, data on disk). Platforms call it again inside
//!   [`OnlineOnlyOps::unpin_file`] on the same open handle that is then unpinned, so a path
//!   swapped between the check and the action is never unpinned.
//! - [`unpin`]: one file, or every file below a folder, one item at a time.
//! - [`classify_dehydration`] and [`DehydrationTracker`]: the "freed / pending / failed"
//!   follow-up with a pure, clock-injected schedule.
//!
//! # Why folders are not unpinned with `CF_SET_PIN_FLAG_RECURSE`
//!
//! The test sync provider (M4-07) showed that `CfSetPinState(UNPINNED, RECURSE)` on a folder
//! overwrites the pin state of **every** descendant: `PINNED` and `EXCLUDED` children become
//! `UNPINNED` (the provider then dehydrates them, and an excluded file may start syncing), and
//! not-in-sync files and plain non-placeholder files get the `UNPINNED` attribute too. That
//! breaks §10.3 (pinned, excluded and unsynced items are never processed), so [`unpin`] walks
//! the folder itself and unpins each eligible file on its own handle. One failing item never
//! stops the rest (the "no `RECURSE_STOP_ON_ERROR`" requirement); the folder's own pin state is
//! left unchanged.

pub mod mock;
// The tests use `C:\\...` paths, which only Windows splits into components.
#[cfg(all(test, windows))]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::attrs::{FileAttrs, ReparseTag};
use crate::canon::{CanonicalPath, win32_alters_name};
use crate::model::FsId;
use crate::pipeline::{ObserveError, Observed};
use crate::scan::CancelToken;

/// Pin state of a cloud placeholder (`CF_PIN_STATE`).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PinState {
    /// `CF_PIN_STATE_UNSPECIFIED`: the provider decides.
    Unspecified,
    /// `CF_PIN_STATE_PINNED`: always keep on this device.
    Pinned,
    /// `CF_PIN_STATE_UNPINNED`: free the local copy.
    Unpinned,
    /// `CF_PIN_STATE_EXCLUDED`: not synced at all.
    Excluded,
    /// `CF_PIN_STATE_INHERIT`: takes the parent's state.
    Inherit,
    /// A value this version does not know.
    Other(i32),
}

impl PinState {
    /// From the raw `CF_PIN_STATE` value.
    pub fn from_raw(v: i32) -> Self {
        match v {
            0 => Self::Unspecified,
            1 => Self::Pinned,
            2 => Self::Unpinned,
            3 => Self::Excluded,
            4 => Self::Inherit,
            v => Self::Other(v),
        }
    }

    /// The raw `CF_PIN_STATE` value.
    pub fn raw(self) -> i32 {
        match self {
            Self::Unspecified => 0,
            Self::Pinned => 1,
            Self::Unpinned => 2,
            Self::Excluded => 3,
            Self::Inherit => 4,
            Self::Other(v) => v,
        }
    }
}

/// `CfGetPlaceholderInfo(CF_PLACEHOLDER_INFO_STANDARD)` of a placeholder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaceholderInfo {
    /// Pin state.
    pub pin: PinState,
    /// `InSyncState == CF_IN_SYNC_STATE_IN_SYNC`.
    pub in_sync: bool,
    /// Bytes of file data present on disk (`OnDiskDataSize`); 0 once dehydrated.
    pub on_disk_bytes: u64,
    /// Bytes known to match the cloud copy (`ValidatedDataSize`).
    pub validated_bytes: u64,
}

/// What the platform says about the placeholder state of an item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaceholderStatus {
    /// Not a cloud placeholder (`ERROR_NOT_A_CLOUD_FILE`): a plain file, also inside a sync
    /// root. Its sync state is unknown, so it is never acted on.
    NotPlaceholder,
    /// The state could not be read (OS error code, 0 if the values were implausible).
    Unknown {
        /// OS error code.
        code: u32,
    },
    /// A placeholder.
    Placeholder(PlaceholderInfo),
}

/// Re-validation of one item right before acting (§9.1-3, §10.1-3): what an attribute-only
/// open shows, plus the placeholder state read on the same handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceholderCheck {
    /// Attributes, reparse tag, size, last write time, file id, volume serial and final path
    /// (compare with the scan record as the action pipeline does for other actions).
    pub observed: Observed,
    /// Placeholder state.
    pub placeholder: PlaceholderStatus,
    /// Attributes of the parent folder (`None` if they could not be read). Used to refuse files
    /// whose folder the user pinned ("always keep on this device").
    pub parent_attrs: Option<FileAttrs>,
}

/// Why an item is not unpinned. Never a reason to retry: the item is skipped and reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Refusal {
    /// Not a cloud placeholder: sync state unknown (`Keep`).
    NotPlaceholder,
    /// The placeholder state could not be read.
    StateUnknown,
    /// A reparse point that is not a Cloud Files placeholder (junction, symlink, other filter).
    NotCloudReparse,
    /// Not in sync with the cloud (local changes not uploaded yet).
    NotInSync,
    /// Pinned by the user ("always keep on this device"); see [`UnpinPolicy::allow_pinned`].
    Pinned,
    /// The parent folder is pinned; see [`UnpinPolicy::allow_pinned`].
    ParentPinned,
    /// Excluded from sync (`PINNED|UNPINNED` attributes or `CF_PIN_STATE_EXCLUDED`).
    Excluded,
    /// The pin state is inherited from the parent (`CF_PIN_STATE_INHERIT`); the effective
    /// state is not resolved, so the item is left alone.
    PinInherited,
    /// A pin state value this version does not know.
    UnknownPinState,
    /// No data on disk: already online-only (or empty), nothing to free.
    NothingToFree,
    /// A folder whose listing is not local (`RECALL_ON_OPEN`): never enumerated.
    RecallOnOpen,
}

impl Refusal {
    /// Stable code for the journal and the UI (camelCase).
    pub fn code(self) -> &'static str {
        match self {
            Self::NotPlaceholder => "notPlaceholder",
            Self::StateUnknown => "stateUnknown",
            Self::NotCloudReparse => "notCloudReparse",
            Self::NotInSync => "notInSync",
            Self::Pinned => "pinned",
            Self::ParentPinned => "parentPinned",
            Self::Excluded => "excluded",
            Self::PinInherited => "pinInherited",
            Self::UnknownPinState => "unknownPinState",
            Self::NothingToFree => "nothingToFree",
            Self::RecallOnOpen => "recallOnOpen",
        }
    }
}

/// Options of one unpin operation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnpinPolicy {
    /// Also unpin files the user pinned (or whose folder is pinned). Off by default (§9.2:
    /// pinned files are offered separately and only processed when the user opts in).
    /// Excluded, unsynced and non-placeholder items are never unpinned.
    pub allow_pinned: bool,
}

/// `attrs` carry the pinned marker (`PINNED` without `UNPINNED`).
fn attrs_pinned(a: FileAttrs) -> bool {
    a.contains(FileAttrs::PINNED) && !a.contains(FileAttrs::UNPINNED)
}

/// `attrs` carry the excluded marker (`PINNED|UNPINNED`, M2-07).
fn attrs_excluded(a: FileAttrs) -> bool {
    a.contains(FileAttrs::PINNED.union(FileAttrs::UNPINNED))
}

impl PlaceholderCheck {
    /// The placeholder info, if this is a placeholder.
    pub fn info(&self) -> Option<&PlaceholderInfo> {
        match &self.placeholder {
            PlaceholderStatus::Placeholder(i) => Some(i),
            _ => None,
        }
    }

    /// Why this **file** must not be unpinned, or `None` if it may be. The single source of
    /// the eligibility rules: [`unpin`] calls it before [`OnlineOnlyOps::unpin_file`], and
    /// platforms call it again inside `unpin_file` on the handle they then act on.
    pub fn unpin_refusal(&self, policy: UnpinPolicy) -> Option<Refusal> {
        let attrs = self.observed.attrs;
        let tag = self.observed.reparse_tag;
        if tag != ReparseTag::NONE && !tag.is_cloud() {
            return Some(Refusal::NotCloudReparse);
        }
        let info = match self.placeholder {
            PlaceholderStatus::NotPlaceholder => return Some(Refusal::NotPlaceholder),
            PlaceholderStatus::Unknown { .. } => return Some(Refusal::StateUnknown),
            PlaceholderStatus::Placeholder(i) => i,
        };
        if attrs_excluded(attrs) || info.pin == PinState::Excluded {
            return Some(Refusal::Excluded);
        }
        match info.pin {
            PinState::Unspecified | PinState::Unpinned => {}
            PinState::Pinned => {
                if !policy.allow_pinned {
                    return Some(Refusal::Pinned);
                }
            }
            PinState::Inherit => return Some(Refusal::PinInherited),
            PinState::Excluded => return Some(Refusal::Excluded),
            PinState::Other(_) => return Some(Refusal::UnknownPinState),
        }
        if attrs_pinned(attrs) && !policy.allow_pinned {
            return Some(Refusal::Pinned);
        }
        if !info.in_sync {
            return Some(Refusal::NotInSync);
        }
        match self.parent_attrs {
            None => return Some(Refusal::StateUnknown),
            Some(p) if attrs_excluded(p) => return Some(Refusal::Excluded),
            Some(p) if attrs_pinned(p) && !policy.allow_pinned => {
                return Some(Refusal::ParentPinned);
            }
            Some(_) => {}
        }
        if info.on_disk_bytes == 0 {
            return Some(Refusal::NothingToFree);
        }
        None
    }

    /// Why the files below this **folder** must not be walked, or `None` if they may be. The
    /// folder itself is not changed; its descendants are checked one by one.
    pub fn folder_refusal(&self, policy: UnpinPolicy) -> Option<Refusal> {
        let attrs = self.observed.attrs;
        let tag = self.observed.reparse_tag;
        if attrs.contains(FileAttrs::RECALL_ON_OPEN) {
            return Some(Refusal::RecallOnOpen);
        }
        if tag != ReparseTag::NONE && !tag.is_cloud() {
            return Some(Refusal::NotCloudReparse);
        }
        // A folder must be a placeholder: that is what proves it is inside a registered sync
        // root.
        let info = match self.placeholder {
            PlaceholderStatus::NotPlaceholder => return Some(Refusal::NotPlaceholder),
            PlaceholderStatus::Unknown { .. } => return Some(Refusal::StateUnknown),
            PlaceholderStatus::Placeholder(i) => i,
        };
        if attrs_excluded(attrs) || info.pin == PinState::Excluded {
            return Some(Refusal::Excluded);
        }
        if (info.pin == PinState::Pinned || attrs_pinned(attrs)) && !policy.allow_pinned {
            return Some(Refusal::Pinned);
        }
        None
    }
}

/// Which mechanism unpinned a file.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UnpinMethod {
    /// `CfSetPinState(CF_PIN_STATE_UNPINNED)`.
    PinState,
    /// Fallback: file attributes `+UNPINNED −PINNED` (what Explorer's "Free up space" does),
    /// used only when the pin-state API reports that it is not supported.
    Attributes,
}

/// What undo needs to restore a file's pin state exactly (§10.4: "pin again"). Journaled in
/// the result of every unpinned item (`outcome.unpin`), e.g.
/// `{"previous":"unspecified","fsId":"0000…1234","volumeSerial":2882343476,"method":"pinState"}`.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PinRecord {
    /// Pin state before unpinning ([`PinState::Unspecified`], or [`PinState::Pinned`] when the
    /// user opted in to unpinning pinned files; [`PinState::Unpinned`] if it already was).
    pub previous: PinState,
    /// File id at unpin time (32 hex digits); undo refuses another file.
    #[ts(type = "string | null")]
    pub fs_id: Option<FsId>,
    /// Volume serial at unpin time.
    pub volume_serial: Option<u64>,
    /// How the file was unpinned.
    pub method: UnpinMethod,
    /// The file found at the path when unpinning was **not** the one re-validated (the path
    /// was swapped between the check and the action) and pinning it back right away failed:
    /// an unexpected file is left unpinned until undone. Written only when `true`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unexpected_file: bool,
}

/// The file [`OnlineOnlyOps::unpin_file`] must find on its handle **before** it changes
/// anything: the identity the caller re-validated. `None` fields are not checked (e.g. the
/// folder walk of [`unpin`], which takes them from its own check).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnpinExpect {
    /// File id.
    pub fs_id: Option<FsId>,
    /// Volume serial.
    pub volume_serial: Option<u64>,
    /// Canonical final path of the handle.
    pub final_path: Option<CanonicalPath>,
}

impl UnpinExpect {
    /// No expectation.
    pub const NONE: Self = Self {
        fs_id: None,
        volume_serial: None,
        final_path: None,
    };

    /// The identity shown by `observed`.
    pub fn of(observed: &Observed) -> Self {
        Self {
            fs_id: observed.fs_id,
            volume_serial: observed.volume_serial,
            final_path: observed.final_path.clone(),
        }
    }

    /// Why the item opened as `observed` is not the expected one, or `None` if it is.
    pub fn refusal(&self, observed: &Observed) -> Option<OnlineOnlyError> {
        if let Some(want) = self.volume_serial {
            match observed.volume_serial {
                None => return Some(OnlineOnlyError::IdentityUnknown),
                Some(got) if got != want => return Some(OnlineOnlyError::IdentityChanged),
                Some(_) => {}
            }
        }
        if let Some(want) = self.fs_id {
            match observed.fs_id {
                None => return Some(OnlineOnlyError::IdentityUnknown),
                Some(got) if got != want => return Some(OnlineOnlyError::IdentityChanged),
                Some(_) => {}
            }
        }
        if let Some(want) = &self.final_path {
            match &observed.final_path {
                Some(got) if got.folded() == want.folded() => {}
                _ => return Some(OnlineOnlyError::PathChanged),
            }
        }
        None
    }
}

/// One unpinned file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnpinnedItem {
    /// Path as passed to the platform.
    pub path: PathBuf,
    /// Undo record.
    pub record: PinRecord,
}

/// One item left alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedItem {
    /// Path.
    pub path: PathBuf,
    /// Why.
    pub reason: OnlineOnlyError,
}

/// Result of [`unpin`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnpinReport {
    /// Files unpinned (the provider frees them later; follow with [`DehydrationTracker`]).
    pub unpinned: Vec<UnpinnedItem>,
    /// Items below a folder that were left alone, with the reason.
    pub skipped: Vec<SkippedItem>,
    /// The walk was cancelled before every item was visited.
    pub cancelled: bool,
}

/// Which platform call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OsOp {
    /// Reading the placeholder state.
    GetPlaceholderInfo,
    /// Setting the pin state.
    SetPinState,
    /// The attribute fallback.
    SetAttributes,
    /// Listing a folder.
    ListDir,
}

/// Why an online-only operation did not happen. The item is left unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnlineOnlyError {
    /// The attribute-only open (or reading its information) failed.
    Observe(ObserveError),
    /// A path component is a name Win32 would alter (§10: never acted on).
    NameNotSupported,
    /// A file became a folder or vice versa.
    TypeChanged,
    /// The item is not eligible (re-checked on the handle that would be acted on).
    Refused(Refusal),
    /// Another file now has this path.
    IdentityChanged,
    /// The item's final path is not the expected one (or could not be read).
    PathChanged,
    /// Undo: the file id or volume serial is unknown, so identity cannot be confirmed.
    IdentityUnknown,
    /// Undo: the pin state is no longer the one this app set (the user or provider changed it).
    PinChanged(PinState),
    /// Undo: the previous state cannot be restored with the available mechanism.
    CannotRestore(PinState),
    /// A platform call failed with this OS error code.
    Os {
        /// Which call.
        op: OsOp,
        /// OS error code.
        code: u32,
    },
}

impl OnlineOnlyError {
    /// Stable code for the journal and the UI (camelCase).
    pub fn code(&self) -> &'static str {
        match self {
            Self::Observe(ObserveError::NotFound) => "missing",
            Self::Observe(ObserveError::AccessDenied) => "accessDenied",
            Self::Observe(ObserveError::VolumeGone) => "volumeGone",
            Self::Observe(ObserveError::Other(_)) => "observeFailed",
            Self::NameNotSupported => "nameNotSupported",
            Self::TypeChanged => "typeChanged",
            Self::Refused(r) => r.code(),
            Self::IdentityChanged => "identityChanged",
            Self::PathChanged => "pathChanged",
            Self::IdentityUnknown => "identityUnknown",
            Self::PinChanged(_) => "pinChanged",
            Self::CannotRestore(_) => "cannotRestore",
            Self::Os { .. } => "osError",
        }
    }
}

/// One folder entry as listed (not opened).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// Name exactly as stored.
    pub name: String,
    /// Attributes from the listing (cloud markers visible only with placeholders exposed).
    pub attrs: FileAttrs,
    /// Reparse tag from the listing (`NONE` if not a reparse point).
    pub reparse_tag: ReparseTag,
}

/// Platform primitives. Implementations open items with attribute-read access only, never read
/// or recall file data, and expose cloud placeholders to the calling thread.
pub trait OnlineOnlyOps: Send + Sync {
    /// Re-validation right before acting. Errors mean "do not act".
    fn check(&self, path: &Path) -> Result<PlaceholderCheck, OnlineOnlyError>;

    /// Unpins one **file**. Must open the file once, read its state on that handle, refuse
    /// another file than `expect` ([`UnpinExpect::refusal`]), refuse it with
    /// [`PlaceholderCheck::unpin_refusal`] (and refuse folders with
    /// [`OnlineOnlyError::TypeChanged`]), and set the pin state on that same handle. Callers
    /// use [`unpin`], which also checks first.
    fn unpin_file(
        &self,
        path: &Path,
        policy: UnpinPolicy,
        expect: &UnpinExpect,
    ) -> Result<UnpinnedItem, OnlineOnlyError>;

    /// Undo: restores `record.previous` on the same file (same id and volume), only while its
    /// pin state is still `UNPINNED`. Restoring [`PinState::Pinned`] makes the provider
    /// download the file again; restoring `Unspecified` downloads nothing.
    fn repin(&self, path: &Path, record: &PinRecord) -> Result<(), OnlineOnlyError>;

    /// Entries of a folder, without opening them. Callers never list a folder whose check
    /// shows `RECALL_ON_OPEN`.
    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>, OnlineOnlyError>;

    /// Dehydration status of a file unpinned with `record` (§9.3).
    fn poll(&self, path: &Path, record: &PinRecord) -> DehydrationStatus {
        classify_dehydration(&self.check(path), record)
    }
}

/// `true` if a component of `path` is a name Win32 would alter, or not valid Unicode.
pub fn path_has_unsupported_name(path: &Path) -> bool {
    path.components().any(|c| match c {
        std::path::Component::Normal(n) => n.to_str().is_none_or(win32_alters_name),
        std::path::Component::CurDir | std::path::Component::ParentDir => true,
        _ => false,
    })
}

/// Unpins a file, or every eligible file below a folder (see the [module docs](self) for why
/// folders are walked instead of using `RECURSE`).
///
/// - A file: [`OnlineOnlyOps::check`] → [`PlaceholderCheck::unpin_refusal`] →
///   [`OnlineOnlyOps::unpin_file`] (which re-checks on its handle). Any problem is an `Err`.
/// - A folder: `Err` only if the folder itself cannot be used ([`PlaceholderCheck::folder_refusal`]).
///   Each descendant file is checked and unpinned on its own; ineligible or failing items go to
///   [`UnpinReport::skipped`] and the walk continues. Links and non-cloud reparse points are
///   not followed; `RECALL_ON_OPEN` folders are not listed. `unpin_file` is never called for an
///   item whose check refused it.
pub fn unpin(
    ops: &dyn OnlineOnlyOps,
    path: &Path,
    is_dir: bool,
    policy: UnpinPolicy,
    cancel: &CancelToken,
) -> Result<UnpinReport, OnlineOnlyError> {
    if path_has_unsupported_name(path) {
        return Err(OnlineOnlyError::NameNotSupported);
    }
    let c = ops.check(path)?;
    if c.observed.attrs.is_dir() != is_dir {
        return Err(OnlineOnlyError::TypeChanged);
    }
    let mut report = UnpinReport::default();
    if !is_dir {
        if let Some(r) = c.unpin_refusal(policy) {
            return Err(OnlineOnlyError::Refused(r));
        }
        let expect = UnpinExpect::of(&c.observed);
        report.unpinned.push(ops.unpin_file(path, policy, &expect)?);
        return Ok(report);
    }
    if let Some(r) = c.folder_refusal(policy) {
        return Err(OnlineOnlyError::Refused(r));
    }
    let mut stack = vec![path.to_path_buf()];
    let mut first = true;
    while let Some(dir) = stack.pop() {
        if cancel.is_cancelled() {
            report.cancelled = true;
            break;
        }
        // Re-check each subfolder right before listing it (the root was checked above).
        if !std::mem::take(&mut first) {
            match ops.check(&dir) {
                Ok(c) if !c.observed.attrs.is_dir() => {
                    report
                        .skipped
                        .push(skip(&dir, OnlineOnlyError::TypeChanged));
                    continue;
                }
                Ok(c) => {
                    if let Some(r) = c.folder_refusal(policy) {
                        report.skipped.push(skip(&dir, OnlineOnlyError::Refused(r)));
                        continue;
                    }
                }
                Err(e) => {
                    report.skipped.push(skip(&dir, e));
                    continue;
                }
            }
        }
        let entries = match ops.list_dir(&dir) {
            Ok(e) => e,
            Err(e) => {
                report.skipped.push(skip(&dir, e));
                continue;
            }
        };
        for e in entries {
            if cancel.is_cancelled() {
                report.cancelled = true;
                break;
            }
            let p = dir.join(&e.name);
            if win32_alters_name(&e.name) {
                report
                    .skipped
                    .push(skip(&p, OnlineOnlyError::NameNotSupported));
                continue;
            }
            if e.reparse_tag != ReparseTag::NONE && !e.reparse_tag.is_cloud() {
                report
                    .skipped
                    .push(skip(&p, OnlineOnlyError::Refused(Refusal::NotCloudReparse)));
                continue;
            }
            if e.attrs.is_dir() {
                if e.attrs.contains(FileAttrs::RECALL_ON_OPEN) {
                    report
                        .skipped
                        .push(skip(&p, OnlineOnlyError::Refused(Refusal::RecallOnOpen)));
                } else {
                    stack.push(p);
                }
                continue;
            }
            match unpin_one_file(ops, &p, policy) {
                Ok(item) => report.unpinned.push(item),
                Err(err) => report.skipped.push(skip(&p, err)),
            }
        }
    }
    Ok(report)
}

fn skip(path: &Path, reason: OnlineOnlyError) -> SkippedItem {
    SkippedItem {
        path: path.to_path_buf(),
        reason,
    }
}

fn unpin_one_file(
    ops: &dyn OnlineOnlyOps,
    path: &Path,
    policy: UnpinPolicy,
) -> Result<UnpinnedItem, OnlineOnlyError> {
    let c = ops.check(path)?;
    if c.observed.attrs.is_dir() {
        return Err(OnlineOnlyError::TypeChanged);
    }
    if let Some(r) = c.unpin_refusal(policy) {
        return Err(OnlineOnlyError::Refused(r));
    }
    ops.unpin_file(path, policy, &UnpinExpect::of(&c.observed))
}

/// Checks done by platforms in [`OnlineOnlyOps::repin`] on the handle they then act on:
/// same file, still a placeholder, still `UNPINNED`.
pub fn repin_refusal(check: &PlaceholderCheck, record: &PinRecord) -> Option<OnlineOnlyError> {
    if check.observed.attrs.is_dir() {
        return Some(OnlineOnlyError::TypeChanged);
    }
    match (record.fs_id, check.observed.fs_id) {
        (Some(a), Some(b)) if a == b => {}
        (Some(_), Some(_)) => return Some(OnlineOnlyError::IdentityChanged),
        _ => return Some(OnlineOnlyError::IdentityUnknown),
    }
    match (record.volume_serial, check.observed.volume_serial) {
        (Some(a), Some(b)) if a == b => {}
        (Some(_), Some(_)) => return Some(OnlineOnlyError::IdentityChanged),
        _ => return Some(OnlineOnlyError::IdentityUnknown),
    }
    let info = match check.placeholder {
        PlaceholderStatus::Placeholder(i) => i,
        PlaceholderStatus::NotPlaceholder => {
            return Some(OnlineOnlyError::Refused(Refusal::NotPlaceholder));
        }
        PlaceholderStatus::Unknown { .. } => {
            return Some(OnlineOnlyError::Refused(Refusal::StateUnknown));
        }
    };
    if info.pin != PinState::Unpinned {
        return Some(OnlineOnlyError::PinChanged(info.pin));
    }
    None
}

// ---------------------------------------------------------------------------------------------
// Dehydration follow-up (§9.3)
// ---------------------------------------------------------------------------------------------

/// Why a file is not freed yet.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PendingReason {
    /// Unpinned and in sync; the provider has not freed it yet. This is also what a file that
    /// is open in another program looks like: providers free open files after they are closed
    /// (M2-07: OneDrive freed it about 4 s after the handle was closed).
    AwaitingProvider,
    /// The file changed after unpinning; the provider uploads it before freeing it.
    NotInSync,
    /// The file was already unpinned before this action (Dropbox marks every file so by
    /// default), so unpinning changed nothing: the provider frees it on its own schedule,
    /// which may be much later. Not polled again (see [`DehydrationStatus::is_final`]).
    ProviderSchedule,
}

/// Why a file will not be freed by this operation. Final.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FailReason {
    /// The file is gone (deleted, renamed or its volume removed).
    Missing,
    /// Another file now has this path.
    IdentityChanged,
    /// Not a placeholder any more.
    NotPlaceholder,
    /// The pin state changed (the user pinned it again, or the provider reset it).
    PinChanged,
    /// The state could not be read.
    CheckFailed,
}

/// Result of polling one unpinned file (§9.3: "freed / pending / failed").
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "status", content = "reason")]
pub enum DehydrationStatus {
    /// Dehydrated: `RECALL_ON_DATA_ACCESS` set and no data on disk.
    Freed,
    /// Not yet.
    Pending(PendingReason),
    /// Will not happen.
    Failed(FailReason),
}

impl DehydrationStatus {
    /// `Freed` and `Failed` do not change any more during one follow-up. A file that was
    /// already unpinned before ([`PendingReason::ProviderSchedule`]) is not waited for either:
    /// this action did not change it, and the provider may keep it for a long time.
    pub fn is_final(self) -> bool {
        !matches!(
            self,
            Self::Pending(PendingReason::AwaitingProvider | PendingReason::NotInSync)
        )
    }
}

/// Classifies a fresh [`OnlineOnlyOps::check`] of a file unpinned with `record`.
pub fn classify_dehydration(
    check: &Result<PlaceholderCheck, OnlineOnlyError>,
    record: &PinRecord,
) -> DehydrationStatus {
    let c = match check {
        Ok(c) => c,
        Err(OnlineOnlyError::Observe(ObserveError::NotFound | ObserveError::VolumeGone)) => {
            return DehydrationStatus::Failed(FailReason::Missing);
        }
        Err(_) => return DehydrationStatus::Failed(FailReason::CheckFailed),
    };
    if let (Some(a), Some(b)) = (record.fs_id, c.observed.fs_id)
        && a != b
    {
        return DehydrationStatus::Failed(FailReason::IdentityChanged);
    }
    if let (Some(a), Some(b)) = (record.volume_serial, c.observed.volume_serial)
        && a != b
    {
        return DehydrationStatus::Failed(FailReason::IdentityChanged);
    }
    let info = match c.placeholder {
        PlaceholderStatus::Placeholder(i) => i,
        PlaceholderStatus::NotPlaceholder => {
            return DehydrationStatus::Failed(FailReason::NotPlaceholder);
        }
        PlaceholderStatus::Unknown { .. } => {
            return DehydrationStatus::Failed(FailReason::CheckFailed);
        }
    };
    if info.pin != PinState::Unpinned {
        return DehydrationStatus::Failed(FailReason::PinChanged);
    }
    if c.observed.attrs.contains(FileAttrs::RECALL_ON_DATA_ACCESS) && info.on_disk_bytes == 0 {
        return DehydrationStatus::Freed;
    }
    if !info.in_sync {
        return DehydrationStatus::Pending(PendingReason::NotInSync);
    }
    if record.previous == PinState::Unpinned {
        return DehydrationStatus::Pending(PendingReason::ProviderSchedule);
    }
    DehydrationStatus::Pending(PendingReason::AwaitingProvider)
}

/// Timing of the follow-up (§9.3: "default 5 minutes, configurable").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollConfig {
    /// First poll after unpinning (M2-07: OneDrive frees files in about 2 s).
    pub first_delay: Duration,
    /// Between later polls.
    pub interval: Duration,
    /// Total follow-up time; files still pending then stay "pending".
    pub total: Duration,
}

impl Default for PollConfig {
    fn default() -> Self {
        Self {
            first_delay: Duration::from_secs(3),
            interval: Duration::from_secs(15),
            total: Duration::from_secs(5 * 60),
        }
    }
}

impl PollConfig {
    /// A config with the minimums applied: `interval >= 1 s`, `first_delay <= total`.
    pub fn sanitized(self) -> Self {
        let interval = self.interval.max(Duration::from_secs(1));
        let first_delay = self.first_delay.min(self.total);
        Self {
            first_delay,
            interval,
            total: self.total,
        }
    }
}

/// Counts per status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DehydrationCounts {
    /// Freed.
    pub freed: usize,
    /// Pending.
    pub pending: usize,
    /// Failed.
    pub failed: usize,
}

/// The follow-up schedule after unpinning: pure, with the clock passed in (`now` is the time
/// since an arbitrary fixed start, e.g. `Instant::elapsed` of the operation).
///
/// The first poll is due `first_delay` after creation, then every `interval`; the last poll is
/// at `total` at the latest. Only pending items are polled again. The follow-up is finished
/// when nothing is pending or the last poll has run; items still pending then remain pending
/// (the provider may free them later, e.g. after an open file is closed).
#[derive(Debug, Clone)]
pub struct DehydrationTracker<K: Ord + Clone> {
    cfg: PollConfig,
    deadline: Duration,
    next: Option<Duration>,
    items: BTreeMap<K, DehydrationStatus>,
    rounds: u32,
}

impl<K: Ord + Clone> DehydrationTracker<K> {
    /// Starts following `keys` (all pending) at `now`.
    pub fn new(cfg: PollConfig, keys: impl IntoIterator<Item = K>, now: Duration) -> Self {
        let cfg = cfg.sanitized();
        let items: BTreeMap<K, DehydrationStatus> = keys
            .into_iter()
            .map(|k| {
                (
                    k,
                    DehydrationStatus::Pending(PendingReason::AwaitingProvider),
                )
            })
            .collect();
        let next = (!items.is_empty()).then_some(now + cfg.first_delay);
        Self {
            cfg,
            deadline: now + cfg.total,
            next,
            items,
            rounds: 0,
        }
    }

    /// When the next poll is due, or `None` once finished.
    pub fn next_due(&self) -> Option<Duration> {
        self.next
    }

    /// `true` once nothing is pending or the last poll has run.
    pub fn is_finished(&self) -> bool {
        self.next.is_none()
    }

    /// Polls rounds run so far.
    pub fn rounds(&self) -> u32 {
        self.rounds
    }

    /// If a poll is due at `now`, probes every pending item and schedules the next poll;
    /// returns whether a poll ran.
    pub fn poll_due(
        &mut self,
        now: Duration,
        mut probe: impl FnMut(&K) -> DehydrationStatus,
    ) -> bool {
        match self.next {
            Some(due) if now >= due => {}
            _ => return false,
        }
        for (k, st) in &mut self.items {
            if !st.is_final() {
                *st = probe(k);
            }
        }
        self.rounds += 1;
        let pending = self.items.values().any(|s| !s.is_final());
        self.next =
            (pending && now < self.deadline).then(|| (now + self.cfg.interval).min(self.deadline));
        true
    }

    /// Current status of each item.
    pub fn statuses(&self) -> &BTreeMap<K, DehydrationStatus> {
        &self.items
    }

    /// Counts per status.
    pub fn counts(&self) -> DehydrationCounts {
        let mut c = DehydrationCounts::default();
        for s in self.items.values() {
            match s {
                DehydrationStatus::Freed => c.freed += 1,
                DehydrationStatus::Pending(_) => c.pending += 1,
                DehydrationStatus::Failed(_) => c.failed += 1,
            }
        }
        c
    }
}
