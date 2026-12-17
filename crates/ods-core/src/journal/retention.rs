//! Retention: deletes old journal files (§10.4, default 90 days).

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::{JournalIndex, is_journal_name};

/// Result of [`super::Journal::prune`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Files deleted.
    pub deleted: u32,
    /// Expired files kept because they hold unacknowledged incomplete operations.
    pub kept_unacknowledged: u32,
    /// Expired files kept because they hold hardlink items that are not resolved yet (the
    /// journal is the only record of the temporary file with the original data).
    pub kept_hardlink: u32,
    /// Files that could not be inspected or deleted.
    pub errors: u32,
}

/// Age is measured from the file's last write (mtime): a file is only written during its own
/// launch (acks go to the newest file), so this is the launch time plus its duration and it
/// does not depend on parsing the name.
pub(crate) fn prune(
    dir: &Path,
    current: &str,
    retention: Duration,
    now: SystemTime,
) -> PruneReport {
    let mut report = PruneReport::default();
    let Some(cutoff) = now.checked_sub(retention) else {
        return report;
    };
    let Ok(rd) = fs::read_dir(dir) else {
        return report;
    };
    let mut expired = Vec::new();
    for e in rd.flatten() {
        let Some(name) = e.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !is_journal_name(&name) || name == current {
            continue;
        }
        match e.metadata().and_then(|m| m.modified()) {
            Ok(t) if t < cutoff => expired.push(name),
            Ok(_) => {}
            Err(_) => report.errors += 1,
        }
    }
    if expired.is_empty() {
        return report;
    }
    // Never drop an abnormal termination the user has not been told about.
    let index = JournalIndex::load(dir);
    let keep: HashSet<&str> = index
        .operations
        .iter()
        .filter(|o| !o.acknowledged && o.is_incomplete())
        .map(|o| o.file.as_str())
        .collect();
    // Never drop the only record of a hardlink item's temporary file (unresolved recovery, a
    // failed rollback, a pending item). Its recovery lines may sit in a newer file that is
    // pruned first: the item then becomes a recovery candidate again, which is harmless
    // (recovery decides from the current state) and journals its state anew.
    let hardlink: HashSet<&str> = index
        .operations
        .iter()
        .filter(|o| {
            o.items
                .iter()
                .any(super::ItemEntry::hardlink_needs_attention)
        })
        .map(|o| o.file.as_str())
        .collect();
    for name in expired {
        if keep.contains(name.as_str()) {
            report.kept_unacknowledged += 1;
            continue;
        }
        if hardlink.contains(name.as_str()) {
            report.kept_hardlink += 1;
            continue;
        }
        match fs::remove_file(dir.join(&name)) {
            Ok(()) => report.deleted += 1,
            Err(_) => report.errors += 1,
        }
    }
    report
}
