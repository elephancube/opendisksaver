//! History queries over a [`JournalIndex`]: operation summaries, item pages, undo candidates
//! and CSV export.

use std::collections::HashSet;
use std::io::{self, Write};

use serde::Serialize;

use super::record::{ActionKind, EndStatus, OperationId, Outcome};
use super::time::rfc3339;
use super::{ItemEntry, JournalIndex, OperationEntry};
use crate::hardlink::{HardlinkRecord, RecoveryState};
use crate::online_only::{DehydrationStatus, PinRecord, PinState};
use crate::query::Page;

/// Count and bytes of items with one kind of outcome.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeTally {
    /// Items.
    pub count: u32,
    /// Sum of their sizes at scan time.
    pub bytes: u64,
}

impl OutcomeTally {
    fn add(&mut self, size: u64) {
        self.count = self.count.saturating_add(1);
        self.bytes = self.bytes.saturating_add(size);
    }
}

/// One row of the history list.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationSummary {
    /// Id.
    pub id: OperationId,
    /// Kind.
    pub kind: ActionKind,
    /// Dry run.
    pub dry_run: bool,
    /// Start, Unix milliseconds.
    pub started: i64,
    /// End, Unix milliseconds (`None`: still running or ended abnormally).
    pub ended: Option<i64>,
    /// How it ended (`None`: still running or ended abnormally).
    pub end_status: Option<EndStatus>,
    /// All items.
    pub total: OutcomeTally,
    /// Done.
    pub succeeded: OutcomeTally,
    /// Of those, deleted permanently: `permanentDelete` items and `recycle` items the OS
    /// deleted without putting them in the Recycle Bin. Cannot be undone.
    pub deleted_permanently: OutcomeTally,
    /// Of those, `recycle` items the OS deleted without putting them in the Recycle Bin.
    pub deleted_not_recycled: OutcomeTally,
    /// Dry run: would have been done.
    pub simulated: OutcomeTally,
    /// Skipped.
    pub skipped: OutcomeTally,
    /// Failed.
    pub failed: OutcomeTally,
    /// Not run (cancelled / aborted).
    pub not_run: OutcomeTally,
    /// Intent without result (state unknown).
    pub pending: OutcomeTally,
    /// Items that can still be restored from the Recycle Bin (if the bin was not emptied).
    pub restorable: u32,
    /// `unpin` operations: unpinned items that can still be pinned again ("undo").
    pub repinnable: u32,
    /// Of those, items that were pinned before ("always keep on this device"): pinning them
    /// again makes the provider download them again.
    pub repin_downloads: OutcomeTally,
    /// `unpin` operations: the states recorded by the dehydration follow-up (`None` if no
    /// follow-up was recorded, e.g. a dry run or the app ended first).
    pub follow_up: Option<FollowUpTally>,
    /// `hardlinkReplace` operations: replaced files that can still be made independent again
    /// (their temporary copy was recycled and not restored yet; undo needs it to still be in
    /// the Recycle Bin).
    pub hardlink_undoable: u32,
}

/// Items of an `unpin` operation by the state the dehydration follow-up found (§9.3).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowUpTally {
    /// The provider freed the local copy.
    pub freed: OutcomeTally,
    /// Not freed when the follow-up ended (open files are freed after they are closed).
    pub pending: OutcomeTally,
    /// Will not be freed (the file changed, was pinned again, or is gone).
    pub failed: OutcomeTally,
}

/// One row of an operation's item list.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    /// Index within the operation.
    pub index: u32,
    /// Batch number.
    pub batch: u32,
    /// Action.
    pub action: ActionKind,
    /// Display path.
    pub path: String,
    /// Size at scan time.
    pub size: u64,
    /// Result (`None`: intent without result).
    pub outcome: Option<Outcome>,
    /// `unpin` items: the state the dehydration follow-up found, if recorded.
    pub follow_up: Option<DehydrationStatus>,
    /// Hardlink items: what the last recovery found, if it ran.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub hardlink_recovery: Option<RecoveryState>,
    /// Hardlink items not resolved yet ([`ItemEntry::hardlink_needs_attention`]): the
    /// temporary name that keeps the replaced file's original data, so the user can restore it
    /// by hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub hardlink_temp: Option<String>,
}

/// Data to undo one unpinned item: pin it again with its recorded previous state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepinCandidate {
    /// Operation the item belongs to.
    pub op: OperationId,
    /// Item index.
    pub index: u32,
    /// Display path.
    pub path: String,
    /// Canonical path, if recorded.
    pub canonical: Option<String>,
    /// Size at scan time.
    pub size: u64,
    /// What to restore, and the file identity to require.
    pub record: PinRecord,
}

impl RepinCandidate {
    /// Restoring the previous state downloads the file again ([`PinState::Pinned`]).
    pub fn downloads(&self) -> bool {
        self.record.previous == PinState::Pinned
    }
}

/// An unpinned item whose follow-up state is not final yet
/// ([`JournalIndex::stale_follow_ups`]): what a later read-only re-check needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleFollowUp {
    /// Operation the item belongs to.
    pub op: OperationId,
    /// Item index.
    pub index: u32,
    /// Display path.
    pub path: String,
    /// The unpin record (file identity checked by the re-check).
    pub record: PinRecord,
}

/// The `related` value of a `repin` item: which unpin item it undoes.
pub fn repin_ref(op: &OperationId, index: u32) -> String {
    item_ref(op, index)
}

/// `<operation>#<item>`: the `related` value of undo items (`repin`, `hardlinkUndo`) naming
/// the item they undo.
pub fn item_ref(op: &OperationId, index: u32) -> String {
    format!("{}#{index}", op.0)
}

/// Skip reasons of `hardlinkUndo` items after which the replacement is not offered for undo
/// again: the temporary copy is gone from the Recycle Bin, or the replaced name no longer
/// leads to the kept file (deleted, replaced by another file).
pub const SKIP_HARDLINK_UNDO_FINAL: &[&str] =
    &[SKIP_NOT_IN_RECYCLE_BIN, "missing", "replaceChanged"];

/// Data to undo one hardlink replacement (§10.4): restore the temporary copy from the Recycle
/// Bin and put it back under the replaced name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardlinkUndoCandidate {
    /// Operation the item belongs to.
    pub op: OperationId,
    /// Item index.
    pub index: u32,
    /// The replaced file's display path.
    pub path: String,
    /// Its canonical path, if recorded.
    pub canonical: Option<String>,
    /// Size at scan time.
    pub size: u64,
    /// Recycle Bin identity of the temporary copy.
    pub recycle_id: String,
    /// The replacement's record.
    pub record: HardlinkRecord,
}

/// A hardlink item (replacement or undo) of a real run that may have been interrupted between
/// its steps: its intent has no result, or its result is a failure (a failed step's rollback
/// may itself have failed), and no recovery has been recorded for it yet — or the last one
/// recorded is unresolved for a transient reason
/// ([`RecoveryState::is_retryable`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HardlinkRecoveryCandidate {
    /// Operation the item belongs to.
    pub op: OperationId,
    /// Item index.
    pub index: u32,
    /// `hardlinkReplace` or `hardlinkUndo`.
    pub action: ActionKind,
    /// The replaced file's display path.
    pub path: String,
    /// The record (temporary name, identities).
    pub record: HardlinkRecord,
}

/// Skip reasons of `repin` items after which the item is not offered for undo again: the file
/// is gone or another one, or its pin state was changed by someone else (repinning would
/// overwrite that choice).
pub const SKIP_REPIN_FINAL: &[&str] = &[
    "missing",
    "identityChanged",
    "identityUnknown",
    "pinChanged",
    "notPlaceholder",
    "typeChanged",
];

/// Data to undo one recycled item (M3-08).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreCandidate {
    /// Operation the item belongs to.
    pub op: OperationId,
    /// Item index.
    pub index: u32,
    /// Original action (`recycle`; hardlink replacements are undone through
    /// [`JournalIndex::hardlink_undo_candidates`]).
    pub action: ActionKind,
    /// Original display path.
    pub path: String,
    /// Original canonical path, if recorded.
    pub canonical: Option<String>,
    /// Size at scan time.
    pub size: u64,
    /// Opaque Recycle Bin identity from `PostDeleteItem`.
    pub recycle_id: String,
}

/// Skip reason of a `restore` item whose Recycle Bin item no longer exists (the bin was
/// emptied or the item purged). Such an item is not offered for undo again.
pub const SKIP_NOT_IN_RECYCLE_BIN: &str = "notInRecycleBin";

impl JournalIndex {
    /// Recycle Bin identities that cannot be restored any more: restored by a successful
    /// `restore` item, or found gone from the Recycle Bin by one.
    fn restored_ids(&self) -> HashSet<&str> {
        self.operations
            .iter()
            .flat_map(|o| o.items.iter())
            .filter(|i| {
                i.intent.action == ActionKind::Restore
                    && match &i.outcome {
                        Some(Outcome::Succeeded { .. }) => true,
                        Some(Outcome::Skipped { reason }) => reason == SKIP_NOT_IN_RECYCLE_BIN,
                        _ => false,
                    }
            })
            .filter_map(|i| i.intent.related.as_deref())
            .collect()
    }

    /// Unpin items that were pinned again (or found final by a `repin` item), as
    /// [`repin_ref`]s.
    fn repinned_refs(&self) -> HashSet<&str> {
        self.operations
            .iter()
            .flat_map(|o| o.items.iter())
            .filter(|i| {
                i.intent.action == ActionKind::Repin
                    && match &i.outcome {
                        Some(Outcome::Succeeded { .. }) => true,
                        Some(Outcome::Skipped { reason }) => {
                            SKIP_REPIN_FINAL.contains(&reason.as_str())
                        }
                        _ => false,
                    }
            })
            .filter_map(|i| i.intent.related.as_deref())
            .collect()
    }

    /// Unpin items of `op` that may be pinned again, with the record to restore: the result's
    /// record, or — for an item of a real (not dry) run whose result line is missing (the app
    /// ended or the journal failed mid-batch) — the record written with its intent. Whether
    /// such an item was really unpinned is unknown; the platform refuses it unless the file
    /// is the same one and its pin state is `UNPINNED`.
    fn repinnable_in<'a>(
        op: &'a OperationEntry,
        done: &'a HashSet<&str>,
    ) -> impl Iterator<Item = (&'a ItemEntry, &'a PinRecord)> + 'a {
        op.items.iter().filter_map(move |i| {
            let record = match &i.outcome {
                Some(o) => o.pin_record()?,
                None if !op.dry_run => i.intent.unpin.as_ref()?,
                None => return None,
            };
            (op.kind == ActionKind::Unpin
                && i.intent.action == ActionKind::Unpin
                && !done.contains(repin_ref(&op.id, i.index).as_str()))
            .then_some((i, record))
        })
    }

    /// Unpinned items whose dehydration follow-up never reached a final state: the recorded
    /// state is pending (or none was recorded, e.g. the app ended before the follow-up wrote
    /// it), the item was really unpinned (a result with its [`PinRecord`]) and not pinned again.
    /// Only real, ended `unpin` operations for which `include` returns `true` (callers leave
    /// out operations whose follow-up is still running). Newest operations first, at most
    /// `limit` items.
    pub fn stale_follow_ups(
        &self,
        include: impl Fn(&OperationEntry) -> bool,
        limit: usize,
    ) -> Vec<StaleFollowUp> {
        let done = self.repinned_refs();
        self.operations
            .iter()
            .filter(|op| {
                op.kind == ActionKind::Unpin && !op.dry_run && op.end.is_some() && include(op)
            })
            .flat_map(|op| {
                let done = &done;
                op.items.iter().filter_map(move |i| {
                    let record = i.outcome.as_ref()?.pin_record()?;
                    let stale = matches!(i.follow_up, None | Some(DehydrationStatus::Pending(_)));
                    (stale
                        && i.intent.action == ActionKind::Unpin
                        && !done.contains(repin_ref(&op.id, i.index).as_str()))
                    .then(|| StaleFollowUp {
                        op: op.id.clone(),
                        index: i.index,
                        path: i.intent.path.clone(),
                        record: *record,
                    })
                })
            })
            .take(limit)
            .collect()
    }

    /// Unpinned items of an `unpin` operation that were not pinned again yet.
    pub fn repin_candidates(&self, id: &OperationId) -> Vec<RepinCandidate> {
        let done = self.repinned_refs();
        let Some(op) = self.operation(id) else {
            return Vec::new();
        };
        Self::repinnable_in(op, &done)
            .map(|(i, record)| RepinCandidate {
                op: op.id.clone(),
                index: i.index,
                path: i.intent.path.clone(),
                canonical: i.intent.canonical.clone(),
                size: i.intent.size,
                record: *record,
            })
            .collect()
    }

    fn restorable_in<'a>(
        op: &'a OperationEntry,
        restored: &'a HashSet<&str>,
    ) -> impl Iterator<Item = (&'a ItemEntry, &'a str)> + 'a {
        op.items.iter().filter_map(move |i| match &i.outcome {
            Some(Outcome::Succeeded {
                recycle_id: Some(id),
                ..
            }) if i.intent.action == ActionKind::Recycle && !restored.contains(id.as_str()) => {
                Some((i, id.as_str()))
            }
            _ => None,
        })
    }

    /// Hardlink replacements that were undone (or found final by an undo attempt), as
    /// [`item_ref`]s.
    fn hardlink_undone_refs(&self) -> HashSet<&str> {
        self.operations
            .iter()
            .flat_map(|o| o.items.iter())
            .filter(|i| {
                i.intent.action == ActionKind::HardlinkUndo
                    && match (&i.outcome, &i.hardlink_recovery) {
                        (Some(Outcome::Succeeded { .. }), _) => true,
                        (Some(Outcome::Skipped { reason }), _) => {
                            SKIP_HARDLINK_UNDO_FINAL.contains(&reason.as_str())
                        }
                        // An interrupted undo that the recovery completed.
                        (_, Some(RecoveryState::RenamedBack | RecoveryState::RolledBack)) => true,
                        _ => false,
                    }
            })
            .filter_map(|i| i.intent.related.as_deref())
            .collect()
    }

    fn hardlink_undoable_in<'a>(
        op: &'a OperationEntry,
        done: &'a HashSet<&str>,
    ) -> impl Iterator<Item = (&'a ItemEntry, &'a str, &'a HardlinkRecord)> + 'a {
        op.items
            .iter()
            .filter_map(move |i| match (&i.outcome, &i.intent.hardlink) {
                (
                    Some(Outcome::Succeeded {
                        recycle_id: Some(id),
                        ..
                    }),
                    Some(rec),
                ) if !op.dry_run
                    && op.kind == ActionKind::HardlinkReplace
                    && i.intent.action == ActionKind::HardlinkReplace
                    && !done.contains(item_ref(&op.id, i.index).as_str()) =>
                {
                    Some((i, id.as_str(), rec))
                }
                _ => None,
            })
    }

    /// Replaced items of a `hardlinkReplace` operation that were not undone yet.
    pub fn hardlink_undo_candidates(&self, id: &OperationId) -> Vec<HardlinkUndoCandidate> {
        let done = self.hardlink_undone_refs();
        let Some(op) = self.operation(id) else {
            return Vec::new();
        };
        Self::hardlink_undoable_in(op, &done)
            .map(|(i, rid, rec)| HardlinkUndoCandidate {
                op: op.id.clone(),
                index: i.index,
                path: i.intent.path.clone(),
                canonical: i.intent.canonical.clone(),
                size: i.intent.size,
                recycle_id: rid.to_owned(),
                record: rec.clone(),
            })
            .collect()
    }

    /// Hardlink items of real runs (any launch) that may have been interrupted between
    /// steps and have no recovery recorded yet; see [`HardlinkRecoveryCandidate`]. Oldest
    /// first.
    pub fn hardlink_recovery_candidates(&self) -> Vec<HardlinkRecoveryCandidate> {
        let mut out: Vec<HardlinkRecoveryCandidate> = self
            .operations
            .iter()
            .rev()
            .filter(|o| !o.dry_run)
            .flat_map(|o| {
                o.items.iter().filter_map(move |i| {
                    let rec = i.intent.hardlink.as_ref()?;
                    let action = i.intent.action;
                    let interrupted = matches!(i.outcome, None | Some(Outcome::Failed { .. }));
                    (matches!(
                        action,
                        ActionKind::HardlinkReplace | ActionKind::HardlinkUndo
                    ) && interrupted
                        && i.hardlink_recovery
                            .as_ref()
                            .is_none_or(RecoveryState::is_retryable))
                    .then(|| HardlinkRecoveryCandidate {
                        op: o.id.clone(),
                        index: i.index,
                        action,
                        path: i.intent.path.clone(),
                        record: rec.clone(),
                    })
                })
            })
            .collect();
        out.sort_by(|a, b| a.op.cmp(&b.op).then(a.index.cmp(&b.index)));
        out
    }

    /// History list, newest first.
    pub fn list_operations(&self, offset: u32, limit: u32) -> Page<OperationSummary> {
        let restored = self.restored_ids();
        let repinned = self.repinned_refs();
        let undone = self.hardlink_undone_refs();
        let items = self
            .operations
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|o| summarize(o, &restored, &repinned, &undone))
            .collect();
        Page {
            items,
            total: u32::try_from(self.operations.len()).unwrap_or(u32::MAX),
            offset,
        }
    }

    /// Summary of one operation.
    pub fn summary(&self, id: &OperationId) -> Option<OperationSummary> {
        let restored = self.restored_ids();
        let repinned = self.repinned_refs();
        let undone = self.hardlink_undone_refs();
        self.operation(id)
            .map(|o| summarize(o, &restored, &repinned, &undone))
    }

    /// Items of one operation in index order. `None` if the operation is unknown.
    pub fn operation_items(
        &self,
        id: &OperationId,
        offset: u32,
        limit: u32,
    ) -> Option<Page<HistoryItem>> {
        let op = self.operation(id)?;
        let items = op
            .items
            .iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|i| HistoryItem {
                index: i.index,
                batch: i.batch,
                action: i.intent.action,
                path: i.intent.path.clone(),
                size: i.intent.size,
                outcome: i.outcome.clone(),
                follow_up: i.follow_up,
                hardlink_recovery: i.hardlink_recovery.clone(),
                hardlink_temp: i
                    .hardlink_needs_attention()
                    .then(|| i.intent.hardlink.as_ref().map(|r| r.temp_path.clone()))
                    .flatten(),
            })
            .collect();
        Some(Page {
            items,
            total: u32::try_from(op.items.len()).unwrap_or(u32::MAX),
            offset,
        })
    }

    /// Items of an operation that went to the Recycle Bin and were not restored yet.
    pub fn restore_candidates(&self, id: &OperationId) -> Vec<RestoreCandidate> {
        let restored = self.restored_ids();
        let Some(op) = self.operation(id) else {
            return Vec::new();
        };
        Self::restorable_in(op, &restored)
            .map(|(i, rid)| RestoreCandidate {
                op: op.id.clone(),
                index: i.index,
                action: i.intent.action,
                path: i.intent.path.clone(),
                canonical: i.intent.canonical.clone(),
                size: i.intent.size,
                recycle_id: rid.to_owned(),
            })
            .collect()
    }

    /// Writes one operation (`Some`) or all operations (`None`, newest first) as CSV.
    ///
    /// RFC 4180 (CRLF, fields quoted when needed, quotes doubled), UTF-8 with a BOM: Excel —
    /// the tool most users open CSV with on Windows — reads BOM-less CSV in the ANSI code page
    /// and garbles non-ASCII (e.g. Japanese) paths; other common readers accept or strip the
    /// BOM. Text cells that start with `=`, `+`, `-`, `@`, tab or CR get a leading `'` so
    /// spreadsheet apps do not evaluate file names as formulas (CSV injection).
    pub fn write_csv<W: Write>(&self, op: Option<&OperationId>, mut out: W) -> io::Result<()> {
        out.write_all("\u{feff}".as_bytes())?;
        write_row(
            &mut out,
            &[
                "operation_id",
                "operation_kind",
                "dry_run",
                "operation_started_utc",
                "operation_end",
                "batch",
                "item",
                "action",
                "path",
                "canonical_path",
                "size_bytes",
                "fs_id",
                "volume_serial",
                "outcome",
                "detail",
                "recycle_id",
                "follow_up",
            ],
        )?;
        let ops: Vec<&OperationEntry> = match op {
            Some(id) => self.operation(id).into_iter().collect(),
            None => self.operations.iter().collect(),
        };
        for o in ops {
            let started = rfc3339(o.started);
            let end = match o.end {
                Some((_, s)) => enum_name(&s),
                None => "unfinished".to_owned(),
            };
            for i in &o.items {
                let (outcome, detail, recycle) = match &i.outcome {
                    None => ("pending".to_owned(), String::new(), String::new()),
                    Some(oc) => {
                        let (detail, recycle) = match oc {
                            Outcome::Succeeded {
                                recycle_id,
                                deleted_not_recycled,
                                unpin,
                            } => (
                                if *deleted_not_recycled {
                                    "deletedNotRecycled".to_owned()
                                } else if let Some(r) = unpin {
                                    let mut d = format!("previousPin={}", enum_name(&r.previous));
                                    if r.unexpected_file {
                                        d.push_str(";unexpectedFile");
                                    }
                                    d
                                } else {
                                    String::new()
                                },
                                recycle_id.clone().unwrap_or_default(),
                            ),
                            Outcome::Simulated => (String::new(), String::new()),
                            Outcome::Skipped { reason } => (reason.clone(), String::new()),
                            Outcome::Failed { code, message } => (
                                match message {
                                    Some(m) => format!("0x{code:08X} {m}"),
                                    None => format!("0x{code:08X}"),
                                },
                                String::new(),
                            ),
                            Outcome::NotRun { reason } => (enum_name(reason), String::new()),
                        };
                        (outcome_name(oc).to_owned(), detail, recycle)
                    }
                };
                let it = &i.intent;
                write_row(
                    &mut out,
                    &[
                        &o.id.0,
                        &enum_name(&o.kind),
                        if o.dry_run { "true" } else { "false" },
                        &started,
                        &end,
                        &i.batch.to_string(),
                        &i.index.to_string(),
                        &enum_name(&it.action),
                        &it.path,
                        it.canonical.as_deref().unwrap_or(""),
                        &it.size.to_string(),
                        &it.fs_id
                            .map(|f| format!("{:032x}", f.0))
                            .unwrap_or_default(),
                        &it.volume_serial
                            .map(|s| format!("{s:016x}"))
                            .unwrap_or_default(),
                        &outcome,
                        &detail,
                        &recycle,
                        &i.follow_up.map(follow_up_name).unwrap_or_default(),
                    ],
                )?;
            }
        }
        out.flush()
    }
}

/// `freed`, `pending:<reason>` or `failed:<reason>`.
fn follow_up_name(s: DehydrationStatus) -> String {
    match s {
        DehydrationStatus::Freed => "freed".to_owned(),
        DehydrationStatus::Pending(r) => format!("pending:{}", enum_name(&r)),
        DehydrationStatus::Failed(r) => format!("failed:{}", enum_name(&r)),
    }
}

fn summarize(
    o: &OperationEntry,
    restored: &HashSet<&str>,
    repinned: &HashSet<&str>,
    undone: &HashSet<&str>,
) -> OperationSummary {
    let mut s = OperationSummary {
        id: o.id.clone(),
        kind: o.kind,
        dry_run: o.dry_run,
        started: o.started,
        ended: o.end.map(|(t, _)| t),
        end_status: o.end.map(|(_, s)| s),
        total: OutcomeTally::default(),
        succeeded: OutcomeTally::default(),
        deleted_permanently: OutcomeTally::default(),
        deleted_not_recycled: OutcomeTally::default(),
        simulated: OutcomeTally::default(),
        skipped: OutcomeTally::default(),
        failed: OutcomeTally::default(),
        not_run: OutcomeTally::default(),
        pending: OutcomeTally::default(),
        restorable: 0,
        repinnable: 0,
        repin_downloads: OutcomeTally::default(),
        follow_up: None,
        hardlink_undoable: 0,
    };
    for i in &o.items {
        let size = i.intent.size;
        s.total.add(size);
        if let Some(f) = i.follow_up {
            let t = s.follow_up.get_or_insert_with(FollowUpTally::default);
            match f {
                DehydrationStatus::Freed => t.freed.add(size),
                DehydrationStatus::Pending(_) => t.pending.add(size),
                DehydrationStatus::Failed(_) => t.failed.add(size),
            }
        }
        match &i.outcome {
            None => s.pending.add(size),
            Some(oc @ Outcome::Succeeded { .. }) => {
                s.succeeded.add(size);
                if oc.is_deleted_not_recycled() {
                    s.deleted_not_recycled.add(size);
                    s.deleted_permanently.add(size);
                } else if i.intent.action == ActionKind::PermanentDelete {
                    s.deleted_permanently.add(size);
                }
            }
            Some(Outcome::Simulated) => s.simulated.add(size),
            Some(Outcome::Skipped { .. }) => s.skipped.add(size),
            Some(Outcome::Failed { .. }) => s.failed.add(size),
            Some(Outcome::NotRun { .. }) => s.not_run.add(size),
        }
    }
    s.restorable =
        u32::try_from(JournalIndex::restorable_in(o, restored).count()).unwrap_or(u32::MAX);
    s.hardlink_undoable =
        u32::try_from(JournalIndex::hardlink_undoable_in(o, undone).count()).unwrap_or(u32::MAX);
    for (i, r) in JournalIndex::repinnable_in(o, repinned) {
        s.repinnable = s.repinnable.saturating_add(1);
        if r.previous == PinState::Pinned {
            s.repin_downloads.add(i.intent.size);
        }
    }
    s
}

fn outcome_name(o: &Outcome) -> &'static str {
    match o {
        Outcome::Succeeded { .. } => "succeeded",
        Outcome::Simulated => "simulated",
        Outcome::Skipped { .. } => "skipped",
        Outcome::Failed { .. } => "failed",
        Outcome::NotRun { .. } => "notRun",
    }
}

/// The serde name of a unit enum value (same spelling as in the journal).
fn enum_name<T: Serialize>(v: &T) -> String {
    match serde_json::to_value(v) {
        Ok(serde_json::Value::String(s)) => s,
        _ => String::new(),
    }
}

fn write_row<W: Write>(out: &mut W, fields: &[&str]) -> io::Result<()> {
    let mut line = String::new();
    for (n, f) in fields.iter().enumerate() {
        if n > 0 {
            line.push(',');
        }
        push_field(&mut line, f);
    }
    line.push_str("\r\n");
    out.write_all(line.as_bytes())
}

fn push_field(line: &mut String, f: &str) {
    let guard = f.starts_with(['=', '+', '-', '@', '\t', '\r']);
    let quote =
        guard || f.contains([',', '"', '\r', '\n']) || f.starts_with(' ') || f.ends_with(' ');
    if quote {
        line.push('"');
    }
    if guard {
        line.push('\'');
    }
    for c in f.chars() {
        if c == '"' {
            line.push('"');
        }
        line.push(c);
    }
    if quote {
        line.push('"');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(f: &str) -> String {
        let mut s = String::new();
        push_field(&mut s, f);
        s
    }

    #[test]
    fn csv_quoting() {
        assert_eq!(field("plain"), "plain");
        assert_eq!(field(r"C:\a,b"), r#""C:\a,b""#);
        assert_eq!(field(r#"say "hi""#), r#""say ""hi""""#);
        assert_eq!(field("two\nlines"), "\"two\nlines\"");
        assert_eq!(field("=cmd()"), r#""'=cmd()""#);
        assert_eq!(field("-1"), r#""'-1""#);
        assert_eq!(field(" lead"), r#"" lead""#);
        assert_eq!(field("日本語"), "日本語");
    }
}
