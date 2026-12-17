//! Keep-file policy of duplicate groups (spec §8.2, plan M5-02).
//!
//! Detection ([`find_duplicates`](super::find_duplicates)) says which files are the same;
//! this module decides which copy of every group stays. It is pure: the report and a
//! "was this node removed?" predicate in, node ids out. No file is touched here.
//!
//! # Policies
//!
//! [`KeepPolicy::Oldest`] / [`Newest`](KeepPolicy::Newest) keep the file with the smallest /
//! largest last write time (a file with an unknown time is never preferred over one with a
//! known time); [`ShortestPath`](KeepPolicy::ShortestPath) keeps the shortest display path;
//! [`Manual`](KeepPolicy::Manual) keeps what the user picked and skips groups without a pick.
//! A manual pick ([`ManualKeep`]) also overrides an automatic policy for its group. Ties fall
//! back to the shortest path and then to the path order of the report, so the result is
//! deterministic.
//!
//! # Never every copy
//!
//! A group always keeps one file ([`plan_keep`] picks the keep file first and the removals are
//! the others), and the backend re-checks every batch that reaches an action:
//! [`validate_picks`] rejects a pick that has no keep file, whose keep file is among the
//! removals, or whose removals cover every remaining copy ([`PickError::AllCopies`]), whatever
//! the UI sent. Files already removed by an earlier action of the scan (`is_removed`) are not
//! offered and do not count as remaining copies, so after one copy was recycled the last
//! remaining pair still keeps one. A group with fewer than two remaining copies is skipped.
//!
//! # Space
//!
//! Space is counted per physical file with the engine's [`DuplicateFile::freeable`]: a plan's
//! `freed_recycle` is the sum over the removed files, so with the smallest-`freeable` file kept
//! it equals [`DuplicateGroup::reclaimable`]. A file that has other names in the tree
//! ([`DuplicateFile::merged`]) is recycled with all of its names (the copy is the physical
//! file), but cannot be replaced by a hardlink (refused by the pipeline: it has several names),
//! so `freed_hardlink` counts only single-name files.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{DuplicateFile, DuplicateGroup, DuplicateReport};
use crate::model::NodeId;

/// Which copy of a group stays.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeepPolicy {
    /// The file with the oldest last write time.
    Oldest,
    /// The file with the newest last write time.
    Newest,
    /// The file with the shortest path.
    ShortestPath,
    /// Only what the user picked.
    Manual,
}

/// The user's pick of the file to keep in one group.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualKeep {
    /// Group index.
    pub group: u32,
    /// Node of the file to keep (a file's `node` of the group).
    pub keep: u32,
}

/// Input of [`plan_keep`].
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeepRequest {
    /// Policy applied to groups without a manual pick.
    pub policy: KeepPolicy,
    /// Groups to plan (`null`: all groups of the report).
    #[serde(default)]
    pub groups: Option<Vec<u32>>,
    /// Manual picks.
    #[serde(default)]
    pub manual: Vec<ManualKeep>,
}

/// One group of a plan: keep one, act on the others.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedGroup {
    /// Group index.
    pub group: u32,
    /// Node of the file to keep.
    pub keep: u32,
    /// Nodes of the files to remove or replace (one node per physical file).
    pub remove: Vec<u32>,
    /// Bytes freed when the removed files are recycled (and the Recycle Bin is emptied).
    pub freed_recycle: u64,
    /// Bytes freed when the removed files are replaced by hardlinks.
    pub freed_hardlink: u64,
}

/// Why a group has no plan.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipReason {
    /// Not a group of the report.
    InvalidGroup,
    /// Manual policy and no pick for this group.
    NoKeepChosen,
    /// The picked file is not (or no longer) a copy in this group.
    KeepNotInGroup,
    /// Fewer than two copies remain (the others were removed meanwhile).
    TooFewCopies,
}

/// A group that was not planned.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkippedGroup {
    /// Group index as requested.
    pub group: u32,
    /// Why.
    pub reason: SkipReason,
}

/// Totals of a plan.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeepPlanSummary {
    /// Planned groups.
    pub groups: u32,
    /// Physical files to remove or replace.
    pub files: u32,
    /// Bytes freed by recycling them.
    pub freed_recycle: u64,
    /// Bytes freed by replacing them with hardlinks.
    pub freed_hardlink: u64,
    /// Groups without a plan.
    pub skipped: u32,
}

/// Result of [`plan_keep`].
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeepPlan {
    /// Planned groups in request order.
    pub groups: Vec<PlannedGroup>,
    /// Groups left out.
    pub skipped: Vec<SkippedGroup>,
    /// Totals.
    pub summary: KeepPlanSummary,
}

/// One group's `(keep, remove)` as sent to an action.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupPick {
    /// Group index.
    pub group: u32,
    /// Node of the file to keep.
    #[serde(default)]
    pub keep: Option<u32>,
    /// Nodes of the files to remove or replace.
    #[serde(default)]
    pub remove: Vec<u32>,
}

/// Why a batch of picks is rejected (the whole batch: nothing runs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PickError {
    /// Not a group of the report.
    #[error("unknown group {0}")]
    UnknownGroup(u32),
    /// The same group twice.
    #[error("group {0} appears more than once")]
    DuplicateGroup(u32),
    /// No file to keep was given.
    #[error("group {0} has no file to keep")]
    NoKeep(u32),
    /// The file to keep is not a remaining copy of the group.
    #[error("the file to keep is not a copy in group {0}")]
    KeepNotInGroup(u32),
    /// A file to remove is not a remaining copy of the group.
    #[error("a file to remove is not a copy in group {0}")]
    RemoveNotInGroup(u32),
    /// The file to keep is also to be removed.
    #[error("the file to keep is also removed in group {0}")]
    KeepAlsoRemoved(u32),
    /// Every remaining copy of the group would be removed.
    #[error("every copy of group {0} would be removed")]
    AllCopies(u32),
    /// Nothing to remove.
    #[error("nothing to remove in group {0}")]
    NothingToRemove(u32),
}

impl PickError {
    /// UI error code (`error.<code>`).
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnknownGroup(_) => "duplicates.invalidGroup",
            Self::DuplicateGroup(_) => "duplicates.duplicateGroup",
            Self::NoKeep(_) => "duplicates.noKeep",
            Self::KeepNotInGroup(_) => "duplicates.keepNotInGroup",
            Self::RemoveNotInGroup(_) => "duplicates.removeNotInGroup",
            Self::KeepAlsoRemoved(_) => "duplicates.keepAlsoRemoved",
            Self::AllCopies(_) => "duplicates.allCopies",
            Self::NothingToRemove(_) => "duplicates.nothingToRemove",
        }
    }
}

/// A validated pick, resolved to nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidPick {
    /// Group index.
    pub group: u32,
    /// The file kept.
    pub keep: NodeId,
    /// The files to replace by hardlinks (one node per physical file).
    pub replace: Vec<NodeId>,
    /// The nodes to recycle: every name of each removed file known to the tree.
    pub recycle: Vec<NodeId>,
    /// Content hash of the group (hex).
    pub content_hash: String,
}

/// `true` if no name of `f` was removed by an earlier action.
fn live(f: &DuplicateFile, is_removed: &dyn Fn(NodeId) -> bool) -> bool {
    !is_removed(f.node) && f.merged.iter().all(|n| !is_removed(*n))
}

fn path_len(f: &DuplicateFile) -> usize {
    f.path.chars().count()
}

/// Index (into `files`) of the file `policy` keeps among `candidates`.
fn choose(files: &[DuplicateFile], candidates: &[usize], policy: KeepPolicy) -> Option<usize> {
    let time = |i: usize| files[i].modified;
    // Unknown times (<= 0) sort after every known time for both Oldest and Newest.
    let known = |i: usize| time(i) > 0;
    candidates.iter().copied().min_by(|&a, &b| {
        use std::cmp::Ordering;
        let by_time = match policy {
            KeepPolicy::Oldest => match (known(a), known(b)) {
                (true, true) => time(a).cmp(&time(b)),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => Ordering::Equal,
            },
            KeepPolicy::Newest => match (known(a), known(b)) {
                (true, true) => time(b).cmp(&time(a)),
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                (false, false) => Ordering::Equal,
            },
            KeepPolicy::ShortestPath | KeepPolicy::Manual => Ordering::Equal,
        };
        by_time
            .then_with(|| path_len(&files[a]).cmp(&path_len(&files[b])))
            .then_with(|| a.cmp(&b))
    })
}

/// Bytes freed by replacing `f` with a hardlink: only a file with a single name qualifies.
fn freed_by_hardlink(f: &DuplicateFile) -> u64 {
    if f.merged.is_empty() && f.link_count.is_none_or(|n| n <= 1) {
        f.freeable
    } else {
        0
    }
}

fn plan_group(
    index: u32,
    g: &DuplicateGroup,
    req: &KeepRequest,
    manual: &HashMap<u32, u32>,
    is_removed: &dyn Fn(NodeId) -> bool,
) -> Result<PlannedGroup, SkipReason> {
    let remaining: Vec<usize> = (0..g.files.len())
        .filter(|&i| live(&g.files[i], is_removed))
        .collect();
    if remaining.len() < 2 {
        return Err(SkipReason::TooFewCopies);
    }
    let keep = match manual.get(&index) {
        Some(node) => *remaining
            .iter()
            .find(|&&i| g.files[i].node.0 == *node)
            .ok_or(SkipReason::KeepNotInGroup)?,
        None if req.policy == KeepPolicy::Manual => return Err(SkipReason::NoKeepChosen),
        None => choose(&g.files, &remaining, req.policy).ok_or(SkipReason::TooFewCopies)?,
    };
    let removed: Vec<&DuplicateFile> = remaining
        .iter()
        .filter(|&&i| i != keep)
        .map(|&i| &g.files[i])
        .collect();
    Ok(PlannedGroup {
        group: index,
        keep: g.files[keep].node.0,
        remove: removed.iter().map(|f| f.node.0).collect(),
        freed_recycle: removed.iter().map(|f| f.freeable).sum(),
        freed_hardlink: removed.iter().map(|f| freed_by_hardlink(f)).sum(),
    })
}

/// Applies `req` to the groups of `report`. `is_removed` tells which nodes an earlier action of
/// this scan removed (they are not offered). A group in the result always keeps one file and
/// has at least one file to remove.
pub fn plan_keep(
    report: &DuplicateReport,
    req: &KeepRequest,
    is_removed: &dyn Fn(NodeId) -> bool,
) -> KeepPlan {
    let manual: HashMap<u32, u32> = req.manual.iter().map(|m| (m.group, m.keep)).collect();
    let wanted: Vec<u32> = match &req.groups {
        Some(g) => g.clone(),
        None => (0..u32::try_from(report.groups.len()).unwrap_or(u32::MAX)).collect(),
    };
    let mut seen = HashSet::new();
    let mut plan = KeepPlan::default();
    for index in wanted {
        if !seen.insert(index) {
            continue;
        }
        let Some(g) = report.groups.get(index as usize) else {
            plan.skipped.push(SkippedGroup {
                group: index,
                reason: SkipReason::InvalidGroup,
            });
            continue;
        };
        match plan_group(index, g, req, &manual, is_removed) {
            Ok(p) => plan.groups.push(p),
            Err(reason) => plan.skipped.push(SkippedGroup {
                group: index,
                reason,
            }),
        }
    }
    plan.summary = KeepPlanSummary {
        groups: u32::try_from(plan.groups.len()).unwrap_or(u32::MAX),
        files: u32::try_from(plan.groups.iter().map(|g| g.remove.len()).sum::<usize>())
            .unwrap_or(u32::MAX),
        freed_recycle: plan.groups.iter().map(|g| g.freed_recycle).sum(),
        freed_hardlink: plan.groups.iter().map(|g| g.freed_hardlink).sum(),
        skipped: u32::try_from(plan.skipped.len()).unwrap_or(u32::MAX),
    };
    plan
}

/// Checks a batch of picks sent to an action and resolves it to nodes. The whole batch is
/// rejected on the first violation, in particular when a group would lose every copy.
pub fn validate_picks(
    report: &DuplicateReport,
    picks: &[GroupPick],
    is_removed: &dyn Fn(NodeId) -> bool,
) -> Result<Vec<ValidPick>, PickError> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(picks.len());
    for pick in picks {
        let g = report
            .groups
            .get(pick.group as usize)
            .ok_or(PickError::UnknownGroup(pick.group))?;
        if !seen.insert(pick.group) {
            return Err(PickError::DuplicateGroup(pick.group));
        }
        let remaining: Vec<&DuplicateFile> =
            g.files.iter().filter(|f| live(f, is_removed)).collect();
        let find = |node: u32| remaining.iter().find(|f| f.node.0 == node).copied();
        let removes: HashSet<u32> = pick.remove.iter().copied().collect();
        // Every remaining copy is among the removals (also when no keep file was given).
        if !remaining.is_empty() && remaining.iter().all(|f| removes.contains(&f.node.0)) {
            return Err(PickError::AllCopies(pick.group));
        }
        let keep_node = pick.keep.ok_or(PickError::NoKeep(pick.group))?;
        let keep = find(keep_node).ok_or(PickError::KeepNotInGroup(pick.group))?;
        if removes.contains(&keep_node) {
            return Err(PickError::KeepAlsoRemoved(pick.group));
        }
        if removes.is_empty() {
            return Err(PickError::NothingToRemove(pick.group));
        }
        let mut replace = Vec::with_capacity(removes.len());
        let mut recycle = Vec::new();
        for node in &pick.remove {
            let f = find(*node).ok_or(PickError::RemoveNotInGroup(pick.group))?;
            if replace.contains(&f.node) {
                continue;
            }
            replace.push(f.node);
            recycle.push(f.node);
            recycle.extend(f.merged.iter().copied());
        }
        // Defence in depth: at least one remaining copy stays untouched.
        debug_assert!(remaining.len() > replace.len());
        out.push(ValidPick {
            group: pick.group,
            keep: keep.node,
            replace,
            recycle,
            content_hash: super::hex(&g.hash),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::duplicates::DuplicateSummary;
    use crate::model::UNIX_EPOCH_FILETIME;
    use crate::verdict::Verdict;

    const DAY: i64 = 864_000_000_000;

    fn ft(days: i64) -> i64 {
        UNIX_EPOCH_FILETIME + days * DAY
    }

    fn file(node: u32, path: &str, modified: i64, freeable: u64) -> DuplicateFile {
        DuplicateFile {
            node: NodeId(node),
            merged: Vec::new(),
            path: path.to_string(),
            other_paths: Vec::new(),
            allocated: freeable,
            freeable,
            modified,
            link_count: Some(1),
            streams: None,
            identity: None,
            verdict: Verdict::Unclassified,
        }
    }

    fn report(groups: Vec<Vec<DuplicateFile>>) -> DuplicateReport {
        DuplicateReport {
            groups: groups
                .into_iter()
                .map(|files| {
                    let reclaimable = files.iter().map(|f| f.freeable).sum::<u64>()
                        - files.iter().map(|f| f.freeable).min().unwrap_or(0);
                    DuplicateGroup {
                        size: 100,
                        hash: [7; 32],
                        files,
                        reclaimable,
                    }
                })
                .collect(),
            summary: DuplicateSummary::default(),
        }
    }

    fn none(_: NodeId) -> bool {
        false
    }

    fn req(policy: KeepPolicy) -> KeepRequest {
        KeepRequest {
            policy,
            groups: None,
            manual: Vec::new(),
        }
    }

    fn sample() -> DuplicateReport {
        report(vec![vec![
            file(1, r"C:\a\long\path\x.bin", ft(10), 100),
            file(2, r"C:\a\x.bin", ft(30), 100),
            file(3, r"C:\b\mid\x.bin", ft(20), 100),
        ]])
    }

    fn only(p: &KeepPlan) -> &PlannedGroup {
        assert_eq!(p.groups.len(), 1, "{p:?}");
        &p.groups[0]
    }

    #[test]
    fn policies_pick_oldest_newest_and_shortest_path() {
        let r = sample();
        assert_eq!(
            only(&plan_keep(&r, &req(KeepPolicy::Oldest), &none)).keep,
            1
        );
        assert_eq!(
            only(&plan_keep(&r, &req(KeepPolicy::Newest), &none)).keep,
            2
        );
        let p = plan_keep(&r, &req(KeepPolicy::ShortestPath), &none);
        assert_eq!(only(&p).keep, 2);
        assert_eq!(only(&p).remove, vec![1, 3]);
    }

    #[test]
    fn unknown_times_are_never_preferred_and_ties_are_deterministic() {
        let r = report(vec![vec![
            file(1, r"C:\x.bin", 0, 100),
            file(2, r"C:\aa\x.bin", ft(5), 100),
            file(3, r"C:\bb\x.bin", ft(5), 100),
        ]]);
        // Oldest and newest both ignore the unknown time; the tie on time falls to path length
        // and then to report order.
        assert_eq!(
            only(&plan_keep(&r, &req(KeepPolicy::Oldest), &none)).keep,
            2
        );
        assert_eq!(
            only(&plan_keep(&r, &req(KeepPolicy::Newest), &none)).keep,
            2
        );
        let all_unknown = report(vec![vec![
            file(1, r"C:\long\x.bin", 0, 1),
            file(2, r"C:\x.bin", 0, 1),
        ]]);
        assert_eq!(
            only(&plan_keep(&all_unknown, &req(KeepPolicy::Oldest), &none)).keep,
            2
        );
    }

    #[test]
    fn manual_policy_needs_a_pick_and_a_pick_overrides_an_automatic_policy() {
        let r = sample();
        let p = plan_keep(&r, &req(KeepPolicy::Manual), &none);
        assert!(p.groups.is_empty());
        assert_eq!(p.skipped[0].reason, SkipReason::NoKeepChosen);

        let mut q = req(KeepPolicy::Manual);
        q.manual = vec![ManualKeep { group: 0, keep: 3 }];
        let p = plan_keep(&r, &q, &none);
        assert_eq!(only(&p).keep, 3);
        assert_eq!(only(&p).remove, vec![1, 2]);

        let mut q = req(KeepPolicy::Oldest);
        q.manual = vec![ManualKeep { group: 0, keep: 3 }];
        assert_eq!(only(&plan_keep(&r, &q, &none)).keep, 3);

        // A pick that is not a copy of the group is not replaced by the policy.
        q.manual = vec![ManualKeep { group: 0, keep: 99 }];
        let p = plan_keep(&r, &q, &none);
        assert!(p.groups.is_empty());
        assert_eq!(p.skipped[0].reason, SkipReason::KeepNotInGroup);
    }

    #[test]
    fn every_planned_group_keeps_a_file_that_is_not_removed() {
        let r = report(vec![
            vec![file(1, "a", ft(1), 5), file(2, "bb", ft(2), 5)],
            vec![
                file(3, "c", ft(3), 5),
                file(4, "dd", ft(4), 5),
                file(5, "eee", ft(5), 5),
            ],
        ]);
        for policy in [
            KeepPolicy::Oldest,
            KeepPolicy::Newest,
            KeepPolicy::ShortestPath,
        ] {
            let p = plan_keep(&r, &req(policy), &none);
            assert_eq!(p.groups.len(), 2);
            for g in &p.groups {
                assert!(!g.remove.is_empty());
                assert!(!g.remove.contains(&g.keep));
            }
            assert_eq!(p.summary.files, 3);
        }
    }

    #[test]
    fn removed_files_are_not_offered_and_a_last_copy_is_never_planned() {
        let r = sample();
        // Node 2 was removed meanwhile: it is neither kept nor removed again.
        let removed = |n: NodeId| n.0 == 2;
        let p = plan_keep(&r, &req(KeepPolicy::Newest), &removed);
        assert_eq!(only(&p).keep, 3);
        assert_eq!(only(&p).remove, vec![1]);
        // Two of three are gone: nothing left to deduplicate.
        let removed = |n: NodeId| n.0 != 1;
        let p = plan_keep(&r, &req(KeepPolicy::Newest), &removed);
        assert!(p.groups.is_empty());
        assert_eq!(p.skipped[0].reason, SkipReason::TooFewCopies);
        // A manual pick of a removed file is refused.
        let removed = |n: NodeId| n.0 == 1;
        let mut q = req(KeepPolicy::Manual);
        q.manual = vec![ManualKeep { group: 0, keep: 1 }];
        let p = plan_keep(&r, &q, &removed);
        assert_eq!(p.skipped[0].reason, SkipReason::KeepNotInGroup);
    }

    #[test]
    fn a_name_removed_anywhere_makes_the_file_unavailable() {
        let mut f = file(1, "a", ft(1), 5);
        f.merged = vec![NodeId(9)];
        let r = report(vec![vec![
            f,
            file(2, "bb", ft(2), 5),
            file(3, "ccc", ft(3), 5),
        ]]);
        let removed = |n: NodeId| n.0 == 9;
        let p = plan_keep(&r, &req(KeepPolicy::Oldest), &removed);
        assert_eq!(only(&p).keep, 2);
        assert_eq!(only(&p).remove, vec![3]);
    }

    #[test]
    fn invalid_and_repeated_groups_are_reported_once() {
        let r = sample();
        let q = KeepRequest {
            policy: KeepPolicy::Oldest,
            groups: Some(vec![0, 0, 5]),
            manual: Vec::new(),
        };
        let p = plan_keep(&r, &q, &none);
        assert_eq!(p.groups.len(), 1);
        assert_eq!(
            p.skipped,
            vec![SkippedGroup {
                group: 5,
                reason: SkipReason::InvalidGroup
            }]
        );
        assert_eq!(p.summary.skipped, 1);
    }

    #[test]
    fn freed_space_is_counted_per_physical_file_like_the_engine() {
        // Freeable 0: other names outside the tree keep the data; another file has several
        // names inside the tree (recycled with all of them, but not replaceable).
        let mut shared = file(2, "bb", ft(2), 100);
        shared.merged = vec![NodeId(20)];
        let mut outside = file(3, "ccc", ft(3), 0);
        outside.link_count = Some(2);
        let r = report(vec![vec![
            file(1, "a", ft(1), 100),
            shared,
            outside,
            file(4, "dddd", ft(4), 50),
        ]]);
        let g = &r.groups[0];
        // Keeping the smallest-freeable file (node 3) frees exactly the group's reclaimable.
        let mut q = req(KeepPolicy::Manual);
        q.manual = vec![ManualKeep { group: 0, keep: 3 }];
        let p = plan_keep(&r, &q, &none);
        assert_eq!(only(&p).freed_recycle, g.reclaimable);
        assert_eq!(only(&p).freed_recycle, 250);
        // Replacing by hardlinks frees only single-name files (node 2 is refused).
        assert_eq!(only(&p).freed_hardlink, 150);
        assert_eq!(p.summary.freed_recycle, 250);
        assert_eq!(p.summary.files, 3);
        // Keeping another file never frees more than the best choice.
        let p = plan_keep(&r, &req(KeepPolicy::Oldest), &none);
        assert!(only(&p).freed_recycle <= g.reclaimable);
    }

    fn pick(group: u32, keep: Option<u32>, remove: &[u32]) -> GroupPick {
        GroupPick {
            group,
            keep,
            remove: remove.to_vec(),
        }
    }

    #[test]
    fn a_batch_that_removes_every_copy_is_rejected() {
        let r = sample();
        // Everything removed, with and without a keep file.
        assert_eq!(
            validate_picks(&r, &[pick(0, None, &[1, 2, 3])], &none).unwrap_err(),
            PickError::AllCopies(0)
        );
        assert_eq!(
            validate_picks(&r, &[pick(0, Some(1), &[1, 2, 3])], &none).unwrap_err(),
            PickError::AllCopies(0)
        );
        // Duplicate entries in `remove` do not hide it.
        assert_eq!(
            validate_picks(&r, &[pick(0, Some(2), &[1, 2, 3, 3])], &none).unwrap_err(),
            PickError::AllCopies(0)
        );
        // One bad group rejects the whole batch.
        let two = report(vec![
            vec![file(1, "a", ft(1), 5), file(2, "b", ft(2), 5)],
            vec![file(3, "c", ft(1), 5), file(4, "d", ft(2), 5)],
        ]);
        assert_eq!(
            validate_picks(
                &two,
                &[pick(0, Some(1), &[2]), pick(1, Some(3), &[3, 4])],
                &none
            )
            .unwrap_err(),
            PickError::AllCopies(1)
        );
        // Copies removed earlier do not count: removing the last remaining other copy while the
        // keep file is the only one left would leave a single file, but keeping it is fine.
        let removed = |n: NodeId| n.0 == 3;
        assert_eq!(
            validate_picks(&r, &[pick(0, Some(1), &[2])], &removed)
                .unwrap()
                .len(),
            1
        );
        // ... whereas removing both of the two remaining copies is "all copies".
        assert_eq!(
            validate_picks(&r, &[pick(0, None, &[1, 2])], &removed).unwrap_err(),
            PickError::AllCopies(0)
        );
    }

    #[test]
    fn other_malformed_picks_are_rejected() {
        let r = sample();
        let err = |p: GroupPick| validate_picks(&r, &[p], &none).unwrap_err();
        assert_eq!(err(pick(7, Some(1), &[2])), PickError::UnknownGroup(7));
        assert_eq!(err(pick(0, None, &[2])), PickError::NoKeep(0));
        assert_eq!(err(pick(0, Some(99), &[2])), PickError::KeepNotInGroup(0));
        assert_eq!(err(pick(0, Some(1), &[99])), PickError::RemoveNotInGroup(0));
        assert_eq!(
            err(pick(0, Some(1), &[1, 2])),
            PickError::KeepAlsoRemoved(0)
        );
        assert_eq!(err(pick(0, Some(1), &[])), PickError::NothingToRemove(0));
        assert_eq!(
            validate_picks(&r, &[pick(0, Some(1), &[2]), pick(0, Some(1), &[3])], &none)
                .unwrap_err(),
            PickError::DuplicateGroup(0)
        );
        // A removed file cannot be kept or removed again.
        let removed = |n: NodeId| n.0 == 2;
        assert_eq!(
            validate_picks(&r, &[pick(0, Some(2), &[1])], &removed).unwrap_err(),
            PickError::KeepNotInGroup(0)
        );
        assert_eq!(
            validate_picks(&r, &[pick(0, Some(1), &[2])], &removed).unwrap_err(),
            PickError::RemoveNotInGroup(0)
        );
        assert_eq!(PickError::AllCopies(0).code(), "duplicates.allCopies");
    }

    #[test]
    fn valid_picks_resolve_to_nodes_with_all_names_for_recycling() {
        let mut shared = file(2, "bb", ft(2), 100);
        shared.merged = vec![NodeId(20), NodeId(21)];
        let r = report(vec![vec![
            file(1, "a", ft(1), 100),
            shared,
            file(3, "ccc", ft(3), 100),
        ]]);
        let v = validate_picks(&r, &[pick(0, Some(1), &[2, 3])], &none).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].keep, NodeId(1));
        assert_eq!(v[0].replace, vec![NodeId(2), NodeId(3)]);
        assert_eq!(
            v[0].recycle,
            vec![NodeId(2), NodeId(20), NodeId(21), NodeId(3)]
        );
        assert_eq!(v[0].content_hash.len(), 64);
        // A merged name is not a file of its own.
        assert_eq!(
            validate_picks(&r, &[pick(0, Some(1), &[20])], &none).unwrap_err(),
            PickError::RemoveNotInGroup(0)
        );
    }

    #[test]
    fn a_plan_always_passes_validation() {
        let r = sample();
        for policy in [
            KeepPolicy::Oldest,
            KeepPolicy::Newest,
            KeepPolicy::ShortestPath,
        ] {
            let plan = plan_keep(&r, &req(policy), &none);
            let picks: Vec<GroupPick> = plan
                .groups
                .iter()
                .map(|g| pick(g.group, Some(g.keep), &g.remove))
                .collect();
            assert!(validate_picks(&r, &picks, &none).is_ok());
        }
    }
}
