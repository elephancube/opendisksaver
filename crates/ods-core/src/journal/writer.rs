//! Append-only journal writer with the write-ahead batch protocol (§10.4).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use super::record::{
    AckLine, ActionKind, EndStatus, FollowUpLine, HardlinkRecoveryLine, HardlinkStepLine,
    IntentItem, IntentLine, Line, OpEndLine, OpStartLine, OperationId, Outcome, Record, ResultLine,
};
use super::time::{file_stamp, unix_millis};
use super::{FILE_PREFIX, FILE_SUFFIX, JournalError, JournalIndex, PruneReport, StartupReport};
use crate::hardlink::{HardlinkStep, RecoveryState};
use crate::online_only::DehydrationStatus;

/// The journal of this app launch: one JSON Lines file in the journal directory.
///
/// The file is created lazily on the first write, so launches that do nothing leave no file.
/// Durability: every protocol step ends with [`File::sync_data`], which is `FlushFileBuffers`
/// on Windows (`fdatasync` on Linux, `fsync` on macOS). The directory entry of a new
/// file is not separately synced: NTFS journals its metadata, and on other platforms the
/// first data sync of a new file also persists its size and allocation.
#[derive(Debug)]
pub struct Journal {
    dir: PathBuf,
    file_name: String,
    file: Option<File>,
    op_prefix: String,
    next_op: u32,
    /// A previous write failed, possibly leaving a partial line: start the next write on a new
    /// line so the next record is not glued to the fragment.
    torn: bool,
}

/// An operation in progress. Returned by [`Journal::begin_operation`]; required for every
/// later step and consumed by [`Journal::end_operation`].
#[derive(Debug)]
#[must_use = "end the operation with Journal::end_operation"]
pub struct OperationHandle {
    id: OperationId,
    kind: ActionKind,
    dry_run: bool,
    next_batch: u32,
    next_item: u32,
    outstanding: Option<u32>,
}

impl OperationHandle {
    /// The operation id.
    pub fn id(&self) -> &OperationId {
        &self.id
    }

    /// The operation kind.
    pub fn kind(&self) -> ActionKind {
        self.kind
    }

    /// Whether this is a dry run.
    pub fn dry_run(&self) -> bool {
        self.dry_run
    }
}

/// Proof that a batch's intent is durably on disk.
///
/// Only [`Journal::write_intents`] creates it, and only after the intent lines were flushed.
/// The executor takes the items to process from [`PendingBatch::items`], so nothing can be
/// executed without a durable intent. Hand it back to [`Journal::write_results`]. Dropping it
/// without results leaves the batch "incomplete", which the next launch reports.
#[derive(Debug)]
#[must_use = "execute the batch, then pass it to Journal::write_results"]
pub struct PendingBatch {
    pub(super) op: OperationId,
    pub(super) batch: u32,
    pub(super) first_item: u32,
    pub(super) dry_run: bool,
    pub(super) items: Vec<IntentItem>,
}

impl PendingBatch {
    /// The items to execute, in intent order. Results must be given in the same order.
    pub fn items(&self) -> &[IntentItem] {
        &self.items
    }

    /// Batch number within the operation (0-based).
    pub fn index(&self) -> u32 {
        self.batch
    }

    /// Item index (within the operation) of the first item of this batch; item `k` of
    /// [`Self::items`] has index `first_item() + k`.
    pub fn first_item(&self) -> u32 {
        self.first_item
    }

    /// Operation this batch belongs to.
    pub fn operation(&self) -> &OperationId {
        &self.op
    }

    /// Whether the operation is a dry run (executors must not change anything).
    pub fn dry_run(&self) -> bool {
        self.dry_run
    }
}

impl Journal {
    /// Opens the journal of this launch in `dir` (created if missing). The app passes
    /// `%LOCALAPPDATA%\OpenDiskSaver\journal\`; the core does not pick locations.
    ///
    /// The file name is `journal-<UTC yyyymmddThhmmssmmmZ>-p<pid>.jsonl`, which sorts by
    /// launch time.
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, JournalError> {
        Self::open_with(dir.into(), SystemTime::now(), std::process::id())
    }

    pub(crate) fn open_with(dir: PathBuf, now: SystemTime, pid: u32) -> Result<Self, JournalError> {
        fs::create_dir_all(&dir)?;
        let stem = format!("{}-p{pid}", file_stamp(unix_millis(now)));
        let mut file_name = format!("{FILE_PREFIX}{stem}{FILE_SUFFIX}");
        // A collision needs the same pid in the same millisecond; disambiguate anyway.
        let mut n = 1;
        while dir.join(&file_name).exists() {
            file_name = format!("{FILE_PREFIX}{stem}-{n}{FILE_SUFFIX}");
            n += 1;
        }
        let op_prefix = file_name
            .trim_start_matches(FILE_PREFIX)
            .trim_end_matches(FILE_SUFFIX)
            .to_owned();
        Ok(Self {
            dir,
            file_name,
            file: None,
            op_prefix,
            next_op: 1,
            torn: false,
        })
    }

    /// The journal directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Path of this launch's file (it may not exist yet).
    pub fn path(&self) -> PathBuf {
        self.dir.join(&self.file_name)
    }

    /// File name of this launch's file.
    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    /// Starts an operation and durably records its header.
    pub fn begin_operation(
        &mut self,
        kind: ActionKind,
        dry_run: bool,
    ) -> Result<OperationHandle, JournalError> {
        let id = OperationId(format!("{}-{}", self.op_prefix, self.next_op));
        self.next_op += 1;
        self.append(vec![Record::OpStart(OpStartLine {
            op: id.clone(),
            ts: now_ms(),
            kind,
            dry_run,
        })])?;
        Ok(OperationHandle {
            id,
            kind,
            dry_run,
            next_batch: 0,
            next_item: 0,
            outstanding: None,
        })
    }

    /// Step 1 of a batch: writes one intent line per item and flushes. Only after this returns
    /// `Ok` may the batch be executed, using the returned token's items.
    ///
    /// Fails if the previous batch has no results yet, or if `items` is empty.
    pub fn write_intents(
        &mut self,
        op: &mut OperationHandle,
        items: Vec<IntentItem>,
    ) -> Result<PendingBatch, JournalError> {
        if op.outstanding.is_some() {
            return Err(JournalError::BatchOutstanding);
        }
        if items.is_empty() {
            return Err(JournalError::EmptyBatch);
        }
        let count = u32::try_from(items.len()).map_err(|_| JournalError::TooManyItems)?;
        let first_item = op.next_item;
        let end = first_item
            .checked_add(count)
            .ok_or(JournalError::TooManyItems)?;
        let batch = op.next_batch;
        let ts = now_ms();
        let records: Vec<Record> = items
            .iter()
            .zip(first_item..)
            .map(|(it, n)| Record::Intent(Box::new(IntentLine::new(&op.id, batch, n, ts, it))))
            .collect();
        self.append(records)?;
        op.next_item = end;
        op.next_batch += 1;
        op.outstanding = Some(batch);
        Ok(PendingBatch {
            op: op.id.clone(),
            batch,
            first_item,
            dry_run: op.dry_run,
            items,
        })
    }

    /// Step 2 of a batch: writes one result line per item (same order as
    /// [`PendingBatch::items`]) and flushes.
    ///
    /// Nothing is written (and the batch stays incomplete) if the count does not match, the
    /// batch belongs to another operation, or an outcome contradicts the dry-run flag
    /// (`succeeded` in a dry run, `simulated` in a real run).
    pub fn write_results(
        &mut self,
        op: &mut OperationHandle,
        batch: PendingBatch,
        outcomes: Vec<Outcome>,
    ) -> Result<(), JournalError> {
        if batch.op != op.id || op.outstanding != Some(batch.batch) {
            return Err(JournalError::ForeignBatch);
        }
        if outcomes.len() != batch.items.len() {
            return Err(JournalError::ResultCount {
                expected: batch.items.len(),
                got: outcomes.len(),
            });
        }
        for o in &outcomes {
            match (o, op.dry_run) {
                (Outcome::Succeeded { .. }, true) => {
                    return Err(JournalError::OutcomeMismatch("succeeded in a dry run"));
                }
                (Outcome::Simulated, false) => {
                    return Err(JournalError::OutcomeMismatch("simulated in a real run"));
                }
                _ => {}
            }
        }
        let ts = now_ms();
        let records: Vec<Record> = outcomes
            .into_iter()
            .zip(batch.first_item..)
            .map(|(outcome, item)| {
                Record::Result(ResultLine {
                    op: op.id.clone(),
                    batch: batch.batch,
                    item,
                    ts,
                    outcome,
                })
            })
            .collect();
        self.append(records)?;
        op.outstanding = None;
        Ok(())
    }

    /// Records the end of an operation.
    ///
    /// Fails (writing nothing) if a batch still awaits results; in that case record its items
    /// as [`Outcome::NotRun`] first.
    pub fn end_operation(
        &mut self,
        op: OperationHandle,
        status: EndStatus,
    ) -> Result<(), JournalError> {
        if op.outstanding.is_some() {
            return Err(JournalError::BatchOutstanding);
        }
        self.append(vec![Record::OpEnd(OpEndLine {
            op: op.id,
            ts: now_ms(),
            status,
        })])
    }

    /// Marks incomplete operations from earlier launches as shown to the user, so the next
    /// startup scan does not report them again.
    ///
    /// Acks are appended to this launch's file rather than editing old files: journal files
    /// stay strictly append-only (an interrupted rewrite could damage the very evidence being
    /// acknowledged), and an ack is always newer than its operation, so retention never drops
    /// the ack before the operation it refers to.
    pub fn acknowledge(&mut self, ops: &[OperationId]) -> Result<(), JournalError> {
        if ops.is_empty() {
            return Ok(());
        }
        let ts = now_ms();
        let records: Vec<Record> = ops
            .iter()
            .map(|op| Record::Ack(AckLine { op: op.clone(), ts }))
            .collect();
        self.append(records)
    }

    /// Records the final dehydration state of unpinned items of operation `op` after the
    /// follow-up (§9.3): one line per `(item index, status)`, flushed. The operation may have
    /// ended already; a later line for the same item replaces an earlier one when read.
    pub fn record_follow_up(
        &mut self,
        op: &OperationId,
        statuses: &[(u32, DehydrationStatus)],
    ) -> Result<(), JournalError> {
        if statuses.is_empty() {
            return Ok(());
        }
        let ts = now_ms();
        let records: Vec<Record> = statuses
            .iter()
            .map(|&(item, status)| {
                Record::FollowUp(FollowUpLine {
                    op: op.clone(),
                    item,
                    ts,
                    status,
                })
            })
            .collect();
        self.append(records)
    }

    /// Write-ahead marker of a hardlink item (§8.3): item `item` of the batch awaiting its
    /// results is about to take `step`. Written and flushed **before** the step runs; if this
    /// fails the step must not run.
    ///
    /// Fails without writing if no batch is outstanding or `item` is not one of its items.
    pub fn record_hardlink_step(
        &mut self,
        op: &OperationHandle,
        item: u32,
        step: HardlinkStep,
    ) -> Result<(), JournalError> {
        if op.outstanding.is_none() || item >= op.next_item {
            return Err(JournalError::ForeignBatch);
        }
        self.append(vec![Record::HardlinkStep(HardlinkStepLine {
            op: op.id.clone(),
            item,
            ts: now_ms(),
            step,
        })])
    }

    /// Records what the recovery of an interrupted hardlink item (of any launch) found and
    /// did. Flushed. The last line for an item wins when read.
    pub fn record_hardlink_recovery(
        &mut self,
        op: &OperationId,
        item: u32,
        state: &RecoveryState,
    ) -> Result<(), JournalError> {
        self.append(vec![Record::HardlinkRecovery(HardlinkRecoveryLine {
            op: op.clone(),
            item,
            ts: now_ms(),
            state: state.clone(),
        })])
    }

    /// Reads all journal files (including this launch's).
    pub fn load(&self) -> JournalIndex {
        JournalIndex::load(&self.dir)
    }

    /// Startup scan: unacknowledged operations from earlier launches that have intents
    /// without results (abnormal termination). Show them, then call
    /// [`Journal::acknowledge`].
    pub fn startup_scan(&self) -> StartupReport {
        self.load().startup_report(Some(&self.file_name))
    }

    /// Deletes journal files whose last write is older than `retention` (default
    /// [`super::DEFAULT_RETENTION`]). Never deletes this launch's file, and keeps files that
    /// still hold unacknowledged incomplete operations so they are reported first.
    pub fn prune(&self, retention: Duration) -> PruneReport {
        super::retention::prune(&self.dir, &self.file_name, retention, SystemTime::now())
    }

    fn append(&mut self, records: Vec<Record>) -> Result<(), JournalError> {
        let mut buf = String::new();
        if self.torn {
            buf.push('\n');
        }
        for r in records {
            let line = serde_json::to_string(&Line::new(r))
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            buf.push_str(&line);
            buf.push('\n');
        }
        let res = self.write_and_sync(buf.as_bytes());
        // Any failure may have left a partial line behind.
        self.torn = res.is_err();
        res.map_err(JournalError::Io)
    }

    fn write_and_sync(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.file.is_none() {
            let f = OpenOptions::new()
                .append(true)
                .create_new(true)
                .open(self.dir.join(&self.file_name))?;
            self.file = Some(f);
        }
        let Some(f) = self.file.as_mut() else {
            return Err(io::Error::other("journal file not open"));
        };
        f.write_all(bytes)?;
        // `FlushFileBuffers` on Windows.
        f.sync_data()
    }
}

fn now_ms() -> i64 {
    unix_millis(SystemTime::now())
}
