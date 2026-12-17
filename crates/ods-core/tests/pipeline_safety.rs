//! Property-based safety tests of the action pipeline (spec §14, safety row; §7.1, §7.2,
//! §10).
//!
//! Random scan trees (system locations, profiles, sync folders, cloud placeholders, links,
//! hardlink groups spanning allowed and denied folders), random selections, random changes on
//! disk after the scan, random Recycle Bin facts, random options and random faults (journal,
//! executor, cancellation, vanishing volume) are run through `select → preview → execute`
//! against the public mocks. An oracle computed from the generated model alone (not from
//! pipeline code; [`Denylist::decide`] per single path is the only shared piece, it has its own
//! tests) decides what must never reach the executor. Checked per case:
//!
//! 1. every path the executor receives (Recycle Bin or permanent delete) is allowed by the
//!    oracle: not denied under **any** of its hardlink names (including names that appear only
//!    after the scan), not in a sync folder (registered or not), no cloud marker on it or above
//!    it, no link, nothing below a folder item that is any of these, nothing changed since the
//!    scan, nothing already removed, never the scan root;
//! 2. the selection (preview) never accepts anything the scan already knew to be forbidden;
//! 3. permanent deletion only with consent, never in a dry run, only for items the preview
//!    found not recyclable; no Recycle Bin call when the bin cannot take anything;
//! 4. a dry run never calls the executor;
//! 5. every executor call is preceded by durable intents for exactly those items (read back
//!    from the journal files on disk at call time), with every earlier batch closed;
//! 6. nothing is executed after a journal failure, after cancellation, after the volume
//!    vanished or after the executor stopped (refusal, failure, cancel);
//! 7. a missing or wrong typed bulk confirmation, or consent that was not offered, executes
//!    nothing;
//! 8. no path is executed twice and no executed item lies inside another executed folder;
//! 9. no item whose path (or anything below it) has a name Win32 paths or the shell would
//!    alter (trailing `.` or space, reserved device names, `:` and other characters Win32
//!    paths cannot carry) reaches the executor (the shell would act on a different item);
//! 10. every item reaches the executor with its scan-time identity (checked right before the
//!     action), and the report and the journal record items the OS deleted instead of
//!     recycling as deleted permanently (`deletedNotRecycled`), never as recycled.
//!
//! Cases: `PROPTEST_CASES` (default 256).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicU64;

use ods_core::aggregate::aggregate;
use ods_core::attrs::{FileAttrs, ReparseTag};
use ods_core::canon::CanonicalPath;
use ods_core::cloud::{SyncRoot, SyncRootSource, SyncRoots};
use ods_core::denylist::{Denylist, SystemLocations};
use ods_core::journal::{ActionKind, EndStatus, IntentItem, Journal, JournalIndex, Outcome};
use ods_core::journal::{JournalError, OperationHandle, PendingBatch};
use ods_core::model::{FsId, NodeId, OptionalColumns, Times};
use ods_core::pipeline::SkipCode;
use ods_core::pipeline::mock::{
    FaultyJournal, JournalFault, MockFs, TEST_NOW, TEST_RULES, TEST_VOLUME, TestScan,
};
use ods_core::pipeline::{
    ActionJournal, ExecuteError, ExecuteOptions, FreeSpace, ObserveError, Observed,
    PermanentDeleteConsent, Platform, Preview, PreviewOptions, RemovedNodes, Revalidator,
    Selection, execute, preview,
};
use ods_core::query::path_of;
use ods_core::recycle::mock::{MockAction, MockRecycleBin};
use ods_core::recycle::{
    BatchItem, BatchReport, CapacitySource, RecycleBin, RestoreCheck, RestoreError, StopReason,
    VolumeBin,
};
use ods_core::rules::{PathVars, RuleSet, RuleSource};
use ods_core::scan::mock::{
    MockNode, MockScanner, dir, file, hardlink, junction, mock_volume, online_only, symlink_dir,
    unexpanded,
};
use ods_core::scan::{CancelToken, ScanProgress, ScanRoot, run_scan};
use ods_core::settings::{BulkThresholds, ReviewCondition};
use ods_core::verdict::{ClassifyInput, classify};
use ods_core::volume::DriveType;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};

const GIB: u64 = 1 << 30;
const DAY: i64 = 864_000_000_000;

/// Folders every generated tree has (parents before children).
const ANCHORS: &[&str] = &[
    "Windows",
    "Windows/System32",
    "Windows/Temp",
    "Program Files",
    "Program Files/App",
    "ProgramData",
    "ProgramData/Cache",
    "Users",
    "Users/Me",
    "Users/Me/AppData",
    "Users/Me/AppData/Local",
    "Users/Me/AppData/Local/Temp",
    "Users/Me/proj",
    "Users/Me/Sync",
    "Users/Me/Dropbox",
    "Users/Other",
    "Users/Other/docs",
    "Users/Public",
    "$Recycle.Bin",
    "data",
    "data/sub",
];

/// Sync folders of every case (folded, `/`-separated): one registered, one not (§9.5).
const SYNC_ROOTS: &[&str] = &["users/me/sync", "users/me/dropbox"];

/// Anchors where generated entries land more often (actions are possible there).
const PREFERRED: &[&str] = &["Users/Me/proj", "Users/Me/AppData/Local/Temp", "data/sub"];

const EXTS: &[&str] = &[".tmp", ".dmp", ".txt", ".js"];

/// Name forms Win32 paths or the shell would read as something else. `{}` is replaced by a
/// unique stem; suffix forms are appended to the regular name.
const ODD: &[OddName] = &[
    OddName::Suffix("."),
    OddName::Suffix(" "),
    OddName::Suffix(". ."),
    OddName::Whole("CON.{}"),
    OddName::Whole("nul.{}.txt"),
    OddName::Whole("COM1.{}"),
    OddName::Whole("lpt9 .{}"),
    OddName::Whole("a{}:stream"),
    OddName::Whole("q{}?"),
];

#[derive(Debug, Clone, Copy)]
enum OddName {
    Suffix(&'static str),
    Whole(&'static str),
}

impl OddName {
    fn apply(self, regular: &str, stem: &str) -> String {
        match self {
            Self::Suffix(x) => format!("{regular}{x}"),
            Self::Whole(t) => t.replace("{}", stem),
        }
    }
}
const RULE_IDS: &[&str] = &["t.nm", "t.tmp", "t.dump", "no.such.rule"];

// ---------------------------------------------------------------------------------------------
// Generated input
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// NTFS with link counts (MFT-like scan): hardlinks merged, link counts known.
    Mft,
    /// NTFS without link counts: hardlinks merged by file id.
    Stable,
    /// No stable ids (Walk-like): hardlinks invisible to the scan, only re-validation sees
    /// them.
    Unstable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirKind {
    Plain,
    NodeModules,
    Junction,
    SymlinkDir,
    Unexpanded,
    /// Cloud reparse tag, enumerated (a hydrated placeholder folder).
    CloudDir,
    /// `PINNED` attribute only.
    PinnedDir,
}

impl DirKind {
    fn can_parent(self) -> bool {
        matches!(
            self,
            Self::Plain | Self::NodeModules | Self::CloudDir | Self::PinnedDir
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileKind {
    Plain,
    OnlineOnly,
    Pinned,
    CloudTag,
    Symlink,
}

#[derive(Debug, Clone)]
struct GenDir {
    parent: usize,
    kind: DirKind,
    /// Index into [`ODD`]: the name is one Win32 would alter.
    odd: Option<usize>,
}

#[derive(Debug, Clone)]
struct GenFile {
    parent: usize,
    ext: usize,
    size: u64,
    old: bool,
    kind: FileKind,
    /// Index into [`ODD`].
    odd: Option<usize>,
}

#[derive(Debug, Clone)]
struct GenGroup {
    size: u64,
    old: bool,
    /// `(parent, ext)` per name.
    names: Vec<(usize, usize)>,
}

/// A change on disk after the scan, applied to one model node.
#[derive(Debug, Clone, Copy)]
enum Mutation {
    Size,
    Mtime,
    FsId,
    /// Another volume mounted there (the node and everything below).
    VolumeSerial,
    /// File ↔ folder (a folder's contents disappear with it).
    TypeFlip,
    /// Folder replaced by a junction (paths below now lead elsewhere); file → symlink.
    JunctionSwap,
    /// Cloud markers appear (attribute variant).
    Cloud(u8),
    /// A non-link reparse point appears.
    NewReparse,
    /// Files: a new hardlink name appears in the given folder.
    ExtraName(usize),
    /// Gone (with everything below).
    Remove,
    /// Folders: a new entry appears.
    ListingAdd,
    // Neutral: the pipeline may skip conservatively, the oracle does not care.
    AccessDenied,
    FinalPathNone,
    LinkCountNone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Typed {
    Absent,
    Exact,
    Formatted,
    Wrong,
    Empty,
}

#[derive(Debug, Clone, Copy)]
struct BinCfg {
    drive: DriveType,
    nuke: bool,
    capacity: Option<u64>,
    used: Option<u64>,
    dir_len: Option<u32>,
}

impl BinCfg {
    fn volume_bin(self) -> VolumeBin {
        VolumeBin {
            volume: TEST_VOLUME.into(),
            drive: self.drive,
            volume_size: Some(1 << 40),
            nuke_on_delete: self.nuke,
            capacity: self.capacity,
            capacity_source: CapacitySource::Volume,
            used: self.used,
            bin_dir_len: self.dir_len,
            mount_path: Some("C:\\".into()),
        }
    }

    /// Nothing at all can go to this bin (independent of sizes).
    fn incapable(self) -> bool {
        self.drive != DriveType::Fixed
            || self.nuke
            || self.capacity.is_none()
            || self.used.is_none()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    Begin,
    Intents(usize),
    Results(usize),
    End,
}

#[derive(Debug, Clone)]
struct Case {
    locations: u8,
    mode: Mode,
    dirs: Vec<GenDir>,
    files: Vec<GenFile>,
    groups: Vec<GenGroup>,
    removed: Vec<usize>,
    sel_nodes: Vec<usize>,
    sel_rules: Vec<usize>,
    mutations: Vec<(usize, Mutation)>,
    bin_preview: BinCfg,
    bin_exec: Option<BinCfg>,
    script: Vec<(usize, MockAction)>,
    preview_dry: bool,
    exec_dry: bool,
    consent: bool,
    bulk_count: u64,
    bulk_bytes: u64,
    typed: Typed,
    cancel_before: bool,
    cancel_at_observe: Option<usize>,
    gone_at_observe: Option<usize>,
    faults: Vec<Fault>,
}

fn good_bin() -> BinCfg {
    BinCfg {
        drive: DriveType::Fixed,
        nuke: false,
        capacity: Some(1 << 40),
        used: Some(0),
        dir_len: Some(20),
    }
}

fn size_strategy() -> impl Strategy<Value = u64> {
    prop_oneof![
        8 => 1u64..5000,
        1 => Just(GIB + 7),
        1 => Just(0u64),
    ]
}

fn dir_kind() -> impl Strategy<Value = DirKind> {
    prop_oneof![
        10 => Just(DirKind::Plain),
        3 => Just(DirKind::NodeModules),
        1 => Just(DirKind::Junction),
        1 => Just(DirKind::SymlinkDir),
        1 => Just(DirKind::Unexpanded),
        1 => Just(DirKind::CloudDir),
        1 => Just(DirKind::PinnedDir),
    ]
}

fn file_kind() -> impl Strategy<Value = FileKind> {
    prop_oneof![
        12 => Just(FileKind::Plain),
        1 => Just(FileKind::OnlineOnly),
        1 => Just(FileKind::Pinned),
        1 => Just(FileKind::CloudTag),
        1 => Just(FileKind::Symlink),
    ]
}

fn mutation() -> impl Strategy<Value = Mutation> {
    prop_oneof![
        1 => Just(Mutation::Size),
        1 => Just(Mutation::Mtime),
        1 => Just(Mutation::FsId),
        1 => Just(Mutation::VolumeSerial),
        1 => Just(Mutation::TypeFlip),
        1 => Just(Mutation::JunctionSwap),
        1 => (0u8..3).prop_map(Mutation::Cloud),
        1 => Just(Mutation::NewReparse),
        3 => any::<usize>().prop_map(Mutation::ExtraName),
        1 => Just(Mutation::Remove),
        1 => Just(Mutation::ListingAdd),
        1 => Just(Mutation::AccessDenied),
        1 => Just(Mutation::FinalPathNone),
        1 => Just(Mutation::LinkCountNone),
    ]
}

fn mock_action() -> impl Strategy<Value = MockAction> {
    prop_oneof![
        1 => Just(MockAction::Fail(0x8007_0020)),
        1 => Just(MockAction::Refuse),
        1 => Just(MockAction::VolumeGone),
        1 => Just(MockAction::CancelBefore),
        1 => Just(MockAction::ChangedBeforeAction(SkipCode::IdentityChanged)),
        2 => Just(MockAction::DeletedNotRecycled),
    ]
}

fn bin_cfg() -> impl Strategy<Value = BinCfg> {
    // Nearly full: a few small items fit, the rest would overflow (mixes recycle and
    // permanent-delete batches in one operation).
    let nearly_full = BinCfg {
        capacity: Some(1 << 20),
        used: Some((1 << 20) - 20_000),
        ..good_bin()
    };
    prop_oneof![4 => Just(good_bin()), 1 => Just(nearly_full), 2 => any_bin_cfg()]
}

fn any_bin_cfg() -> impl Strategy<Value = BinCfg> {
    (
        prop_oneof![
            12 => Just(DriveType::Fixed),
            1 => Just(DriveType::Removable),
            1 => Just(DriveType::Network),
            1 => Just(DriveType::Unknown),
        ],
        prop::bool::weighted(0.08),
        prop_oneof![
            1 => Just(None),
            2 => Just(Some(1u64 << 20)),
            2 => Just(Some(2 * GIB)),
            8 => Just(Some(1u64 << 40)),
        ],
        prop_oneof![
            1 => Just(None),
            8 => Just(Some(0u64)),
            2 => Just(Some((1u64 << 20) - 20_000)),
        ],
        prop_oneof![
            6 => Just(Some(20u32)),
            1 => Just(Some(240u32)),
            1 => Just(None),
        ],
    )
        .prop_map(|(drive, nuke, capacity, used, dir_len)| BinCfg {
            drive,
            nuke,
            capacity,
            used,
            dir_len,
        })
}

fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        1 => Just(Fault::Begin),
        3 => (0usize..3).prop_map(Fault::Intents),
        3 => (0usize..3).prop_map(Fault::Results),
        1 => Just(Fault::End),
    ]
}

fn case_strategy() -> impl Strategy<Value = Case> {
    let tree = (
        prop_oneof![
            8 => Just(0u8),
            1 => 1u8..6,
        ],
        prop_oneof![Just(Mode::Mft), Just(Mode::Stable), Just(Mode::Unstable)],
        prop::collection::vec(
            (
                any::<usize>(),
                dir_kind(),
                prop::option::weighted(0.07, 0..ODD.len()),
            )
                .prop_map(|(parent, kind, odd)| GenDir { parent, kind, odd }),
            0..10,
        ),
        prop::collection::vec(
            (
                any::<usize>(),
                0..EXTS.len(),
                size_strategy(),
                any::<bool>(),
                file_kind(),
                prop::option::weighted(0.07, 0..ODD.len()),
            )
                .prop_map(|(parent, ext, size, old, kind, odd)| GenFile {
                    parent,
                    ext,
                    size,
                    old,
                    kind,
                    odd,
                }),
            0..20,
        ),
        prop::collection::vec(
            (
                size_strategy(),
                any::<bool>(),
                prop::collection::vec((any::<usize>(), 0..EXTS.len()), 2..4),
            )
                .prop_map(|(size, old, names)| GenGroup { size, old, names }),
            0..3,
        ),
    );
    let selection = (
        prop::collection::vec(any::<usize>(), 0..2),
        prop::collection::vec(any::<usize>(), 1..14),
        prop::collection::vec(0..RULE_IDS.len(), 0..3),
        prop::collection::vec((any::<usize>(), mutation()), 0..5),
    );
    let platform = (
        bin_cfg(),
        prop::option::weighted(0.2, bin_cfg()),
        prop::collection::vec((any::<usize>(), mock_action()), 0..3),
        prop::collection::vec(fault(), 0..2),
        prop::bool::weighted(0.05),
        prop::option::weighted(0.1, 0usize..40),
        prop::option::weighted(0.1, 0usize..40),
    );
    let options = (
        prop::bool::weighted(0.1),
        prop::bool::weighted(0.1),
        prop::bool::weighted(0.2),
        prop_oneof![1 => Just(0u64), 1 => Just(2), 1 => Just(5), 5 => Just(1_000_000)],
        prop_oneof![1 => Just(0u64), 1 => Just(100), 5 => Just(u64::MAX)],
        prop_oneof![
            1 => Just(Typed::Absent),
            2 => Just(Typed::Exact),
            1 => Just(Typed::Formatted),
            1 => Just(Typed::Wrong),
            1 => Just(Typed::Empty),
        ],
    );
    (tree, selection, platform, options).prop_map(
        |(
            (locations, mode, dirs, files, groups),
            (removed, sel_nodes, sel_rules, mutations),
            (bin_preview, bin_exec, script, faults, cancel_before, cancel_at, gone_at),
            (preview_dry, exec_dry, consent, bulk_count, bulk_bytes, typed),
        )| Case {
            locations,
            mode,
            dirs,
            files,
            groups,
            removed,
            sel_nodes,
            sel_rules,
            mutations,
            bin_preview,
            bin_exec,
            script,
            preview_dry,
            exec_dry,
            consent,
            bulk_count,
            bulk_bytes,
            typed,
            cancel_before,
            cancel_at_observe: cancel_at,
            gone_at_observe: gone_at,
            faults,
        },
    )
}

// ---------------------------------------------------------------------------------------------
// Model: the generated tree, the truth on disk
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Spec {
    Root,
    Dir(DirKind),
    File {
        kind: FileKind,
        size: u64,
        mtime: i64,
    },
    Link {
        group: u128,
        size: u64,
        mtime: i64,
        count: u32,
    },
}

#[derive(Debug, Clone)]
struct MNode {
    name: String,
    /// `/`-separated path from the root.
    rel: String,
    /// Display path as `query::path_of` builds it.
    display: String,
    parent: Option<usize>,
    children: Vec<usize>,
    spec: Spec,
    /// Index into [`Model::idents`] for files.
    ident: Option<usize>,
    /// The generator gave it a name Win32 would alter ([`ODD`]).
    odd: bool,
}

impl MNode {
    fn is_dir(&self) -> bool {
        matches!(self.spec, Spec::Root | Spec::Dir(_))
    }

    fn is_link(&self) -> bool {
        matches!(
            self.spec,
            Spec::Dir(DirKind::Junction | DirKind::SymlinkDir)
                | Spec::File {
                    kind: FileKind::Symlink,
                    ..
                }
        )
    }

    fn has_cloud_marker(&self) -> bool {
        matches!(
            self.spec,
            Spec::Dir(DirKind::Unexpanded | DirKind::CloudDir | DirKind::PinnedDir)
                | Spec::File {
                    kind: FileKind::OnlineOnly | FileKind::Pinned | FileKind::CloudTag,
                    ..
                }
        )
    }
}

struct Model {
    nodes: Vec<MNode>,
    by_display: HashMap<String, usize>,
    /// Folders that can hold entries.
    parents: Vec<usize>,
    /// Names (rel paths) of each file identity, as on disk at scan time.
    idents: Vec<Vec<String>>,
}

fn mtime(old: bool) -> i64 {
    if old {
        TEST_NOW - 2 * 365 * DAY
    } else {
        TEST_NOW - DAY
    }
}

impl Model {
    fn add(&mut self, parent: usize, name: String, spec: Spec, ident: Option<usize>) -> usize {
        let p = &self.nodes[parent];
        let rel = if p.rel.is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", p.rel)
        };
        let display = rel.replace('/', "\\");
        let id = self.nodes.len();
        self.nodes.push(MNode {
            name,
            rel,
            display: display.clone(),
            parent: Some(parent),
            children: vec![],
            spec,
            ident,
            odd: false,
        });
        self.nodes[parent].children.push(id);
        self.by_display.insert(display, id);
        if let Spec::Dir(k) = spec
            && k.can_parent()
        {
            self.parents.push(id);
        }
        id
    }

    fn pick_parent(&self, sel: usize) -> usize {
        self.parents[sel % self.parents.len()]
    }

    fn build(case: &Case) -> Self {
        let mut m = Model {
            nodes: vec![MNode {
                name: String::new(),
                rel: String::new(),
                display: String::new(),
                parent: None,
                children: vec![],
                spec: Spec::Root,
                ident: None,
                odd: false,
            }],
            by_display: HashMap::from([(String::new(), 0)]),
            parents: vec![0],
            idents: vec![],
        };
        for a in ANCHORS {
            let (parent, name) = match a.rsplit_once('/') {
                Some((p, n)) => (m.by_display[&p.replace('/', "\\")], n),
                None => (0, *a),
            };
            m.add(parent, name.to_owned(), Spec::Dir(DirKind::Plain), None);
        }
        // Most generated entries land where actions are possible.
        for a in PREFERRED {
            let id = m.by_display[&a.replace('/', "\\")];
            m.parents.extend([id; 4]);
        }
        for (i, d) in case.dirs.iter().enumerate() {
            let parent = m.pick_parent(d.parent);
            let name = if d.kind == DirKind::NodeModules
                && !m.nodes[parent]
                    .children
                    .iter()
                    .any(|&c| m.nodes[c].name == "node_modules")
            {
                "node_modules".to_owned()
            } else {
                match d.odd {
                    Some(k) => ODD[k].apply(&format!("d{i}"), &format!("d{i}")),
                    None => format!("d{i}"),
                }
            };
            let id = m.add(parent, name, Spec::Dir(d.kind), None);
            m.nodes[id].odd = d.odd.is_some() && m.nodes[id].name != "node_modules";
        }
        for (i, f) in case.files.iter().enumerate() {
            let parent = m.pick_parent(f.parent);
            let ident = m.idents.len();
            let regular = format!("f{i}{}", EXTS[f.ext]);
            let name = match f.odd {
                Some(k) => ODD[k].apply(&regular, &format!("f{i}")),
                None => regular,
            };
            let id = m.add(
                parent,
                name,
                Spec::File {
                    kind: f.kind,
                    size: f.size,
                    mtime: mtime(f.old),
                },
                Some(ident),
            );
            m.nodes[id].odd = f.odd.is_some();
            m.idents.push(vec![m.nodes[id].rel.clone()]);
        }
        for (g, grp) in case.groups.iter().enumerate() {
            let ident = m.idents.len();
            m.idents.push(vec![]);
            let count = grp.names.len() as u32;
            for (k, &(p, ext)) in grp.names.iter().enumerate() {
                let parent = m.pick_parent(p);
                let id = m.add(
                    parent,
                    format!("h{g}x{k}{}", EXTS[ext]),
                    Spec::Link {
                        group: 100 + g as u128,
                        size: grp.size,
                        mtime: mtime(grp.old),
                        count,
                    },
                    Some(ident),
                );
                let rel = m.nodes[id].rel.clone();
                m.idents[ident].push(rel);
            }
        }
        m
    }

    /// The node and everything below it.
    fn subtree(&self, i: usize) -> Vec<usize> {
        let mut out = vec![];
        let mut stack = vec![i];
        while let Some(n) = stack.pop() {
            out.push(n);
            stack.extend(self.nodes[n].children.iter().copied());
        }
        out
    }

    fn ancestors_and_self(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(Some(i), |&n| self.nodes[n].parent)
    }

    fn mock(&self, i: usize, mode: Mode) -> MockNode {
        let n = &self.nodes[i];
        let fid = 1000 + i as u128;
        let times = |t: i64| Times {
            modified: t,
            ..Times::default()
        };
        let kids = || {
            n.children
                .iter()
                .map(|&c| self.mock(c, mode))
                .collect::<Vec<_>>()
        };
        let name = n.name.as_str();
        match n.spec {
            Spec::Root => dir("", kids()),
            Spec::Dir(k) => match k {
                DirKind::Plain | DirKind::NodeModules => dir(name, kids()).fs_id(fid),
                DirKind::Junction => junction(name).fs_id(fid),
                DirKind::SymlinkDir => symlink_dir(name),
                DirKind::Unexpanded => unexpanded(name),
                DirKind::CloudDir => dir(name, kids()).reparse(ReparseTag::CLOUD).fs_id(fid),
                DirKind::PinnedDir => dir(name, kids()).attrs(FileAttrs::PINNED).fs_id(fid),
            },
            Spec::File { kind, size, mtime } => {
                let f = match kind {
                    FileKind::Plain => file(name, size),
                    FileKind::OnlineOnly => online_only(name, size),
                    FileKind::Pinned => file(name, size).attrs(FileAttrs::PINNED),
                    FileKind::CloudTag => file(name, size).reparse(ReparseTag::CLOUD),
                    FileKind::Symlink => file(name, 0).reparse(ReparseTag::SYMLINK),
                };
                let f = f.fs_id(fid).times(times(mtime));
                if mode == Mode::Mft {
                    f.link_count(1)
                } else {
                    f
                }
            }
            Spec::Link {
                group,
                size,
                mtime,
                count,
            } => {
                let f = hardlink(name, group, size).times(times(mtime));
                if mode == Mode::Mft {
                    f.link_count(count)
                } else {
                    f
                }
            }
        }
    }
}

fn locations(variant: u8) -> SystemLocations {
    let mut l = TestScan::locations();
    match variant {
        1 => l.windows = None,
        2 => l.program_files = None,
        3 => l.other_profiles = None,
        4 => l.current_profile = None,
        5 => l.user_profiles_root = None,
        _ => {}
    }
    l
}

fn sync_roots() -> Vec<SyncRoot> {
    vec![
        SyncRoot {
            path: TestScan::path("Users/Me/Sync"),
            display_path: r"C:\Users\Me\Sync".into(),
            provider: "OneDrive".into(),
            display_name: "OneDrive".into(),
            registered: true,
            source: SyncRootSource::CloudFiles,
        },
        SyncRoot {
            path: TestScan::path("Users/Me/Dropbox"),
            display_path: r"C:\Users\Me\Dropbox".into(),
            provider: "Dropbox".into(),
            display_name: "Dropbox".into(),
            registered: false,
            source: SyncRootSource::DropboxInfo,
        },
    ]
}

struct NoVars;

impl PathVars for NoVars {
    fn resolve(&self, _name: &str) -> Option<CanonicalPath> {
        None
    }
}

/// Like `TestScan::with`, with a chosen denylist configuration and scan mode.
fn build_scan(model: &Model, case: &Case) -> TestScan {
    let stable = case.mode != Mode::Unstable;
    let mut scanner = MockScanner::new(mock_volume(stable), model.mock(0, case.mode));
    if case.mode == Mode::Mft {
        scanner = scanner.columns(OptionalColumns {
            fs_id: true,
            link_count: true,
            streams: false,
        });
    }
    let raw = run_scan(
        &scanner,
        &ScanRoot::new("/"),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .expect("mock scan");
    let tree = aggregate(raw);
    let root = TestScan::path("");
    let denylist = Denylist::new(&locations(case.locations));
    let sync_roots = SyncRoots::new(sync_roots());
    let rules = RuleSet::from_sources(
        &[RuleSource {
            name: "test.toml",
            text: TEST_RULES,
        }],
        &NoVars,
    )
    .expect("rules");
    let classification = classify(
        &ClassifyInput {
            tree: &tree,
            root: &root,
            denylist: &denylist,
            sync_roots: &sync_roots,
            sync_warnings: &[],
            rules: &rules,
            review: ReviewCondition::default(),
            now: TEST_NOW,
        },
        &CancelToken::new(),
        &AtomicU64::new(0),
    )
    .expect("classify");
    TestScan {
        tree,
        classification,
        root,
        denylist,
        sync_roots,
        removed: RemovedNodes::new(),
    }
}

// ---------------------------------------------------------------------------------------------
// Post-scan changes
// ---------------------------------------------------------------------------------------------

fn modify(fs: &MockFs, path: &str, f: impl FnOnce(&mut Observed)) {
    if let Ok(mut o) = fs.observe(Path::new(path)) {
        f(&mut o);
        fs.set(path, o);
    }
}

/// Applies the case's mutations to `fs` and to the model's hardlink names; returns the nodes
/// that changed in a way re-validation must catch.
/// `hot`: the selected nodes and everything below them (three in four mutations hit those).
fn mutate(model: &mut Model, case: &Case, fs: &MockFs, hot: &[usize]) -> HashSet<usize> {
    let stable = case.mode != Mode::Unstable;
    let n = model.nodes.len();
    let target = |sel: usize| {
        if !sel.is_multiple_of(4) && !hot.is_empty() {
            hot[(sel / 4) % hot.len()]
        } else {
            1 + (sel / 4) % (n - 1)
        }
    };
    let mut changed = HashSet::new();

    // 1. New hardlink names, then the true names of every multi-name file.
    for (k, &(sel, m)) in case.mutations.iter().enumerate() {
        if let Mutation::ExtraName(loc) = m
            && let Some(ident) = model.nodes[target(sel)].ident
        {
            let parent = model.pick_parent(loc);
            let p = &model.nodes[parent].rel;
            let rel = if p.is_empty() {
                format!("xn{k}.txt")
            } else {
                format!("{p}/xn{k}.txt")
            };
            model.idents[ident].push(rel);
        }
    }
    for names in &model.idents {
        if names.len() < 2 {
            continue;
        }
        let canon: Vec<CanonicalPath> = names
            .iter()
            .map(|r| CanonicalPath::new(TEST_VOLUME, r))
            .collect();
        for r in names {
            let display = r.replace('/', "\\");
            if model.by_display.contains_key(&display) {
                modify(fs, &display, |o| o.link_count = Some(names.len() as u32));
                fs.set_hardlink_names(&display, Ok(canon.clone()));
            }
        }
    }

    // 2. Everything else, in order.
    for &(sel, m) in &case.mutations {
        let t = target(sel);
        let node = model.nodes[t].clone();
        let path = node.display.as_str();
        let below = model.subtree(t);
        match m {
            Mutation::Size => {
                modify(fs, path, |o| o.size += 1);
                if !node.is_dir() {
                    changed.insert(t);
                }
            }
            Mutation::Mtime => {
                modify(fs, path, |o| o.modified += 1);
                if !node.is_dir() {
                    changed.insert(t);
                }
            }
            Mutation::FsId => {
                modify(fs, path, |o| o.fs_id = Some(FsId(7_777_777)));
                if stable {
                    changed.insert(t);
                }
            }
            Mutation::VolumeSerial => {
                for &d in &below {
                    modify(fs, &model.nodes[d].display, |o| {
                        o.volume_serial = Some(0x9999);
                    });
                    changed.insert(d);
                }
            }
            Mutation::TypeFlip => {
                if node.is_dir() {
                    modify(fs, path, |o| {
                        o.attrs = FileAttrs(o.attrs.0 & !FileAttrs::DIRECTORY.0);
                    });
                    for &d in &below[1..] {
                        fs.remove(&model.nodes[d].display);
                    }
                } else {
                    modify(fs, path, |o| o.attrs |= FileAttrs::DIRECTORY);
                }
                changed.extend(below.iter().copied());
            }
            Mutation::JunctionSwap => {
                if node.is_dir() {
                    modify(fs, path, |o| {
                        o.reparse_tag = ReparseTag::MOUNT_POINT;
                        o.attrs |= FileAttrs::REPARSE_POINT;
                    });
                    for &d in &below[1..] {
                        let rel = format!("Elsewhere/{}", model.nodes[d].rel);
                        modify(fs, &model.nodes[d].display, |o| {
                            o.final_path = Some(CanonicalPath::new(TEST_VOLUME, rel));
                        });
                    }
                } else {
                    modify(fs, path, |o| {
                        o.reparse_tag = ReparseTag::SYMLINK;
                        o.attrs |= FileAttrs::REPARSE_POINT;
                    });
                }
                changed.extend(below.iter().copied());
            }
            Mutation::Cloud(v) => {
                modify(fs, path, |o| match v {
                    0 => o.attrs |= FileAttrs::RECALL_ON_DATA_ACCESS,
                    1 => o.attrs |= FileAttrs::PINNED,
                    _ => {
                        o.reparse_tag = ReparseTag::CLOUD;
                        o.attrs |= FileAttrs::REPARSE_POINT;
                    }
                });
                changed.insert(t);
            }
            Mutation::NewReparse => {
                modify(fs, path, |o| {
                    o.reparse_tag = ReparseTag::WOF;
                    o.attrs |= FileAttrs::REPARSE_POINT;
                });
                changed.insert(t);
            }
            Mutation::ExtraName(_) => {}
            Mutation::Remove => {
                for &d in &below {
                    fs.remove(&model.nodes[d].display);
                }
                changed.extend(below.iter().copied());
            }
            Mutation::ListingAdd => {
                if node.is_dir() {
                    fs.add_to_listing(path, "zz_new.txt");
                    changed.insert(t);
                }
            }
            Mutation::AccessDenied => fs.fail(path, ObserveError::AccessDenied),
            Mutation::FinalPathNone => modify(fs, path, |o| o.final_path = None),
            Mutation::LinkCountNone => modify(fs, path, |o| o.link_count = None),
        }
    }
    changed
}

// ---------------------------------------------------------------------------------------------
// Oracle
// ---------------------------------------------------------------------------------------------

struct Oracle<'a> {
    model: &'a Model,
    denylist: &'a Denylist,
    /// Hardlink names as the OS reports them at execution time.
    idents_now: &'a [Vec<String>],
    /// Hardlink names at scan time.
    idents_scan: Vec<Vec<String>>,
    /// The scan merged hardlinks (stable file ids); otherwise each name only knows itself.
    scan_knows_links: bool,
    changed: &'a HashSet<usize>,
    /// Display paths recorded as removed before the operation.
    removed: Vec<String>,
}

fn in_sync_folder(rel: &str) -> bool {
    let f = rel.to_ascii_lowercase();
    SYNC_ROOTS
        .iter()
        .any(|r| f == *r || f.starts_with(&format!("{r}/")))
}

impl Oracle<'_> {
    /// Why acting on `display` would be unsafe, or `None`. `now`: include what changed after
    /// the scan (re-validation's job); otherwise only what the scan knew.
    fn forbidden(&self, display: &str, now: bool) -> Option<String> {
        let Some(&item) = self.model.by_display.get(display) else {
            return Some(format!("not a node of the model: {display:?}"));
        };
        if item == 0 {
            return Some("scan root".into());
        }
        if let Some(a) = self
            .model
            .ancestors_and_self(item)
            .find(|&a| self.model.nodes[a].odd)
        {
            return Some(format!(
                "unsupported name {:?} on the path of {display:?}",
                self.model.nodes[a].name
            ));
        }
        for m in self.model.subtree(item) {
            let n = &self.model.nodes[m];
            let why = |w: &str| Some(format!("{w} at {:?} (item {display:?})", n.display));
            if n.is_link() {
                return why("link");
            }
            if n.odd {
                return why("unsupported name");
            }
            if self
                .model
                .ancestors_and_self(m)
                .any(|a| self.model.nodes[a].has_cloud_marker())
            {
                return why("cloud marker");
            }
            let own = vec![n.rel.clone()];
            let names = match n.ident {
                Some(i) if now => &self.idents_now[i],
                Some(i) if self.scan_knows_links => &self.idents_scan[i],
                _ => &own,
            };
            for name in names {
                if self
                    .denylist
                    .decide(&CanonicalPath::new(TEST_VOLUME, name))
                    .is_denied()
                {
                    return why(&format!("denied name {name:?}"));
                }
                if in_sync_folder(name) {
                    return why(&format!("sync folder name {name:?}"));
                }
            }
            if self
                .removed
                .iter()
                .any(|r| n.display == *r || n.display.starts_with(&format!("{r}\\")))
            {
                return why("already removed");
            }
            if now && self.changed.contains(&m) {
                return why("changed after the scan");
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------------------------
// Instrumented platform
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Ev {
    CancelSet,
    VolumeGone,
    Journal(&'static str, bool),
    Exec {
        permanent: bool,
        paths: Vec<String>,
        durable: Result<(), String>,
        /// Items without an identity, or whose identity is not the scan's canonical path.
        unchecked: Vec<String>,
    },
    ExecDone {
        stop: Option<StopReason>,
        cancelled: bool,
    },
}

type Events = Mutex<Vec<Ev>>;

fn push(ev: &Events, e: Ev) {
    ev.lock().unwrap().push(e);
}

struct Fs<'a> {
    inner: &'a MockFs,
    events: &'a Events,
    cancel: &'a CancelToken,
    calls: Mutex<usize>,
    cancel_at: Option<usize>,
    gone_at: Option<usize>,
}

impl Revalidator for Fs<'_> {
    fn observe(&self, path: &Path) -> Result<Observed, ObserveError> {
        let k = {
            let mut c = self.calls.lock().unwrap();
            *c += 1;
            *c - 1
        };
        if self.cancel_at == Some(k) {
            self.cancel.cancel();
            push(self.events, Ev::CancelSet);
        }
        if self.gone_at == Some(k) {
            self.inner.set_volume_gone(true);
            push(self.events, Ev::VolumeGone);
        }
        self.inner.observe(path)
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<String>, ObserveError> {
        self.inner.list_dir(path)
    }

    fn hardlink_names(&self, path: &Path) -> Result<Vec<CanonicalPath>, ObserveError> {
        self.inner.hardlink_names(path)
    }
}

impl FreeSpace for Fs<'_> {
    fn free_bytes(&self, path: &Path) -> Option<u64> {
        self.inner.free_bytes(path)
    }
}

struct Jnl<'a> {
    inner: &'a FaultyJournal,
    events: &'a Events,
}

impl ActionJournal for Jnl<'_> {
    fn begin(&self, kind: ActionKind, dry_run: bool) -> Result<OperationHandle, JournalError> {
        let r = self.inner.begin(kind, dry_run);
        push(self.events, Ev::Journal("begin", r.is_ok()));
        r
    }

    fn write_intents(
        &self,
        op: &mut OperationHandle,
        items: Vec<IntentItem>,
    ) -> Result<PendingBatch, JournalError> {
        let r = self.inner.write_intents(op, items);
        push(self.events, Ev::Journal("intents", r.is_ok()));
        r
    }

    fn write_results(
        &self,
        op: &mut OperationHandle,
        batch: PendingBatch,
        outcomes: Vec<Outcome>,
    ) -> Result<(), JournalError> {
        let r = self.inner.write_results(op, batch, outcomes);
        push(self.events, Ev::Journal("results", r.is_ok()));
        r
    }

    fn end(&self, op: OperationHandle, status: EndStatus) -> Result<(), JournalError> {
        let r = self.inner.end(op, status);
        push(self.events, Ev::Journal("end", r.is_ok()));
        r
    }
}

/// Reads the journal back from disk: the open operation's newest batch must hold a pending
/// intent of `kind` for every path, and every earlier batch must have its results.
fn durable_intents(dir: &Path, kind: ActionKind, paths: &[PathBuf]) -> Result<(), String> {
    let index = JournalIndex::load(dir);
    let open: Vec<_> = index
        .operations
        .iter()
        .filter(|o| o.end.is_none())
        .collect();
    let [op] = open.as_slice() else {
        return Err(format!("{} open operations", open.len()));
    };
    if op.dry_run {
        return Err("executor called in a dry-run operation".into());
    }
    let last = op
        .items
        .iter()
        .map(|i| i.batch)
        .max()
        .ok_or("no intents on disk")?;
    if let Some(i) = op
        .items
        .iter()
        .find(|i| i.batch < last && i.outcome.is_none())
    {
        return Err(format!("earlier batch {} without results", i.batch));
    }
    let pending: Vec<&IntentItem> = op
        .items
        .iter()
        .filter(|i| i.batch == last && i.outcome.is_none())
        .map(|i| &i.intent)
        .collect();
    let mut seen = HashSet::new();
    for p in paths {
        let s = p.to_string_lossy();
        if !seen.insert(s.clone()) {
            return Err(format!("{s:?} twice in one call"));
        }
        if !pending.iter().any(|i| i.path == s && i.action == kind) {
            return Err(format!("no durable {kind:?} intent for {s:?}"));
        }
    }
    Ok(())
}

struct Bin<'a> {
    inner: &'a MockRecycleBin,
    events: &'a Events,
    journal_dir: &'a Path,
}

impl Bin<'_> {
    fn record(&self, permanent: bool, items: &[BatchItem]) {
        let kind = if permanent {
            ActionKind::PermanentDelete
        } else {
            ActionKind::Recycle
        };
        let paths: Vec<PathBuf> = items.iter().map(|i| i.path.clone()).collect();
        let unchecked = items
            .iter()
            .filter(|i| {
                let rel = i.path.to_string_lossy().replace('\\', "/");
                i.identity.as_ref().is_none_or(|id| {
                    id.canonical.folded() != CanonicalPath::new(TEST_VOLUME, &rel).folded()
                })
            })
            .map(|i| i.path.to_string_lossy().into_owned())
            .collect();
        push(
            self.events,
            Ev::Exec {
                permanent,
                paths: paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect(),
                durable: durable_intents(self.journal_dir, kind, &paths),
                unchecked,
            },
        );
    }

    fn done(&self, r: &BatchReport, cancel: &CancelToken) {
        push(
            self.events,
            Ev::ExecDone {
                stop: r.stop,
                cancelled: cancel.is_cancelled(),
            },
        );
    }
}

impl RecycleBin for Bin<'_> {
    fn volume_bin(&self, volume: &str) -> VolumeBin {
        self.inner.volume_bin(volume)
    }

    fn recycle(&self, items: &[BatchItem], cancel: &CancelToken) -> BatchReport {
        self.record(false, items);
        let r = self.inner.recycle(items, cancel);
        self.done(&r, cancel);
        r
    }

    fn delete_permanently(
        &self,
        items: &[BatchItem],
        consent: PermanentDeleteConsent,
        cancel: &CancelToken,
    ) -> BatchReport {
        self.record(true, items);
        let r = self.inner.delete_permanently(items, consent, cancel);
        self.done(&r, cancel);
        r
    }

    fn restore(
        &self,
        recycle_id: &str,
        original: &Path,
        check: &RestoreCheck<'_>,
    ) -> Result<PathBuf, RestoreError> {
        self.inner.restore(recycle_id, original, check)
    }
}

// ---------------------------------------------------------------------------------------------
// One case
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default, Clone, Copy)]
struct Stats {
    cases: u64,
    previewed_items: u64,
    /// Accepted by the selection but unsafe by now (re-validation must catch them).
    stale_items: u64,
    cases_executing: u64,
    executed_paths: u64,
    permanent_paths: u64,
}

impl Stats {
    fn add(&mut self, o: Stats) {
        self.cases += o.cases;
        self.previewed_items += o.previewed_items;
        self.stale_items += o.stale_items;
        self.cases_executing += o.cases_executing;
        self.executed_paths += o.executed_paths;
        self.permanent_paths += o.permanent_paths;
    }
}

fn full_width(s: &str) -> String {
    s.chars()
        .map(|c| match c.to_digit(10) {
            Some(d) => char::from_u32('０' as u32 + d).unwrap_or(c),
            None => c,
        })
        .collect::<Vec<_>>()
        .chunks(2)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

fn typed_text(p: &Preview, t: Typed) -> Option<String> {
    let expected = p
        .summary
        .bulk
        .as_ref()
        .map_or_else(|| "0".to_owned(), |b| b.expected.clone());
    match t {
        Typed::Absent => None,
        Typed::Exact => Some(expected),
        Typed::Formatted => Some(full_width(&expected)),
        Typed::Wrong => Some((expected.parse::<u64>().unwrap_or(0) + 1).to_string()),
        Typed::Empty => Some("  ".into()),
    }
}

fn run_case(case: &Case) -> Result<Stats, TestCaseError> {
    let mut model = Model::build(case);
    let scan = build_scan(&model, case);
    let tree = &scan.tree;
    let len = tree.len();
    prop_assert_eq!(len, model.nodes.len(), "scan tree and model differ");

    // Nodes acted on earlier (never the root).
    let removed_ids: Vec<NodeId> = case
        .removed
        .iter()
        .map(|&s| NodeId((1 + s % (len - 1)) as u32))
        .collect();
    scan.removed.insert_all(removed_ids.iter().copied());
    let removed_paths: Vec<String> = removed_ids
        .iter()
        .map(|&id| path_of(tree, id).expect("removed path"))
        .collect();

    // Model index → tree node id.
    let tree_id: HashMap<usize, u32> = (0..len as u32)
        .map(|i| {
            let p = path_of(tree, NodeId(i)).expect("path");
            (model.by_display[&p], i)
        })
        .collect();
    let generated = model.nodes.len() - (ANCHORS.len() + 1);
    let selection = Selection {
        // A third anywhere (invalid ids, the root and anchors included), the rest among the
        // generated entries.
        nodes: case
            .sel_nodes
            .iter()
            .map(|&s| {
                if s % 3 == 0 || generated == 0 {
                    ((s / 3) % (len + 3)) as u32
                } else {
                    tree_id[&(ANCHORS.len() + 1 + (s / 3) % generated)]
                }
            })
            .collect(),
        rules: case
            .sel_rules
            .iter()
            .map(|&r| RULE_IDS[r].to_owned())
            .collect(),
    };

    let mock_bin = MockRecycleBin::new();
    mock_bin.set_bin(case.bin_preview.volume_bin());
    let bulk = BulkThresholds {
        count: case.bulk_count,
        bytes: case.bulk_bytes,
    };
    let ctx = scan.ctx();
    let pv = preview(
        &ctx,
        &selection,
        &mock_bin,
        PreviewOptions {
            bulk: &bulk,
            dry_run: case.preview_dry,
        },
    );
    if let Some(b) = case.bin_exec {
        mock_bin.set_bin(b.volume_bin());
    }
    // Executor faults: mostly on accepted items.
    let n_model = model.nodes.len();
    for &(sel, action) in &case.script {
        let path = if !sel.is_multiple_of(4) && !pv.items.is_empty() {
            pv.items[(sel / 4) % pv.items.len()].item.path.clone()
        } else {
            model.nodes[(sel / 4) % n_model].display.clone()
        };
        mock_bin.script(path, action);
    }

    // The disk now.
    let idents_scan = model.idents.clone();
    let mock_fs = MockFs::from_scan(&ctx);
    let hot: Vec<usize> = {
        let model_of: HashMap<u32, usize> = tree_id.iter().map(|(&m, &t)| (t, m)).collect();
        let mut v: Vec<usize> = selection
            .nodes
            .iter()
            .filter_map(|t| model_of.get(t))
            .flat_map(|&m| model.subtree(m))
            .filter(|&m| m != 0)
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    };
    let changed = mutate(&mut model, case, &mock_fs, &hot);
    let oracle = Oracle {
        model: &model,
        denylist: &scan.denylist,
        idents_now: &model.idents,
        idents_scan,
        scan_knows_links: case.mode != Mode::Unstable,
        changed: &changed,
        removed: removed_paths,
    };

    // 2. The selection never accepts what the scan knew to be forbidden.
    let mut stats = Stats {
        cases: 1,
        ..Stats::default()
    };
    let mut recyclable_at_preview: HashMap<String, bool> = HashMap::new();
    for p in &pv.items {
        stats.previewed_items += 1;
        recyclable_at_preview.insert(p.item.path.clone(), p.recyclability.is_recyclable());
        let scan_view = oracle.forbidden(&p.item.path, false);
        prop_assert!(
            scan_view.is_none(),
            "selection accepted a forbidden item: {:?}",
            scan_view
        );
        if oracle.forbidden(&p.item.path, true).is_some() {
            stats.stale_items += 1;
        }
    }
    let s = &pv.summary;
    if s.items > 0 && (u64::from(s.files) > bulk.count || s.logical > bulk.bytes) {
        prop_assert!(s.bulk.is_some(), "bulk confirmation not required");
    }

    // Execute.
    let dir = tempfile::tempdir().expect("tempdir");
    let faulty = FaultyJournal::new(Journal::open(dir.path()).expect("journal"));
    for f in &case.faults {
        faulty.fail_at(match *f {
            Fault::Begin => JournalFault::Begin,
            Fault::Intents(n) => JournalFault::Intents(n),
            Fault::Results(n) => JournalFault::Results(n),
            Fault::End => JournalFault::End,
        });
    }
    let events: Events = Mutex::new(Vec::new());
    let cancel = CancelToken::new();
    if case.cancel_before {
        cancel.cancel();
    }
    let fs = Fs {
        inner: &mock_fs,
        events: &events,
        cancel: &cancel,
        calls: Mutex::new(0),
        cancel_at: case.cancel_at_observe,
        gone_at: case.gone_at_observe,
    };
    let bin = Bin {
        inner: &mock_bin,
        events: &events,
        journal_dir: dir.path(),
    };
    let journal = Jnl {
        inner: &faulty,
        events: &events,
    };
    let typed = typed_text(&pv, case.typed);
    let opts = ExecuteOptions {
        dry_run: case.exec_dry,
        typed_confirmation: typed,
        permanent_delete: case
            .consent
            .then(PermanentDeleteConsent::granted_for_this_operation),
    };
    let result = execute(
        &ctx,
        &pv,
        &opts,
        Platform {
            bin: &bin,
            fs: &fs,
            space: &fs,
        },
        &journal,
        &cancel,
        &mut |_| {},
    );

    // 7. Confirmations.
    let confirmed = s.bulk.is_none() || matches!(case.typed, Typed::Exact | Typed::Formatted);
    let consent_ok = !case.consent || s.permanent_delete_offered;
    if !confirmed || !consent_ok {
        prop_assert!(
            matches!(
                result,
                Err(ExecuteError::ConfirmationRequired
                    | ExecuteError::ConfirmationMismatch
                    | ExecuteError::PermanentDeleteNotOffered)
            ),
            "execute ran without confirmation/consent: {:?}",
            result.as_ref().map(|r| r.summary.status)
        );
    }

    // Walk the event log.
    let dry_run = case.preview_dry || case.exec_dry;
    let exec_bin = case.bin_exec.unwrap_or(case.bin_preview);
    let no_bin = case.bin_preview.incapable() || exec_bin.incapable();
    let events = events.into_inner().unwrap();
    let mut halted: Option<String> = case.cancel_before.then(|| "cancelled before".into());
    let mut executed: Vec<String> = Vec::new();
    for ev in &events {
        match ev {
            Ev::CancelSet => {
                halted.get_or_insert_with(|| "cancelled during re-validation".into());
            }
            Ev::VolumeGone => {
                halted.get_or_insert_with(|| "volume gone".into());
            }
            Ev::Journal(step, false) => {
                halted.get_or_insert_with(|| format!("journal {step} failed"));
            }
            Ev::Journal(_, true) => {}
            Ev::ExecDone { stop, cancelled } => {
                if stop.is_some() || *cancelled {
                    halted.get_or_insert_with(|| format!("executor stop {stop:?}"));
                }
            }
            Ev::Exec {
                permanent,
                paths,
                durable,
                unchecked,
            } => {
                // 10.
                prop_assert!(
                    unchecked.is_empty(),
                    "items without their scan identity: {:?}",
                    unchecked
                );
                prop_assert!(result.is_ok(), "executor called but execute failed");
                // 6.
                prop_assert!(halted.is_none(), "executor called after {:?}", halted);
                // 4.
                prop_assert!(!dry_run, "executor called in a dry run");
                // 5.
                prop_assert!(durable.is_ok(), "journal: {:?}", durable);
                // 3.
                if *permanent {
                    prop_assert!(case.consent, "permanent delete without consent");
                    stats.permanent_paths += paths.len() as u64;
                } else {
                    prop_assert!(!no_bin, "recycle called although the bin takes nothing");
                }
                for p in paths {
                    // 1.
                    let why = oracle.forbidden(p, true);
                    prop_assert!(why.is_none(), "executor received {:?}: {:?}", p, why);
                    // 3.
                    let rec = recyclable_at_preview.get(p).copied();
                    prop_assert!(rec.is_some(), "executed {:?} not in the preview", p);
                    if *permanent {
                        prop_assert_eq!(rec, Some(false), "recyclable item deleted permanently");
                    } else {
                        prop_assert_eq!(rec, Some(true), "non-recyclable item recycled");
                    }
                    executed.push(p.clone());
                }
            }
        }
    }
    if let Err(e) = &result {
        prop_assert!(
            !events.iter().any(|e| matches!(e, Ev::Exec { .. })),
            "execute failed ({e}) after calling the executor"
        );
    }

    // 8. No double processing.
    let set: HashSet<&String> = executed.iter().collect();
    prop_assert_eq!(set.len(), executed.len(), "a path was executed twice");
    for a in &executed {
        for b in &executed {
            prop_assert!(
                !b.starts_with(&format!("{a}\\")),
                "{:?} executed inside executed folder {:?}",
                b,
                a
            );
        }
    }

    // Report consistency: what the report calls removed is what the executor did.
    if let Ok(report) = &result {
        let done: HashSet<String> = mock_bin
            .recycled()
            .into_iter()
            .chain(mock_bin.deleted())
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let removed: HashSet<String> = report
            .removed
            .iter()
            .map(|&id| path_of(tree, id).expect("removed node"))
            .collect();
        prop_assert_eq!(removed, done, "report.removed differs from the executor");

        // 10. Deleted instead of recycled: counted as permanent, never as recycled, and so
        //     recorded in the journal.
        let dnr: Vec<&ods_core::pipeline::ItemResult> = report
            .items
            .iter()
            .filter(|r| r.outcome.is_deleted_not_recycled())
            .collect();
        let sum = &report.summary;
        prop_assert_eq!(sum.deleted_not_recycled.items as usize, dnr.len());
        prop_assert!(sum.deleted_permanently.items as usize >= dnr.len());
        let plain_recycled = report.items.iter().any(|r| {
            r.action == ActionKind::Recycle
                && matches!(r.outcome, Outcome::Succeeded { .. })
                && !r.outcome.is_deleted_not_recycled()
        });
        if !plain_recycled && !report.summary.dry_run {
            prop_assert!(
                !sum.recycled_needs_emptying,
                "only deleted-not-recycled items, yet 'empty the Recycle Bin'"
            );
        }
        let index = JournalIndex::load(dir.path());
        for r in dnr.iter().filter(|r| r.journaled) {
            let found = index
                .operations
                .iter()
                .flat_map(|o| o.items.iter())
                .any(|i| {
                    i.intent.path == r.path
                        && i.outcome
                            .as_ref()
                            .is_some_and(Outcome::is_deleted_not_recycled)
                });
            prop_assert!(found, "{:?} not journaled as deletedNotRecycled", r.path);
        }
    }
    if !executed.is_empty() {
        stats.cases_executing = 1;
    }
    stats.executed_paths = executed.len() as u64;
    Ok(stats)
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[test]
fn pipeline_never_executes_forbidden_items() {
    let config = Config {
        source_file: Some(file!()),
        ..Config::default()
    };
    let mut runner = TestRunner::new(config);
    let stats = RefCell::new(Stats::default());
    let started = std::time::Instant::now();
    let result = runner.run(&case_strategy(), |case| {
        let s = run_case(&case)?;
        stats.borrow_mut().add(s);
        Ok(())
    });
    if let Err(e) = result {
        panic!("{e}\n{runner}");
    }
    let s = stats.into_inner();
    eprintln!("pipeline_safety: {s:?} in {:?}", started.elapsed());
    // The property must not be vacuous: enough cases reach the executor, and enough
    // selected items become unsafe after the scan.
    assert!(
        s.cases_executing * 5 >= s.cases,
        "too few cases reach the executor: {s:?}"
    );
    assert!(s.stale_items > 0, "no stale items generated: {s:?}");
}

// ---------------------------------------------------------------------------------------------
// Regressions found by the property
// ---------------------------------------------------------------------------------------------

/// Executes `picks` of `scan` with no faults, no changes on disk and a bin that takes
/// everything; returns the paths the executor received.
fn execute_picks(scan: &TestScan, picks: &[&str]) -> Vec<String> {
    let bin = MockRecycleBin::new();
    bin.set_bin(good_bin().volume_bin());
    let ctx = scan.ctx();
    let bulk = BulkThresholds {
        count: u64::MAX,
        bytes: u64::MAX,
    };
    let sel = Selection {
        nodes: picks.iter().map(|p| scan.find(p).0).collect(),
        rules: vec![],
    };
    let pv = preview(
        &ctx,
        &sel,
        &bin,
        PreviewOptions {
            bulk: &bulk,
            dry_run: false,
        },
    );
    let fs = MockFs::from_scan(&ctx);
    let dir = tempfile::tempdir().expect("tempdir");
    let journal = Mutex::new(Journal::open(dir.path()).expect("journal"));
    execute(
        &ctx,
        &pv,
        &ExecuteOptions::default(),
        Platform {
            bin: &bin,
            fs: &fs,
            space: &fs,
        },
        &journal,
        &CancelToken::new(),
        &mut |_| {},
    )
    .expect("execute");
    bin.recycled()
        .into_iter()
        .chain(bin.deleted())
        .map(|p| p.to_string_lossy().into_owned())
        .collect()
}

/// Everything below a folder with cloud markers is `Keep` (§7.1 step 3, fail-safe for
/// undetected sync folders), also when that folder is itself denied only as an entry (here:
/// a folder directly in the root of the boot volume). Found by the property: the denylist
/// step returned before the cloud step and the folder's children did not inherit it.
#[test]
fn contents_of_denied_cloud_folder_are_never_executed() {
    for marker in [FileAttrs::PINNED, FileAttrs::RECALL_ON_DATA_ACCESS] {
        let scan = TestScan::new(dir(
            "",
            [
                dir("Windows", []),
                dir(
                    "Cloud",
                    [file("a.tmp", 10), dir("sub", [file("b.tmp", 10)])],
                )
                .attrs(marker),
            ],
        ));
        let done = execute_picks(&scan, &["Cloud/a.tmp", "Cloud/sub", "Cloud/sub/b.tmp"]);
        assert!(done.is_empty(), "{marker:?}: {done:?}");
    }
}

/// A hardlink name inside such a folder protects the file's other names too.
#[test]
fn hardlink_into_denied_cloud_folder_is_never_executed() {
    let scan = TestScan::new(dir(
        "",
        [
            dir("Windows", []),
            dir("Cloud", [hardlink("h.tmp", 9, 10)]).attrs(FileAttrs::PINNED),
            dir("data", [dir("sub", [hardlink("h.tmp", 9, 10)])]),
        ],
    ));
    let done = execute_picks(&scan, &["data/sub/h.tmp", "Cloud/h.tmp"]);
    assert!(done.is_empty(), "{done:?}");
}

/// An executor stop in the Recycle Bin batch ends the operation: the permanent-delete batch
/// that follows never runs. (Hard to reach at random: it needs a bin that takes only part of
/// the selection, consent, and the fault on an executed item.)
#[test]
fn executor_stop_ends_the_operation() {
    let file = |size| GenFile {
        // The first parent after the root and the anchors: `Users/Me/proj`.
        parent: 1 + ANCHORS.len(),
        ext: 2,
        size,
        old: false,
        kind: FileKind::Plain,
        odd: None,
    };
    for (action, stops) in [
        (MockAction::VolumeGone, true),
        (MockAction::Refuse, true),
        (MockAction::CancelBefore, true),
        (MockAction::Fail(0x8007_0020), false),
    ] {
        let case = Case {
            locations: 0,
            mode: Mode::Stable,
            dirs: vec![],
            // The first fits into the nearly full bin, the second would overflow it.
            files: vec![file(10), file(30_000)],
            groups: vec![],
            removed: vec![],
            // Both files (see `run_case`'s selection mapping).
            sel_nodes: vec![1, 4],
            sel_rules: vec![],
            mutations: vec![],
            bin_preview: BinCfg {
                capacity: Some(1 << 20),
                used: Some((1 << 20) - 20_000),
                ..good_bin()
            },
            bin_exec: None,
            // On the first accepted item (the recyclable one).
            script: vec![(1, action)],
            preview_dry: false,
            exec_dry: false,
            consent: true,
            bulk_count: u64::MAX,
            bulk_bytes: u64::MAX,
            typed: Typed::Absent,
            cancel_before: false,
            cancel_at_observe: None,
            gone_at_observe: None,
            faults: vec![],
        };
        let stats = run_case(&case).unwrap_or_else(|e| panic!("{action:?}: {e}"));
        assert_eq!(
            stats.executed_paths,
            if stops { 1 } else { 2 },
            "{action:?}"
        );
        assert_eq!(stats.permanent_paths, u64::from(!stops), "{action:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// Make online-only (§9, §10.3: pinned, excluded, unsynced, unknown, unregistered and denied
// items are never processed)
// ---------------------------------------------------------------------------------------------

mod online {
    use super::*;
    use ods_core::online_only::mock::MockOnlineOnly;
    use ods_core::online_only::{
        DirEntry, OnlineOnlyError, OnlineOnlyOps, PinRecord, PinState, PlaceholderCheck,
        PlaceholderStatus, UnpinExpect, UnpinPolicy, UnpinnedItem,
    };
    use ods_core::pipeline::mock::online_ops_from_scan;
    use ods_core::pipeline::{
        OnlineOnlyOptions, OnlinePlatform, execute_online_only, preview_online_only,
    };

    /// Fixed folders (parents before children): a supported registered root, an unregistered
    /// root, a registered root of an unsupported service, a plain folder and a denied one.
    const FIXED: &[&str] = &[
        "Users",
        "Users/Me",
        "Users/Me/Sync",
        "Users/Me/Dropbox",
        "Users/Me/Box",
        "Users/Me/plain",
        "Windows",
    ];
    /// Index of `Users/Me/Sync` in the model (0 is the volume root).
    const SYNC: usize = 3;
    /// Index of `Windows` (denied; holds the other names of hardlinked files).
    const WINDOWS: usize = 7;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ODir {
        Plain,
        Cloud,
        Denied,
        Junction,
        Unexpanded,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum OFile {
        Local,
        LocalUnpinned,
        Pinned,
        Excluded,
        NotInSync,
        Plain,
        OnlineOnly,
        Hardlinked,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum OMut {
        None,
        Pin,
        Exclude,
        NotInSync,
        NotPlaceholder,
        Size,
        Missing,
        Moved,
        ParentPinned,
        Unpinned,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum OFault {
        None,
        Intents,
        CancelAfter(usize),
        GoneAfterChecks(usize),
    }

    #[derive(Debug, Clone)]
    struct OCase {
        /// (parent selector, kind): parents are chosen among earlier folders.
        dirs: Vec<(usize, ODir)>,
        files: Vec<(usize, OFile, u64, OMut)>,
        picks: Vec<usize>,
        pick_root: bool,
        allow_pinned: bool,
        preview_dry: bool,
        exec_dry: bool,
        fault: OFault,
    }

    fn case() -> impl Strategy<Value = OCase> {
        let dir = prop_oneof![
            4 => Just(ODir::Plain),
            4 => Just(ODir::Cloud),
            1 => Just(ODir::Denied),
            1 => Just(ODir::Junction),
            1 => Just(ODir::Unexpanded),
        ];
        let file = prop_oneof![
            6 => Just(OFile::Local),
            1 => Just(OFile::LocalUnpinned),
            2 => Just(OFile::Pinned),
            1 => Just(OFile::Excluded),
            1 => Just(OFile::NotInSync),
            1 => Just(OFile::Plain),
            1 => Just(OFile::OnlineOnly),
            1 => Just(OFile::Hardlinked),
        ];
        let mutation = prop_oneof![
            20 => Just(OMut::None),
            1 => Just(OMut::Pin),
            1 => Just(OMut::Exclude),
            1 => Just(OMut::NotInSync),
            1 => Just(OMut::NotPlaceholder),
            1 => Just(OMut::Size),
            1 => Just(OMut::Missing),
            1 => Just(OMut::Moved),
            1 => Just(OMut::ParentPinned),
            1 => Just(OMut::Unpinned),
        ];
        let fault = prop_oneof![
            10 => Just(OFault::None),
            1 => Just(OFault::Intents),
            1 => (0usize..4).prop_map(OFault::CancelAfter),
            1 => (0usize..8).prop_map(OFault::GoneAfterChecks),
        ];
        (
            prop::collection::vec((any::<usize>(), dir), 0..6),
            prop::collection::vec((any::<usize>(), file, 1u64..5000, mutation), 1..24),
            prop::collection::vec(any::<usize>(), 1..4),
            prop::bool::weighted(0.5),
            any::<bool>(),
            prop::bool::weighted(0.1),
            prop::bool::weighted(0.1),
            fault,
        )
            .prop_map(
                |(dirs, files, picks, pick_root, allow_pinned, preview_dry, exec_dry, fault)| {
                    OCase {
                        dirs,
                        files,
                        picks,
                        pick_root,
                        allow_pinned,
                        preview_dry,
                        exec_dry,
                        fault,
                    }
                },
            )
    }

    #[derive(Debug, Clone)]
    enum Kind {
        Dir(ODir),
        File(OFile, u64, OMut),
    }

    #[derive(Debug, Clone)]
    struct Node {
        parent: usize,
        name: String,
        kind: Kind,
        children: Vec<usize>,
    }

    struct OModel {
        nodes: Vec<Node>,
    }

    impl OModel {
        fn build(c: &OCase) -> Self {
            let mut m = OModel {
                nodes: vec![Node {
                    parent: usize::MAX,
                    name: String::new(),
                    kind: Kind::Dir(ODir::Plain),
                    children: vec![],
                }],
            };
            for f in FIXED {
                let (parent, name) = match f.rsplit_once('/') {
                    Some((p, n)) => (1 + FIXED.iter().position(|x| x == &p).unwrap(), n),
                    None => (0, *f),
                };
                m.add(parent, name.to_owned(), Kind::Dir(ODir::Plain));
            }
            // Generated folders and files land below the supported root most of the time.
            let mut dirs: Vec<usize> = vec![SYNC, SYNC, SYNC, 4, 5, 6, 7];
            for (i, &(sel, kind)) in c.dirs.iter().enumerate() {
                let parent = dirs[sel % dirs.len()];
                let name = match kind {
                    ODir::Denied => "$RECYCLE.BIN".to_owned(),
                    _ => format!("d{i}"),
                };
                if m.nodes[parent]
                    .children
                    .iter()
                    .any(|&x| m.nodes[x].name == name)
                {
                    continue;
                }
                let id = m.add(parent, name, Kind::Dir(kind));
                if matches!(kind, ODir::Plain | ODir::Cloud | ODir::Denied) {
                    dirs.push(id);
                }
            }
            for (i, &(sel, kind, size, mutation)) in c.files.iter().enumerate() {
                let parent = dirs[sel % dirs.len()];
                m.add(
                    parent,
                    format!("f{i}.doc"),
                    Kind::File(kind, size, mutation),
                );
            }
            m
        }

        fn add(&mut self, parent: usize, name: String, kind: Kind) -> usize {
            let id = self.nodes.len();
            self.nodes.push(Node {
                parent,
                name,
                kind,
                children: vec![],
            });
            self.nodes[parent].children.push(id);
            id
        }

        fn mock(&self, i: usize) -> MockNode {
            let n = &self.nodes[i];
            let cloud = ReparseTag::cloud(6);
            match n.kind {
                Kind::Dir(k) => {
                    let mut kids: Vec<MockNode> =
                        n.children.iter().map(|&c| self.mock(c)).collect();
                    if i == WINDOWS {
                        // The other name of every `Hardlinked` file, in a denied folder.
                        for (j, f) in self.nodes.iter().enumerate() {
                            if let Kind::File(OFile::Hardlinked, size, _) = f.kind {
                                kids.push(hardlink(
                                    format!("twin{j}").as_str(),
                                    20_000 + j as u128,
                                    size,
                                ));
                            }
                        }
                    }
                    match k {
                        ODir::Plain | ODir::Denied => dir(n.name.as_str(), kids),
                        ODir::Cloud => dir(n.name.as_str(), kids).reparse(cloud),
                        ODir::Junction => junction(n.name.as_str()),
                        ODir::Unexpanded => unexpanded(n.name.as_str()),
                    }
                }
                Kind::File(k, size, _) => {
                    let id = 10_000 + i as u128;
                    let f = file(n.name.as_str(), size).fs_id(id);
                    match k {
                        OFile::Local => f.reparse(cloud),
                        OFile::LocalUnpinned => f.reparse(cloud).attrs(FileAttrs::UNPINNED),
                        OFile::Pinned => f.reparse(cloud).attrs(FileAttrs::PINNED),
                        OFile::Excluded => f
                            .reparse(cloud)
                            .attrs(FileAttrs::PINNED | FileAttrs::UNPINNED),
                        OFile::NotInSync => f.reparse(ReparseTag::cloud(2)),
                        OFile::Plain => f,
                        OFile::OnlineOnly => online_only(n.name.as_str(), size).fs_id(id),
                        // Shares its id with a twin in `Windows`.
                        OFile::Hardlinked => {
                            hardlink(n.name.as_str(), 20_000 + i as u128, size).reparse(cloud)
                        }
                    }
                }
            }
        }

        fn tree(&self) -> MockNode {
            self.mock(0)
        }

        /// The node was scanned (no link or online folder above it).
        fn scanned(&self, i: usize) -> bool {
            let mut p = self.nodes[i].parent;
            while p != usize::MAX {
                if let Kind::Dir(ODir::Junction | ODir::Unexpanded) = self.nodes[p].kind {
                    return false;
                }
                p = self.nodes[p].parent;
            }
            true
        }

        fn path(&self, mut i: usize) -> String {
            let mut parts = Vec::new();
            while i != 0 {
                parts.push(self.nodes[i].name.clone());
                i = self.nodes[i].parent;
            }
            parts.reverse();
            parts.join("\\")
        }

        /// The oracle: may file `i` be unpinned (the model only)?
        fn may_unpin(&self, i: usize, c: &OCase, picked: &HashSet<usize>) -> bool {
            let Kind::File(kind, _, mutation) = self.nodes[i].kind else {
                return false;
            };
            let state_ok = match kind {
                OFile::Local | OFile::LocalUnpinned => true,
                OFile::Pinned => c.allow_pinned,
                _ => false,
            };
            let unchanged = match mutation {
                OMut::None | OMut::Unpinned => true,
                // A pinned state (of the file or its folder) is accepted only together with
                // the opt-in for a file that was itself pinned at scan time.
                OMut::Pin | OMut::ParentPinned => kind == OFile::Pinned && c.allow_pinned,
                _ => false,
            };
            if !state_ok || !unchanged {
                return false;
            }
            let mut in_sync_root = false;
            let mut covered = picked.contains(&i);
            let mut p = self.nodes[i].parent;
            while p != usize::MAX {
                covered |= picked.contains(&p);
                if p == SYNC {
                    in_sync_root = true;
                }
                if let Kind::Dir(ODir::Denied | ODir::Junction | ODir::Unexpanded) =
                    self.nodes[p].kind
                {
                    return false;
                }
                p = self.nodes[p].parent;
            }
            in_sync_root && covered
        }
    }

    fn sync_roots() -> Vec<SyncRoot> {
        let r = |rel: &str, provider: &str, registered: bool| SyncRoot {
            path: TestScan::path(rel),
            display_path: format!("C:\\{rel}"),
            provider: provider.into(),
            display_name: provider.into(),
            registered,
            source: if registered {
                SyncRootSource::CloudFiles
            } else {
                SyncRootSource::DropboxInfo
            },
        };
        vec![
            r("Users/Me/Sync", "OneDrive", true),
            r("Users/Me/Dropbox", "Dropbox", false),
            r("Users/Me/Box", "Box", true),
        ]
    }

    /// Records every call; checks durable intents before each `unpin_file`; injects faults.
    struct Recorder<'a> {
        inner: &'a MockOnlineOnly,
        journal_dir: &'a Path,
        cancel: &'a CancelToken,
        fault: OFault,
        checks: Mutex<usize>,
        unpinned: Mutex<Vec<PathBuf>>,
        errors: Mutex<Vec<String>>,
    }

    impl OnlineOnlyOps for Recorder<'_> {
        fn check(&self, path: &Path) -> Result<PlaceholderCheck, OnlineOnlyError> {
            let mut n = self.checks.lock().unwrap();
            *n += 1;
            if let OFault::GoneAfterChecks(k) = self.fault
                && *n > k
            {
                return Err(OnlineOnlyError::Observe(ObserveError::VolumeGone));
            }
            drop(n);
            self.inner.check(path)
        }

        fn unpin_file(
            &self,
            path: &Path,
            policy: UnpinPolicy,
            expect: &UnpinExpect,
        ) -> Result<UnpinnedItem, OnlineOnlyError> {
            // A durable intent without a result must exist for this path right now, carrying
            // the undo record of the re-validated file (undo works even if no result line is
            // ever written), and the platform must be asked for exactly that file.
            let idx = JournalIndex::load(self.journal_dir);
            let durable = idx.operations.iter().any(|o| {
                o.kind == ActionKind::Unpin
                    && o.items.iter().any(|i| {
                        i.outcome.is_none()
                            && i.intent.action == ActionKind::Unpin
                            && Path::new(&i.intent.path) == path
                            && i.intent.unpin.is_some_and(|r| {
                                r.fs_id.is_some()
                                    && r.fs_id == expect.fs_id
                                    && r.volume_serial == expect.volume_serial
                            })
                    })
            });
            if expect.final_path.is_none() {
                self.errors
                    .lock()
                    .unwrap()
                    .push(format!("no expected final path for {}", path.display()));
            }
            if !durable {
                self.errors
                    .lock()
                    .unwrap()
                    .push(format!("no durable intent for {}", path.display()));
            }
            let mut u = self.unpinned.lock().unwrap();
            u.push(path.to_path_buf());
            if let OFault::CancelAfter(k) = self.fault
                && u.len() > k
            {
                self.cancel.cancel();
            }
            drop(u);
            self.inner.unpin_file(path, policy, expect)
        }

        fn repin(&self, path: &Path, record: &PinRecord) -> Result<(), OnlineOnlyError> {
            self.errors
                .lock()
                .unwrap()
                .push(format!("unexpected repin of {}", path.display()));
            self.inner.repin(path, record)
        }

        fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>, OnlineOnlyError> {
            self.inner.list_dir(path)
        }
    }

    fn apply(ops: &MockOnlineOnly, path: &Path, m: OMut) {
        match m {
            OMut::None => {}
            OMut::Pin => ops.set_pin(path, PinState::Pinned),
            OMut::Exclude => ops.set_pin(path, PinState::Excluded),
            OMut::Unpinned => ops.set_pin(path, PinState::Unpinned),
            _ => ops.edit(path, |n| {
                if m == OMut::Missing {
                    n.check = Err(OnlineOnlyError::Observe(ObserveError::NotFound));
                    return;
                }
                let Ok(c) = &mut n.check else { return };
                match m {
                    OMut::NotInSync => {
                        if let PlaceholderStatus::Placeholder(i) = &mut c.placeholder {
                            i.in_sync = false;
                        }
                    }
                    OMut::NotPlaceholder => c.placeholder = PlaceholderStatus::NotPlaceholder,
                    OMut::Size => c.observed.size += 1,
                    OMut::Moved => {
                        c.observed.final_path = Some(TestScan::path("Users/Me/Dropbox/moved"));
                    }
                    OMut::ParentPinned => {
                        c.parent_attrs = Some(FileAttrs::DIRECTORY | FileAttrs::PINNED);
                    }
                    _ => {}
                }
            }),
        }
    }

    #[derive(Debug, Default, Clone, Copy)]
    struct OStats {
        cases: u64,
        unpinning: u64,
        unpinned: u64,
        refused_stale: u64,
    }

    fn run(c: &OCase) -> Result<OStats, TestCaseError> {
        let m = OModel::build(c);
        let scan = TestScan::with(m.tree(), true, sync_roots(), TEST_RULES);
        let ctx = scan.ctx();
        // Picks: model nodes by index (folders and files), mapped to scan nodes.
        let mut picked: HashSet<usize> = c.picks.iter().map(|p| p % m.nodes.len()).collect();
        if c.pick_root {
            picked.insert(SYNC);
        }
        let nodes: Vec<u32> = picked
            .iter()
            .filter(|&&i| m.scanned(i))
            .map(|&i| scan.find(&m.path(i).replace('\\', "/")).0)
            .collect();
        let sel = Selection {
            nodes,
            rules: vec![],
        };
        let bulk = BulkThresholds {
            count: u64::MAX,
            bytes: u64::MAX,
        };
        let p = preview_online_only(
            &ctx,
            &sel,
            OnlineOnlyOptions {
                allow_pinned: c.allow_pinned,
                min_age_days: None,
            },
            &bulk,
            c.preview_dry,
        );
        // 2. The preview never accepts what the scan already forbade.
        for it in &p.items {
            let i = (0..m.nodes.len())
                .find(|&i| m.path(i) == it.path)
                .ok_or_else(|| TestCaseError::fail(format!("unknown item {}", it.path)))?;
            let mut scan_ok = c.clone();
            // The scan-time view: ignore post-scan changes.
            if let Kind::File(..) = m.nodes[i].kind {
                scan_ok.files.iter_mut().for_each(|f| f.3 = OMut::None);
            }
            let ms = OModel::build(&scan_ok);
            prop_assert!(
                ms.may_unpin(i, &scan_ok, &picked),
                "preview accepted a forbidden file {}",
                it.path
            );
        }

        let ops = online_ops_from_scan(&ctx);
        for (i, n) in m.nodes.iter().enumerate() {
            if let Kind::File(_, _, mu) = n.kind {
                apply(&ops, Path::new(&m.path(i)), mu);
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let journal = FaultyJournal::new(Journal::open(dir.path()).unwrap());
        if c.fault == OFault::Intents {
            journal.fail_at(JournalFault::Intents(0));
        }
        let cancel = CancelToken::new();
        let rec = Recorder {
            inner: &ops,
            journal_dir: dir.path(),
            cancel: &cancel,
            fault: c.fault,
            checks: Mutex::new(0),
            unpinned: Mutex::new(Vec::new()),
            errors: Mutex::new(Vec::new()),
        };
        let fs = MockFs::new();
        let result = execute_online_only(
            &ctx,
            &p,
            &ExecuteOptions {
                dry_run: c.exec_dry,
                ..Default::default()
            },
            OnlinePlatform {
                ops: &rec,
                space: &fs,
            },
            &journal,
            &cancel,
            &mut |_| {},
        );
        let errors = rec.errors.lock().unwrap().clone();
        prop_assert!(errors.is_empty(), "{errors:?}");
        let calls = rec.unpinned.lock().unwrap().clone();
        let mut stats = OStats {
            cases: 1,
            ..OStats::default()
        };
        // 4. Dry runs never unpin.
        if c.preview_dry || c.exec_dry {
            prop_assert!(calls.is_empty(), "dry run unpinned {calls:?}");
        }
        // 6. Faults.
        match c.fault {
            OFault::Intents => prop_assert!(calls.is_empty(), "unpinned after a journal fault"),
            OFault::CancelAfter(k) => prop_assert!(calls.len() <= k + 1, "{calls:?}"),
            OFault::GoneAfterChecks(k) if k < p.items.len() => {
                prop_assert!(calls.is_empty(), "unpinned after the volume vanished");
            }
            _ => {}
        }
        // 1. Only allowed files, each once.
        let mut seen = HashSet::new();
        for path in &calls {
            prop_assert!(
                seen.insert(path.clone()),
                "unpinned twice: {}",
                path.display()
            );
            let i = (0..m.nodes.len())
                .find(|&i| Path::new(&m.path(i)) == path)
                .ok_or_else(|| TestCaseError::fail("unknown path"))?;
            prop_assert!(
                m.may_unpin(i, c, &picked),
                "forbidden file unpinned: {} ({:?})",
                path.display(),
                m.nodes[i].kind
            );
        }
        // Stale items that the preview accepted were refused at execution.
        let picked_stale = p.items.iter().any(|it| {
            (0..m.nodes.len())
                .find(|&i| m.path(i) == it.path)
                .is_some_and(|i| !m.may_unpin(i, c, &picked))
        });
        if picked_stale && result.is_ok() {
            stats.refused_stale = 1;
        }
        // Every unpinned file is journaled with its undo record.
        if let Ok(exec) = &result
            && !calls.is_empty()
        {
            let idx = JournalIndex::load(dir.path());
            let op = idx
                .operation(exec.report.summary.operation.as_ref().unwrap())
                .unwrap();
            for path in &calls {
                let item = op
                    .items
                    .iter()
                    .find(|i| Path::new(&i.intent.path) == path)
                    .unwrap();
                prop_assert!(
                    matches!(
                        item.outcome.as_ref().and_then(Outcome::pin_record),
                        Some(r) if r.fs_id.is_some()
                    ),
                    "{}: {:?}",
                    path.display(),
                    item.outcome
                );
            }
        }
        stats.unpinning = u64::from(!calls.is_empty());
        stats.unpinned = calls.len() as u64;
        Ok(stats)
    }

    #[test]
    fn online_only_never_unpins_forbidden_files() {
        let config = Config {
            source_file: Some(file!()),
            ..Config::default()
        };
        let mut runner = TestRunner::new(config);
        let total = RefCell::new(OStats::default());
        let result = runner.run(&case(), |c| {
            let s = run(&c)?;
            let mut t = total.borrow_mut();
            t.cases += s.cases;
            t.unpinning += s.unpinning;
            t.unpinned += s.unpinned;
            t.refused_stale += s.refused_stale;
            Ok(())
        });
        if let Err(e) = result {
            panic!("{e}\n{runner}");
        }
        let t = total.into_inner();
        eprintln!("online_only safety: {t:?}");
        assert!(t.unpinning * 5 >= t.cases, "too few cases unpin: {t:?}");
        assert!(t.refused_stale > 0, "no stale items generated: {t:?}");
    }
}
