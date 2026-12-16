//! Helpers shared by the real-volume tests (`mft_real`, `mft_vhdx`): record collection,
//! scanning a record list, per-folder summaries and the MFT vs walk differential.
#![allow(dead_code, clippy::print_stdout)]

use std::collections::BTreeMap;
use std::sync::Arc;

use ods_core::aggregate::{AggregatedTree, SizeMode, aggregate};
use ods_core::model::{NodeFlags, NodeId, VolumeInfo};
use ods_core::scan::{
    BuildLimits, CancelToken, ScanProgress, ScanRoot, ScanTree, run_scan, run_scan_with,
};
use ods_ipc::{MAX_NAME_UNITS, WireName, WireRecord};
use ods_mft::MftEntry;
use ods_win::mft_scanner::RecordStreamScanner;
use ods_win::mft_scanner::diag::{PathMask, human};
use ods_win::walk::WalkScanner;

/// The helper's mapping of a parser entry to a wire record (`mft_pipe::server`), without the
/// per-record name cap (test volumes stay far below it).
pub fn entry_to_wire(e: MftEntry) -> Option<WireRecord> {
    let names: Vec<WireName> = e
        .names
        .into_iter()
        .filter(|n| !n.name.is_empty() && n.name.len() <= MAX_NAME_UNITS)
        .map(|n| WireName {
            parent_frn: n.parent_frn,
            name: n.name,
        })
        .collect();
    if names.is_empty() {
        return None;
    }
    Some(WireRecord {
        frn: e.frn,
        is_dir: e.is_dir,
        attrs: e.attrs,
        reparse_tag: e.reparse_tag,
        logical: e.logical,
        allocated: e.allocated,
        created: e.created,
        modified: e.modified,
        accessed: e.accessed,
        link_count: e.link_count,
        ads_count: e.ads_count,
        ads_logical: e.ads_logical,
        ads_allocated: e.ads_allocated,
        names,
    })
}

/// Runs the fast-scan record mapping over `records` (no folder-only switch, so per-folder
/// counts stay exact).
pub fn scan_records(volume: VolumeInfo, records: Arc<Vec<WireRecord>>, root: &str) -> ScanTree {
    let scanner = RecordStreamScanner::new(
        volume,
        Box::new(move || {
            let r = Arc::clone(&records);
            Box::new((0..r.len()).map(move |i| r[i].clone()))
        }),
    );
    run_scan_with(
        &scanner,
        &ScanRoot::new(root),
        &ScanProgress::new(),
        &CancelToken::new(),
        BuildLimits {
            max_nodes: usize::MAX,
        },
    )
    .expect("record scan")
}

/// Walks `root` with the (non-elevated) walk scanner.
pub fn walk_tree(volume: VolumeInfo, root: &str) -> ScanTree {
    run_scan(
        &WalkScanner::new(volume),
        &ScanRoot::new(root),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .expect("walk")
}

/// Totals of one folder (or of the files directly in a folder).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderStats {
    pub files: u64,
    pub dirs: u64,
    pub logical: u64,
    pub allocated: u64,
}

impl FolderStats {
    fn add_file(&mut self, agg: &AggregatedTree, id: NodeId) {
        if agg.table().flags(id).contains(NodeFlags::LINK_EXTRA) {
            return;
        }
        self.files += 1;
        self.logical = self.logical.saturating_add(agg.size(id, SizeMode::Logical));
        self.allocated = self
            .allocated
            .saturating_add(agg.size(id, SizeMode::Allocated));
    }

    fn of_dir(agg: &AggregatedTree, id: NodeId) -> Self {
        let s = agg.stats(id).copied().unwrap_or_default();
        Self {
            files: u64::from(s.file_count),
            dirs: u64::from(s.dir_count),
            logical: s.logical,
            allocated: s.allocated,
        }
    }
}

/// One row of a [`folder_summary`].
#[derive(Debug, Clone)]
pub struct FolderRow {
    /// Masked path for printing.
    pub display: String,
    pub stats: FolderStats,
}

/// Lower-cased real path -> row. Keys are only used to match rows of two scans.
pub type Summary = BTreeMap<String, FolderRow>;

/// Folders whose children are listed one level deeper (depth 2 below the root).
const EXPAND: [&str; 4] = [
    "windows",
    "program files",
    "program files (x86)",
    "programdata",
];

fn is_dir(agg: &AggregatedTree, id: NodeId) -> bool {
    agg.table().flags(id).contains(NodeFlags::IS_DIR)
}

fn child_named(agg: &AggregatedTree, dir: NodeId, name: &str) -> Option<NodeId> {
    agg.children(dir, SizeMode::Logical)
        .iter()
        .copied()
        .find(|&c| agg.table().display_name(c).eq_ignore_ascii_case(name))
}

/// The node at `path` (components below the root, case-insensitive).
pub fn lookup(agg: &AggregatedTree, path: &[&str]) -> Option<NodeId> {
    let mut cur = agg.root();
    for c in path {
        cur = child_named(agg, cur, c)?;
    }
    Some(cur)
}

/// Lists `dir`'s child folders (and one row for the files directly in it) into `out`.
fn list_level(
    agg: &AggregatedTree,
    dir: NodeId,
    prefix: &[String],
    mask: &PathMask,
    out: &mut Summary,
) {
    let mut files = FolderStats::default();
    for &c in agg.children(dir, SizeMode::Logical) {
        if is_dir(agg, c) {
            let mut comps = prefix.to_vec();
            comps.push(agg.table().display_name(c).into_owned());
            out.insert(
                comps.join("\\").to_lowercase(),
                FolderRow {
                    display: mask.mask(&comps),
                    stats: FolderStats::of_dir(agg, c),
                },
            );
        } else {
            files.add_file(agg, c);
        }
    }
    let label = format!("{}\\(files)", mask.mask(prefix).trim_end_matches('\\'));
    out.insert(
        format!("{}\\(files)", prefix.join("\\").to_lowercase()),
        FolderRow {
            display: label,
            stats: files,
        },
    );
}

/// Per-folder totals: depth 1 below the root, depth 2 below `Windows`, `Program Files*`,
/// `ProgramData` and `Users\<user>` (the current user's profile, if `user` is given).
pub fn folder_summary(agg: &AggregatedTree, mask: &PathMask, user: Option<&str>) -> Summary {
    let mut out = Summary::new();
    let root = agg.root();
    list_level(agg, root, &[], mask, &mut out);
    for &c in agg.children(root, SizeMode::Logical) {
        let name = agg.table().display_name(c).into_owned();
        if is_dir(agg, c) && EXPAND.iter().any(|e| e.eq_ignore_ascii_case(&name)) {
            list_level(agg, c, &[name], mask, &mut out);
        }
    }
    if let Some(u) = user
        && let Some(users) = child_named(agg, root, "Users")
        && let Some(profile) = child_named(agg, users, u)
    {
        let comps = [
            agg.table().display_name(users).into_owned(),
            agg.table().display_name(profile).into_owned(),
        ];
        list_level(agg, profile, &comps, mask, &mut out);
    }
    out
}

/// Root totals of a tree.
pub fn root_stats(agg: &AggregatedTree) -> FolderStats {
    let mut s = FolderStats::of_dir(agg, agg.root());
    s.dirs += 1;
    s
}

/// Thresholds for printing a differential row.
#[derive(Debug, Clone, Copy)]
pub struct DiffThreshold {
    pub files: u64,
    pub bytes: u64,
}

impl DiffThreshold {
    /// From `ODS_DIFF_MIN_FILES` / `ODS_DIFF_MIN_MIB` (defaults 50 files / 64 MiB).
    pub fn from_env() -> Self {
        let get = |k: &str, d: u64| {
            std::env::var(k)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(d)
        };
        Self {
            files: get("ODS_DIFF_MIN_FILES", 50),
            bytes: get("ODS_DIFF_MIN_MIB", 64) << 20,
        }
    }
}

fn delta(a: u64, b: u64) -> i128 {
    i128::from(a) - i128::from(b)
}

fn sdelta_bytes(d: i128) -> String {
    let sign = if d < 0 { "-" } else { "+" };
    format!(
        "{sign}{}",
        human(u64::try_from(d.unsigned_abs()).unwrap_or(u64::MAX))
    )
}

/// One compared row: `(display, mft, walk)`.
pub type DiffRow = (String, FolderStats, FolderStats);

/// Rows of `mft` and `walk` whose difference exceeds `t`, largest allocated difference first.
pub fn diff_rows(mft: &Summary, walk: &Summary, t: DiffThreshold) -> Vec<DiffRow> {
    let mut keys: Vec<&String> = mft.keys().chain(walk.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut rows: Vec<DiffRow> = keys
        .into_iter()
        .filter_map(|k| {
            let m = mft.get(k);
            let w = walk.get(k);
            let display = m.or(w).map(|r| r.display.clone())?;
            let ms = m.map(|r| r.stats).unwrap_or_default();
            let ws = w.map(|r| r.stats).unwrap_or_default();
            let big = delta(ms.files, ws.files).unsigned_abs() >= u128::from(t.files)
                || delta(ms.allocated, ws.allocated).unsigned_abs() >= u128::from(t.bytes)
                || delta(ms.logical, ws.logical).unsigned_abs() >= u128::from(t.bytes)
                || m.is_none()
                || w.is_none();
            big.then_some((display, ms, ws))
        })
        .collect();
    rows.sort_by_key(|(_, m, w)| std::cmp::Reverse(delta(m.allocated, w.allocated).abs()));
    rows
}

/// Prints [`diff_rows`].
pub fn print_diff(mft: &Summary, walk: &Summary, t: DiffThreshold) {
    println!(
        "-- folders differing by >= {} files or >= {} (MFT - Walk; files / dirs / logical / allocated)",
        t.files,
        human(t.bytes)
    );
    for (display, m, w) in diff_rows(mft, walk, t) {
        println!(
            "{:>+9} files {:>+8} dirs {:>12} logical {:>12} allocated | MFT {:>9} files {:>10} | Walk {:>9} files {:>10}  {display}",
            delta(m.files, w.files),
            delta(m.dirs, w.dirs),
            sdelta_bytes(delta(m.logical, w.logical)),
            sdelta_bytes(delta(m.allocated, w.allocated)),
            m.files,
            human(m.allocated),
            w.files,
            human(w.allocated),
        );
    }
}

/// Prints a summary as a table (largest allocated first).
pub fn print_summary(label: &str, s: &Summary) {
    println!("-- {label}: folders (files / dirs / logical / allocated)");
    let mut rows: Vec<&FolderRow> = s.values().collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.stats.allocated));
    for r in rows {
        println!(
            "{:>9} files {:>8} dirs {:>12} logical {:>12} allocated  {}",
            r.stats.files,
            r.stats.dirs,
            human(r.stats.logical),
            human(r.stats.allocated),
            r.display
        );
    }
}

/// Prints root totals against the volume's used space (`GetDiskFreeSpaceExW`).
pub fn print_totals(label: &str, s: FolderStats, used: u64) {
    println!(
        "{label:<6} total: {:>9} files {:>8} dirs {:>12} logical {:>12} allocated ({} vs used space {}: {})",
        s.files,
        s.dirs,
        human(s.logical),
        human(s.allocated),
        human(s.allocated),
        human(used),
        sdelta_bytes(delta(s.allocated, used)),
    );
}

/// Aggregates a tree.
pub fn agg(tree: ScanTree) -> AggregatedTree {
    aggregate(tree)
}
