//! "Make online-only" through the action pipeline (§9.3, §10.1): select → preview →
//! re-validate → batched execute → journal → re-measure, with the platform primitives of
//! [`online_only`](crate::online_only).
//!
//! # Selection ([`select_online_only`])
//!
//! The user picks files or folders of one scan ([`Selection::nodes`]; rule selections do not
//! apply here and are ignored). The unit of work is always **one file**:
//!
//! - a picked file is taken if it passes the file gates below;
//! - a picked folder must lie inside a sync root registered with the Cloud Files API whose
//!   service supports online-only and that this app may act on ([`SyncRoot::app_can_unpin`];
//!   Dropbox is advice-only, [`ExcludeReason::ProviderManaged`]); it is expanded into
//!   the files below it **as the scan saw them** that pass the file gates. Files that do not
//!   pass are left alone and counted by reason ([`OnlineOnlySummary::left_below`]); a folder
//!   with no such file is excluded ([`ExcludeReason::NoCandidates`]).
//!
//! Folders are expanded here instead of being walked at execution time
//! ([`online_only::unpin`](crate::online_only::unpin) on a folder) because the journal is
//! write-ahead (§10.4): every file that may be unpinned must have a durable intent first, and
//! a file that appeared after the scan was never previewed. Each file still gets its own
//! per-file check, exactly like the folder walk does (never `CF_SET_PIN_FLAG_RECURSE`).
//!
//! File gates, the first failing one decides the [`ExcludeReason`]:
//!
//! 1. not a synthetic row, not already online-only, not a link, not a file with several names;
//! 2. the classification: `OnlineOnlyCandidate`, or `Keep` because it is pinned
//!    ([`CloudReason::Pinned`]); every other verdict or `Keep` reason excludes it;
//! 3. defence in depth, independent of the classification: no name of the file on the
//!    denylist, the deepest sync root containing it registered, supported and actionable by
//!    this app ([`ExcludeReason::ProviderManaged`] for Dropbox) (an unregistered
//!    root around or inside a registered one wins, §9.5), and its scan attributes say
//!    "local and in sync" ([`cloud_file_state`] is `LocalInSync`, or `Pinned`);
//! 4. pinned files only with [`OnlineOnlyOptions::allow_pinned`] (§9.2: offered separately,
//!    off by default). Files that only this opt-in would add are counted in
//!    [`OnlineOnlySummary::pinned_available`].
//!
//! # Preview ([`preview_online_only`])
//!
//! Files, logical and allocated bytes, and the **bytes expected to be freed**: the allocated
//! size of the files (all are local, in sync and not hardlinked), per sync root, without the
//! files that were already unpinned ([`OnlineOnlySummary::already_unpinned`], Dropbox's
//! default: unpinning them changes nothing, the provider frees them when it decides). The same
//! bulk confirmation, dry-run and sync-discovery rules as the Recycle Bin preview apply.
//!
//! Preview accuracy (not safety): a file whose own attributes say "not pinned" is counted even
//! if its folder is pinned; the re-validation refuses it as `parentPinned` (it reads the
//! parent's attributes), so the preview may count more than is unpinned. The scan attributes
//! of the parent could exclude such files earlier.
//!
//! # Re-validation and execution ([`execute_online_only`])
//!
//! Per batch ([`BATCH_MAX_ITEMS`] files): cancel check → re-validation of every file through
//! [`OnlineOnlyOps::check`] (an attribute-only open: identity against the scan record like
//! the other actions — type, cloud reparse tag, volume serial, `fs_id`, size, last write time,
//! final path, denylist, supported sync root — then the placeholder state read on that handle
//! with [`PlaceholderCheck::unpin_refusal`]) → journal intents (flushed) → for each file that
//! passed, [`OnlineOnlyOps::unpin_file`], which opens the file once more, refuses another
//! file than the re-validated one (file id, volume serial, final path: [`UnpinExpect`]),
//! applies the same eligibility rules on that handle and unpins on it → journal results
//! (flushed) with the [`PinRecord`] of every unpinned file. The intent already carries the pin
//! state and identity seen at re-validation, so a file whose result line is never written
//! (crash, journal failure) can still be pinned again from history. Each file's policy allows
//! a pinned state only if the file was pinned at scan time and the user opted in, so a file
//! the user pinned after the scan is refused. As a second line of defence, if the file id
//! reported by `unpin_file` is not the expected one, the file is pinned back right away and
//! skipped as `identityChanged`; only if that fails is the unpin journaled, as a success
//! marked [`PinRecord::unexpected_file`] (reported, and still undoable). Dry runs re-validate,
//! journal `simulated` and never call `unpin_file`. A vanished volume or a journal failure stops the operation; a cancel
//! takes effect between files.
//!
//! The data is not deleted: the provider frees the local copy later. The unpinned files are
//! returned ([`OnlineOnlyExecution::follow_up`]) for the dehydration follow-up
//! ([`super::FollowUp`]).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::execute::{
    ExecProgress, ExecStatus, ExecuteError, ExecuteOptions, ExecutionReport, ItemResult,
    SpaceChange, StopCause, canonical_string, check_bulk, finish_items, with_failure_message,
};
use super::preview::{BulkConfirmation, ExcludeCount, PreviewWarning, page};
use super::revalidate::{FreeSpace, Observed, SkipCode};
use super::select::{
    ExcludeReason, Excluded, Expected, Selection, depth, display, has_ancestor_in,
    has_unsupported_name, is_multi_name, representable,
};
use super::{ActionJournal, BATCH_MAX_ITEMS, ScanContext};
use crate::aggregate::SizeMode;
use crate::attrs::FileAttrs;
use crate::canon::{CanonicalPath, node_path, node_paths, win32_alters_name};
use crate::cloud::{CloudFileState, CloudService, SyncRootIndex, cloud_file_state};
use crate::denylist::DenyDecision;
use crate::journal::{ActionKind, EndStatus, IntentItem, NotRunReason, Outcome};
use crate::model::{NodeFlags, NodeId};
use crate::online_only::{
    OnlineOnlyError, OnlineOnlyOps, PinRecord, PinState, PlaceholderCheck, UnpinExpect,
    UnpinMethod, UnpinPolicy,
};
use crate::pipeline::ObserveError;
use crate::query::{Page, path_of};
use crate::scan::CancelToken;
use crate::settings::BulkThresholds;
use crate::verdict::{CloudReason, Reason, Verdict, unused_for_days};

/// Options of a "make online-only" preview.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OnlineOnlyOptions {
    /// Also take pinned files (§9.2: a separate, explicit opt-in; off by default).
    pub allow_pinned: bool,
    /// Only files not used (later of write and access time) for at least this many days
    /// (§9.2 "free only what has not been used for over a year"). Files with no known time
    /// never qualify. The other gates are unchanged; the re-validation at execution does not
    /// depend on it.
    pub min_age_days: Option<u32>,
}

/// One file to make online-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnlineOnlyItem {
    /// Node id.
    pub node: NodeId,
    /// OS / display path (what the journal records and the platform opens).
    pub path: String,
    /// Canonical path.
    pub canonical: CanonicalPath,
    /// The sync root it is in.
    pub root: SyncRootIndex,
    /// Logical bytes.
    pub logical: u64,
    /// Allocated bytes: what is expected to be freed.
    pub allocated: u64,
    /// Pinned at scan time (taken because the user opted in).
    pub pinned: bool,
    /// Already unpinned at scan time (`UNPINNED` attribute while still local; Dropbox marks
    /// every file so by default): unpinning changes nothing and the provider frees it on its
    /// own schedule, so it is not counted in the expected space.
    pub already_unpinned: bool,
    /// Scan-time state.
    pub expected: Expected,
}

impl OnlineOnlyItem {
    /// The unpin policy of this file: a pinned state is accepted only for a file that was
    /// pinned at scan time (and therefore only with the opt-in).
    pub fn policy(&self) -> UnpinPolicy {
        UnpinPolicy {
            allow_pinned: self.pinned,
        }
    }
}

/// Result of [`select_online_only`].
#[derive(Debug, Clone, Default)]
pub struct OnlineOnlySelection {
    /// Accepted files, in node order.
    pub items: Vec<OnlineOnlyItem>,
    /// Rejected picks, in node order.
    pub excluded: Vec<Excluded>,
    /// Picks covered by a picked folder above them (or picked twice).
    pub merged: u32,
    /// Files below picked folders that were left alone, by reason.
    pub left_below: BTreeMap<ExcludeReason, u32>,
    /// Pinned files that only [`OnlineOnlyOptions::allow_pinned`] would add.
    pub pinned_available: FileTally,
}

/// Files and bytes.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileTally {
    /// Files.
    pub files: u32,
    /// Logical bytes.
    pub logical: u64,
    /// Allocated bytes.
    pub allocated: u64,
}

impl FileTally {
    fn add(&mut self, logical: u64, allocated: u64) {
        self.files = self.files.saturating_add(1);
        self.logical = self.logical.saturating_add(logical);
        self.allocated = self.allocated.saturating_add(allocated);
    }
}

/// The accepted files of one sync root.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineOnlyRoot {
    /// Display name of the sync folder.
    pub name: String,
    /// Its path, for display.
    pub path: String,
    /// The service.
    pub service: CloudService,
    /// Files to make online-only (all).
    pub tally: FileTally,
    /// Of those, pinned files (opt-in).
    pub pinned: FileTally,
}

/// Aggregates of a "make online-only" preview.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineOnlySummary {
    /// Effective dry-run at preview time.
    pub dry_run: bool,
    /// Pinned files are included (the user opted in).
    pub allow_pinned: bool,
    /// Files to make online-only.
    pub files: u32,
    /// Their logical bytes.
    pub logical: u64,
    /// Their allocated bytes.
    pub allocated: u64,
    /// Bytes expected to be freed once the provider has dehydrated them: the allocated size
    /// of the local, in-sync files this action unpins (not of [`Self::already_unpinned`]).
    pub expected_freed: u64,
    /// Of the files, those already unpinned before (Dropbox's default): this action does not
    /// change them, and the provider frees them on its own schedule (maybe much later).
    pub already_unpinned: FileTally,
    /// Of the files, the pinned ones (included only with the opt-in).
    pub pinned_included: FileTally,
    /// Pinned files of the selection that the opt-in would add (zero when it is on).
    pub pinned_available: FileTally,
    /// Per sync root.
    pub roots: Vec<OnlineOnlyRoot>,
    /// Picks covered by a picked folder or picked twice.
    pub merged: u32,
    /// Picks excluded.
    pub excluded: u32,
    /// Excluded picks by reason.
    pub excluded_by_reason: Vec<ExcludeCount>,
    /// Files below picked folders left alone, by reason (already online-only, pinned, not in
    /// sync, …).
    pub left_below: Vec<ExcludeCount>,
    /// Warnings, most important first.
    pub warnings: Vec<PreviewWarning>,
    /// Set when a typed confirmation is required.
    pub bulk: Option<BulkConfirmation>,
    /// Sync-folder discovery was incomplete: only a dry run may execute.
    pub sync_discovery_incomplete: bool,
}

/// One accepted file for the UI.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OnlineOnlyRow {
    /// Node id.
    pub node: u32,
    /// Display path.
    pub path: String,
    /// Logical bytes.
    pub logical: u64,
    /// Allocated bytes (expected to be freed).
    pub allocated: u64,
    /// Pinned (included by the opt-in).
    pub pinned: bool,
    /// Name of its sync folder.
    pub root: String,
}

/// A computed "make online-only" preview: the full file list (kept in Rust) and its summary.
#[derive(Debug, Clone)]
pub struct OnlineOnlyPreview {
    tree_nodes: usize,
    volume_guid: String,
    /// Accepted files in node order.
    pub items: Vec<OnlineOnlyItem>,
    /// Excluded picks in node order.
    pub excluded: Vec<Excluded>,
    /// Aggregates.
    pub summary: OnlineOnlySummary,
    root_names: Vec<String>,
}

impl OnlineOnlyPreview {
    /// A page of accepted files (`limit` clamped to [`MAX_PAGE`](crate::query::MAX_PAGE)).
    pub fn rows(&self, offset: u32, limit: u32) -> Page<OnlineOnlyRow> {
        let it = self.items.iter().map(|i| OnlineOnlyRow {
            node: i.node.0,
            path: i.path.clone(),
            logical: i.logical,
            allocated: i.allocated,
            pinned: i.pinned,
            root: self
                .root_names
                .get(usize::from(i.root))
                .cloned()
                .unwrap_or_default(),
        });
        page(it, offset, limit)
    }

    /// A page of excluded picks.
    pub fn excluded_page(&self, offset: u32, limit: u32) -> Page<Excluded> {
        page(self.excluded.iter().cloned(), offset, limit)
    }

    /// `true` if `ctx` is the scan this preview was computed for.
    pub fn matches(&self, ctx: &ScanContext<'_>) -> bool {
        self.tree_nodes == ctx.tree.len() && self.volume_guid == ctx.tree.volume().guid
    }
}

// ---------------------------------------------------------------------------------------------
// Selection
// ---------------------------------------------------------------------------------------------

fn excluded(ctx: &ScanContext<'_>, id: NodeId, reason: ExcludeReason) -> Excluded {
    Excluded {
        node: id.0,
        path: display(ctx, id),
        reason,
        deny: None,
        blocker: None,
    }
}

/// The supported sync root containing `canonical`, or why there is none.
fn supported_root(
    ctx: &ScanContext<'_>,
    canonical: &CanonicalPath,
) -> Result<SyncRootIndex, ExcludeReason> {
    let Some(i) = ctx.sync_roots.containing(&canonical.folded()) else {
        return Err(ExcludeReason::NotInSupportedSyncRoot);
    };
    let r = &ctx.sync_roots.roots()[usize::from(i)];
    if !r.registered {
        return Err(ExcludeReason::UnregisteredSyncFolder);
    }
    if !r.supports_online_only() {
        return Err(ExcludeReason::ProviderNotSupported);
    }
    if !r.app_can_unpin() {
        return Err(ExcludeReason::ProviderManaged);
    }
    Ok(i)
}

/// What the file gates found.
#[derive(Debug, Clone, Copy)]
struct Accepted {
    root: SyncRootIndex,
    pinned: bool,
}

/// The file gates of the [module docs](self), without the opt-in (gate 4).
fn file_gates(ctx: &ScanContext<'_>, id: NodeId) -> Result<Accepted, ExcludeReason> {
    let tree = ctx.tree;
    let table = tree.table();
    let flags = table.flags(id);
    if flags.contains(NodeFlags::FOLDED_FILES) {
        return Err(ExcludeReason::NotIndividuallyScanned);
    }
    if flags.contains(NodeFlags::ONLINE_ONLY) || flags.contains(NodeFlags::UNEXPANDED) {
        return Err(ExcludeReason::AlreadyOnlineOnly);
    }
    let tag = table.reparse_tag(id);
    if flags.contains(NodeFlags::NOT_FOLLOWED) || tag.is_link() {
        return Err(ExcludeReason::Link);
    }
    if is_multi_name(table, id) {
        return Err(ExcludeReason::Hardlinked);
    }
    let pinned = match (
        ctx.classification.verdict(id),
        ctx.classification.reason(id),
    ) {
        (Verdict::OnlineOnlyCandidate, _) => false,
        (Verdict::Keep, Reason::CloudFile { reason, .. }) => match reason {
            CloudReason::Pinned => true,
            CloudReason::Candidate => false,
            CloudReason::Excluded => return Err(ExcludeReason::CloudExcluded),
            CloudReason::NotInSync => return Err(ExcludeReason::CloudNotInSync),
            CloudReason::Unknown => return Err(ExcludeReason::CloudStateUnknown),
            CloudReason::OnlineOnly => return Err(ExcludeReason::AlreadyOnlineOnly),
            CloudReason::ProviderNotSupported => {
                return Err(ExcludeReason::ProviderNotSupported);
            }
        },
        (Verdict::Keep, Reason::Denied(_)) => return Err(ExcludeReason::Denied),
        (Verdict::Keep, Reason::UnregisteredSyncFolder(_)) => {
            return Err(ExcludeReason::UnregisteredSyncFolder);
        }
        (Verdict::Keep, Reason::SyncFolder(_)) => return Err(ExcludeReason::CloudStateUnknown),
        (Verdict::Keep, Reason::NotIndividuallyScanned) => {
            return Err(ExcludeReason::NotIndividuallyScanned);
        }
        (Verdict::Keep, Reason::CloudPlaceholder) => {
            return Err(ExcludeReason::NotInSupportedSyncRoot);
        }
        (Verdict::Keep, _) => return Err(ExcludeReason::Keep),
        _ => return Err(ExcludeReason::NotInSupportedSyncRoot),
    };
    // Defence in depth, independent of the classification.
    let owner = tree.link_owner(id).unwrap_or(id);
    let names = node_paths(table, ctx.root, owner);
    if names.len() != 1 {
        return Err(ExcludeReason::Hardlinked);
    }
    if let DenyDecision::Denied(_) = ctx.denylist.decide_names(&names) {
        return Err(ExcludeReason::Denied);
    }
    let root = supported_root(ctx, &names[0])?;
    let want = if pinned {
        CloudFileState::Pinned
    } else {
        CloudFileState::LocalInSync
    };
    if cloud_file_state(table.attrs(id), tag) != want {
        return Err(ExcludeReason::CloudStateUnknown);
    }
    Ok(Accepted { root, pinned })
}

struct Selector<'c, 'a> {
    ctx: &'c ScanContext<'a>,
    opts: OnlineOnlyOptions,
    out: OnlineOnlySelection,
    taken: HashSet<NodeId>,
}

impl Selector<'_, '_> {
    /// Applies gate 4 and records the file. Returns whether it was taken.
    fn take(&mut self, id: NodeId, a: Accepted) -> Result<bool, ExcludeReason> {
        let tree = self.ctx.tree;
        let logical = tree.size(id, SizeMode::Logical);
        let allocated = tree.size(id, SizeMode::Allocated);
        if let Some(days) = self.opts.min_age_days
            && !unused_for_days(
                self.ctx.tree.table().times(id),
                self.ctx.classification.now(),
                days,
            )
        {
            return Err(ExcludeReason::TooRecent);
        }
        if a.pinned && !self.opts.allow_pinned {
            self.out.pinned_available.add(logical, allocated);
            return Err(ExcludeReason::Pinned);
        }
        if !self.taken.insert(id) {
            self.out.merged += 1;
            return Ok(false);
        }
        let table = tree.table();
        let attrs = table.attrs(id);
        let already_unpinned =
            attrs.contains(FileAttrs::UNPINNED) && !attrs.contains(FileAttrs::PINNED);
        self.out.items.push(OnlineOnlyItem {
            node: id,
            path: display(self.ctx, id),
            canonical: node_path(table, self.ctx.root, id),
            root: a.root,
            logical,
            allocated,
            pinned: a.pinned,
            already_unpinned,
            expected: Expected::of(table, id),
        });
        Ok(true)
    }

    fn below(&mut self, reason: ExcludeReason) {
        *self.out.left_below.entry(reason).or_default() += 1;
    }

    fn pick_file(&mut self, id: NodeId) {
        match file_gates(self.ctx, id).and_then(|a| self.take(id, a)) {
            Ok(_) => {}
            Err(r) => {
                let e = excluded(self.ctx, id, r);
                self.out.excluded.push(e);
            }
        }
    }

    /// Expands a picked folder; returns whether it was accepted (some file below it taken).
    fn pick_folder(&mut self, id: NodeId) -> bool {
        let ctx = self.ctx;
        let tree = ctx.tree;
        let table = tree.table();
        let flags = table.flags(id);
        let tag = table.reparse_tag(id);
        let reject = |s: &mut Self, r| {
            let e = excluded(ctx, id, r);
            s.out.excluded.push(e);
            false
        };
        if flags.contains(NodeFlags::FOLDED_FILES) {
            return reject(self, ExcludeReason::NotIndividuallyScanned);
        }
        if flags.contains(NodeFlags::NOT_FOLLOWED) || tag.is_link() {
            return reject(self, ExcludeReason::Link);
        }
        let canonical = node_path(table, ctx.root, id);
        if ctx.denylist.decide(&canonical).is_denied() {
            return reject(self, ExcludeReason::Denied);
        }
        if let Err(r) = supported_root(ctx, &canonical) {
            return reject(self, r);
        }
        let before = self.out.items.len();
        let mut stack = vec![id];
        while let Some(d) = stack.pop() {
            for &c in tree.children(d, SizeMode::Allocated) {
                let Ok(name) = std::str::from_utf8(table.name_bytes(c)) else {
                    self.below(ExcludeReason::UnrepresentablePath);
                    continue;
                };
                if win32_alters_name(name) {
                    self.below(ExcludeReason::UnsupportedName);
                    continue;
                }
                if ctx.removed.contains(c) {
                    self.below(ExcludeReason::AlreadyRemoved);
                    continue;
                }
                let cf = table.flags(c);
                if cf.contains(NodeFlags::IS_DIR) {
                    if cf.contains(NodeFlags::NOT_FOLLOWED) || table.reparse_tag(c).is_link() {
                        self.below(ExcludeReason::Link);
                    } else if cf.contains(NodeFlags::FOLDED_FILES) {
                        self.below(ExcludeReason::NotIndividuallyScanned);
                    } else if !cf.contains(NodeFlags::UNEXPANDED) {
                        // Online folders (not listed) hold nothing local.
                        stack.push(c);
                    }
                    continue;
                }
                match file_gates(ctx, c).and_then(|a| self.take(c, a)) {
                    Ok(_) => {}
                    Err(r) => self.below(r),
                }
            }
        }
        if self.out.items.len() == before {
            return reject(self, ExcludeReason::NoCandidates);
        }
        true
    }
}

/// Resolves a selection for "make online-only" (see the [module docs](self)).
pub fn select_online_only(
    ctx: &ScanContext<'_>,
    sel: &Selection,
    opts: OnlineOnlyOptions,
) -> OnlineOnlySelection {
    let tree = ctx.tree;
    let table = tree.table();
    let n = tree.len();
    let mut s = Selector {
        ctx,
        opts,
        out: OnlineOnlySelection::default(),
        taken: HashSet::new(),
    };
    let mut picked: Vec<NodeId> = Vec::new();
    let mut seen: HashSet<NodeId> = HashSet::new();
    for &raw in &sel.nodes {
        let id = NodeId(raw);
        if !id.is_some() || id.index() >= n {
            s.out.excluded.push(Excluded {
                node: raw,
                path: String::new(),
                reason: ExcludeReason::InvalidNode,
                deny: None,
                blocker: None,
            });
            continue;
        }
        if seen.insert(id) {
            picked.push(id);
        } else {
            s.out.merged += 1;
        }
    }
    // Folders before the files below them, so covered picks are merged.
    picked.sort_unstable_by_key(|&id| (depth(table, id), id));
    let mut folders: HashSet<NodeId> = HashSet::new();
    for id in picked {
        if has_ancestor_in(table, id, &folders) {
            s.out.merged += 1;
            continue;
        }
        if ctx.removed.is_removed(table, id) {
            s.out
                .excluded
                .push(excluded(ctx, id, ExcludeReason::AlreadyRemoved));
            continue;
        }
        if !representable(table, id) {
            s.out
                .excluded
                .push(excluded(ctx, id, ExcludeReason::UnrepresentablePath));
            continue;
        }
        if has_unsupported_name(table, id) {
            s.out
                .excluded
                .push(excluded(ctx, id, ExcludeReason::UnsupportedName));
            continue;
        }
        if table.flags(id).contains(NodeFlags::IS_DIR) {
            // Only an accepted folder covers the picks below it.
            if s.pick_folder(id) {
                folders.insert(id);
            }
        } else {
            s.pick_file(id);
        }
    }
    let mut out = s.out;
    out.items.sort_unstable_by_key(|i| i.node);
    out.excluded.sort_by_key(|e| e.node);
    out
}

// ---------------------------------------------------------------------------------------------
// Preview
// ---------------------------------------------------------------------------------------------

/// Computes the "make online-only" preview of `sel`.
pub fn preview_online_only(
    ctx: &ScanContext<'_>,
    sel: &Selection,
    opts: OnlineOnlyOptions,
    bulk: &BulkThresholds,
    dry_run: bool,
) -> OnlineOnlyPreview {
    let chosen = select_online_only(ctx, sel, opts);
    let roots = ctx.sync_roots.roots();
    let mut per_root: BTreeMap<SyncRootIndex, (FileTally, FileTally)> = BTreeMap::new();
    let mut total = FileTally::default();
    let mut pinned = FileTally::default();
    let mut already_unpinned = FileTally::default();
    for i in &chosen.items {
        total.add(i.logical, i.allocated);
        if i.already_unpinned {
            already_unpinned.add(i.logical, i.allocated);
        }
        let e = per_root.entry(i.root).or_default();
        e.0.add(i.logical, i.allocated);
        if i.pinned {
            pinned.add(i.logical, i.allocated);
            e.1.add(i.logical, i.allocated);
        }
    }
    let count = |m: BTreeMap<ExcludeReason, u32>| -> Vec<ExcludeCount> {
        m.into_iter()
            .map(|(reason, items)| ExcludeCount { reason, items })
            .collect()
    };
    let mut excl: BTreeMap<ExcludeReason, u32> = BTreeMap::new();
    for e in &chosen.excluded {
        *excl.entry(e.reason).or_default() += 1;
    }
    let sync_discovery_incomplete = !ctx.classification.discovery_warnings().is_empty();
    let exceeded_count = u64::from(total.files) > bulk.count;
    let exceeded_bytes = total.logical > bulk.bytes;
    let bulk_conf =
        (total.files > 0 && (exceeded_count || exceeded_bytes)).then(|| BulkConfirmation {
            expected: total.files.to_string(),
            files: total.files,
            logical: total.logical,
            count_threshold: bulk.count,
            bytes_threshold: bulk.bytes,
            count_exceeded: exceeded_count,
            bytes_exceeded: exceeded_bytes,
        });

    let mut warnings = Vec::new();
    if sync_discovery_incomplete {
        let mut sources = Vec::new();
        for d in ctx.classification.discovery_warnings() {
            if !sources.contains(&d.source) {
                sources.push(d.source);
            }
        }
        warnings.push(PreviewWarning::SyncDiscoveryIncomplete { sources });
    }
    if dry_run {
        warnings.push(PreviewWarning::DryRun);
    }
    if total.files == 0 {
        warnings.push(PreviewWarning::NothingToMakeOnlineOnly);
    } else {
        warnings.push(PreviewWarning::ProviderFreesLater);
    }
    if already_unpinned.files > 0 {
        warnings.push(PreviewWarning::AlreadyUnpinned {
            items: already_unpinned.files,
            allocated: already_unpinned.allocated,
        });
    }
    if pinned.files > 0 {
        warnings.push(PreviewWarning::PinnedIncluded {
            items: pinned.files,
            allocated: pinned.allocated,
        });
    }
    if ctx.tree.is_folder_only() {
        warnings.push(PreviewWarning::FolderOnlyScan);
    }

    let root_names: Vec<String> = roots.iter().map(|r| r.display_name.clone()).collect();
    let summary = OnlineOnlySummary {
        dry_run,
        allow_pinned: opts.allow_pinned,
        files: total.files,
        logical: total.logical,
        allocated: total.allocated,
        expected_freed: total.allocated.saturating_sub(already_unpinned.allocated),
        already_unpinned,
        pinned_included: pinned,
        pinned_available: chosen.pinned_available,
        roots: per_root
            .into_iter()
            .filter_map(|(i, (tally, pinned))| {
                let r = roots.get(usize::from(i))?;
                Some(OnlineOnlyRoot {
                    name: r.display_name.clone(),
                    path: r.display_path.clone(),
                    service: r.service(),
                    tally,
                    pinned,
                })
            })
            .collect(),
        merged: chosen.merged,
        excluded: u32::try_from(chosen.excluded.len()).unwrap_or(u32::MAX),
        excluded_by_reason: count(excl),
        left_below: count(chosen.left_below),
        warnings,
        bulk: bulk_conf,
        sync_discovery_incomplete,
    };
    OnlineOnlyPreview {
        tree_nodes: ctx.tree.len(),
        volume_guid: ctx.tree.volume().guid.clone(),
        items: chosen.items,
        excluded: chosen.excluded,
        summary,
        root_names,
    }
}

// ---------------------------------------------------------------------------------------------
// Re-validation
// ---------------------------------------------------------------------------------------------

/// Re-validation of one file did not pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnlineRevalidation {
    /// Skip the file with this reason code.
    Skip(String),
    /// The volume is gone: stop the operation.
    VolumeGone,
}

fn skip(code: &str) -> OnlineRevalidation {
    OnlineRevalidation::Skip(code.to_owned())
}

/// Identity of a cloud file against its scan record (pure): the same checks as
/// [`check_observed`](super::check_observed) except that the cloud placeholder markers are
/// expected rather than refused.
pub fn check_cloud_identity(
    e: &Expected,
    o: &Observed,
    volume_serial: u64,
    fs_id_stable: bool,
) -> Result<(), SkipCode> {
    if o.attrs.is_dir() != e.is_dir || e.is_dir {
        return Err(SkipCode::TypeChanged);
    }
    if !o.reparse_tag.is_cloud() || o.reparse_tag.is_link() {
        return Err(SkipCode::ReparseChanged);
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
    if o.size != e.size {
        return Err(SkipCode::SizeChanged);
    }
    if e.modified != 0 && o.modified != e.modified {
        return Err(SkipCode::ModifiedChanged);
    }
    if o.link_count.is_some_and(|n| n >= 2) {
        return Err(SkipCode::Link);
    }
    Ok(())
}

/// Re-validates one file right before its batch: identity, location and the placeholder
/// state (see the [module docs](self)). Returns the check on success.
pub fn revalidate_online_item(
    ctx: &ScanContext<'_>,
    item: &OnlineOnlyItem,
    ops: &dyn OnlineOnlyOps,
) -> Result<PlaceholderCheck, OnlineRevalidation> {
    let volume = ctx.tree.volume();
    let c = match ops.check(Path::new(&item.path)) {
        Ok(c) => c,
        Err(OnlineOnlyError::Observe(ObserveError::VolumeGone)) => {
            return Err(OnlineRevalidation::VolumeGone);
        }
        Err(e) => return Err(skip(e.code())),
    };
    check_cloud_identity(
        &item.expected,
        &c.observed,
        volume.serial,
        volume.fs_id_stable,
    )
    .map_err(|c| skip(c.code()))?;
    let Some(fin) = &c.observed.final_path else {
        return Err(skip(SkipCode::PathUnverified.code()));
    };
    if fin.folded() != item.canonical.folded() {
        return Err(skip(SkipCode::PathChanged.code()));
    }
    if ctx.denylist.decide(fin).is_denied() {
        return Err(skip(SkipCode::Denied.code()));
    }
    match supported_root(ctx, fin) {
        Ok(r) if r == item.root => {}
        _ => return Err(skip(SkipCode::SyncFolder.code())),
    }
    if let Some(r) = c.unpin_refusal(item.policy()) {
        return Err(skip(r.code()));
    }
    Ok(c)
}

// ---------------------------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------------------------

/// The platform hooks used by [`execute_online_only`].
#[derive(Clone, Copy)]
pub struct OnlinePlatform<'a> {
    /// Cloud Files primitives.
    pub ops: &'a dyn OnlineOnlyOps,
    /// Free-space measurement.
    pub space: &'a dyn FreeSpace,
}

/// One unpinned file to follow until the provider frees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FollowUpItem {
    /// Item index in the journal operation.
    pub index: u32,
    /// Node id.
    pub node: u32,
    /// Path.
    pub path: String,
    /// The undo record (identity checked while polling).
    pub record: PinRecord,
    /// Logical bytes.
    pub logical: u64,
    /// Allocated bytes expected to be freed.
    pub allocated: u64,
}

/// Result of [`execute_online_only`].
#[derive(Debug, Clone)]
pub struct OnlineOnlyExecution {
    /// The common execution report (`removed` is always empty: files stay where they are).
    pub report: ExecutionReport,
    /// The unpinned files.
    pub follow_up: Vec<FollowUpItem>,
}

/// Checks the confirmations without doing anything (also enforced by
/// [`execute_online_only`]).
pub fn check_execute_online(
    preview: &OnlineOnlyPreview,
    opts: &ExecuteOptions,
) -> Result<(), ExecuteError> {
    check_bulk(
        preview.summary.bulk.as_ref(),
        opts.typed_confirmation.as_deref(),
    )?;
    if opts.permanent_delete.is_some() {
        return Err(ExecuteError::PermanentDeleteNotOffered);
    }
    if preview.summary.sync_discovery_incomplete && !(opts.dry_run || preview.summary.dry_run) {
        return Err(ExecuteError::SyncDiscoveryIncomplete);
    }
    Ok(())
}

fn result(item: &OnlineOnlyItem, outcome: Outcome, journaled: bool) -> ItemResult {
    ItemResult {
        node: item.node.0,
        path: item.path.clone(),
        is_dir: false,
        action: ActionKind::Unpin,
        outcome,
        journaled,
        logical: item.logical,
        freed: item.allocated,
    }
}

fn progress_add(p: &mut ExecProgress, o: &Outcome) {
    match o {
        Outcome::Succeeded { .. } => p.succeeded += 1,
        Outcome::Simulated => p.simulated += 1,
        Outcome::Skipped { .. } => p.skipped += 1,
        Outcome::Failed { .. } => p.failed += 1,
        Outcome::NotRun { .. } => {}
    }
    p.done += 1;
}

/// What happened to one file at execution.
enum Unpinned {
    Done(Outcome, Option<PinRecord>),
    VolumeGone,
}

/// What re-validation saw of one file: the identity `unpin_file` must find again, and the
/// undo record written with the intent.
#[derive(Debug, Clone)]
struct Revalidated {
    expect: UnpinExpect,
    record: PinRecord,
}

impl Revalidated {
    fn of(c: &PlaceholderCheck) -> Self {
        Self {
            expect: UnpinExpect::of(&c.observed),
            record: PinRecord {
                previous: c.info().map_or(PinState::Unspecified, |i| i.pin),
                fs_id: c.observed.fs_id,
                volume_serial: c.observed.volume_serial,
                method: UnpinMethod::PinState,
                unexpected_file: false,
            },
        }
    }
}

/// Unpins one re-validated file. `unpin_file` refuses another file than `expect` on the handle
/// it acts on; as a second line of defence, a result naming another file id than the scanned
/// one is pinned back at once (see the [module docs](self)).
fn unpin_one(
    ops: &dyn OnlineOnlyOps,
    path: &Path,
    item: &OnlineOnlyItem,
    expect: &UnpinExpect,
    stable: bool,
) -> Unpinned {
    match ops.unpin_file(path, item.policy(), expect) {
        Ok(u) => {
            let swapped = (stable
                && item
                    .expected
                    .fs_id
                    .is_some_and(|want| u.record.fs_id != Some(want)))
                || expect
                    .fs_id
                    .is_some_and(|want| u.record.fs_id != Some(want));
            if swapped {
                // Another (eligible) file now has this path: undo at once.
                return match ops.repin(path, &u.record) {
                    Ok(()) => Unpinned::Done(
                        Outcome::Skipped {
                            reason: SkipCode::IdentityChanged.code().into(),
                        },
                        None,
                    ),
                    Err(_) => {
                        // Not a plain success: an unexpected file stays unpinned. Journaled
                        // with its record so that undo can still pin it again.
                        let record = PinRecord {
                            unexpected_file: true,
                            ..u.record
                        };
                        Unpinned::Done(Outcome::unpinned(record), Some(record))
                    }
                };
            }
            Unpinned::Done(Outcome::unpinned(u.record), Some(u.record))
        }
        Err(OnlineOnlyError::Observe(ObserveError::VolumeGone)) => Unpinned::VolumeGone,
        Err(OnlineOnlyError::Os { code, op }) => Unpinned::Done(
            with_failure_message(Outcome::Failed {
                code,
                message: failure_message(code, op),
            }),
            None,
        ),
        Err(e) => Unpinned::Done(
            Outcome::Skipped {
                reason: e.code().into(),
            },
            None,
        ),
    }
}

fn failure_message(code: u32, op: crate::online_only::OsOp) -> Option<String> {
    crate::journal::failure_key(code)
        .map(str::to_owned)
        .or_else(|| {
            serde_json::to_value(op)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
        })
}

/// Executes a "make online-only" preview (see the [module docs](self)).
///
/// Returns `Err` only if nothing was executed (confirmations, stale preview, or the journal
/// could not record the operation start). `progress` is called before the first and after
/// every batch.
pub fn execute_online_only(
    ctx: &ScanContext<'_>,
    preview: &OnlineOnlyPreview,
    opts: &ExecuteOptions,
    platform: OnlinePlatform<'_>,
    journal: &dyn ActionJournal,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(&ExecProgress),
) -> Result<OnlineOnlyExecution, ExecuteError> {
    if !preview.matches(ctx) {
        return Err(ExecuteError::StalePreview);
    }
    check_execute_online(preview, opts)?;
    let dry_run = opts.dry_run || preview.summary.dry_run;
    if !dry_run && !ctx.classification.discovery_warnings().is_empty() {
        return Err(ExecuteError::SyncDiscoveryIncomplete);
    }
    let volume = ctx.tree.volume();
    let serial = volume.serial;
    let total = preview.items.len();
    let mut p = ExecProgress {
        batch: 0,
        batches: u32::try_from(total.div_ceil(BATCH_MAX_ITEMS)).unwrap_or(u32::MAX),
        done: 0,
        total: u32::try_from(total).unwrap_or(u32::MAX),
        succeeded: 0,
        simulated: 0,
        skipped: 0,
        failed: 0,
    };
    if total == 0 {
        return Ok(OnlineOnlyExecution {
            report: finish_items(
                Vec::new(),
                ActionKind::Unpin,
                None,
                dry_run,
                None,
                true,
                ExecStatus::NothingToDo,
                Vec::new(),
            ),
            follow_up: Vec::new(),
        });
    }

    let root_path = path_of(ctx.tree, ctx.tree.root()).unwrap_or_default();
    let before = platform.space.free_bytes(Path::new(&root_path));
    let mut op = journal.begin(ActionKind::Unpin, dry_run)?;
    progress(&p);

    let mut results: Vec<ItemResult> = Vec::with_capacity(total);
    let mut follow_up = Vec::new();
    let mut stop: Option<StopCause> = None;
    let mut outstanding = false;
    for batch in preview.items.chunks(BATCH_MAX_ITEMS) {
        if stop.is_none() && cancel.is_cancelled() {
            stop = Some(StopCause::Cancelled);
        }
        if let Some(s) = stop {
            for it in batch {
                let o = Outcome::NotRun {
                    reason: s.not_run(),
                };
                progress_add(&mut p, &o);
                results.push(result(it, o, false));
            }
            continue;
        }

        // 1. Re-validation, right before the batch.
        let mut checks: Vec<Result<Revalidated, String>> = Vec::with_capacity(batch.len());
        for it in batch {
            match revalidate_online_item(ctx, it, platform.ops) {
                Ok(c) => checks.push(Ok(Revalidated::of(&c))),
                Err(OnlineRevalidation::Skip(code)) => checks.push(Err(code)),
                Err(OnlineRevalidation::VolumeGone) => {
                    stop = Some(StopCause::VolumeGone);
                    break;
                }
            }
        }
        if let Some(s) = stop {
            for it in batch {
                let o = Outcome::NotRun {
                    reason: s.not_run(),
                };
                progress_add(&mut p, &o);
                results.push(result(it, o, false));
            }
            continue;
        }

        // 2. Write-ahead intents, with the pin state and identity seen at re-validation (undo
        //    falls back to them if the result line is never written).
        let intents: Vec<IntentItem> = batch
            .iter()
            .zip(&checks)
            .map(|(it, check)| IntentItem {
                action: ActionKind::Unpin,
                path: it.path.clone(),
                canonical: Some(canonical_string(&it.canonical)),
                size: it.logical,
                fs_id: it.expected.fs_id,
                volume_serial: Some(serial),
                related: None,
                unpin: check.as_ref().ok().map(|r| r.record),
                hardlink: None,
            })
            .collect();
        let pending = match journal.write_intents(&mut op, intents) {
            Ok(b) => b,
            Err(_) => {
                stop = Some(StopCause::JournalFailed);
                for it in batch {
                    let o = Outcome::NotRun {
                        reason: NotRunReason::Aborted,
                    };
                    progress_add(&mut p, &o);
                    results.push(result(it, o, false));
                }
                continue;
            }
        };

        // 3. Execute what passed, with the paths of the durable intent.
        let first = pending.first_item();
        let mut outcomes: Vec<Outcome> = Vec::with_capacity(batch.len());
        let mut records: Vec<Option<PinRecord>> = Vec::with_capacity(batch.len());
        for (k, (it, check)) in batch.iter().zip(&checks).enumerate() {
            let (o, rec) = match check {
                Err(code) => (
                    Outcome::Skipped {
                        reason: code.clone(),
                    },
                    None,
                ),
                Ok(_) if dry_run => (Outcome::Simulated, None),
                Ok(_) if stop.is_some() || cancel.is_cancelled() => {
                    let s = stop.unwrap_or(StopCause::Cancelled);
                    stop = Some(s);
                    (
                        Outcome::NotRun {
                            reason: s.not_run(),
                        },
                        None,
                    )
                }
                Ok(r) => {
                    let path = PathBuf::from(&pending.items()[k].path);
                    match unpin_one(platform.ops, &path, it, &r.expect, volume.fs_id_stable) {
                        Unpinned::Done(o, rec) => (o, rec),
                        Unpinned::VolumeGone => {
                            stop = Some(StopCause::VolumeGone);
                            (
                                Outcome::Skipped {
                                    reason: SkipCode::Missing.code().into(),
                                },
                                None,
                            )
                        }
                    }
                }
            };
            outcomes.push(o);
            records.push(rec);
        }

        // 4. Results.
        let journaled = match journal.write_results(&mut op, pending, outcomes.clone()) {
            Ok(()) => true,
            Err(_) => {
                outstanding = true;
                stop = Some(StopCause::JournalFailed);
                false
            }
        };
        for (k, ((it, o), rec)) in batch.iter().zip(outcomes).zip(records).enumerate() {
            if let Some(record) = rec {
                follow_up.push(FollowUpItem {
                    index: first + u32::try_from(k).unwrap_or(u32::MAX),
                    node: it.node.0,
                    path: it.path.clone(),
                    record,
                    logical: it.logical,
                    allocated: it.allocated,
                });
            }
            progress_add(&mut p, &o);
            results.push(result(it, o, journaled));
        }
        p.batch += 1;
        progress(&p);
    }

    let status = stop.map_or(ExecStatus::Completed, |s| match s {
        StopCause::Cancelled => ExecStatus::Cancelled,
        _ => ExecStatus::Aborted,
    });
    let id = op.id().clone();
    let journal_complete = if outstanding {
        drop(op);
        false
    } else {
        journal
            .end(op, stop.map_or(EndStatus::Completed, StopCause::end_status))
            .is_ok()
    };
    let after = platform.space.free_bytes(Path::new(&root_path));
    let space = vec![SpaceChange {
        volume: ctx.root.volume().to_owned(),
        mount_path: (!root_path.is_empty()).then_some(root_path),
        before,
        after,
    }];
    Ok(OnlineOnlyExecution {
        report: finish_items(
            results,
            ActionKind::Unpin,
            Some(id),
            dry_run,
            stop,
            journal_complete,
            status,
            space,
        ),
        follow_up,
    })
}
