//! Write-ahead action journal (§10.4).
//!
//! # Format
//!
//! One JSON Lines file per app launch in the journal directory
//! (`%LOCALAPPDATA%\OpenDiskSaver\journal\`, chosen by the app), named
//! `journal-<UTC yyyymmddThhmmssmmmZ>-p<pid>.jsonl` so names sort by launch time. Every line
//! carries `schemaVersion` and a `type`:
//!
//! ```text
//! {"schemaVersion":1,"type":"opStart","op":"20261217T101500123Z-p4242-1","ts":1797502500200,"kind":"recycle","dryRun":false}
//! {"schemaVersion":1,"type":"intent","op":"20261217T101500123Z-p4242-1","batch":0,"item":0,"ts":1797502500210,"action":"recycle","path":"C:\\Users\\a\\x.tmp","canonical":"\\\\?\\Volume{…}\\users\\a\\x.tmp","size":42,"fsId":"00000000000000000001000000001234","volumeSerial":"00000000abcd1234"}
//! {"schemaVersion":1,"type":"result","op":"20261217T101500123Z-p4242-1","batch":0,"item":0,"ts":1797502500350,"outcome":{"status":"succeeded","recycleId":"C:\\$Recycle.Bin\\S-1-5-21-…\\$RAB12CD.tmp"}}
//! {"schemaVersion":1,"type":"opEnd","op":"20261217T101500123Z-p4242-1","ts":1797502500400,"status":"completed"}
//! {"schemaVersion":1,"type":"ack","op":"20261210T080000000Z-p1000-3","ts":1797502500500}
//! ```
//!
//! # Protocol
//!
//! [`Journal::begin_operation`] → per batch: [`Journal::write_intents`] (flush) → execute the
//! returned [`PendingBatch`]'s items → [`Journal::write_results`] (flush) →
//! [`Journal::end_operation`]. The [`PendingBatch`] token is the only source of items to
//! execute and exists only after the intent is durable.
//!
//! # Reading
//!
//! [`JournalIndex::load`] reads every file, tolerating a torn last line, unknown fields and
//! record types, and corrupt lines or files (skipped and counted in
//! [`JournalIndex::warnings`]; nothing panics). Paths appear only in the journal itself, never
//! in warnings (privacy, §13).
//!
//! Compatibility: an operation or item kind written by a newer version reads as
//! [`ActionKind::Unknown`] (listed, never undoable). Versions before that fallback existed
//! (before M4) cannot read lines with a kind they do not know (`repin`) or a newer follow-up
//! state: each such line is skipped as invalid and counted as a warning (an unknown `opStart`
//! also turns that operation's later lines into orphans); every other line and operation
//! still loads.
//!
//! `followUp` lines are written by the launch that ran the operation, after it, so they are in
//! the same file as the operation and after its results. They are matched to items by
//! operation id and item index across all files; for one item the last line read wins (file
//! names sort by launch time, lines by write order).

mod history;
mod record;
mod retention;
mod time;
mod writer;

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::time::Duration;

use serde::Serialize;

use crate::hardlink::{HardlinkStep, RecoveryState};
use crate::online_only::DehydrationStatus;

pub use history::{
    FollowUpTally, HardlinkRecoveryCandidate, HardlinkUndoCandidate, HistoryItem, OperationSummary,
    OutcomeTally, RepinCandidate, RestoreCandidate, SKIP_HARDLINK_UNDO_FINAL,
    SKIP_NOT_IN_RECYCLE_BIN, SKIP_REPIN_FINAL, StaleFollowUp, item_ref, repin_ref,
};
pub use record::{
    ActionKind, EndStatus, IntentItem, NotRunReason, OperationId, Outcome, SCHEMA_VERSION,
    failure_key,
};
pub use retention::PruneReport;
pub use writer::{Journal, OperationHandle, PendingBatch};

use record::{Line, Record};

/// Default retention of journal files (§10.4).
pub const DEFAULT_RETENTION: Duration = Duration::from_secs(90 * 24 * 60 * 60);

pub(crate) const FILE_PREFIX: &str = "journal-";
pub(crate) const FILE_SUFFIX: &str = ".jsonl";

/// Files larger than this are not read (a journal of a few million items stays far below).
const MAX_FILE_BYTES: u64 = 1 << 30;

/// Journal write/protocol errors.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// Writing or flushing the journal failed. The batch must not be executed.
    #[error("journal I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The previous batch still awaits its results.
    #[error("the previous batch has no results yet")]
    BatchOutstanding,
    /// The batch token belongs to another operation or batch.
    #[error("batch does not belong to this operation")]
    ForeignBatch,
    /// Result count differs from the batch's item count.
    #[error("expected {expected} results, got {got}")]
    ResultCount {
        /// Items in the batch.
        expected: usize,
        /// Results given.
        got: usize,
    },
    /// An outcome contradicts the operation's dry-run flag.
    #[error("outcome not allowed: {0}")]
    OutcomeMismatch(&'static str),
    /// A batch must contain at least one item.
    #[error("empty batch")]
    EmptyBatch,
    /// More than `u32::MAX` items in one operation.
    #[error("too many items in one operation")]
    TooManyItems,
}

/// What went wrong while reading (no paths other than the journal file name).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WarningKind {
    /// The file could not be read (I/O error kind).
    Unreadable(std::io::ErrorKind),
    /// The file exceeds the size limit and was skipped.
    TooLarge,
    /// The last line is incomplete (torn write at termination). Expected after a crash.
    TornTail,
    /// A line is not valid UTF-8 or JSON, or misses required fields.
    InvalidLine,
    /// A record refers to an operation whose header was not found.
    Orphan,
    /// A second record for the same item (the first is kept).
    Duplicate,
}

/// A problem found while reading the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalWarning {
    /// Journal file name.
    pub file: String,
    /// 1-based line number, if line-specific.
    pub line: Option<u64>,
    /// What happened.
    pub kind: WarningKind,
}

/// One recorded item of an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemEntry {
    /// Index within the operation (0-based, across batches).
    pub index: u32,
    /// Batch number.
    pub batch: u32,
    /// The intent.
    pub intent: IntentItem,
    /// The result; `None` if the intent was written but no result (abnormal termination).
    pub outcome: Option<Outcome>,
    /// `unpin` items: the state found by the dehydration follow-up (§9.3), if recorded.
    pub follow_up: Option<DehydrationStatus>,
    /// Hardlink items: the last step announced before it ran (write-ahead), if any.
    pub hardlink_step: Option<HardlinkStep>,
    /// Hardlink items: what the recovery of an interrupted item found, if it ran.
    pub hardlink_recovery: Option<RecoveryState>,
}

impl ItemEntry {
    /// A hardlink item whose temporary file may still hold the replaced file's original data
    /// and that nothing resolved yet: recovery left it unresolved, or it has not run on an
    /// item that ended without a result, whose rollback failed or whose recycle was not
    /// confirmed. The journal record is then the only place that names the temporary file.
    pub fn hardlink_needs_attention(&self) -> bool {
        use crate::hardlink::failure;
        if self.intent.hardlink.is_none() {
            return false;
        }
        match &self.hardlink_recovery {
            Some(state) => !state.is_resolved(),
            None => match &self.outcome {
                None => true,
                Some(Outcome::Failed { message, .. }) => matches!(
                    message.as_deref(),
                    Some(failure::ROLLBACK | failure::RECYCLE_UNCONFIRMED)
                ),
                Some(_) => false,
            },
        }
    }
}

/// One operation as read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationEntry {
    /// Id.
    pub id: OperationId,
    /// Kind.
    pub kind: ActionKind,
    /// Dry run.
    pub dry_run: bool,
    /// Start, Unix milliseconds.
    pub started: i64,
    /// End time and status, if the end line was written.
    pub end: Option<(i64, EndStatus)>,
    /// An ack line exists (the incomplete state was shown to the user).
    pub acknowledged: bool,
    /// Journal file name holding the operation.
    pub file: String,
    /// Items ordered by index.
    pub items: Vec<ItemEntry>,
}

impl OperationEntry {
    /// Items whose intent has no result.
    pub fn pending(&self) -> impl Iterator<Item = &ItemEntry> {
        self.items.iter().filter(|i| i.outcome.is_none())
    }

    /// `true` if any intent lacks a result (the app ended abnormally mid-batch).
    pub fn is_incomplete(&self) -> bool {
        self.pending().next().is_some()
    }
}

/// An operation interrupted by abnormal termination, for the startup notification.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IncompleteOperation {
    /// Operation id (pass to `acknowledge` once shown).
    pub id: OperationId,
    /// Kind.
    pub kind: ActionKind,
    /// Dry run.
    pub dry_run: bool,
    /// Start, Unix milliseconds.
    pub started: i64,
    /// Items in the operation.
    pub total_items: u32,
    /// Items whose intent has no result: their state is unknown (they may or may not have
    /// been processed).
    pub pending_items: u32,
    /// Bytes of the pending items.
    pub pending_bytes: u64,
}

/// Result of the startup scan.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupReport {
    /// Unacknowledged incomplete operations, newest first.
    pub incomplete: Vec<IncompleteOperation>,
    /// Number of unreadable files or lines skipped (torn last lines not counted).
    pub warning_count: u32,
}

/// All operations read from the journal directory.
#[derive(Debug, Clone, Default)]
pub struct JournalIndex {
    /// Operations, newest first.
    pub operations: Vec<OperationEntry>,
    /// Reading problems.
    pub warnings: Vec<JournalWarning>,
}

#[derive(Default)]
struct OpBuild {
    entry: Option<OperationEntry>,
    items: BTreeMap<u32, ItemEntry>,
    results: Vec<(u64, String, u32, Outcome)>,
    follow_ups: Vec<(u32, DehydrationStatus)>,
    steps: Vec<(u32, HardlinkStep)>,
    recoveries: Vec<(u32, RecoveryState)>,
}

impl JournalIndex {
    /// Reads every `journal-*.jsonl` file in `dir`. A missing directory yields an empty index.
    pub fn load(dir: &Path) -> Self {
        let mut index = JournalIndex::default();
        let mut names = Vec::new();
        match fs::read_dir(dir) {
            Ok(rd) => {
                for e in rd.flatten() {
                    if let Some(n) = e.file_name().to_str()
                        && is_journal_name(n)
                    {
                        names.push(n.to_owned());
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return index,
            Err(e) => {
                index.warnings.push(JournalWarning {
                    file: String::new(),
                    line: None,
                    kind: WarningKind::Unreadable(e.kind()),
                });
                return index;
            }
        }
        names.sort();

        let mut ops: HashMap<OperationId, OpBuild> = HashMap::new();
        let mut order: Vec<OperationId> = Vec::new();
        let mut acked: HashSet<OperationId> = HashSet::new();
        for name in &names {
            let path = dir.join(name);
            let bytes = match fs::metadata(&path) {
                Ok(m) if m.len() > MAX_FILE_BYTES => {
                    index.warn(name, None, WarningKind::TooLarge);
                    continue;
                }
                _ => match fs::read(&path) {
                    Ok(b) => b,
                    Err(e) => {
                        index.warn(name, None, WarningKind::Unreadable(e.kind()));
                        continue;
                    }
                },
            };
            index.read_file(name, &bytes, &mut ops, &mut order, &mut acked);
        }

        for id in order {
            let Some(mut b) = ops.remove(&id) else {
                continue;
            };
            let Some(mut entry) = b.entry.take() else {
                continue;
            };
            for (line, file, item, outcome) in b.results {
                match b.items.get_mut(&item) {
                    Some(it) if it.outcome.is_none() => it.outcome = Some(outcome),
                    Some(_) => index.warn(&file, Some(line), WarningKind::Duplicate),
                    None => index.warn(&file, Some(line), WarningKind::Orphan),
                }
            }
            // Unknown items are ignored; the last line per item wins.
            for (item, status) in b.follow_ups {
                if let Some(it) = b.items.get_mut(&item) {
                    it.follow_up = Some(status);
                }
            }
            for (item, step) in b.steps {
                if let Some(it) = b.items.get_mut(&item) {
                    it.hardlink_step = Some(step);
                }
            }
            for (item, state) in b.recoveries {
                if let Some(it) = b.items.get_mut(&item) {
                    it.hardlink_recovery = Some(state);
                }
            }
            entry.items = b.items.into_values().collect();
            entry.acknowledged = acked.contains(&entry.id);
            index.operations.push(entry);
        }
        // Newest first; ids embed the launch stamp, so they break ties deterministically.
        index
            .operations
            .sort_by(|a, b| b.started.cmp(&a.started).then_with(|| b.id.cmp(&a.id)));
        index
    }

    fn warn(&mut self, file: &str, line: Option<u64>, kind: WarningKind) {
        self.warnings.push(JournalWarning {
            file: file.to_owned(),
            line,
            kind,
        });
    }

    fn read_file(
        &mut self,
        name: &str,
        bytes: &[u8],
        ops: &mut HashMap<OperationId, OpBuild>,
        order: &mut Vec<OperationId>,
        acked: &mut HashSet<OperationId>,
    ) {
        let ends_with_newline = bytes.last() == Some(&b'\n');
        let segments: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
        let last = segments.len().saturating_sub(1);
        for (i, seg) in segments.iter().enumerate() {
            let line_no = i as u64 + 1;
            let seg = seg.strip_suffix(b"\r").unwrap_or(seg);
            if seg.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let parsed = std::str::from_utf8(seg)
                .ok()
                .and_then(|s| serde_json::from_str::<Line>(s).ok());
            let Some(line) = parsed else {
                let kind = if i == last && !ends_with_newline {
                    WarningKind::TornTail
                } else {
                    WarningKind::InvalidLine
                };
                self.warn(name, Some(line_no), kind);
                continue;
            };
            match line.record {
                Record::OpStart(s) => {
                    let b = ops.entry(s.op.clone()).or_default();
                    if b.entry.is_some() {
                        self.warn(name, Some(line_no), WarningKind::Duplicate);
                        continue;
                    }
                    order.push(s.op.clone());
                    b.entry = Some(OperationEntry {
                        id: s.op,
                        kind: s.kind,
                        dry_run: s.dry_run,
                        started: s.ts,
                        end: None,
                        acknowledged: false,
                        file: name.to_owned(),
                        items: Vec::new(),
                    });
                }
                Record::Intent(l) => match ops.get_mut(&l.op) {
                    Some(b) if b.entry.is_some() => match b.items.entry(l.item) {
                        Entry::Occupied(_) => {
                            self.warn(name, Some(line_no), WarningKind::Duplicate);
                        }
                        Entry::Vacant(v) => {
                            v.insert(ItemEntry {
                                index: l.item,
                                batch: l.batch,
                                intent: l.to_item(),
                                outcome: None,
                                follow_up: None,
                                hardlink_step: None,
                                hardlink_recovery: None,
                            });
                        }
                    },
                    _ => self.warn(name, Some(line_no), WarningKind::Orphan),
                },
                Record::Result(r) => match ops.get_mut(&r.op) {
                    Some(b) if b.entry.is_some() => {
                        b.results
                            .push((line_no, name.to_owned(), r.item, r.outcome));
                    }
                    _ => self.warn(name, Some(line_no), WarningKind::Orphan),
                },
                Record::OpEnd(e) => match ops.get_mut(&e.op).and_then(|b| b.entry.as_mut()) {
                    Some(entry) if entry.end.is_none() => entry.end = Some((e.ts, e.status)),
                    Some(_) => self.warn(name, Some(line_no), WarningKind::Duplicate),
                    None => self.warn(name, Some(line_no), WarningKind::Orphan),
                },
                Record::Ack(a) => {
                    acked.insert(a.op);
                }
                Record::FollowUp(f) => match ops.get_mut(&f.op) {
                    Some(b) if b.entry.is_some() => b.follow_ups.push((f.item, f.status)),
                    _ => self.warn(name, Some(line_no), WarningKind::Orphan),
                },
                Record::HardlinkStep(l) => match ops.get_mut(&l.op) {
                    Some(b) if b.entry.is_some() => b.steps.push((l.item, l.step)),
                    _ => self.warn(name, Some(line_no), WarningKind::Orphan),
                },
                Record::HardlinkRecovery(l) => match ops.get_mut(&l.op) {
                    Some(b) if b.entry.is_some() => b.recoveries.push((l.item, l.state)),
                    _ => self.warn(name, Some(line_no), WarningKind::Orphan),
                },
                Record::Unknown => {}
            }
        }
    }

    /// Looks up an operation.
    pub fn operation(&self, id: &OperationId) -> Option<&OperationEntry> {
        self.operations.iter().find(|o| &o.id == id)
    }

    /// Unacknowledged incomplete operations, newest first, excluding those in
    /// `exclude_file` (this launch's own file, whose operations may still be running).
    pub fn startup_report(&self, exclude_file: Option<&str>) -> StartupReport {
        let incomplete = self
            .operations
            .iter()
            .filter(|o| !o.acknowledged && Some(o.file.as_str()) != exclude_file)
            .filter(|o| o.is_incomplete())
            .map(|o| {
                let (n, bytes) = o
                    .pending()
                    .fold((0u32, 0u64), |(n, b), i| (n + 1, b + i.intent.size));
                IncompleteOperation {
                    id: o.id.clone(),
                    kind: o.kind,
                    dry_run: o.dry_run,
                    started: o.started,
                    total_items: u32::try_from(o.items.len()).unwrap_or(u32::MAX),
                    pending_items: n,
                    pending_bytes: bytes,
                }
            })
            .collect();
        let warning_count = self
            .warnings
            .iter()
            .filter(|w| w.kind != WarningKind::TornTail)
            .count();
        StartupReport {
            incomplete,
            warning_count: u32::try_from(warning_count).unwrap_or(u32::MAX),
        }
    }
}

/// Compact sortable UTC stamp of a Unix-millisecond time for file names, e.g.
/// `20261217T101500123Z`.
pub fn utc_stamp(ms: i64) -> String {
    time::file_stamp(ms)
}

pub(crate) fn is_journal_name(n: &str) -> bool {
    n.starts_with(FILE_PREFIX) && n.ends_with(FILE_SUFFIX) && n.len() > FILE_PREFIX.len()
}

#[cfg(test)]
mod tests;
