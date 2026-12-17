//! The dehydration follow-up after "make online-only" (§9.3, §10.1 step 6): which unpinned
//! files the provider has freed, which are still pending and which will not be freed, plus
//! the measured free space.
//!
//! [`FollowUp`] is pure state with the clock passed in (built on
//! [`DehydrationTracker`]); the app drives it from a background thread, sleeping until
//! [`FollowUp::next_due`]. Probing uses [`OnlineOnlyOps::poll`], which only reads attributes
//! and placeholder information on an attribute-only handle (no data is read, nothing is
//! recalled). The final states go to the journal ([`FollowUp::final_statuses`],
//! [`Journal::record_follow_up`](crate::journal::Journal::record_follow_up)).
//!
//! A follow-up that ended before the provider freed everything (time up, app closed) leaves
//! pending states in the journal. [`recheck_stale`] looks at those files again later (when the
//! history is shown) with the same read-only check, so the history catches up with what the
//! provider did meanwhile.

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::online::FollowUpItem;
use crate::journal::{OperationId, StaleFollowUp};
use crate::online_only::{
    DehydrationStatus, DehydrationTracker, FailReason, OnlineOnlyError, OnlineOnlyOps,
    PendingReason, PollConfig, classify_dehydration,
};
use crate::pipeline::ObserveError;
use crate::query::{MAX_PAGE, Page};

/// Items and bytes with one follow-up state.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowUpCount {
    /// Files.
    pub items: u32,
    /// Their allocated bytes at scan time (what freeing them frees).
    pub allocated: u64,
}

impl FollowUpCount {
    fn add(&mut self, allocated: u64) {
        self.items = self.items.saturating_add(1);
        self.allocated = self.allocated.saturating_add(allocated);
    }
}

/// Snapshot of a follow-up, sent to the UI after every poll.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowUpProgress {
    /// The unpin operation being followed.
    pub operation: OperationId,
    /// Polls done so far.
    pub rounds: u32,
    /// No further polls (everything final, the time is up, or it was stopped).
    pub finished: bool,
    /// Stopped before the time was up (cancelled or the app is closing).
    pub stopped: bool,
    /// All followed files.
    pub total: FollowUpCount,
    /// Freed by the provider.
    pub freed: FollowUpCount,
    /// Not freed yet.
    pub pending: FollowUpCount,
    /// Of the pending ones, files waiting for the provider: what an open file looks like
    /// (freed after it is closed).
    pub awaiting_provider: u32,
    /// Of the pending ones, files changed after unpinning (uploaded before being freed).
    pub not_in_sync: u32,
    /// Of the pending ones, files that were already unpinned before this action (Dropbox's
    /// default): it changed nothing for them, and the provider frees them on its own schedule.
    /// They are checked once and not waited for.
    pub provider_schedule: u32,
    /// Will not be freed.
    pub failed: FollowUpCount,
    /// Free bytes of the volume before the operation.
    pub free_before: Option<u64>,
    /// Free bytes at the last poll.
    pub free_now: Option<u64>,
    /// Seconds the follow-up runs at most.
    pub total_seconds: u64,
}

/// One followed file.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowUpRow {
    /// Item index in the journal operation.
    pub index: u32,
    /// Node id.
    pub node: u32,
    /// Path.
    pub path: String,
    /// Allocated bytes at scan time.
    pub allocated: u64,
    /// Current state.
    pub status: DehydrationStatus,
}

/// Which followed files to page.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FollowUpFilter {
    /// All.
    All,
    /// Freed.
    Freed,
    /// Pending.
    Pending,
    /// Failed.
    Failed,
}

/// The follow-up of one unpin operation. See the [module docs](self).
#[derive(Debug, Clone)]
pub struct FollowUp {
    operation: OperationId,
    items: Vec<FollowUpItem>,
    tracker: DehydrationTracker<usize>,
    free_before: Option<u64>,
    free_now: Option<u64>,
    stopped: bool,
    total: Duration,
}

impl FollowUp {
    /// Starts following `items` of `operation` at `now` (time since an arbitrary fixed
    /// start). `free_before` is the free space measured before the operation.
    pub fn new(
        operation: OperationId,
        items: Vec<FollowUpItem>,
        cfg: PollConfig,
        now: Duration,
        free_before: Option<u64>,
    ) -> Self {
        let cfg = cfg.sanitized();
        Self {
            operation,
            tracker: DehydrationTracker::new(cfg, 0..items.len(), now),
            items,
            free_before,
            free_now: free_before,
            stopped: false,
            total: cfg.total,
        }
    }

    /// The operation.
    pub fn operation(&self) -> &OperationId {
        &self.operation
    }

    /// When the next poll is due (`None`: finished).
    pub fn next_due(&self) -> Option<Duration> {
        if self.stopped {
            None
        } else {
            self.tracker.next_due()
        }
    }

    /// `true` once no further polls will run.
    pub fn is_finished(&self) -> bool {
        self.next_due().is_none()
    }

    /// Stops polling (cancel, app exit). States stay as last seen.
    pub fn stop(&mut self) {
        if !self.tracker.is_finished() {
            self.stopped = true;
        }
    }

    /// Polls the pending files if a poll is due at `now`; returns whether it ran.
    pub fn poll_due(&mut self, now: Duration, ops: &dyn OnlineOnlyOps) -> bool {
        if self.stopped {
            return false;
        }
        let items = &self.items;
        self.tracker.poll_due(now, |&i| {
            let it = &items[i];
            ops.poll(Path::new(&it.path), &it.record)
        })
    }

    /// Records a free-space measurement.
    pub fn set_free_now(&mut self, free: Option<u64>) {
        if free.is_some() {
            self.free_now = free;
        }
    }

    /// The current snapshot.
    pub fn progress(&self) -> FollowUpProgress {
        let mut p = FollowUpProgress {
            operation: self.operation.clone(),
            rounds: self.tracker.rounds(),
            finished: self.is_finished(),
            stopped: self.stopped,
            total: FollowUpCount::default(),
            freed: FollowUpCount::default(),
            pending: FollowUpCount::default(),
            awaiting_provider: 0,
            not_in_sync: 0,
            provider_schedule: 0,
            failed: FollowUpCount::default(),
            free_before: self.free_before,
            free_now: self.free_now,
            total_seconds: self.total.as_secs(),
        };
        for (&i, st) in self.tracker.statuses() {
            let a = self.items[i].allocated;
            p.total.add(a);
            match st {
                DehydrationStatus::Freed => p.freed.add(a),
                DehydrationStatus::Pending(r) => {
                    p.pending.add(a);
                    match r {
                        PendingReason::AwaitingProvider => p.awaiting_provider += 1,
                        PendingReason::NotInSync => p.not_in_sync += 1,
                        PendingReason::ProviderSchedule => p.provider_schedule += 1,
                    }
                }
                DehydrationStatus::Failed(_) => p.failed.add(a),
            }
        }
        p
    }

    /// A page of followed files (`limit` clamped to [`MAX_PAGE`]).
    pub fn rows(&self, filter: FollowUpFilter, offset: u32, limit: u32) -> Page<FollowUpRow> {
        let all: Vec<FollowUpRow> = self
            .tracker
            .statuses()
            .iter()
            .filter(|(_, st)| match filter {
                FollowUpFilter::All => true,
                FollowUpFilter::Freed => **st == DehydrationStatus::Freed,
                FollowUpFilter::Pending => matches!(st, DehydrationStatus::Pending(_)),
                FollowUpFilter::Failed => matches!(st, DehydrationStatus::Failed(_)),
            })
            .map(|(&i, &status)| {
                let it = &self.items[i];
                FollowUpRow {
                    index: it.index,
                    node: it.node,
                    path: it.path.clone(),
                    allocated: it.allocated,
                    status,
                }
            })
            .collect();
        let total = all.len();
        let start = (offset as usize).min(total);
        let end = start
            .saturating_add(limit.min(MAX_PAGE) as usize)
            .min(total);
        Page {
            items: all[start..end].to_vec(),
            total: u32::try_from(total).unwrap_or(u32::MAX),
            offset,
        }
    }

    /// `(journal item index, state)` of every followed file, for
    /// [`Journal::record_follow_up`](crate::journal::Journal::record_follow_up).
    pub fn final_statuses(&self) -> Vec<(u32, DehydrationStatus)> {
        self.tracker
            .statuses()
            .iter()
            .map(|(&i, &st)| (self.items[i].index, st))
            .collect()
    }
}

/// Most files [`recheck_stale`] is given per history load (bounds the time spent opening
/// files; the rest is re-checked on a later load).
pub const RECHECK_MAX_ITEMS: usize = 100;

/// Re-checks unpinned files whose recorded follow-up state was not final
/// ([`JournalIndex::stale_follow_ups`](crate::journal::JournalIndex::stale_follow_ups)), with
/// the follow-up's own read-only probe ([`OnlineOnlyOps::check`]: attributes and placeholder
/// information on an attribute-only handle; no data is read, nothing is recalled).
///
/// Returns, per operation (in input order), the files that reached a state worth recording:
/// freed, or failed for a lasting reason. Files still pending are left as recorded, and so are
/// files whose state could not be read now ([`FailReason::CheckFailed`]) or whose volume is
/// not connected: these may change, and the next history load checks them again.
pub fn recheck_stale(
    stale: &[StaleFollowUp],
    ops: &dyn OnlineOnlyOps,
) -> Vec<(OperationId, Vec<(u32, DehydrationStatus)>)> {
    let mut out: Vec<(OperationId, Vec<(u32, DehydrationStatus)>)> = Vec::new();
    for s in stale {
        let check = ops.check(Path::new(&s.path));
        if matches!(
            check,
            Err(OnlineOnlyError::Observe(ObserveError::VolumeGone))
        ) {
            continue;
        }
        let status = classify_dehydration(&check, &s.record);
        let record = match status {
            DehydrationStatus::Freed => true,
            DehydrationStatus::Failed(r) => r != FailReason::CheckFailed,
            DehydrationStatus::Pending(_) => false,
        };
        if !record {
            continue;
        }
        match out.last_mut() {
            Some((op, v)) if *op == s.op => v.push((s.index, status)),
            _ => out.push((s.op.clone(), vec![(s.index, status)])),
        }
    }
    out
}
