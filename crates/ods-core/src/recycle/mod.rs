//! Recycle Bin executor interface and recyclability assessment (§10.2).
//!
//! The pipeline (§10.1) uses three pieces:
//!
//! 1. **Assessment** before the preview: [`assess`] asks the platform for the facts of each
//!    volume's Recycle Bin ([`RecycleBin::volume_bin`]) and decides per item whether it would
//!    really go to the Recycle Bin ([`Recyclability`]), including the **overflow** check: items
//!    that would push the bin over its capacity (Windows then permanently purges the oldest
//!    entries, possibly items of the same operation, which makes them impossible to undo) are
//!    not recyclable either. The preview shows these as "would be permanently deleted"; the
//!    pipeline excludes them unless the user opted in for this one operation.
//! 2. **Execution** of a journaled batch: [`RecycleBin::recycle`] (never deletes permanently;
//!    refuses at the last moment anything the OS would not recycle) or, only with explicit
//!    per-operation consent, [`RecycleBin::delete_permanently`]. Both return one journal
//!    [`Outcome`] per input item, in input order, ready for `Journal::write_results`.
//! 3. **Undo**: [`RecycleBin::restore`] puts an item back from the Recycle Bin by the opaque
//!    id recorded in [`Outcome::Succeeded::recycle_id`](Outcome::Succeeded).
//!
//! The decision logic here is OS-independent and unit-tested; the Windows implementation
//! lives in `ods_win::recycle`. [`mock::MockRecycleBin`] is a scriptable implementation for
//! pipeline tests.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::canon::NETWORK_VOLUME_PREFIX;
use crate::journal::{NotRunReason, Outcome};
use crate::scan::CancelToken;
use crate::volume::DriveType;

pub mod mock;

#[cfg(test)]
mod tests;

/// Bytes added per **file** (and once more per item, for the `$I…` metadata file Windows
/// creates next to it) when checking capacity and overflow: covers the allocation rounding of
/// each file. A folder of thousands of tiny files costs thousands of clusters, not its
/// logical size. Errs on the side of "would overflow" (conservative, §10.2).
pub const ITEM_OVERHEAD: u64 = 4096;

/// Safety margin on an item's estimated Recycle Bin cost, in 1/64ths of the cost (≈ 1.6 %):
/// covers folder entries, MFT records of small files counted differently by the bin, and
/// rounding in Windows' own accounting, which is not documented.
pub const COST_MARGIN_64THS: u64 = 1;

/// One mebibyte; the Windows `MaxCapacity` registry value is in these units.
pub const MIB: u64 = 1024 * 1024;

/// Longest path (UTF-16 units, without the terminating NUL) the Windows shell moves into the
/// Recycle Bin: `MAX_PATH` − 1. A folder whose contents would end up longer than this inside
/// `$Recycle.Bin\<SID>\$R…\` is not recycled by the shell (it offers to delete it
/// permanently instead, measured on Windows 11).
pub const MAX_BIN_PATH: u32 = 259;

/// Safety margin on [`MAX_BIN_PATH`]: the `$R…` name keeps a folder's "extension", and the
/// exact limit the shell applies is not documented. Errs towards "not recyclable".
pub const BIN_PATH_MARGIN: u32 = 16;

/// Length of a `$R` + 6 characters Recycle Bin item name.
const BIN_ITEM_NAME_LEN: u32 = 8;

/// Skip reason written to the journal for an item the OS would not have recycled
/// ([`Outcome::Skipped`]): refused at `PreDeleteItem` time, or excluded by assessment.
pub const SKIP_NOT_RECYCLABLE: &str = "notRecyclable";

// ---------------------------------------------------------------------------------------------
// Facts about a volume's Recycle Bin
// ---------------------------------------------------------------------------------------------

/// Where the capacity in [`VolumeBin::capacity`] came from.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CapacitySource {
    /// Group policy "Maximum allowed Recycle Bin size" (percent of the volume).
    Policy,
    /// The per-volume setting (`MaxCapacity`, MiB).
    Volume,
    /// No setting: Windows' default, computed from the volume size ([`default_capacity`]).
    Default,
    /// Could not be determined.
    Unknown,
}

/// What the platform knows about one volume's Recycle Bin (for the current user).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeBin {
    /// Volume key ([`CanonicalPath::volume`](crate::canon::CanonicalPath::volume)).
    pub volume: String,
    /// Drive type of the volume (`Unknown` when the volume could not be queried, e.g. gone).
    pub drive: DriveType,
    /// Total size of the volume in bytes, if known.
    pub volume_size: Option<u64>,
    /// "Don't move files to the Recycle Bin" is set for this volume, or by policy.
    pub nuke_on_delete: bool,
    /// Maximum size of this volume's Recycle Bin in bytes, if known.
    pub capacity: Option<u64>,
    /// Where `capacity` came from.
    pub capacity_source: CapacitySource,
    /// Bytes currently in this volume's Recycle Bin (`SHQueryRecycleBinW`), if known.
    pub used: Option<u64>,
    /// Length (UTF-16 units) of the current user's Recycle Bin folder on this volume
    /// (`X:\$Recycle.Bin\<SID>`), if known. Used for the folder path-length check.
    pub bin_dir_len: Option<u32>,
    /// Where the volume is mounted (`C:\`, or a folder path for a volume mounted in a
    /// folder), for display; `None` if it has no mount path.
    pub mount_path: Option<String>,
}

impl VolumeBin {
    /// A volume nothing is known about (everything on it is not recyclable).
    pub fn unknown(volume: impl Into<String>) -> Self {
        Self {
            volume: volume.into(),
            drive: DriveType::Unknown,
            volume_size: None,
            nuke_on_delete: false,
            capacity: None,
            capacity_source: CapacitySource::Unknown,
            used: None,
            bin_dir_len: None,
            mount_path: None,
        }
    }

    /// Free room before the bin overflows (`capacity − used`, 0 when already full).
    pub fn free(&self) -> Option<u64> {
        Some(self.capacity?.saturating_sub(self.used?))
    }

    /// Why this volume has no Recycle Bin at all (rules 1–3 of [`assess_with`]): a network,
    /// removable or other non-fixed drive. `None` for a fixed drive, even one set to delete
    /// immediately (`NukeOnDelete`: it has a bin setting).
    pub fn no_bin_reason(&self) -> Option<NotRecyclableReason> {
        if self.volume.starts_with(NETWORK_VOLUME_PREFIX) || self.drive == DriveType::Network {
            return Some(NotRecyclableReason::Network);
        }
        match self.drive {
            DriveType::Fixed => None,
            DriveType::Removable => Some(NotRecyclableReason::Removable),
            _ => Some(NotRecyclableReason::UnsupportedDrive),
        }
    }
}

/// Windows' default Recycle Bin capacity for a volume of `volume_size` bytes, when neither a
/// per-volume `MaxCapacity` nor a policy is set: 10 % of the first 40 GiB plus 5 % of the rest,
/// in whole MiB (rounded down).
///
/// This is the documented behaviour since Windows Vista and matches the `MaxCapacity` values
/// Windows 11 writes on first use within a few MiB (rounded down here, which errs towards
/// "would overflow"). Older Windows versions used a flat 10 %; the Windows-version difference is
/// a known risk (§10.2) and only matters when the registry has no value, which is rare once the
/// Recycle Bin of a volume has been used.
pub fn default_capacity(volume_size: u64) -> u64 {
    let mib = volume_size / MIB;
    const FIRST: u64 = 40 * 1024; // 40 GiB in MiB
    let cap_mib = if mib <= FIRST {
        mib / 10
    } else {
        FIRST / 10 + (mib - FIRST) / 20
    };
    cap_mib * MIB
}

// ---------------------------------------------------------------------------------------------
// Assessment
// ---------------------------------------------------------------------------------------------

/// Why an item would not go to the Recycle Bin.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NotRecyclableReason {
    /// On a network drive or UNC path.
    Network,
    /// On a removable drive (USB stick, card).
    Removable,
    /// On a drive type without a Recycle Bin (optical, RAM disk) or that could not be queried.
    UnsupportedDrive,
    /// The volume's Recycle Bin is set to delete immediately (`NukeOnDelete`, or the
    /// "Do not move deleted files to the Recycle Bin" policy).
    NukeOnDelete,
    /// A folder whose contents would get paths longer than the shell allows inside the
    /// Recycle Bin (see [`MAX_BIN_PATH`]).
    PathTooLong,
    /// The Recycle Bin capacity could not be determined.
    CapacityUnknown,
    /// The item alone is larger than the Recycle Bin.
    TooLarge,
    /// The current Recycle Bin usage could not be determined, so overflow cannot be ruled out.
    UsageUnknown,
    /// Moving the item would overflow the Recycle Bin (older entries would be purged).
    Overflow,
}

/// Whether an item would go to the Recycle Bin.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "reason", rename_all = "camelCase")]
pub enum Recyclability {
    /// It fits.
    Recyclable,
    /// It would be deleted permanently (or the bin would purge older entries).
    NotRecyclable(NotRecyclableReason),
}

impl Recyclability {
    /// `true` for [`Recyclability::Recyclable`].
    pub fn is_recyclable(self) -> bool {
        matches!(self, Self::Recyclable)
    }
}

/// An item to assess: its volume and its size (for a directory, the total of its subtree).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleCandidate {
    /// Volume key ([`CanonicalPath::volume`](crate::canon::CanonicalPath::volume)).
    pub volume: String,
    /// Logical size in bytes (directories: the whole subtree).
    pub size: u64,
    /// Allocated size in bytes (directories: the whole subtree); 0 if unknown.
    pub allocated: u64,
    /// Files in the item (1 for a file; the files below a folder).
    pub files: u32,
    /// For a directory: the length (UTF-16 units) of the longest path below it, relative to
    /// the directory (`sub\file.txt` = 12). `None` for files, empty or unknown subtrees.
    pub subtree_rel_len: Option<u32>,
}

impl RecycleCandidate {
    /// A file (or a directory without subtree information) of `size` logical bytes.
    pub fn new(volume: impl Into<String>, size: u64) -> Self {
        Self {
            volume: volume.into(),
            size,
            allocated: 0,
            files: 1,
            subtree_rel_len: None,
        }
    }

    /// The estimated room the item takes in the Recycle Bin: the larger of its logical and
    /// allocated sizes, plus [`ITEM_OVERHEAD`] per file and once for the `$I…` file, plus
    /// [`COST_MARGIN_64THS`].
    pub fn cost(&self) -> u64 {
        let files = u64::from(self.files.max(1));
        let base = self
            .size
            .max(self.allocated)
            .saturating_add(ITEM_OVERHEAD.saturating_mul(files + 1));
        base.saturating_add((base / 64).saturating_mul(COST_MARGIN_64THS))
    }
}

/// Per-volume summary for the preview.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeSummary {
    /// The volume's Recycle Bin facts.
    pub bin: VolumeBin,
    /// Items on this volume.
    pub items: u32,
    /// Items that fit.
    pub recyclable_items: u32,
    /// Bytes of the items that fit (logical sizes).
    pub recyclable_bytes: u64,
    /// Items excluded because they would overflow the bin.
    pub overflow_items: u32,
    /// Bytes of those items.
    pub overflow_bytes: u64,
    /// Items not recyclable for any other reason.
    pub other_items: u32,
    /// Bytes of those items.
    pub other_bytes: u64,
    /// Set when the volume has no Recycle Bin at all ([`VolumeBin::no_bin_reason`]): the
    /// preview shows that instead of the bin's capacity and usage.
    #[serde(default)]
    pub no_bin: Option<NotRecyclableReason>,
}

/// Result of [`assess`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assessment {
    /// One entry per input item, in input order.
    pub items: Vec<Recyclability>,
    /// One entry per distinct volume, in order of first appearance.
    pub volumes: Vec<VolumeSummary>,
}

impl Assessment {
    /// `true` if every item is recyclable.
    pub fn all_recyclable(&self) -> bool {
        self.items.iter().all(|r| r.is_recyclable())
    }
}

/// Assesses `items`, querying each distinct volume once through `bin`.
pub fn assess(bin: &dyn RecycleBin, items: &[RecycleCandidate]) -> Assessment {
    let mut bins: HashMap<String, VolumeBin> = HashMap::new();
    for it in items {
        if !bins.contains_key(&it.volume) {
            bins.insert(it.volume.clone(), bin.volume_bin(&it.volume));
        }
    }
    assess_with(items, &bins)
}

/// Pure decision logic of [`assess`] over already gathered [`VolumeBin`]s (a volume missing
/// from `bins` counts as [`VolumeBin::unknown`]).
///
/// Per item, the first matching rule wins:
///
/// | # | condition | result |
/// | - | --------- | ------ |
/// | 1 | network volume key (`unc:`) or `DriveType::Network` | `Network` |
/// | 2 | `DriveType::Removable` | `Removable` |
/// | 3 | any drive type other than `Fixed` | `UnsupportedDrive` |
/// | 4 | `nuke_on_delete` | `NukeOnDelete` |
/// | 5 | folder contents too long inside the bin (needs `subtree_rel_len` and `bin_dir_len`): `bin_dir_len + 1 + 8 + 1 + subtree_rel_len > MAX_BIN_PATH − BIN_PATH_MARGIN` | `PathTooLong` |
/// | 6 | capacity unknown | `CapacityUnknown` |
/// | 7 | [`RecycleCandidate::cost`] `> capacity` | `TooLarge` |
/// | 8 | usage unknown | `UsageUnknown` |
/// | 9 | does not fit into the remaining room | `Overflow` |
/// | – | otherwise | `Recyclable` (its cost is taken from the remaining room) |
///
/// Overflow is decided first-fit in input order: an item that does not fit is excluded, and
/// later smaller items may still fit. The remaining room starts at `capacity − used`.
pub fn assess_with(items: &[RecycleCandidate], bins: &HashMap<String, VolumeBin>) -> Assessment {
    let mut order: Vec<String> = Vec::new();
    let mut summaries: HashMap<String, VolumeSummary> = HashMap::new();
    let mut room: HashMap<String, Option<u64>> = HashMap::new();
    let mut out = Vec::with_capacity(items.len());

    for it in items {
        let bin = bins
            .get(&it.volume)
            .cloned()
            .unwrap_or_else(|| VolumeBin::unknown(&it.volume));
        let summary = summaries.entry(it.volume.clone()).or_insert_with(|| {
            order.push(it.volume.clone());
            VolumeSummary {
                no_bin: bin.no_bin_reason(),
                bin: bin.clone(),
                items: 0,
                recyclable_items: 0,
                recyclable_bytes: 0,
                overflow_items: 0,
                overflow_bytes: 0,
                other_items: 0,
                other_bytes: 0,
            }
        });
        let remaining = room.entry(it.volume.clone()).or_insert_with(|| bin.free());
        let verdict = decide(&bin, it, remaining);
        summary.items += 1;
        match verdict {
            Recyclability::Recyclable => {
                summary.recyclable_items += 1;
                summary.recyclable_bytes = summary.recyclable_bytes.saturating_add(it.size);
            }
            Recyclability::NotRecyclable(NotRecyclableReason::Overflow) => {
                summary.overflow_items += 1;
                summary.overflow_bytes = summary.overflow_bytes.saturating_add(it.size);
            }
            Recyclability::NotRecyclable(_) => {
                summary.other_items += 1;
                summary.other_bytes = summary.other_bytes.saturating_add(it.size);
            }
        }
        out.push(verdict);
    }

    let volumes = order
        .into_iter()
        .filter_map(|v| summaries.remove(&v))
        .collect();
    Assessment {
        items: out,
        volumes,
    }
}

fn decide(bin: &VolumeBin, it: &RecycleCandidate, remaining: &mut Option<u64>) -> Recyclability {
    use NotRecyclableReason as R;
    let no = Recyclability::NotRecyclable;
    if it.volume.starts_with(NETWORK_VOLUME_PREFIX) || bin.drive == DriveType::Network {
        return no(R::Network);
    }
    if let Some(r) = bin.no_bin_reason() {
        return no(r);
    }
    if bin.nuke_on_delete {
        return no(R::NukeOnDelete);
    }
    if let (Some(rel), Some(dir)) = (it.subtree_rel_len, bin.bin_dir_len) {
        let in_bin = u64::from(dir) + 1 + u64::from(BIN_ITEM_NAME_LEN) + 1 + u64::from(rel);
        if in_bin > u64::from(MAX_BIN_PATH - BIN_PATH_MARGIN) {
            return no(R::PathTooLong);
        }
    }
    let Some(capacity) = bin.capacity else {
        return no(R::CapacityUnknown);
    };
    let cost = it.cost();
    if cost > capacity {
        return no(R::TooLarge);
    }
    let Some(room) = remaining.as_mut() else {
        return no(R::UsageUnknown);
    };
    if cost > *room {
        return no(R::Overflow);
    }
    *room -= cost;
    Recyclability::Recyclable
}

// ---------------------------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------------------------

/// Why a batch stopped before all its items were attempted. Items after the stop are reported
/// as [`Outcome::NotRun`]; the pipeline must not start further batches after
/// [`StopReason::VolumeGone`] or [`StopReason::Refused`] without re-validating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StopReason {
    /// The cancel token was set.
    Cancelled,
    /// The OS was about to delete an item permanently instead of recycling it; it was refused
    /// and the rest of the batch aborted (§10.2, last line of defence).
    Refused,
    /// The volume disappeared (removed, dismounted) during the batch (§10.3).
    VolumeGone,
    /// The executor itself failed (COM error, worker thread gone). `code` is the `HRESULT`.
    Failed {
        /// `HRESULT` / OS error code.
        code: u32,
    },
}

impl StopReason {
    /// The [`NotRunReason`] for items not attempted because of this stop.
    pub fn not_run_reason(self) -> NotRunReason {
        match self {
            Self::Cancelled => NotRunReason::Cancelled,
            _ => NotRunReason::Aborted,
        }
    }
}

/// What an item must still be right before the executor acts on it (§10.1, M1): the
/// scan-time state that re-validation already compared, checked again by the executor on the
/// item itself immediately before the item is recycled or deleted (`PreDeleteItem` on
/// Windows, or the handle the item is deleted through). Closes most of the window between
/// re-validation of a batch and the action on each of its items (an atomic save replacing the
/// file, a folder swapped for a junction).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemIdentity {
    /// Scan-time state.
    pub expected: crate::pipeline::Expected,
    /// Volume serial number of the scan (`VolumeInfo::serial`).
    pub volume_serial: u64,
    /// File ids are stable on this volume (compared only then).
    pub fs_id_stable: bool,
    /// Canonical path the item's handle must resolve to.
    pub canonical: crate::canon::CanonicalPath,
}

impl ItemIdentity {
    /// Compares what the item looks like now ([`Observed`](crate::pipeline::Observed)) with
    /// the identity: [`check_observed`](crate::pipeline::check_observed) plus the final path.
    pub fn check(&self, o: &crate::pipeline::Observed) -> Result<(), crate::pipeline::SkipCode> {
        crate::pipeline::check_observed_with(
            &self.expected,
            o,
            self.volume_serial,
            self.fs_id_stable,
        )?;
        match &o.final_path {
            None => Err(crate::pipeline::SkipCode::PathUnverified),
            Some(p) if p.folded() != self.canonical.folded() => {
                Err(crate::pipeline::SkipCode::PathChanged)
            }
            Some(_) => Ok(()),
        }
    }
}

/// One item handed to the executor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchItem {
    /// The path (the journal's display path).
    pub path: PathBuf,
    /// Checked right before acting on the item; an item that no longer matches is skipped
    /// with the [`SkipCode`](crate::pipeline::SkipCode) of the difference. `None`: not
    /// checked (tests and tools only; the pipeline always sets it).
    pub identity: Option<ItemIdentity>,
}

impl BatchItem {
    /// An item without an identity check.
    pub fn unchecked(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            identity: None,
        }
    }
}

impl From<PathBuf> for BatchItem {
    fn from(path: PathBuf) -> Self {
        Self::unchecked(path)
    }
}

/// Items without identity checks (tests and tools).
pub fn unchecked_items(paths: &[PathBuf]) -> Vec<BatchItem> {
    paths.iter().cloned().map(BatchItem::unchecked).collect()
}

/// Result of executing one batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReport {
    /// One outcome per input item, in input order (pass to `Journal::write_results`).
    pub outcomes: Vec<Outcome>,
    /// Set if the batch stopped early.
    pub stop: Option<StopReason>,
}

impl BatchReport {
    /// A batch where nothing was attempted.
    pub fn not_run(n: usize, stop: StopReason) -> Self {
        Self {
            outcomes: vec![
                Outcome::NotRun {
                    reason: stop.not_run_reason()
                };
                n
            ],
            stop: Some(stop),
        }
    }
}

/// Explicit per-operation consent to delete permanently (§10.2). Not persisted anywhere: the
/// pipeline creates one only when the user ticked "delete permanently" in this operation's
/// preview, which keeps the decision visible at every call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermanentDeleteConsent(());

impl PermanentDeleteConsent {
    /// The user explicitly allowed permanent deletion for the current operation only.
    pub fn granted_for_this_operation() -> Self {
        Self(())
    }
}

/// Why [`RecycleBin::restore`] failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RestoreError {
    /// The item is no longer in the Recycle Bin (the bin was emptied, the item was purged or
    /// restored by other means). The UI says "cannot undo after emptying the Recycle Bin".
    #[error("the item is no longer in the Recycle Bin")]
    NotInRecycleBin,
    /// Something already exists at the original location; nothing was overwritten.
    #[error("an item already exists at the original location")]
    Conflict,
    /// The recycle id is not a Recycle Bin item of the current user.
    #[error("not a Recycle Bin item id of the current user")]
    InvalidId,
    /// The Recycle Bin records a different original location than expected (the id now
    /// belongs to another deleted item).
    #[error("the Recycle Bin item belongs to a different original location")]
    Mismatch,
    /// The original location is on a volume that is not available.
    #[error("the original volume is not available")]
    VolumeUnavailable,
    /// The original location now resolves somewhere else than recorded in the journal (a
    /// folder on the way was replaced by a junction or link): nothing was moved.
    #[error("the original location now leads somewhere else")]
    PathChanged,
    /// The original location is on the system denylist or inside a sync folder: nothing was
    /// moved.
    #[error("the original location is protected")]
    Protected,
    /// An OS call failed.
    #[error("restore failed with OS error {code:#x}")]
    Os {
        /// `HRESULT` or Win32 error code.
        code: u32,
    },
}

/// What [`RecycleBin::restore`] checks about where the original location resolves now
/// (junctions in its parent folders are followed by the OS when moving back).
#[derive(Clone, Copy)]
pub struct RestoreCheck<'a> {
    /// The journal's canonical form of the original location
    /// ([`CanonicalPath::journal_form`](crate::canon::CanonicalPath::journal_form)), if
    /// recorded.
    pub canonical: Option<&'a str>,
    /// The system denylist.
    pub denylist: &'a crate::denylist::Denylist,
    /// Detected sync folders.
    pub sync_roots: &'a crate::cloud::SyncRoots,
}

impl RestoreCheck<'_> {
    /// Checks the canonical path the original location resolves to now: equal to the
    /// journal's (if recorded), not denied, not inside a sync folder.
    pub fn check(&self, resolved: &crate::canon::CanonicalPath) -> Result<(), RestoreError> {
        if let Some(c) = self.canonical
            && crate::canon::fold(&resolved.journal_form()) != crate::canon::fold(c)
        {
            return Err(RestoreError::PathChanged);
        }
        if self.denylist.decide(resolved).is_denied()
            || self.sync_roots.containing(&resolved.folded()).is_some()
        {
            return Err(RestoreError::Protected);
        }
        Ok(())
    }
}

/// Recycle Bin operations of the platform. Implementations must be usable from any thread.
///
/// Items are paths as the user saw them (the journal's `path`). Directories are accepted and
/// handled as a whole subtree.
pub trait RecycleBin: Send + Sync {
    /// Facts about the Recycle Bin of a volume ([`CanonicalPath::volume`] key). Never fails:
    /// unknown facts are `None` / [`DriveType::Unknown`], which [`assess`] treats as "not
    /// recyclable".
    ///
    /// [`CanonicalPath::volume`]: crate::canon::CanonicalPath::volume
    fn volume_bin(&self, volume: &str) -> VolumeBin;

    /// Moves `items` to the Recycle Bin. Never deletes permanently: an item the OS would not
    /// recycle is refused ([`Outcome::Skipped`] with [`SKIP_NOT_RECYCLABLE`]) and the rest of
    /// the batch is not run ([`StopReason::Refused`]). Successful items carry the recycle id
    /// for [`RecycleBin::restore`].
    ///
    /// Cancellation is checked before each item. Each item's [`BatchItem::identity`] is
    /// checked immediately before the item is recycled; a mismatch skips that item (with the
    /// difference as reason) and the batch goes on. An item the OS removed without putting it
    /// in the Recycle Bin is reported as
    /// [`Outcome::deleted_not_recycled`](crate::journal::Outcome::deleted_not_recycled).
    fn recycle(&self, items: &[BatchItem], cancel: &CancelToken) -> BatchReport;

    /// Deletes `items` permanently, directories recursively (never following links, never
    /// enumerating placeholders). Only with explicit per-operation consent. Cannot be undone.
    /// Identities are checked on the handle the item is deleted through.
    fn delete_permanently(
        &self,
        items: &[BatchItem],
        consent: PermanentDeleteConsent,
        cancel: &CancelToken,
    ) -> BatchReport;

    /// Restores the Recycle Bin item `recycle_id` (from [`Outcome::Succeeded`]) to its
    /// original location, which must be `original` (the journal's path of the item). Never
    /// overwrites: an existing item at the original path is a [`RestoreError::Conflict`].
    /// Where the original location resolves now must pass `check`. Returns the restored path.
    fn restore(
        &self,
        recycle_id: &str,
        original: &Path,
        check: &RestoreCheck<'_>,
    ) -> Result<PathBuf, RestoreError>;
}
