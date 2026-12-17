//! The detection stages of [`find_duplicates`] (see the [module docs](super)).

use std::collections::HashMap;
use std::path::PathBuf;

use rayon::prelude::*;

use super::{
    ContentFile, ContentReader, DuplicateError, DuplicateExclusion, DuplicateFile, DuplicateGroup,
    DuplicateOptions, DuplicateProgress, DuplicateReport, DuplicateStage, DuplicateSummary,
    ExclusionCount, ExpectedFile, FileIdentity, Hash, MAX_CONCURRENCY, PARTIAL_BLOCK, READ_CHUNK,
    ReadError,
};
use crate::aggregate::SizeMode;
use crate::attrs::FileAttrs;
use crate::cloud::has_cloud_markers;
use crate::model::{FileTime, FsId, NodeFlags, NodeId, NodeTable, StreamInfo};
use crate::pipeline::ScanContext;
use crate::pipeline::{has_unsupported_name, representable};
use crate::query::path_of;
use crate::scan::CancelToken;
use crate::verdict::{Reason, Verdict};

/// A file that passed the filters.
#[derive(Debug, Clone)]
struct Candidate {
    node: NodeId,
    size: u64,
    allocated: u64,
    modified: FileTime,
    fs_id: Option<FsId>,
    link_count: Option<u32>,
    streams: Option<StreamInfo>,
    /// Names of the file in the tree (primary plus merged hardlink names).
    names_in_tree: usize,
    path: PathBuf,
}

/// Outcome of hashing one file.
enum Hashed {
    Ok {
        hash: Hash,
        identity: Option<FileIdentity>,
    },
    Changed,
    Cloud,
    Failed,
    Cancelled,
}

#[derive(Default)]
struct Tally {
    excluded: HashMap<DuplicateExclusion, (u64, u64)>,
    hardlink_names: u64,
    files_read: u64,
    changed: u64,
    cloud_at_read: u64,
    read_failed: u64,
}

impl Tally {
    fn exclude(&mut self, r: DuplicateExclusion, bytes: u64) {
        let e = self.excluded.entry(r).or_default();
        e.0 += 1;
        e.1 = e.1.saturating_add(bytes);
    }
}

/// Why a file row is not a candidate (`None`: it is one).
fn exclusion(ctx: &ScanContext<'_>, id: NodeId, min_size: u64) -> Option<DuplicateExclusion> {
    let table = ctx.tree.table();
    let size = table.logical(id);
    if size == 0 {
        return Some(DuplicateExclusion::Empty);
    }
    if size < min_size {
        return Some(DuplicateExclusion::TooSmall);
    }
    if ctx.removed.is_removed(table, id) {
        return Some(DuplicateExclusion::AlreadyRemoved);
    }
    let code = ctx.classification.code(id);
    match code.verdict() {
        Verdict::Keep => {
            return Some(match code.reason() {
                Reason::Denied(_) => DuplicateExclusion::Denied,
                Reason::SyncFolder(_)
                | Reason::CloudFile { .. }
                | Reason::UnregisteredSyncFolder(_) => DuplicateExclusion::SyncFolder,
                Reason::CloudPlaceholder => DuplicateExclusion::CloudPlaceholder,
                _ => DuplicateExclusion::Keep,
            });
        }
        // Inside a registered sync root: deleting or relinking changes the cloud copy.
        Verdict::OnlineOnlyCandidate => return Some(DuplicateExclusion::SyncFolder),
        _ => {}
    }
    if code.cloud().is_some() {
        return Some(DuplicateExclusion::SyncFolder);
    }
    // Fail-safe on the file's own scan record, in addition to the classification.
    let attrs = table.attrs(id);
    let tag = table.reparse_tag(id);
    let flags = table.flags(id);
    if has_cloud_markers(attrs, tag)
        || attrs.intersects(FileAttrs::OFFLINE)
        || flags.contains(NodeFlags::ONLINE_ONLY)
        || flags.contains(NodeFlags::UNEXPANDED)
    {
        return Some(DuplicateExclusion::CloudPlaceholder);
    }
    if attrs.contains(FileAttrs::REPARSE_POINT)
        || tag.is_some()
        || flags.contains(NodeFlags::NOT_FOLLOWED)
    {
        return Some(DuplicateExclusion::ReparsePoint);
    }
    if !representable(table, id) {
        return Some(DuplicateExclusion::UnrepresentablePath);
    }
    if has_unsupported_name(table, id) {
        return Some(DuplicateExclusion::UnsupportedName);
    }
    None
}

fn is_file_row(table: &NodeTable, id: NodeId) -> bool {
    let f = table.flags(id);
    !f.contains(NodeFlags::IS_DIR)
        && !table.attrs(id).is_dir()
        && !f.contains(NodeFlags::FOLDED_FILES)
        && table.parent(id).is_some()
}

fn collect(ctx: &ScanContext<'_>, min_size: u64, tally: &mut Tally) -> Vec<Candidate> {
    let tree = ctx.tree;
    let table = tree.table();
    let mut out = Vec::new();
    for i in 0..table.len() {
        let id = NodeId(i as u32);
        if !is_file_row(table, id) {
            continue;
        }
        if table.flags(id).contains(NodeFlags::LINK_EXTRA) {
            // Counted once through its owner row.
            if table.logical(id) >= min_size {
                tally.hardlink_names += 1;
            }
            continue;
        }
        if let Some(r) = exclusion(ctx, id, min_size) {
            tally.exclude(r, table.logical(id));
            continue;
        }
        let Ok(path) = path_of(tree, id) else {
            continue;
        };
        out.push(Candidate {
            node: id,
            size: table.logical(id),
            allocated: tree.size(id, SizeMode::Allocated),
            modified: table.times(id).modified,
            fs_id: table.fs_id(id),
            link_count: table.link_count(id),
            streams: table.streams(id),
            names_in_tree: table.names_of(id).count(),
            path: PathBuf::from(path),
        });
    }
    out
}

/// Byte ranges hashed in the partial stage: head and tail (the whole file when it is at most
/// two blocks, so the partial hash is the full hash).
fn partial_ranges(size: u64) -> [(u64, u64); 2] {
    if size <= 2 * PARTIAL_BLOCK {
        let head = size.min(PARTIAL_BLOCK);
        [(0, head), (head, size)]
    } else {
        [(0, PARTIAL_BLOCK), (size - PARTIAL_BLOCK, size)]
    }
}

fn covers_whole_file(size: u64) -> bool {
    size <= 2 * PARTIAL_BLOCK
}

fn read_range(
    file: &mut dyn ContentFile,
    (start, end): (u64, u64),
    buf: &mut [u8],
    hasher: &mut blake3::Hasher,
    cancel: &CancelToken,
    progress: &DuplicateProgress,
) -> Result<u64, Option<ReadError>> {
    let mut pos = start;
    while pos < end {
        if cancel.is_cancelled() {
            return Err(None);
        }
        let want = usize::try_from(end - pos)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let n = file.read_at(pos, &mut buf[..want]).map_err(Some)?;
        if n == 0 {
            // Shorter than recorded: it changed.
            return Err(Some(ReadError::Changed));
        }
        let n = n.min(want);
        hasher.update(&buf[..n]);
        pos += n as u64;
        progress.add_bytes(n as u64);
    }
    Ok(end - start)
}

fn hash_file(
    reader: &dyn ContentReader,
    c: &Candidate,
    expect: &ExpectedFile,
    ranges: &[(u64, u64)],
    cancel: &CancelToken,
    progress: &DuplicateProgress,
    bytes_read: &std::sync::atomic::AtomicU64,
) -> Hashed {
    if cancel.is_cancelled() {
        return Hashed::Cancelled;
    }
    let outcome = (|| {
        let mut file = reader.open(&c.path, expect).map_err(Some)?;
        let identity = file.identity();
        let len: u64 = ranges.iter().map(|(s, e)| e - s).sum();
        let mut buf = vec![
            0u8;
            usize::try_from(len)
                .unwrap_or(READ_CHUNK)
                .clamp(1, READ_CHUNK)
        ];
        let mut hasher = blake3::Hasher::new();
        for &r in ranges {
            let n = read_range(file.as_mut(), r, &mut buf, &mut hasher, cancel, progress)?;
            bytes_read.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
        }
        file.verify_unchanged().map_err(Some)?;
        Ok::<_, Option<ReadError>>(Hashed::Ok {
            hash: *hasher.finalize().as_bytes(),
            identity,
        })
    })();
    progress.file_done();
    match outcome {
        Ok(h) => h,
        Err(None) => Hashed::Cancelled,
        Err(Some(ReadError::Changed)) => Hashed::Changed,
        Err(Some(ReadError::CloudFile)) => Hashed::Cloud,
        // Locked files, permissions, vanished files: expected, counted only.
        Err(Some(_)) => Hashed::Failed,
    }
}

/// One physical file during detection: the candidate index plus merged names.
#[derive(Debug, Clone)]
struct Phys {
    cand: usize,
    merged: Vec<usize>,
    identity: Option<FileIdentity>,
    hash: Hash,
}

/// Runs one read stage over `items` (candidate indices with the ranges to hash).
#[allow(clippy::too_many_arguments)]
fn run_stage(
    pool: Option<&rayon::ThreadPool>,
    reader: &dyn ContentReader,
    cands: &[Candidate],
    items: &[(usize, Option<FsId>)],
    full: bool,
    cancel: &CancelToken,
    progress: &DuplicateProgress,
    bytes_read: &std::sync::atomic::AtomicU64,
) -> Vec<Hashed> {
    let work = |&(i, known_id): &(usize, Option<FsId>)| {
        let c = &cands[i];
        let expect = ExpectedFile {
            size: c.size,
            modified: c.modified,
            fs_id: c.fs_id.or(known_id),
        };
        let ranges: Vec<(u64, u64)> = if full {
            vec![(0, c.size)]
        } else {
            partial_ranges(c.size).to_vec()
        };
        hash_file(reader, c, &expect, &ranges, cancel, progress, bytes_read)
    };
    match pool {
        Some(p) => p.install(|| items.par_iter().map(work).collect()),
        None => items.iter().map(work).collect(),
    }
}

/// Merges files with the same identity (names of one physical file) within one size group;
/// the lowest candidate index (node id) stays. Only on volumes with stable file ids.
fn merge_identities(phys: Vec<Phys>, stable: bool) -> Vec<Phys> {
    if !stable {
        return phys;
    }
    let mut out: Vec<Phys> = Vec::with_capacity(phys.len());
    let mut seen: HashMap<FileIdentity, usize> = HashMap::new();
    for p in phys {
        match p.identity {
            Some(id) => {
                if let Some(&k) = seen.get(&id) {
                    out[k].merged.push(p.cand);
                    out[k].merged.extend(p.merged);
                } else {
                    seen.insert(id, out.len());
                    out.push(p);
                }
            }
            None => out.push(p),
        }
    }
    out
}

/// Groups physical files by hash; keeps groups of two or more.
fn by_hash(phys: Vec<Phys>) -> Vec<Vec<Phys>> {
    let mut m: HashMap<Hash, Vec<Phys>> = HashMap::new();
    for p in phys {
        m.entry(p.hash).or_default().push(p);
    }
    m.into_values().filter(|g| g.len() >= 2).collect()
}

/// Finds duplicate files in a classified scan (see the [module docs](super)).
///
/// # Errors
/// [`DuplicateError::FolderOnly`] for folder-only scans, [`DuplicateError::Cancelled`] once
/// `cancel` is set.
pub fn find_duplicates(
    ctx: &ScanContext<'_>,
    reader: &dyn ContentReader,
    options: DuplicateOptions,
    progress: &DuplicateProgress,
    cancel: &CancelToken,
) -> Result<DuplicateReport, DuplicateError> {
    if ctx.tree.is_folder_only() || ctx.classification.is_folder_only() {
        return Err(DuplicateError::FolderOnly);
    }
    let min_size = options.min_size.max(1);
    let concurrency = options.concurrency.clamp(1, MAX_CONCURRENCY);
    let stable = ctx.tree.volume().fs_id_stable;
    progress.begin(DuplicateStage::Grouping, 0, 0);

    let mut tally = Tally::default();
    let cands = collect(ctx, min_size, &mut tally);
    if cancel.is_cancelled() {
        return Err(DuplicateError::Cancelled);
    }

    // Stage 1: by size.
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, c) in cands.iter().enumerate() {
        by_size.entry(c.size).or_default().push(i);
    }
    let mut size_groups: Vec<Vec<usize>> = by_size.into_values().filter(|g| g.len() >= 2).collect();
    // Deterministic order (the result is sorted again at the end).
    size_groups.sort_by_key(|g| std::cmp::Reverse(cands[g[0]].size));

    let pool = (concurrency > 1)
        .then(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(concurrency)
                .thread_name(|i| format!("ods-dup-{i}"))
                .build()
                .ok()
        })
        .flatten();
    let bytes_read = std::sync::atomic::AtomicU64::new(0);

    // Stage 2: head and tail.
    let items: Vec<(usize, Option<FsId>)> =
        size_groups.iter().flatten().map(|&i| (i, None)).collect();
    progress.begin(
        DuplicateStage::Partial,
        items.len() as u64,
        items
            .iter()
            .map(|&(i, _)| {
                partial_ranges(cands[i].size)
                    .iter()
                    .map(|(s, e)| e - s)
                    .sum::<u64>()
            })
            .sum(),
    );
    let results = run_stage(
        pool.as_ref(),
        reader,
        &cands,
        &items,
        false,
        cancel,
        progress,
        &bytes_read,
    );
    tally.files_read += items.len() as u64;
    if cancel.is_cancelled() {
        return Err(DuplicateError::Cancelled);
    }
    let mut partial: HashMap<usize, (Hash, Option<FileIdentity>)> = HashMap::new();
    for (&(i, _), r) in items.iter().zip(results) {
        match r {
            Hashed::Ok { hash, identity } => {
                partial.insert(i, (hash, identity));
            }
            Hashed::Changed => tally.changed += 1,
            Hashed::Cloud => tally.cloud_at_read += 1,
            Hashed::Failed => tally.read_failed += 1,
            Hashed::Cancelled => return Err(DuplicateError::Cancelled),
        }
    }

    // Partial groups; small files are final already.
    let mut finals: Vec<Vec<Phys>> = Vec::new();
    let mut need_full: Vec<Vec<Phys>> = Vec::new();
    for g in &size_groups {
        let phys: Vec<Phys> = g
            .iter()
            .filter_map(|&i| {
                partial.get(&i).map(|&(hash, identity)| Phys {
                    cand: i,
                    merged: Vec::new(),
                    identity,
                    hash,
                })
            })
            .collect();
        let phys = merge_identities(phys, stable);
        for hg in by_hash(phys) {
            if covers_whole_file(cands[hg[0].cand].size) {
                finals.push(hg);
            } else {
                need_full.push(hg);
            }
        }
    }

    // Stage 3: whole files.
    let items: Vec<(usize, Option<FsId>)> = need_full
        .iter()
        .flatten()
        .map(|p| (p.cand, p.identity.map(|i| i.fs_id)))
        .collect();
    progress.begin(
        DuplicateStage::Full,
        items.len() as u64,
        items.iter().map(|&(i, _)| cands[i].size).sum(),
    );
    let results = run_stage(
        pool.as_ref(),
        reader,
        &cands,
        &items,
        true,
        cancel,
        progress,
        &bytes_read,
    );
    if cancel.is_cancelled() {
        return Err(DuplicateError::Cancelled);
    }
    let mut full: HashMap<usize, (Hash, Option<FileIdentity>)> = HashMap::new();
    for (&(i, _), r) in items.iter().zip(results) {
        match r {
            Hashed::Ok { hash, identity } => {
                full.insert(i, (hash, identity));
            }
            Hashed::Changed => tally.changed += 1,
            Hashed::Cloud => tally.cloud_at_read += 1,
            Hashed::Failed => tally.read_failed += 1,
            Hashed::Cancelled => return Err(DuplicateError::Cancelled),
        }
    }
    for g in need_full {
        let phys: Vec<Phys> = g
            .into_iter()
            .filter_map(|mut p| {
                let &(hash, identity) = full.get(&p.cand)?;
                // A different file now stands at the path (replaced between the stages).
                if stable && p.identity.is_some() && identity.is_some() && identity != p.identity {
                    tally.changed += 1;
                    return None;
                }
                p.hash = hash;
                Some(p)
            })
            .collect();
        finals.extend(by_hash(phys));
    }

    let mut groups: Vec<DuplicateGroup> = finals
        .into_iter()
        .map(|g| build_group(ctx, &cands, g))
        .collect();
    groups.sort_by(|a, b| {
        b.reclaimable
            .cmp(&a.reclaimable)
            .then(b.size.cmp(&a.size))
            .then(a.hash.cmp(&b.hash))
    });

    let mut excluded: Vec<ExclusionCount> = DuplicateExclusion::ALL
        .iter()
        .filter_map(|&r| {
            tally
                .excluded
                .get(&r)
                .map(|&(files, bytes)| ExclusionCount {
                    reason: r,
                    files,
                    bytes,
                })
        })
        .collect();
    excluded.retain(|e| e.files > 0);
    let summary = DuplicateSummary {
        groups: u32::try_from(groups.len()).unwrap_or(u32::MAX),
        files: u32::try_from(groups.iter().map(|g| g.files.len()).sum::<usize>())
            .unwrap_or(u32::MAX),
        reclaimable: groups.iter().map(|g| g.reclaimable).sum(),
        min_size,
        candidates: cands.len() as u64,
        candidate_bytes: cands.iter().map(|c| c.size).sum(),
        hardlink_names: tally.hardlink_names,
        files_read: tally.files_read,
        bytes_read: bytes_read.into_inner(),
        changed: tally.changed,
        cloud_at_read: tally.cloud_at_read,
        read_failed: tally.read_failed,
        excluded,
    };
    progress.begin(DuplicateStage::Done, 0, 0);
    Ok(DuplicateReport { groups, summary })
}

fn build_group(ctx: &ScanContext<'_>, cands: &[Candidate], g: Vec<Phys>) -> DuplicateGroup {
    let table = ctx.tree.table();
    let size = cands[g[0].cand].size;
    let hash = g[0].hash;
    let mut files: Vec<DuplicateFile> = g
        .into_iter()
        .map(|p| {
            let c = &cands[p.cand];
            let mut other_paths: Vec<String> = table
                .names_of(c.node)
                .skip(1)
                .map(|(parent, name)| join(ctx, parent, &table.names().display(name)))
                .collect();
            let mut names = c.names_in_tree;
            for &m in &p.merged {
                other_paths.push(cands[m].path.to_string_lossy().into_owned());
                names += cands[m].names_in_tree;
            }
            let freeable = freeable(c.allocated, c.link_count, names);
            DuplicateFile {
                node: c.node,
                merged: p.merged.iter().map(|&m| cands[m].node).collect(),
                path: c.path.to_string_lossy().into_owned(),
                other_paths,
                allocated: c.allocated,
                freeable,
                modified: c.modified,
                link_count: c.link_count,
                streams: c.streams,
                identity: p.identity,
                verdict: ctx.classification.verdict(c.node),
            }
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path).then(a.node.cmp(&b.node)));
    let total: u64 = files.iter().map(|f| f.freeable).sum();
    // Keeping the copy that frees the least frees the most.
    let smallest = files.iter().map(|f| f.freeable).min().unwrap_or(0);
    DuplicateGroup {
        size,
        hash,
        files,
        reclaimable: total - smallest,
    }
}

/// Bytes freed by removing the `names_in_tree` names of a file: none when its link count
/// says that names outside the scanned tree keep the data alive (unknown counts: all).
pub(super) fn freeable(allocated: u64, link_count: Option<u32>, names_in_tree: usize) -> u64 {
    if link_count.is_some_and(|n| n as usize > names_in_tree) {
        0
    } else {
        allocated
    }
}

/// Display path of `name` inside `parent` (as [`path_of`] joins).
fn join(ctx: &ScanContext<'_>, parent: NodeId, name: &str) -> String {
    let mut p = path_of(ctx.tree, parent).unwrap_or_default();
    if !p.is_empty() && !p.ends_with(['\\', '/']) {
        p.push('\\');
    }
    p.push_str(name);
    p
}
