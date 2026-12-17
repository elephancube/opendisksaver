//! Reusable test doubles for the pipeline: a scriptable file system ([`MockFs`], both
//! [`Revalidator`] and [`FreeSpace`]), a journal with injectable failures ([`FaultyJournal`])
//! and a scan fixture builder ([`TestScan`]). Touches no files except the journal directory
//! given to [`FaultyJournal`].
//!
//! ```
//! use ods_core::pipeline::mock::{MockFs, TestScan};
//! use ods_core::scan::mock::{dir, file};
//!
//! let scan = TestScan::new(dir("", [dir("Users", [dir("Me", [file("a.tmp", 10)])])]));
//! let fs = MockFs::from_scan(&scan.ctx()); // the disk exactly as scanned
//! fs.change(r"Users\Me\a.tmp", |o| o.size = 11); // modified after the scan
//! ```

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::revalidate::{FreeSpace, ObserveError, Observed, Revalidator};
use super::{ActionJournal, RemovedNodes, ScanContext};
use crate::aggregate::{AggregatedTree, SizeMode, aggregate};
use crate::attrs::FileAttrs;
use crate::canon::{CanonicalPath, node_path, node_paths};
use crate::cloud::{CloudFileState, SyncRoot, SyncRoots, cloud_file_state};
use crate::denylist::{Denylist, SystemLocations};
use crate::journal::{
    ActionKind, EndStatus, IntentItem, Journal, JournalError, OperationHandle, Outcome,
    PendingBatch,
};
use crate::model::{FileTime, FsId, NodeFlags, NodeId};
use crate::online_only::mock::MockOnlineOnly;
use crate::online_only::{PinState, PlaceholderCheck, PlaceholderInfo, PlaceholderStatus};
use crate::query::path_of;
use crate::rules::{PathVars, RuleSet, RuleSource};
use crate::scan::mock::{MockNode, MockScanner, mock_volume};
use crate::scan::{CancelToken, ScanProgress, ScanRoot, run_scan};
use crate::settings::ReviewCondition;
use crate::verdict::{Classification, ClassifyInput, classify};

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// MockFs
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct FsState {
    entries: HashMap<String, Result<Observed, ObserveError>>,
    dirs: HashMap<String, Vec<String>>,
    links: HashMap<String, Result<Vec<CanonicalPath>, ObserveError>>,
    volume_gone: bool,
    free: VecDeque<u64>,
    observed: Vec<String>,
}

/// A scriptable in-memory file system. Paths are display paths as built by
/// [`query::path_of`](crate::query::path_of). Unknown paths are [`ObserveError::NotFound`].
#[derive(Default)]
pub struct MockFs {
    st: Mutex<FsState>,
}

impl MockFs {
    /// An empty file system.
    pub fn new() -> Self {
        Self::default()
    }

    /// The file system exactly as `ctx`'s scan saw it: every node with a Unicode path, folder
    /// listings, hardlink names of multi-name files (from the tree), final paths equal to the
    /// nodes' canonical paths. Free space: 1000 bytes.
    pub fn from_scan(ctx: &ScanContext<'_>) -> Self {
        let tree = ctx.tree;
        let t = tree.table();
        let serial = tree.volume().serial;
        let fs = Self::new();
        let mut st = guard(&fs.st);
        st.free.push_back(1000);
        for i in 0..tree.len() {
            let id = NodeId(i as u32);
            let flags = t.flags(id);
            if flags.contains(NodeFlags::FOLDED_FILES) {
                continue;
            }
            let Ok(path) = path_of(tree, id) else {
                continue;
            };
            let is_dir = flags.contains(NodeFlags::IS_DIR);
            let owner = tree.link_owner(id).unwrap_or(id);
            let names = node_paths(t, ctx.root, owner);
            let link_count = t
                .link_count(id)
                .or_else(|| Some(u32::try_from(names.len()).unwrap_or(u32::MAX)));
            let mut attrs = t.attrs(id);
            if is_dir {
                attrs |= FileAttrs::DIRECTORY;
            }
            if !is_dir && link_count.is_some_and(|n| n >= 2) {
                st.links.insert(path.clone(), Ok(names));
            }
            if is_dir {
                let names: Vec<String> = tree
                    .children(id, SizeMode::Allocated)
                    .iter()
                    .map(|&c| t.display_name(c).into_owned())
                    .collect();
                st.dirs.insert(path.clone(), names);
            }
            st.entries.insert(
                path,
                Ok(Observed {
                    attrs,
                    reparse_tag: t.reparse_tag(id),
                    size: if is_dir { 0 } else { t.logical(id) },
                    modified: t.times(id).modified,
                    fs_id: t.fs_id(id).filter(|f| *f != FsId::UNKNOWN),
                    volume_serial: Some(serial),
                    link_count,
                    final_path: Some(node_path(t, ctx.root, id)),
                }),
            );
        }
        drop(st);
        fs
    }

    /// Sets the observation of `path`.
    pub fn set(&self, path: &str, o: Observed) {
        guard(&self.st).entries.insert(path.to_owned(), Ok(o));
    }

    /// Changes the observation of an existing `path`.
    ///
    /// # Panics
    /// If `path` is not an observable entry.
    pub fn change(&self, path: &str, f: impl FnOnce(&mut Observed)) {
        let mut st = guard(&self.st);
        match st.entries.get_mut(path) {
            Some(Ok(o)) => f(o),
            _ => panic!("MockFs::change: no entry {path}"),
        }
    }

    /// Makes observing `path` fail.
    pub fn fail(&self, path: &str, e: ObserveError) {
        guard(&self.st).entries.insert(path.to_owned(), Err(e));
    }

    /// Removes `path` (it becomes `NotFound`; its parent listing is not changed, use
    /// [`Self::set_listing`]).
    pub fn remove(&self, path: &str) {
        guard(&self.st).entries.remove(path);
    }

    /// Sets a folder listing.
    pub fn set_listing(&self, path: &str, names: &[&str]) {
        guard(&self.st).dirs.insert(
            path.to_owned(),
            names.iter().map(|s| (*s).to_owned()).collect(),
        );
    }

    /// Adds a name to a folder listing.
    pub fn add_to_listing(&self, path: &str, name: &str) {
        guard(&self.st)
            .dirs
            .entry(path.to_owned())
            .or_default()
            .push(name.to_owned());
    }

    /// Sets the hardlink names (or the error) reported for `path`.
    pub fn set_hardlink_names(&self, path: &str, names: Result<Vec<CanonicalPath>, ObserveError>) {
        guard(&self.st).links.insert(path.to_owned(), names);
    }

    /// While set, every call fails with [`ObserveError::VolumeGone`].
    pub fn set_volume_gone(&self, gone: bool) {
        guard(&self.st).volume_gone = gone;
    }

    /// Free-space answers in order; the last one repeats.
    pub fn set_free(&self, values: &[u64]) {
        guard(&self.st).free = values.iter().copied().collect();
    }

    /// Paths observed so far, in order.
    pub fn observed_paths(&self) -> Vec<String> {
        guard(&self.st).observed.clone()
    }
}

impl Revalidator for MockFs {
    fn observe(&self, path: &Path) -> Result<Observed, ObserveError> {
        let mut st = guard(&self.st);
        let p = path.to_string_lossy().into_owned();
        st.observed.push(p.clone());
        if st.volume_gone {
            return Err(ObserveError::VolumeGone);
        }
        st.entries
            .get(&p)
            .cloned()
            .unwrap_or(Err(ObserveError::NotFound))
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<String>, ObserveError> {
        let st = guard(&self.st);
        if st.volume_gone {
            return Err(ObserveError::VolumeGone);
        }
        st.dirs
            .get(path.to_string_lossy().as_ref())
            .cloned()
            .ok_or(ObserveError::NotFound)
    }

    fn hardlink_names(&self, path: &Path) -> Result<Vec<CanonicalPath>, ObserveError> {
        let st = guard(&self.st);
        if st.volume_gone {
            return Err(ObserveError::VolumeGone);
        }
        st.links
            .get(path.to_string_lossy().as_ref())
            .cloned()
            .unwrap_or(Err(ObserveError::NotFound))
    }
}

impl FreeSpace for MockFs {
    fn free_bytes(&self, _path: &Path) -> Option<u64> {
        let mut st = guard(&self.st);
        if st.free.len() > 1 {
            st.free.pop_front()
        } else {
            st.free.front().copied()
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Online-only primitives as scanned
// ---------------------------------------------------------------------------------------------

/// A [`MockOnlineOnly`] whose items look exactly as `ctx`'s scan saw them: every file and
/// folder with a Unicode path, observed with its scan attributes, size, last write time,
/// volume serial, final path and file id (a missing scan id becomes `1_000_000 + node`), and
/// the placeholder state its attributes imply ([`cloud_file_state`]): local in sync →
/// unspecified (or unpinned) pin, in sync, all data on disk; pinned → pinned; excluded →
/// excluded; not in sync → not in sync; online-only → no data on disk; unknown with a cloud
/// tag → a placeholder in an unknown pin state, otherwise not a placeholder.
pub fn online_ops_from_scan(ctx: &ScanContext<'_>) -> MockOnlineOnly {
    let tree = ctx.tree;
    let t = tree.table();
    let serial = tree.volume().serial;
    let ops = MockOnlineOnly::new();
    for i in 0..tree.len() {
        let id = NodeId(i as u32);
        let flags = t.flags(id);
        if flags.contains(NodeFlags::FOLDED_FILES) {
            continue;
        }
        let Ok(path) = path_of(tree, id) else {
            continue;
        };
        let is_dir = flags.contains(NodeFlags::IS_DIR);
        let mut attrs = t.attrs(id);
        if is_dir {
            attrs |= FileAttrs::DIRECTORY;
        }
        let tag = t.reparse_tag(id);
        let logical = t.logical(id);
        let fs_id = t
            .fs_id(id)
            .filter(|f| *f != FsId::UNKNOWN)
            .unwrap_or(FsId(1_000_000 + u128::from(id.0)));
        let observed = Observed {
            attrs,
            reparse_tag: tag,
            size: if is_dir { 0 } else { logical },
            modified: t.times(id).modified,
            fs_id: Some(fs_id),
            volume_serial: Some(serial),
            link_count: Some(t.link_count(id).unwrap_or(1)),
            final_path: Some(node_path(t, ctx.root, id)),
        };
        let info = |pin, in_sync, on_disk| {
            PlaceholderStatus::Placeholder(PlaceholderInfo {
                pin,
                in_sync,
                on_disk_bytes: on_disk,
                validated_bytes: on_disk,
            })
        };
        let unpinned = attrs.contains(FileAttrs::UNPINNED);
        let base = if unpinned {
            PinState::Unpinned
        } else {
            PinState::Unspecified
        };
        let placeholder = if !tag.is_cloud() {
            PlaceholderStatus::NotPlaceholder
        } else if is_dir {
            info(base, true, 0)
        } else {
            match cloud_file_state(attrs, tag) {
                CloudFileState::LocalInSync => info(base, true, logical),
                CloudFileState::Pinned => info(PinState::Pinned, true, logical),
                CloudFileState::Excluded => info(PinState::Excluded, true, logical),
                CloudFileState::NotInSync => info(base, false, logical),
                CloudFileState::OnlineOnly => info(base, true, 0),
                CloudFileState::Unknown => info(PinState::Other(9), false, logical),
            }
        };
        let parent = t.parent(id);
        let parent_attrs = if parent.is_some() {
            Some(t.attrs(parent) | FileAttrs::DIRECTORY)
        } else {
            Some(FileAttrs::DIRECTORY)
        };
        ops.add(
            PathBuf::from(path),
            PlaceholderCheck {
                observed,
                placeholder,
                parent_attrs,
            },
        );
    }
    ops
}

// ---------------------------------------------------------------------------------------------
// FaultyJournal
// ---------------------------------------------------------------------------------------------

/// A protocol step at which [`FaultyJournal`] fails (with an I/O error, writing nothing).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalFault {
    /// `begin`.
    Begin,
    /// The `nth` (0-based) `write_intents` call.
    Intents(usize),
    /// The `nth` (0-based) `write_results` call.
    Results(usize),
    /// `end`.
    End,
    /// The `nth` (0-based) `hardlink_step` call.
    HardlinkStep(usize),
}

/// A real [`Journal`] that fails at chosen steps.
pub struct FaultyJournal {
    inner: Mutex<Journal>,
    faults: Mutex<Vec<JournalFault>>,
    intents: AtomicUsize,
    results: AtomicUsize,
    steps: AtomicUsize,
}

impl FaultyJournal {
    /// Wraps `journal`; no faults until [`Self::fail_at`].
    pub fn new(journal: Journal) -> Self {
        Self {
            inner: Mutex::new(journal),
            faults: Mutex::new(Vec::new()),
            intents: AtomicUsize::new(0),
            results: AtomicUsize::new(0),
            steps: AtomicUsize::new(0),
        }
    }

    /// Adds a fault.
    pub fn fail_at(&self, f: JournalFault) {
        guard(&self.faults).push(f);
    }

    /// The wrapped journal.
    pub fn journal(&self) -> MutexGuard<'_, Journal> {
        guard(&self.inner)
    }

    fn faulty(&self, f: JournalFault) -> Result<(), JournalError> {
        if guard(&self.faults).contains(&f) {
            Err(JournalError::Io(std::io::Error::other("injected fault")))
        } else {
            Ok(())
        }
    }
}

impl ActionJournal for FaultyJournal {
    fn begin(&self, kind: ActionKind, dry_run: bool) -> Result<OperationHandle, JournalError> {
        self.faulty(JournalFault::Begin)?;
        guard(&self.inner).begin_operation(kind, dry_run)
    }

    fn write_intents(
        &self,
        op: &mut OperationHandle,
        items: Vec<IntentItem>,
    ) -> Result<PendingBatch, JournalError> {
        let n = self.intents.fetch_add(1, Ordering::SeqCst);
        self.faulty(JournalFault::Intents(n))?;
        guard(&self.inner).write_intents(op, items)
    }

    fn write_results(
        &self,
        op: &mut OperationHandle,
        batch: PendingBatch,
        outcomes: Vec<Outcome>,
    ) -> Result<(), JournalError> {
        let n = self.results.fetch_add(1, Ordering::SeqCst);
        self.faulty(JournalFault::Results(n))?;
        guard(&self.inner).write_results(op, batch, outcomes)
    }

    fn end(&self, op: OperationHandle, status: EndStatus) -> Result<(), JournalError> {
        self.faulty(JournalFault::End)?;
        guard(&self.inner).end_operation(op, status)
    }

    fn hardlink_step(
        &self,
        op: &OperationHandle,
        item: u32,
        step: crate::hardlink::HardlinkStep,
    ) -> Result<(), JournalError> {
        let n = self.steps.fetch_add(1, Ordering::SeqCst);
        self.faulty(JournalFault::HardlinkStep(n))?;
        guard(&self.inner).record_hardlink_step(op, item, step)
    }

    fn hardlink_recovery(
        &self,
        op: &crate::journal::OperationId,
        item: u32,
        state: &crate::hardlink::RecoveryState,
    ) -> Result<(), JournalError> {
        guard(&self.inner).record_hardlink_recovery(op, item, state)
    }
}

// ---------------------------------------------------------------------------------------------
// TestScan
// ---------------------------------------------------------------------------------------------

/// Volume key of [`TestScan`] trees (the boot volume of [`TestScan::locations`]).
pub const TEST_VOLUME: &str = "{c0000000-0000-0000-0000-00000000000c}";

/// "Now" used for the review condition of [`TestScan`] (2026-01-01).
pub const TEST_NOW: FileTime = 134_116_992_000_000_000;

/// Rules of [`TestScan::new`]: `**/node_modules/**` and `**/*.tmp` are `SafeToDelete`,
/// `**/*.dmp` is `Review`.
pub const TEST_RULES: &str = r#"
schema_version = 1

[[rule]]
id = "t.nm"
pattern = "**/node_modules/**"
category = "SafeToDelete"
risk = "low"
regenerable = true
description = { en = "npm packages" }

[[rule]]
id = "t.tmp"
pattern = "**/*.tmp"
category = "SafeToDelete"
risk = "low"
regenerable = true
description = { en = "Temporary files" }

[[rule]]
id = "t.dump"
pattern = "**/*.dmp"
category = "Review"
risk = "medium"
regenerable = false
description = { en = "Crash dumps" }
"#;

struct NoVars;

impl PathVars for NoVars {
    fn resolve(&self, _name: &str) -> Option<CanonicalPath> {
        None
    }
}

/// A classified mock scan with everything a [`ScanContext`] needs. The root is the volume
/// root of [`TEST_VOLUME`] named `""`, so display paths look like `Users\Me\a.tmp`.
pub struct TestScan {
    /// Aggregated tree.
    pub tree: AggregatedTree,
    /// Verdicts.
    pub classification: Classification,
    /// Canonical root.
    pub root: CanonicalPath,
    /// Denylist of [`TestScan::locations`].
    pub denylist: Denylist,
    /// Sync roots.
    pub sync_roots: SyncRoots,
    /// Removed nodes.
    pub removed: RemovedNodes,
}

impl TestScan {
    /// Canonical path on [`TEST_VOLUME`].
    pub fn path(rel: &str) -> CanonicalPath {
        CanonicalPath::new(TEST_VOLUME, rel)
    }

    /// System locations: `Windows`, `Program Files`, `ProgramData`, profiles under `Users`
    /// with the current user `Users/Me` and another user `Users/Other`.
    pub fn locations() -> SystemLocations {
        let c = Self::path;
        SystemLocations {
            windows: Some(c("Windows")),
            program_files: Some(c("Program Files")),
            program_files_x86: Some(c("Program Files (x86)")),
            additional_program_files: vec![],
            program_data: Some(c("ProgramData")),
            user_profiles_root: Some(c("Users")),
            current_profile: Some(c("Users/Me")),
            other_profiles: Some(vec![c("Users/Other")]),
            local_app_data: Some(c("Users/Me/AppData/Local")),
            roaming_app_data: Some(c("Users/Me/AppData/Roaming")),
            user_temp: Some(c("Users/Me/AppData/Local/Temp")),
        }
    }

    /// NTFS (stable ids), [`TEST_RULES`], no sync folders.
    pub fn new(tree: MockNode) -> Self {
        Self::with(tree, true, Vec::new(), TEST_RULES)
    }

    /// Full control: stable ids, sync roots and rule TOML.
    ///
    /// # Panics
    /// If the scan or the rules fail.
    pub fn with(tree: MockNode, stable: bool, sync: Vec<SyncRoot>, rules: &str) -> Self {
        Self::build(tree, stable, sync, rules, &Self::locations(), &[])
    }

    /// Full control including the system locations of the denylist and sync-folder
    /// discovery warnings.
    ///
    /// # Panics
    /// If the scan or the rules fail.
    pub fn build(
        tree: MockNode,
        stable: bool,
        sync: Vec<SyncRoot>,
        rules: &str,
        locations: &SystemLocations,
        sync_warnings: &[crate::cloud::DiscoveryWarning],
    ) -> Self {
        let raw = run_scan(
            &MockScanner::new(mock_volume(stable), tree),
            &ScanRoot::new("/"),
            &ScanProgress::new(),
            &CancelToken::new(),
        )
        .expect("mock scan");
        let tree = aggregate(raw);
        let root = Self::path("");
        let denylist = Denylist::new(locations);
        let sync_roots = SyncRoots::new(sync);
        let rules = RuleSet::from_sources(
            &[RuleSource {
                name: "test.toml",
                text: rules,
            }],
            &NoVars,
        )
        .expect("test rules");
        let classification = classify(
            &ClassifyInput {
                tree: &tree,
                root: &root,
                denylist: &denylist,
                sync_roots: &sync_roots,
                sync_warnings,
                rules: &rules,
                review: ReviewCondition::default(),
                now: TEST_NOW,
            },
            &CancelToken::new(),
            &AtomicU64::new(0),
        )
        .expect("classify");
        Self {
            tree,
            classification,
            root,
            denylist,
            sync_roots,
            removed: RemovedNodes::new(),
        }
    }

    /// The pipeline context.
    pub fn ctx(&self) -> ScanContext<'_> {
        ScanContext {
            tree: &self.tree,
            classification: &self.classification,
            root: &self.root,
            denylist: &self.denylist,
            sync_roots: &self.sync_roots,
            removed: &self.removed,
        }
    }

    /// Node at a `/`-separated path below the root.
    ///
    /// # Panics
    /// If there is no such node.
    pub fn find(&self, path: &str) -> NodeId {
        let t = &self.tree;
        let mut cur = t.root();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            cur = *t
                .children(cur, SizeMode::Allocated)
                .iter()
                .find(|&&c| t.table().name_bytes(c) == part.as_bytes())
                .unwrap_or_else(|| panic!("{path}: no {part}"));
        }
        cur
    }
}
