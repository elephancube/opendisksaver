//! Bulk classification of an aggregated scan tree.
//!
//! The tree is walked top-down from the scan root, carrying the folded canonical path in one
//! reusable buffer per worker (names are appended and truncated; no OS call and no per-node
//! path allocation). A directory that is denied as a whole
//! ([`Denylist::subtree_denied`]) is marked without looking at its descendants' paths; inside a
//! sync folder or below a directory with cloud markers, only the denylist is evaluated per
//! node (it still has precedence), plus the cloud state of files in registered sync roots.
//! Large trees are split into tasks of similar size that run on the rayon pool.

use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};

use rayon::prelude::*;

use super::code::{CloudReason, MAX_RULES, VerdictCode};
use super::{Classification, RuleInfo, Verdict};
use crate::aggregate::{AggregatedTree, SizeMode};
use crate::canon::{CanonicalPath, node_path};
use crate::cloud::{
    DiscoveryWarning, SyncRootIndex, SyncRoots, cloud_file_state, has_cloud_markers,
};
use crate::denylist::{DenyDecision, DenyReason, Denylist};
use crate::model::{FileTime, NodeFlags, NodeId};
use crate::rules::RuleSet;
use crate::scan::CancelToken;
use crate::settings::ReviewCondition;

/// FILETIME ticks per day.
const TICKS_PER_DAY: i64 = 864_000_000_000;
/// Nodes between progress updates and cancellation checks.
const TICK: u32 = 4096;

/// Everything classification needs besides the tree.
#[derive(Debug, Clone)]
pub struct ClassifyInput<'a> {
    /// The aggregated scan tree.
    pub tree: &'a AggregatedTree,
    /// Canonical path of the scan root (resolved once by the platform layer). If it cannot be
    /// resolved, pass a path with a volume key that is not a `{GUID}` (e.g. `"unknown"`): the
    /// denylist then denies the whole tree.
    pub root: &'a CanonicalPath,
    /// The system denylist.
    pub denylist: &'a Denylist,
    /// Detected sync folders.
    pub sync_roots: &'a SyncRoots,
    /// Sync-folder discovery problems, kept with the result for the summary.
    pub sync_warnings: &'a [DiscoveryWarning],
    /// The rule DB.
    pub rules: &'a RuleSet,
    /// The review condition from the settings.
    pub review: ReviewCondition,
    /// Current time (FILETIME) for the review condition's age.
    pub now: FileTime,
}

/// Why classification did not produce a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClassifyError {
    /// The cancel token was set.
    #[error("classification cancelled")]
    Cancelled,
    /// The rule set is larger than a verdict code can reference.
    #[error("too many rules ({0}; at most {MAX_RULES})")]
    TooManyRules(usize),
}

/// What the nodes below a directory inherit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// Nothing inherited.
    Normal,
    /// Below a directory with cloud markers.
    Cloud,
    /// Inside a sync folder.
    Sync {
        root: SyncRootIndex,
        registered: bool,
        /// The service supports online-only (registered roots of verified services).
        supported: bool,
    },
    /// Inside a subtree that is denied as a whole.
    Denied(DenyReason),
}

/// `true` if the review condition holds for a file (see the module docs for the size used).
pub(super) fn review_matches(
    cond: &ReviewCondition,
    allocated: u64,
    modified: FileTime,
    now: FileTime,
) -> bool {
    if modified <= 0 || modified > now || allocated < cond.min_size_bytes {
        return false;
    }
    let min_age = i64::from(cond.min_age_days).saturating_mul(TICKS_PER_DAY);
    now - modified >= min_age
}

/// Appends one tree name to a folded path, exactly as [`CanonicalPath::folded`] of the joined
/// path would read (names with separators are neutralized like `canon::node_path` does).
fn push_folded(buf: &mut String, name: &str) {
    if name.is_empty() {
        return;
    }
    if !buf.ends_with('/') {
        buf.push('/');
    }
    if name.contains(['/', '\\']) {
        buf.push_str(&name.replace(['/', '\\'], "\u{FFFD}").to_lowercase());
    } else if name.is_ascii() {
        buf.extend(name.bytes().map(|b| char::from(b.to_ascii_lowercase())));
    } else {
        // Whole-string lowering (final sigma) to match `canon::fold`.
        buf.push_str(&name.to_lowercase());
    }
}

/// A unit of parallel work: some children of one directory, each with its whole subtree.
struct Task {
    parent_path: String,
    ctx: Ctx,
    nodes: Vec<NodeId>,
}

struct Worker<'a> {
    input: &'a ClassifyInput<'a>,
    codes: &'a [AtomicU16],
    rule_verdicts: Vec<Verdict>,
    cancel: &'a CancelToken,
    progress: &'a AtomicU64,
}

/// Per-worker counter for progress and cancellation.
struct Ticker(u32);

impl Worker<'_> {
    fn store(&self, id: NodeId, code: VerdictCode) {
        self.codes[id.index()].store(code.0, Ordering::Relaxed);
    }

    fn tick(&self, t: &mut Ticker) -> Result<(), ClassifyError> {
        t.0 += 1;
        if t.0 >= TICK {
            self.progress.fetch_add(u64::from(t.0), Ordering::Relaxed);
            t.0 = 0;
            if self.cancel.is_cancelled() {
                return Err(ClassifyError::Cancelled);
            }
        }
        Ok(())
    }

    fn flush(&self, t: Ticker) {
        self.progress.fetch_add(u64::from(t.0), Ordering::Relaxed);
    }

    /// The code of a directory or synthetic row inside a sync folder.
    fn sync_code(&self, ctx: Ctx) -> Option<VerdictCode> {
        match ctx {
            Ctx::Sync {
                root,
                registered: false,
                ..
            } => Some(VerdictCode::unregistered_sync(root)),
            Ctx::Sync {
                root,
                registered: true,
                ..
            } => Some(VerdictCode::sync_folder(root)),
            _ => None,
        }
    }

    /// The code of node `id` inside a sync folder: a file in a registered root by its cloud
    /// state, everything else by [`Self::sync_code`].
    fn sync_node_code(&self, id: NodeId, is_dir: bool, ctx: Ctx) -> Option<VerdictCode> {
        match ctx {
            Ctx::Sync {
                root,
                registered: true,
                supported,
            } if !is_dir => {
                let t = self.input.tree.table();
                let state = cloud_file_state(t.attrs(id), t.reparse_tag(id));
                Some(VerdictCode::cloud_file(
                    root,
                    CloudReason::of(state, supported),
                ))
            }
            _ => self.sync_code(ctx),
        }
    }

    fn rule_code(&self, folded: &str) -> Option<VerdictCode> {
        self.input
            .rules
            .classify_index_folded(folded)
            .map(|i| VerdictCode::rule(self.rule_verdicts[i], i))
    }

    fn is_cloud(&self, id: NodeId) -> bool {
        let t = self.input.tree.table();
        let flags = t.flags(id);
        has_cloud_markers(t.attrs(id), t.reparse_tag(id))
            || flags.contains(NodeFlags::ONLINE_ONLY)
            || flags.contains(NodeFlags::UNEXPANDED)
    }

    /// `true` if `dir` or a directory above it carries cloud markers.
    fn cloud_at_or_above(&self, dir: NodeId) -> bool {
        let t = self.input.tree.table();
        let mut cur = dir;
        while cur.is_some() {
            if self.is_cloud(cur) {
                return true;
            }
            cur = t.parent(cur);
        }
        false
    }

    fn review(&self, id: NodeId) -> bool {
        let t = self.input.tree.table();
        review_matches(
            &self.input.review,
            t.allocated(id),
            t.times(id).modified,
            self.input.now,
        )
    }

    /// Verdict of one node at folded path `f` below a parent context; also the context its
    /// children inherit and the sync root it starts, if any.
    fn decide(&self, id: NodeId, f: &str, pctx: Ctx) -> (VerdictCode, Ctx, Option<SyncRootIndex>) {
        let input = self.input;
        let flags = input.tree.table().flags(id);
        if let Ctx::Denied(r) = pctx {
            return (VerdictCode::denied(r), pctx, None);
        }
        if flags.contains(NodeFlags::FOLDED_FILES) {
            // The synthetic name stands for the files directly in the parent folder: the
            // denylist on that path tells whether those files are protected.
            let code = match input.denylist.decide_folded(f) {
                DenyDecision::Denied(r) => VerdictCode::denied(r),
                _ => self
                    .sync_code(pctx)
                    .unwrap_or(VerdictCode::NOT_INDIVIDUALLY_SCANNED),
            };
            return (code, pctx, None);
        }
        let is_dir = flags.contains(NodeFlags::IS_DIR);

        // A sync root starts here (an unregistered one is never left again).
        let mut ctx = pctx;
        let mut found = None;
        if is_dir
            && !matches!(
                pctx,
                Ctx::Sync {
                    registered: false,
                    ..
                }
            )
            && let Some(i) = input.sync_roots.exact(f)
        {
            ctx = sync_ctx(input.sync_roots, i);
            found = Some(i);
        }

        // 1. System denylist.
        if let DenyDecision::Denied(r) = input.denylist.decide_folded(f) {
            let child = if is_dir && input.denylist.subtree_denied(f).is_some() {
                Ctx::Denied(r)
            } else if is_dir && ctx == Ctx::Normal && self.is_cloud(id) {
                // Denied only as an entry: its contents still inherit the cloud fail-safe.
                Ctx::Cloud
            } else {
                ctx
            };
            return (VerdictCode::denied(r), child, found);
        }
        // 2./3. Sync folders.
        if let Some(code) = self.sync_node_code(id, is_dir, ctx) {
            return (code, ctx, found);
        }
        // 3. Cloud markers (fail-safe for undetected sync folders).
        if ctx == Ctx::Cloud {
            return (VerdictCode::CLOUD_PLACEHOLDER, ctx, found);
        }
        if self.is_cloud(id) {
            let child = if is_dir { Ctx::Cloud } else { ctx };
            return (VerdictCode::CLOUD_PLACEHOLDER, child, found);
        }
        // 4. Rules.
        if let Some(code) = self.rule_code(f) {
            return (code, ctx, found);
        }
        // 5. Review condition (files only).
        if !is_dir && self.review(id) {
            return (VerdictCode::REVIEW_CONDITION, ctx, found);
        }
        (VerdictCode::UNCLASSIFIED, ctx, found)
    }

    /// Marks every node below `dir` with `code`.
    fn mark_subtree(
        &self,
        dir: NodeId,
        code: VerdictCode,
        ticker: &mut Ticker,
    ) -> Result<(), ClassifyError> {
        let tree = self.input.tree;
        let mut stack: Vec<NodeId> = tree.children(dir, SizeMode::Allocated).to_vec();
        while let Some(id) = stack.pop() {
            self.store(id, code);
            self.tick(ticker)?;
            stack.extend_from_slice(tree.children(id, SizeMode::Allocated));
        }
        Ok(())
    }

    /// Classifies `nodes` (children of the directory at `parent_path`) and their subtrees.
    fn run(
        &self,
        parent_path: &str,
        pctx: Ctx,
        nodes: &[NodeId],
    ) -> Result<Vec<(SyncRootIndex, NodeId)>, ClassifyError> {
        let tree = self.input.tree;
        let t = tree.table();
        let mut ticker = Ticker(0);
        let mut found = Vec::new();
        let mut buf = String::with_capacity(parent_path.len() + 256);
        buf.push_str(parent_path);
        let mut stack: Vec<(NodeId, usize, Ctx)> =
            nodes.iter().rev().map(|&n| (n, buf.len(), pctx)).collect();
        while let Some((id, plen, pctx)) = stack.pop() {
            buf.truncate(plen);
            push_folded(&mut buf, &t.display_name(id));
            let (code, ctx, root) = self.decide(id, &buf, pctx);
            self.store(id, code);
            if let Some(r) = root {
                found.push((r, id));
            }
            self.tick(&mut ticker)?;
            let kids = tree.children(id, SizeMode::Allocated);
            if kids.is_empty() {
                continue;
            }
            if let Ctx::Denied(r) = ctx {
                self.mark_subtree(id, VerdictCode::denied(r), &mut ticker)?;
                continue;
            }
            let len = buf.len();
            stack.extend(kids.iter().map(|&c| (c, len, ctx)));
        }
        self.flush(ticker);
        Ok(found)
    }

    /// Weight of a node's subtree for task splitting.
    fn weight(&self, id: NodeId) -> usize {
        self.input
            .tree
            .stats(id)
            .map_or(1, |s| 1 + s.file_count as usize + s.dir_count as usize)
    }

    /// Classifies the root and the directories heavier than `threshold` on this thread and
    /// returns the rest as tasks.
    fn split(
        &self,
        threshold: usize,
        root_ctx: Ctx,
        found: &mut Vec<(SyncRootIndex, NodeId)>,
    ) -> Result<Vec<Task>, ClassifyError> {
        let tree = self.input.tree;
        let t = tree.table();
        let mut ticker = Ticker(0);
        let mut tasks = Vec::new();
        let root = tree.root();
        let root_path = self.input.root.folded();
        let (code, ctx, r) = self.decide(root, &root_path, root_ctx);
        self.store(root, code);
        found.extend(r.map(|r| (r, root)));
        let mut big: Vec<(NodeId, String, Ctx)> = vec![(root, root_path, ctx)];
        while let Some((dir, path, ctx)) = big.pop() {
            if let Ctx::Denied(r) = ctx {
                self.mark_subtree(dir, VerdictCode::denied(r), &mut ticker)?;
                continue;
            }
            let mut batch = Vec::new();
            let mut batch_weight = 0;
            for &c in tree.children(dir, SizeMode::Allocated) {
                let w = self.weight(c);
                if w > threshold {
                    let mut p = path.clone();
                    push_folded(&mut p, &t.display_name(c));
                    let (code, cctx, r) = self.decide(c, &p, ctx);
                    self.store(c, code);
                    found.extend(r.map(|r| (r, c)));
                    self.tick(&mut ticker)?;
                    big.push((c, p, cctx));
                    continue;
                }
                batch.push(c);
                batch_weight += w;
                if batch_weight >= threshold {
                    tasks.push(Task {
                        parent_path: path.clone(),
                        ctx,
                        nodes: std::mem::take(&mut batch),
                    });
                    batch_weight = 0;
                }
            }
            if !batch.is_empty() {
                tasks.push(Task {
                    parent_path: path,
                    ctx,
                    nodes: batch,
                });
            }
        }
        self.flush(ticker);
        Ok(tasks)
    }

    /// Classification of one extra hardlink name at folded path `f` (no review condition).
    fn name_code(&self, owner: NodeId, parent: NodeId, f: &str) -> VerdictCode {
        let input = self.input;
        if let DenyDecision::Denied(r) = input.denylist.decide_folded(f) {
            return VerdictCode::denied(r);
        }
        if let Some(i) = input.sync_roots.containing(f) {
            return if input.sync_roots.roots()[usize::from(i)].registered {
                VerdictCode::sync_folder(i)
            } else {
                VerdictCode::unregistered_sync(i)
            };
        }
        // Not the parent's verdict: a folder denied as an entry hides its cloud markers.
        if self.is_cloud(owner) || self.cloud_at_or_above(parent) {
            return VerdictCode::CLOUD_PLACEHOLDER;
        }
        self.rule_code(f).unwrap_or(VerdictCode::UNCLASSIFIED)
    }

    /// Re-classifies hardlink owners over all their names and copies the owner's verdict to
    /// link-extra rows (see the module docs of [`super`]).
    fn fix_hardlinks(&self, codes: &mut [VerdictCode]) {
        let tree = self.input.tree;
        let t = tree.table();
        if t.extra_names().is_empty() {
            return;
        }
        let mut extras: Vec<_> = t.extra_names().iter().collect();
        extras.sort_by_key(|e| e.node);
        for group in extras.chunk_by(|a, b| a.node == b.node) {
            let owner = group[0].node;
            let mut primary = codes[owner.index()];
            // A hardlinked file is never proposed for online-only (cloud placeholders do not
            // take hardlinks; such a file is unexpected): keep it, state unknown.
            if let Some((root, CloudReason::Candidate)) = primary.cloud() {
                primary = VerdictCode::cloud_file(
                    root.unwrap_or(SyncRootIndex::MAX),
                    CloudReason::Unknown,
                );
            }
            let mut keep = primary.keep_rank().map(|r| (r, primary));
            let mut all_rule = primary.rule_index();
            for e in group {
                let mut f = node_path(t, self.input.root, e.parent).folded();
                push_folded(&mut f, &t.names().display(e.name));
                let c = self.name_code(owner, e.parent, &f);
                if let Some(r) = c.keep_rank()
                    && keep.is_none_or(|(k, _)| r < k)
                {
                    keep = Some((r, c));
                }
                all_rule = match (all_rule, c.rule_index()) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    _ => None,
                };
            }
            codes[owner.index()] = if let Some((_, c)) = keep {
                c
            } else if let Some(i) = all_rule {
                VerdictCode::rule(self.rule_verdicts[i], i)
            } else if !t.flags(owner).contains(NodeFlags::IS_DIR) && self.review(owner) {
                VerdictCode::REVIEW_CONDITION
            } else {
                VerdictCode::UNCLASSIFIED
            };
        }
        for (i, f) in t.all_flags().iter().enumerate() {
            if f.contains(NodeFlags::LINK_EXTRA)
                && let Some(owner) = tree.link_owner(NodeId(i as u32))
            {
                codes[i] = codes[owner.index()];
            }
        }
    }
}

/// Classifies every node of a scan tree (see the [module docs](super)).
///
/// `progress` is increased by the number of nodes classified (it ends at about the node
/// count); `cancel` is checked every few thousand nodes.
pub fn classify(
    input: &ClassifyInput<'_>,
    cancel: &CancelToken,
    progress: &AtomicU64,
) -> Result<Classification, ClassifyError> {
    let rules = input.rules.rules();
    if rules.len() > MAX_RULES {
        return Err(ClassifyError::TooManyRules(rules.len()));
    }
    let tree = input.tree;
    let n = tree.len();
    let codes: Vec<AtomicU16> = (0..n).map(|_| AtomicU16::new(0)).collect();
    let rule_verdicts: Vec<Verdict> = rules
        .iter()
        .map(|r| Verdict::of_category(r.category))
        .collect();

    let mut found = Vec::new();
    if n > 0 {
        let worker = Worker {
            input,
            codes: &codes,
            rule_verdicts: rule_verdicts.clone(),
            cancel,
            progress,
        };
        let root_path = input.root.folded();
        let root_ctx = match input.sync_roots.containing(&root_path) {
            Some(i) => {
                found.push((i, tree.root()));
                sync_ctx(input.sync_roots, i)
            }
            None => Ctx::Normal,
        };
        let threshold = (n / (rayon::current_num_threads().max(1) * 16)).max(4096);
        let tasks = worker.split(threshold, root_ctx, &mut found)?;
        let results: Vec<_> = tasks
            .par_iter()
            .map(|task| worker.run(&task.parent_path, task.ctx, &task.nodes))
            .collect::<Result<_, _>>()?;
        found.extend(results.into_iter().flatten());
    }
    cancel_check(cancel)?;

    // Same size and alignment: the in-place collect reuses the allocation.
    let mut codes: Vec<VerdictCode> = codes
        .into_iter()
        .map(|a| VerdictCode(a.into_inner()))
        .collect();
    let fixer = Worker {
        input,
        codes: &[],
        rule_verdicts,
        cancel,
        progress,
    };
    fixer.fix_hardlinks(&mut codes);

    found.sort_unstable();
    found.dedup_by_key(|(r, _)| *r);
    Ok(Classification {
        codes,
        rules: rules.iter().map(RuleInfo::from).collect(),
        sync_roots: input.sync_roots.roots().to_vec(),
        sync_root_nodes: found,
        warnings: input.sync_warnings.to_vec(),
        disabled_rules: input.rules.disabled().len(),
        folder_only: tree.is_folder_only(),
        now: input.now,
    })
}

/// The context inside sync root `i`.
fn sync_ctx(roots: &SyncRoots, i: SyncRootIndex) -> Ctx {
    let r = &roots.roots()[usize::from(i)];
    Ctx::Sync {
        root: i,
        registered: r.registered,
        supported: r.supports_online_only(),
    }
}

fn cancel_check(cancel: &CancelToken) -> Result<(), ClassifyError> {
    if cancel.is_cancelled() {
        Err(ClassifyError::Cancelled)
    } else {
        Ok(())
    }
}
