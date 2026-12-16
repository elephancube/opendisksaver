//! Diagnostics: why records of a fast scan could not be placed in the tree.
//!
//! [`DropAnalysis::analyze`] replays the placement rules of the record mapping (module
//! `ingest`) over a complete record stream and attributes every dropped name to a
//! [`DropReason`]. Its total equals the `ScanOutcome::orphaned` count of a scan of the same
//! records (the unit tests check this on scripted streams), so the breakdown explains exactly
//! what the scan dropped. It is a developer tool for the measurement tests; it keeps every
//! directory of the volume in memory and must not run in the product.
//!
//! # Privacy
//!
//! The report names directories only, never files, and only through [`PathMask`]: at most
//! [`PathMask::MAX_DEPTH`] components below the volume root, with user profile names replaced.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::{self, Write as _};

use ods_core::attrs::{FileAttrs, ReparseTag};
use ods_core::traversal::{Traversal, traversal_decision};
use ods_ipc::WireRecord;
use ods_mft::{ROOT_RECORD, frn_record, frn_sequence};

/// Why a name (directory entry) was not placed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DropReason {
    /// The record has no name at all.
    NoName,
    /// A directory's second and further names (a directory has one parent).
    DirExtraName,
    /// A directory record seen twice.
    DuplicateRecord,
    /// The parent record does not exist as an in-use record.
    ParentMissing,
    /// The parent record exists but with another sequence number (it was reused).
    ParentSeqMismatch,
    /// The parent record is a file.
    ParentIsFile,
    /// The parent directory has no name, so it is dropped itself.
    ParentNameless,
    /// The parent directory is shown but not traversed.
    ParentNotFollowed {
        /// The traversal decision for the parent.
        kind: NotFollowedKind,
        /// The parent's reparse tag.
        tag: u32,
        /// The parent's attributes (without `DIRECTORY`).
        attrs: u32,
    },
    /// The parent chain loops without reaching the root.
    Cycle,
}

/// Which traversal rule stopped at a directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotFollowedKind {
    /// Junction, mount point, symlink, app execution alias.
    Link,
    /// A reparse tag the spec does not follow.
    UnknownReparse,
    /// `RECALL_ON_OPEN`.
    Unexpanded,
}

impl fmt::Display for DropReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoName => f.write_str("record without name"),
            Self::DirExtraName => f.write_str("extra name of a directory"),
            Self::DuplicateRecord => f.write_str("duplicate directory record"),
            Self::ParentMissing => f.write_str("parent record missing"),
            Self::ParentSeqMismatch => f.write_str("parent sequence number mismatch"),
            Self::ParentIsFile => f.write_str("parent is a file"),
            Self::ParentNameless => f.write_str("parent directory has no name"),
            Self::ParentNotFollowed { kind, tag, attrs } => write!(
                f,
                "parent not followed ({kind:?}; tag 0x{tag:08X} {}; attrs 0x{attrs:08X} {})",
                tag_name(*tag),
                attr_names(*attrs)
            ),
            Self::Cycle => f.write_str("parent cycle"),
        }
    }
}

/// Well-known names of reparse tags (`winnt.h` / `ntifs.h`).
pub fn tag_name(tag: u32) -> &'static str {
    match tag {
        0 => "none",
        0xA000_0003 => "MOUNT_POINT",
        0xA000_000C => "SYMLINK",
        0x8000_001B => "APPEXECLINK",
        0x8000_0017 => "WOF",
        0x8000_0013 => "DEDUP",
        0x8000_0007 => "SIS",
        0x8000_000A => "DFS",
        0x8000_0012 => "DFSR",
        0xC000_0004 => "HSM",
        0x8000_0014 => "NFS",
        0x8000_0015 => "FILE_PLACEHOLDER",
        0x8000_0018 => "WCI",
        0x9000_1018 => "WCI_1",
        0xA000_0027 => "WCI_LINK",
        0xA000_1027 => "WCI_LINK_1",
        0xA000_001F => "WCI_TOMBSTONE",
        0x9000_001C => "PROJFS",
        0xA000_0022 => "PROJFS_TOMBSTONE",
        0x8000_001E => "STORAGE_SYNC",
        0x8000_0021 => "ONEDRIVE",
        0xA000_001D => "LX_SYMLINK",
        0x8000_0023 => "AF_UNIX",
        0x8000_0024 => "LX_FIFO",
        0x8000_0025 => "LX_CHR",
        0x8000_0026 => "LX_BLK",
        0xA000_0028 => "DATALESS_CIM",
        0xA000_0019 => "GLOBAL_REPARSE",
        0x8000_0020 => "UNHANDLED",
        t if ReparseTag(t).is_cloud() => "CLOUD_*",
        _ => "?",
    }
}

/// Short names of the attribute bits that matter for traversal and cloud state.
pub fn attr_names(attrs: u32) -> String {
    const BITS: [(u32, &str); 12] = [
        (FileAttrs::HIDDEN.0, "H"),
        (FileAttrs::SYSTEM.0, "S"),
        (FileAttrs::REPARSE_POINT.0, "REPARSE"),
        (FileAttrs::SPARSE.0, "SPARSE"),
        (FileAttrs::COMPRESSED.0, "COMPRESSED"),
        (FileAttrs::OFFLINE.0, "OFFLINE"),
        (FileAttrs::ENCRYPTED.0, "ENCRYPTED"),
        (0x1_0000, "VIRTUAL"),
        (FileAttrs::RECALL_ON_OPEN.0, "RECALL_ON_OPEN/EA"),
        (FileAttrs::PINNED.0, "PINNED"),
        (FileAttrs::UNPINNED.0, "UNPINNED"),
        (FileAttrs::RECALL_ON_DATA_ACCESS.0, "RECALL_ON_DATA_ACCESS"),
    ];
    let names: Vec<&str> = BITS
        .iter()
        .filter(|(b, _)| attrs & b != 0)
        .map(|&(_, n)| n)
        .collect();
    names.join("|")
}

/// Counts and bytes of dropped names.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DropTally {
    /// Dropped names (= entries the scan counts as orphaned).
    pub names: u64,
    /// Dropped names that are directories.
    pub dirs: u64,
    /// Logical bytes of the dropped file names (per name: hardlinks count once per name).
    pub logical: u64,
    /// Allocated bytes of the dropped file names (per name).
    pub allocated: u64,
}

impl DropTally {
    fn add(&mut self, r: &WireRecord) {
        self.names += 1;
        if r.is_dir {
            self.dirs += 1;
        } else {
            self.logical = self.logical.saturating_add(r.logical);
            self.allocated = self.allocated.saturating_add(r.allocated);
        }
    }
}

/// Records none of whose names could be placed: their data is missing from the tree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LostTally {
    /// Records (files and directories).
    pub records: u64,
    /// Logical bytes of the lost files (each record once).
    pub logical: u64,
    /// Allocated bytes of the lost files, including alternate data streams.
    pub allocated: u64,
}

/// Masks directory paths for printing (see the module docs).
#[derive(Debug, Clone, Default)]
pub struct PathMask {
    /// The current user's profile folder name (compared case-insensitively).
    pub user: Option<String>,
}

impl PathMask {
    /// Most components printed below the volume root.
    pub const MAX_DEPTH: usize = 3;

    /// A mask for the user running the process (`USERNAME`).
    pub fn current_user() -> Self {
        Self {
            user: std::env::var("USERNAME").ok().filter(|u| !u.is_empty()),
        }
    }

    /// Joins `components` (from the volume root) as `\a\b\c`, masking the profile folder
    /// below `Users` and cutting after [`Self::MAX_DEPTH`] components (`\...` marks the cut).
    pub fn mask(&self, components: &[String]) -> String {
        let mut out = String::new();
        for (i, c) in components.iter().take(Self::MAX_DEPTH).enumerate() {
            out.push('\\');
            if i == 1 && components[0].eq_ignore_ascii_case("Users") {
                out.push_str(&self.mask_profile(c));
            } else {
                out.push_str(c);
            }
        }
        if components.len() > Self::MAX_DEPTH {
            out.push_str("\\...");
        }
        if out.is_empty() {
            out.push('\\');
        }
        out
    }

    fn mask_profile(&self, c: &str) -> String {
        const SHARED: [&str; 4] = ["Public", "Default", "Default User", "All Users"];
        if self
            .user
            .as_deref()
            .is_some_and(|u| u.eq_ignore_ascii_case(c))
        {
            "%USERNAME%".into()
        } else if SHARED.iter().any(|s| s.eq_ignore_ascii_case(c)) {
            c.to_owned()
        } else {
            "%OTHER_USER%".into()
        }
    }
}

/// Why the children of a directory are not shown, and which directory cut them off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Block {
    reason: DropReason,
    /// Record number of the directory whose subtree is cut off (`None`: no such directory,
    /// e.g. a file whose parent record is missing).
    anchor: Option<u64>,
    /// The anchor's own entry was dropped (so its children are cut off by an ancestor
    /// problem, not by their direct parent's rules).
    anchor_dropped: bool,
}

#[derive(Debug, Clone)]
struct DirInfo {
    attrs: u32,
    tag: u32,
    /// First name: parent reference and name.
    first: Option<(u64, Vec<u16>)>,
}

/// One row of [`DropAnalysis::top`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopRow {
    /// Masked path of the directory whose subtree was cut off, or a placeholder.
    pub path: String,
    /// Why.
    pub reason: DropReason,
    /// What was dropped below it.
    pub tally: DropTally,
}

/// Result of [`DropAnalysis::analyze`].
#[derive(Debug, Clone, Default)]
pub struct DropAnalysis {
    /// Records analyzed.
    pub records: u64,
    /// Names analyzed (all names of all records).
    pub names: u64,
    /// Dropped names by reason; `true` = the direct parent is the cause, `false` = an
    /// ancestor further up is.
    pub by_reason: BTreeMap<(DropReason, bool), DropTally>,
    /// Records with no name placed, by the reason of their first name.
    pub lost: BTreeMap<DropReason, LostTally>,
    /// Dropped names grouped by (masked path of the cut-off directory, reason), largest first.
    pub top: Vec<TopRow>,
}

impl DropAnalysis {
    /// Total dropped names (comparable with `ScanOutcome::orphaned`).
    pub fn total_dropped(&self) -> u64 {
        self.by_reason.values().map(|t| t.names).sum()
    }

    /// Analyzes a complete record stream (order does not matter).
    pub fn analyze(records: &[WireRecord], mask: &PathMask) -> Self {
        let mut a = Analyzer::new(records);
        let mut out = Self {
            records: records.len() as u64,
            ..Self::default()
        };
        let mut top: HashMap<(Option<u64>, DropReason), DropTally> = HashMap::new();
        let mut seen_dirs: HashSet<u64> = HashSet::new();
        let mut root_done = false;
        for r in records {
            out.names += r.names.len() as u64;
            let mut drop = |reason: DropReason, direct: bool, anchor: Option<u64>| {
                out.by_reason.entry((reason, direct)).or_default().add(r);
                top.entry((anchor, reason)).or_default().add(r);
            };
            let rec = frn_record(r.frn);
            if rec == ROOT_RECORD {
                if root_done || !r.is_dir {
                    drop(DropReason::DuplicateRecord, true, None);
                }
                root_done = true;
                continue;
            }
            if r.is_dir && !seen_dirs.insert(r.frn) {
                for _ in 0..r.names.len().max(1) {
                    drop(DropReason::DuplicateRecord, true, None);
                }
                continue;
            }
            if r.names.is_empty() {
                drop(DropReason::NoName, true, None);
                let l = out.lost.entry(DropReason::NoName).or_default();
                add_lost(l, r);
                continue;
            }
            let mut placed = false;
            let mut first_reason = None;
            for (i, n) in r.names.iter().enumerate() {
                if r.is_dir && i > 0 {
                    drop(DropReason::DirExtraName, true, None);
                    continue;
                }
                let own = r.is_dir.then_some(rec);
                match a.place(n.parent_frn, own) {
                    Ok(()) => placed = true,
                    Err((b, direct)) => {
                        first_reason.get_or_insert(b.reason);
                        drop(b.reason, direct, b.anchor);
                    }
                }
            }
            if !placed && let Some(reason) = first_reason {
                add_lost(out.lost.entry(reason).or_default(), r);
            }
        }
        let mut rows: Vec<TopRow> = top
            .into_iter()
            .map(|((anchor, reason), tally)| TopRow {
                path: match anchor {
                    Some(d) => a.path(d, mask),
                    None => format!("({reason})"),
                },
                reason,
                tally,
            })
            .collect();
        // Merge rows that print the same (paths are cut at the mask depth).
        rows.sort_by(|x, y| (&x.path, x.reason).cmp(&(&y.path, y.reason)));
        let mut merged: Vec<TopRow> = Vec::new();
        for row in rows {
            match merged.last_mut() {
                Some(m) if m.path == row.path && m.reason == row.reason => {
                    m.tally.names += row.tally.names;
                    m.tally.dirs += row.tally.dirs;
                    m.tally.logical = m.tally.logical.saturating_add(row.tally.logical);
                    m.tally.allocated = m.tally.allocated.saturating_add(row.tally.allocated);
                }
                _ => merged.push(row),
            }
        }
        merged.sort_by(|x, y| {
            y.tally
                .names
                .cmp(&x.tally.names)
                .then_with(|| x.path.cmp(&y.path))
        });
        out.top = merged;
        out
    }

    /// Human-readable report with the `top_n` largest groups.
    pub fn report(&self, top_n: usize) -> String {
        let mut s = String::new();
        let lost_total: LostTally =
            self.lost
                .values()
                .fold(LostTally::default(), |a, l| LostTally {
                    records: a.records + l.records,
                    logical: a.logical.saturating_add(l.logical),
                    allocated: a.allocated.saturating_add(l.allocated),
                });
        let _ = writeln!(
            s,
            "records {}  names {}  dropped names {}  records lost entirely {} ({} logical, {} allocated)",
            self.records,
            self.names,
            self.total_dropped(),
            lost_total.records,
            human(lost_total.logical),
            human(lost_total.allocated),
        );
        let _ = writeln!(
            s,
            "-- dropped names by reason (direct = the parent itself is the cause)"
        );
        let mut rows: Vec<_> = self.by_reason.iter().collect();
        rows.sort_by_key(|(_, t)| std::cmp::Reverse(t.names));
        for ((reason, direct), t) in rows {
            let _ = writeln!(
                s,
                "{:>9} names ({:>7} dirs) {:>10} logical {:>10} allocated  {} {reason}",
                t.names,
                t.dirs,
                human(t.logical),
                human(t.allocated),
                if *direct { "direct  " } else { "indirect" },
            );
        }
        let _ = writeln!(s, "-- records lost entirely, by reason");
        for (reason, l) in &self.lost {
            let _ = writeln!(
                s,
                "{:>9} records {:>10} logical {:>10} allocated  {reason}",
                l.records,
                human(l.logical),
                human(l.allocated),
            );
        }
        let _ = writeln!(s, "-- top {top_n} cut-off directories by dropped names");
        for row in self.top.iter().take(top_n) {
            let _ = writeln!(
                s,
                "{:>9} names ({:>7} dirs) {:>10} allocated  {}  <- {}",
                row.tally.names,
                row.tally.dirs,
                human(row.tally.allocated),
                row.path,
                row.reason,
            );
        }
        s
    }
}

fn add_lost(l: &mut LostTally, r: &WireRecord) {
    l.records += 1;
    if !r.is_dir {
        l.logical = l.logical.saturating_add(r.logical);
        l.allocated = l
            .allocated
            .saturating_add(r.allocated)
            .saturating_add(r.ads_allocated);
    }
}

/// Bytes as a short human-readable string (binary units).
pub fn human(b: u64) -> String {
    const U: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i + 1 < U.len() {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", U[i])
    }
}

/// Replays the placement rules (see `ingest`).
struct Analyzer {
    /// In-use records by record number: `(sequence, is_dir)` (first record wins).
    records: HashMap<u64, (u16, bool)>,
    dirs: HashMap<u64, DirInfo>,
    root: Option<u64>,
    /// Memo: whether the children of a directory (record number) are placed.
    inner: HashMap<u64, Result<(), Block>>,
}

impl Analyzer {
    fn new(records: &[WireRecord]) -> Self {
        let mut a = Self {
            records: HashMap::new(),
            dirs: HashMap::new(),
            root: None,
            inner: HashMap::new(),
        };
        for r in records {
            let rec = frn_record(r.frn);
            if a.records.contains_key(&rec) {
                continue;
            }
            a.records.insert(rec, (frn_sequence(r.frn), r.is_dir));
            if r.is_dir {
                if rec == ROOT_RECORD {
                    a.root = Some(rec);
                }
                a.dirs.insert(
                    rec,
                    DirInfo {
                        attrs: r.attrs,
                        tag: r.reparse_tag,
                        first: r.names.first().map(|n| (n.parent_frn, n.name.clone())),
                    },
                );
            }
        }
        a
    }

    /// Places a name below `parent_frn`. `own` is the record number of the named entry if it
    /// is a directory (it becomes the anchor of a cut-off subtree). On failure returns the
    /// block and whether the direct parent is the cause.
    fn place(&mut self, parent_frn: u64, own: Option<u64>) -> Result<(), (Block, bool)> {
        let p = self.parent_dir(parent_frn).map_err(|reason| {
            (
                Block {
                    reason,
                    anchor: own,
                    anchor_dropped: true,
                },
                true,
            )
        })?;
        self.inner(p)
            .map_err(|b| (b, !b.anchor_dropped && b.anchor == Some(p)))
    }

    /// The parent directory's record number, or why there is none.
    fn parent_dir(&self, parent_frn: u64) -> Result<u64, DropReason> {
        let rec = frn_record(parent_frn);
        match self.records.get(&rec) {
            None => Err(DropReason::ParentMissing),
            Some(&(seq, _)) if seq != frn_sequence(parent_frn) => {
                Err(DropReason::ParentSeqMismatch)
            }
            Some(&(_, false)) => Err(DropReason::ParentIsFile),
            Some(&(_, true)) => Ok(rec),
        }
    }

    /// Whether the children of directory `start` are placed (memoized, iterative).
    fn inner(&mut self, start: u64) -> Result<(), Block> {
        let mut chain: Vec<u64> = Vec::new();
        let mut on_chain: HashSet<u64> = HashSet::new();
        let mut cur = start;
        // Walk up until a directory whose result is known or can be decided locally.
        let top: Result<(), Block> = loop {
            if let Some(r) = self.inner.get(&cur) {
                break *r;
            }
            if !on_chain.insert(cur) {
                // Every directory on the loop is cut off by the cycle.
                let b = Block {
                    reason: DropReason::Cycle,
                    anchor: Some(cur),
                    anchor_dropped: true,
                };
                for d in chain.drain(..) {
                    self.inner.insert(d, Err(b));
                }
                return Err(b);
            }
            let d = &self.dirs[&cur];
            if Some(cur) == self.root {
                let r = own_state(cur, d);
                self.inner.insert(cur, r);
                break r;
            }
            let Some((parent_frn, _)) = d.first else {
                let r = Err(Block {
                    reason: DropReason::ParentNameless,
                    anchor: Some(cur),
                    anchor_dropped: false,
                });
                self.inner.insert(cur, r);
                break r;
            };
            match self.parent_dir(parent_frn) {
                Err(reason) => {
                    // The directory itself cannot be placed: its subtree is cut off here.
                    let r = Err(Block {
                        reason,
                        anchor: Some(cur),
                        anchor_dropped: true,
                    });
                    self.inner.insert(cur, r);
                    break r;
                }
                Ok(p) => {
                    chain.push(cur);
                    cur = p;
                }
            }
        };
        // Unwind: each directory below inherits its parent's block or applies its own rule.
        let mut r = top;
        while let Some(d) = chain.pop() {
            r = match r {
                Err(b) => Err(b),
                Ok(()) => own_state(d, &self.dirs[&d]),
            };
            self.inner.insert(d, r);
        }
        r
    }

    /// Path components from the root (first names), `None` components if the chain breaks.
    fn path(&self, start: u64, mask: &PathMask) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        let mut cur = start;
        let mut complete = false;
        while seen.insert(cur) {
            if Some(cur) == self.root {
                complete = true;
                break;
            }
            let Some(d) = self.dirs.get(&cur) else { break };
            let Some((parent_frn, name)) = &d.first else {
                break;
            };
            parts.push(String::from_utf16_lossy(name));
            match self.parent_dir(*parent_frn) {
                Ok(p) => cur = p,
                Err(_) => break,
            }
        }
        parts.reverse();
        let masked = mask.mask(&parts);
        if complete {
            masked
        } else {
            // Not connected to the root: the components are relative to an unknown place.
            format!("<detached>{masked}")
        }
    }
}

/// Whether a placed directory shows its children.
fn own_state(rec: u64, d: &DirInfo) -> Result<(), Block> {
    let attrs = FileAttrs(d.attrs) | FileAttrs::DIRECTORY;
    let kind = match traversal_decision(true, attrs, ReparseTag(d.tag)) {
        Traversal::Follow | Traversal::File => return Ok(()),
        Traversal::NotFollowedLink => NotFollowedKind::Link,
        Traversal::NotFollowedUnknownReparse => NotFollowedKind::UnknownReparse,
        // A cloud directory is expanded from the MFT (see `ingest`); without child records
        // nothing is dropped below it either.
        Traversal::Unexpanded if ReparseTag(d.tag).is_cloud() => return Ok(()),
        Traversal::Unexpanded => NotFollowedKind::Unexpanded,
    };
    Err(Block {
        reason: DropReason::ParentNotFollowed {
            kind,
            tag: d.tag,
            attrs: d.attrs & !FileAttrs::DIRECTORY.0,
        },
        anchor: Some(rec),
        anchor_dropped: false,
    })
}
