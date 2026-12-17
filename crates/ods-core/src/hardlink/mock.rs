//! In-memory file system for hardlink tests: [`MockLinkFs`] implements [`HardlinkOps`],
//! [`RecycleBin`], [`Revalidator`] and [`FreeSpace`] over one coherent state (names → file ids
//! → files with contents), with scriptable failures ([`MockFault`]) and simulated crashes
//! ([`MockLinkFs::crash_after`]: the mock panics right after the given step took effect, which
//! tests catch with `std::panic::catch_unwind` to model a killed process).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{
    HardlinkError, HardlinkOp, HardlinkOps, HardlinkRefusal, HeldFile, HeldPair, LinkedState,
    SecurityInfo, Which,
};
use crate::attrs::{FileAttrs, ReparseTag};
use crate::canon::{CanonicalPath, fold};
use crate::journal::{NotRunReason, Outcome};
use crate::model::{FileTime, FsId, NodeFlags, NodeId};
use crate::pipeline::{FreeSpace, ObserveError, Observed, Revalidator, ScanContext, SkipCode};
use crate::query::path_of;
use crate::recycle::{
    BatchItem, BatchReport, CapacitySource, PermanentDeleteConsent, RecycleBin, RestoreCheck,
    RestoreError, StopReason, VolumeBin,
};
use crate::scan::CancelToken;
use crate::volume::DriveType;

/// `ERROR_ALREADY_EXISTS`.
pub const ERROR_ALREADY_EXISTS: u32 = 183;
/// `ERROR_SHARING_VIOLATION`.
pub const ERROR_SHARING_VIOLATION: u32 = 32;
/// `ERROR_ACCESS_DENIED`.
pub const ERROR_ACCESS_DENIED: u32 = 5;

/// A file of the mock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockFile {
    /// Contents.
    pub content: Vec<u8>,
    /// Attributes.
    pub attrs: FileAttrs,
    /// Reparse tag.
    pub reparse_tag: ReparseTag,
    /// Last write time.
    pub modified: FileTime,
    /// Alternate data streams (`None`: cannot be listed).
    pub streams: Option<u32>,
    /// Owner and DACL (`None`: unreadable).
    pub security: Option<SecurityInfo>,
    /// Extended attributes in bytes (`None`: cannot be read).
    pub ea: Option<u32>,
    /// Open for writing by someone else.
    pub in_use: bool,
}

impl MockFile {
    /// A plain file with `content`, the default owner and DACL.
    pub fn new(content: Vec<u8>, modified: FileTime) -> Self {
        Self {
            content,
            attrs: FileAttrs::ARCHIVE,
            reparse_tag: ReparseTag::NONE,
            modified,
            streams: Some(0),
            security: Some(default_security()),
            ea: Some(0),
            in_use: false,
        }
    }
}

/// The owner / DACL every mock file starts with.
pub fn default_security() -> SecurityInfo {
    SecurityInfo {
        owner: vec![1, 5, 0, 0, 0, 0, 0, 5, 21, 0, 0, 0, 1],
        dacl: Some(vec![vec![0, 0x10, 20, 0, 0xFF, 1, 0x1F, 0]]),
        dacl_protected: false,
        label: Vec::new(),
    }
}

/// Where a [`MockFault`] or a crash applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MockPoint {
    /// [`HeldPair::rename_replace`].
    Rename,
    /// [`HeldPair::link`].
    Link,
    /// [`HeldPair::rename_back`].
    RenameBack,
    /// [`HardlinkOps::remove_link`].
    RemoveLink,
    /// [`HardlinkOps::rename_file`].
    RenameFile,
    /// [`RecycleBin::recycle`].
    Recycle,
    /// [`RecycleBin::restore`].
    Restore,
}

/// A scripted failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockFault {
    /// The operation at the point fails with this OS code (changing nothing).
    Fail(MockPoint, u32),
    /// `recycle` refuses: the item is skipped `notRecyclable` and the batch stops
    /// ([`StopReason::Refused`]).
    RecycleRefused,
    /// `link` reports success but links nothing (the verification must catch it).
    LinkSilentlyNothing,
    /// `recycle` moves the item to the bin but reports a failure with this code (an executor
    /// that ended without a completion notice).
    RecycleMovesThenFails(u32),
    /// `open_pair` adds a name (`<keep>.gained`) to the kept file right before reading its
    /// facts (a name gained after re-validation).
    GainKeepLinkOnOpen,
}

#[derive(Default)]
struct State {
    root_display: String,
    root: Option<CanonicalPath>,
    serial: u64,
    fs_name: String,
    /// folded display path → (display path, file id)
    names: BTreeMap<String, (String, FsId)>,
    files: HashMap<FsId, MockFile>,
    /// recycle id → (original display path, file id)
    bin: BTreeMap<String, (String, FsId)>,
    next_id: u128,
    next_bin: u32,
    faults: Vec<MockFault>,
    crash_after: Option<MockPoint>,
    held: HashSet<FsId>,
    events: Vec<String>,
}

fn guard(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn key(p: &str) -> String {
    fold(&p.replace('/', "\\"))
}

/// The in-memory file system (see the [module docs](self)).
#[derive(Default)]
pub struct MockLinkFs {
    st: Mutex<State>,
}

impl MockLinkFs {
    /// An empty NTFS volume with serial `serial` whose display paths start with
    /// `root_display` and map to canonical paths below `root`.
    pub fn new(root_display: &str, root: CanonicalPath, serial: u64) -> Self {
        let fs = Self::default();
        {
            let mut st = guard(&fs.st);
            st.root_display = root_display.to_owned();
            st.root = Some(root);
            st.serial = serial;
            st.fs_name = "NTFS".into();
            st.next_id = 1 << 40;
        }
        fs
    }

    /// Every file of `ctx`'s scan with its scan-time identity, size and last write time.
    /// Contents are `size` bytes of `0x5A` (so files of equal size are byte-identical).
    ///
    /// # Panics
    /// If a file of the scan has no file id.
    pub fn from_scan(ctx: &ScanContext<'_>) -> Self {
        let tree = ctx.tree;
        let t = tree.table();
        let root_display = path_of(tree, tree.root()).unwrap_or_default();
        let fs = Self::new(&root_display, ctx.root.clone(), tree.volume().serial);
        for i in 0..tree.len() {
            let id = NodeId(i as u32);
            let flags = t.flags(id);
            if flags.contains(NodeFlags::IS_DIR) || flags.contains(NodeFlags::FOLDED_FILES) {
                continue;
            }
            let Ok(path) = path_of(tree, id) else {
                continue;
            };
            let fid = t.fs_id(id).expect("mock files need file ids");
            let mut st = guard(&fs.st);
            st.files.entry(fid).or_insert_with(|| {
                let mut f = MockFile::new(
                    vec![0x5A; usize::try_from(t.logical(id)).unwrap_or(0)],
                    t.times(id).modified,
                );
                f.attrs = t.attrs(id);
                f.reparse_tag = t.reparse_tag(id);
                f.streams = Some(t.streams(id).map_or(0, |s| s.count));
                f
            });
            st.names.insert(key(&path), (path, fid));
        }
        fs
    }

    /// Adds a file at `path` with `content`; returns its id.
    pub fn add(&self, path: &str, content: &[u8], modified: FileTime) -> FsId {
        let mut st = guard(&self.st);
        st.next_id += 1;
        let id = FsId(st.next_id);
        st.files
            .insert(id, MockFile::new(content.to_vec(), modified));
        st.names.insert(key(path), (path.to_owned(), id));
        id
    }

    /// Changes the file named `path`.
    ///
    /// # Panics
    /// If nothing has that name.
    pub fn change(&self, path: &str, f: impl FnOnce(&mut MockFile)) {
        let mut st = guard(&self.st);
        let id = st.names.get(&key(path)).expect("no such name").1;
        f(st.files.get_mut(&id).expect("file"));
    }

    /// Sets the file system name (`NTFS` by default).
    pub fn set_fs_name(&self, name: &str) {
        guard(&self.st).fs_name = name.to_owned();
    }

    /// Adds a scripted failure.
    pub fn fault(&self, f: MockFault) {
        guard(&self.st).faults.push(f);
    }

    /// Panics right after `point` took effect (once).
    pub fn crash_after(&self, point: MockPoint) {
        guard(&self.st).crash_after = Some(point);
    }

    /// The file id named by `path`.
    pub fn id_of(&self, path: &str) -> Option<FsId> {
        guard(&self.st).names.get(&key(path)).map(|e| e.1)
    }

    /// The contents of the file named `path`.
    pub fn content(&self, path: &str) -> Option<Vec<u8>> {
        let st = guard(&self.st);
        let id = st.names.get(&key(path))?.1;
        st.files.get(&id).map(|f| f.content.clone())
    }

    /// Number of names of the file named `path`.
    pub fn links(&self, path: &str) -> u32 {
        let st = guard(&self.st);
        st.names
            .get(&key(path))
            .map_or(0, |e| Self::link_count(&st, e.1))
    }

    /// Display paths of all names, sorted.
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = guard(&self.st)
            .names
            .values()
            .map(|e| e.0.clone())
            .collect();
        v.sort();
        v
    }

    /// Recycle Bin contents: `(recycle id, original path)`.
    pub fn bin(&self) -> Vec<(String, String)> {
        guard(&self.st)
            .bin
            .iter()
            .map(|(k, v)| (k.clone(), v.0.clone()))
            .collect()
    }

    /// Removes an item from the Recycle Bin (as if the bin was emptied).
    pub fn purge(&self, recycle_id: &str) {
        guard(&self.st).bin.remove(recycle_id);
    }

    /// Removes a name (as a user would delete it).
    pub fn delete_name(&self, path: &str) {
        guard(&self.st).names.remove(&key(path));
    }

    /// Adds `n` more names (`{path}.link{i}`) to the file named `path`.
    ///
    /// # Panics
    /// If nothing has that name.
    pub fn add_link(&self, path: &str, n: u32) {
        let mut st = guard(&self.st);
        let id = st.names.get(&key(path)).expect("no such name").1;
        for i in 0..n {
            let name = format!("{path}.link{i}");
            st.names.insert(key(&name), (name, id));
        }
    }

    /// What happened, in order (`rename a -> b`, `link b`, `unlink b`, `recycle t`, …).
    pub fn events(&self) -> Vec<String> {
        guard(&self.st).events.clone()
    }

    fn link_count(st: &State, id: FsId) -> u32 {
        u32::try_from(st.names.values().filter(|e| e.1 == id).count()).unwrap_or(u32::MAX)
    }

    fn canon(st: &State, display: &str) -> CanonicalPath {
        let root = st
            .root
            .clone()
            .unwrap_or_else(|| CanonicalPath::new("{mock}", ""));
        let rel = display
            .strip_prefix(st.root_display.as_str())
            .unwrap_or(display);
        let mut p = root;
        for c in rel.split(['\\', '/']).filter(|c| !c.is_empty()) {
            p = p.join(c);
        }
        p
    }

    fn observe_locked(st: &State, path: &str) -> Option<Observed> {
        let (display, id) = st.names.get(&key(path))?.clone();
        let f = st.files.get(&id)?;
        let mut attrs = f.attrs;
        if f.reparse_tag.is_some() {
            attrs |= FileAttrs::REPARSE_POINT;
        }
        Some(Observed {
            attrs,
            reparse_tag: f.reparse_tag,
            size: f.content.len() as u64,
            modified: f.modified,
            fs_id: Some(id),
            volume_serial: Some(st.serial),
            link_count: Some(Self::link_count(st, id)),
            final_path: Some(Self::canon(st, &display)),
        })
    }

    fn held_file(st: &State, path: &str) -> Option<HeldFile> {
        let id = st.names.get(&key(path))?.1;
        let f = st.files.get(&id)?;
        Some(HeldFile {
            observed: Self::observe_locked(st, path)?,
            fs_name: st.fs_name.clone(),
            alternate_streams: f.streams,
            extended_attributes: f.ea,
            security: f.security.clone(),
        })
    }

    fn take_fault(st: &mut State, point: MockPoint) -> Option<u32> {
        let pos = st
            .faults
            .iter()
            .position(|f| matches!(f, MockFault::Fail(p, _) if *p == point))?;
        match st.faults.remove(pos) {
            MockFault::Fail(_, code) => Some(code),
            _ => None,
        }
    }

    fn take(st: &mut State, f: &MockFault) -> bool {
        match st.faults.iter().position(|x| x == f) {
            Some(pos) => {
                st.faults.remove(pos);
                true
            }
            None => false,
        }
    }

    /// Panics (outside the lock) if a crash was scheduled after `point`.
    fn crash_point(&self, point: MockPoint) {
        let crash = {
            let mut st = guard(&self.st);
            if st.crash_after == Some(point) {
                st.crash_after = None;
                true
            } else {
                false
            }
        };
        if crash {
            panic!("mock crash after {point:?}");
        }
    }

    /// Moves the name `from` to `to` (never replacing).
    fn move_name(
        st: &mut State,
        from: &str,
        to: &str,
        op: HardlinkOp,
    ) -> Result<(), HardlinkError> {
        if st.names.contains_key(&key(to)) {
            return Err(HardlinkError::Os {
                code: ERROR_ALREADY_EXISTS,
                op,
            });
        }
        let (_, id) = st.names.remove(&key(from)).ok_or(HardlinkError::Observe {
            which: Which::Replace,
            error: ObserveError::NotFound,
        })?;
        st.names.insert(key(to), (to.to_owned(), id));
        st.events.push(format!("rename {from} -> {to}"));
        Ok(())
    }
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A pair held by [`MockLinkFs::open_pair`].
struct MockPair<'a> {
    fs: &'a MockLinkFs,
    keep_path: String,
    replace_path: String,
    temp: Option<String>,
    keep_id: FsId,
    replace_id: FsId,
    keep: HeldFile,
    replace: HeldFile,
    keep_held: bool,
}

impl Drop for MockPair<'_> {
    fn drop(&mut self) {
        let mut st = guard(&self.fs.st);
        st.held.remove(&self.replace_id);
        if self.keep_held {
            st.held.remove(&self.keep_id);
        }
    }
}

impl HeldPair for MockPair<'_> {
    fn keep(&self) -> &HeldFile {
        &self.keep
    }

    fn replace(&self) -> &HeldFile {
        &self.replace
    }

    fn contents_equal(&mut self, cancel: &CancelToken) -> Result<bool, HardlinkError> {
        if cancel.is_cancelled() {
            return Err(HardlinkError::Cancelled);
        }
        let st = guard(&self.fs.st);
        let a = st.files.get(&self.keep_id).map(|f| &f.content);
        let b = st.files.get(&self.replace_id).map(|f| &f.content);
        Ok(a.is_some() && a == b)
    }

    fn rename_replace(&mut self, temp: &Path) -> Result<(), HardlinkError> {
        {
            let mut st = guard(&self.fs.st);
            if let Some(code) = MockLinkFs::take_fault(&mut st, MockPoint::Rename) {
                return Err(HardlinkError::Os {
                    code,
                    op: HardlinkOp::Rename,
                });
            }
            MockLinkFs::move_name(&mut st, &self.replace_path, &s(temp), HardlinkOp::Rename)?;
        }
        self.temp = Some(s(temp));
        self.fs.crash_point(MockPoint::Rename);
        Ok(())
    }

    fn link(&mut self) -> Result<(), HardlinkError> {
        {
            let mut st = guard(&self.fs.st);
            if let Some(code) = MockLinkFs::take_fault(&mut st, MockPoint::Link) {
                return Err(HardlinkError::Os {
                    code,
                    op: HardlinkOp::Link,
                });
            }
            if MockLinkFs::take(&mut st, &MockFault::LinkSilentlyNothing) {
                return Ok(());
            }
            if st.names.contains_key(&key(&self.replace_path)) {
                return Err(HardlinkError::Os {
                    code: ERROR_ALREADY_EXISTS,
                    op: HardlinkOp::Link,
                });
            }
            // CreateHardLinkW resolves A by path: it must still name A's file.
            if st.names.get(&key(&self.keep_path)).map(|e| e.1) != Some(self.keep_id) {
                return Err(HardlinkError::Os {
                    code: 2,
                    op: HardlinkOp::Link,
                });
            }
            let rp = self.replace_path.clone();
            st.names.insert(key(&rp), (rp.clone(), self.keep_id));
            st.events.push(format!("link {rp}"));
        }
        self.fs.crash_point(MockPoint::Link);
        Ok(())
    }

    fn rename_back(&mut self) -> Result<(), HardlinkError> {
        let Some(temp) = self.temp.clone() else {
            return Ok(());
        };
        {
            let mut st = guard(&self.fs.st);
            if let Some(code) = MockLinkFs::take_fault(&mut st, MockPoint::RenameBack) {
                return Err(HardlinkError::Os {
                    code,
                    op: HardlinkOp::Rename,
                });
            }
            MockLinkFs::move_name(&mut st, &temp, &self.replace_path, HardlinkOp::Rename)?;
        }
        self.temp = None;
        self.fs.crash_point(MockPoint::RenameBack);
        Ok(())
    }

    fn release_keep(&mut self) {
        if self.keep_held {
            guard(&self.fs.st).held.remove(&self.keep_id);
            self.keep_held = false;
        }
    }
}

impl HardlinkOps for MockLinkFs {
    fn open_pair(
        &self,
        keep: &Path,
        replace: &Path,
    ) -> Result<Box<dyn HeldPair + '_>, HardlinkError> {
        let mut st = guard(&self.st);
        let (kp, rp) = (s(keep), s(replace));
        let missing = |which| HardlinkError::Observe {
            which,
            error: ObserveError::NotFound,
        };
        let keep_id = st.names.get(&key(&kp)).ok_or(missing(Which::Keep))?.1;
        if Self::take(&mut st, &MockFault::GainKeepLinkOnOpen) {
            let name = format!("{kp}.gained");
            st.names.insert(key(&name), (name, keep_id));
        }
        let replace_id = st.names.get(&key(&rp)).ok_or(missing(Which::Replace))?.1;
        for id in [keep_id, replace_id] {
            if st.files.get(&id).is_some_and(|f| f.in_use) || st.held.contains(&id) {
                return Err(HardlinkError::Refused(HardlinkRefusal::InUse));
            }
        }
        let keep_f = Self::held_file(&st, &kp).ok_or(missing(Which::Keep))?;
        let replace_f = Self::held_file(&st, &rp).ok_or(missing(Which::Replace))?;
        st.held.insert(keep_id);
        st.held.insert(replace_id);
        Ok(Box::new(MockPair {
            fs: self,
            keep_path: kp,
            replace_path: rp,
            temp: None,
            keep_id,
            replace_id,
            keep: keep_f,
            replace: replace_f,
            keep_held: true,
        }))
    }

    fn inspect(&self, path: &Path) -> Result<Option<Observed>, HardlinkError> {
        Ok(Self::observe_locked(&guard(&self.st), &s(path)))
    }

    fn remove_link(
        &self,
        path: &Path,
        expect: FsId,
        volume_serial: u64,
        unchanged: Option<LinkedState>,
    ) -> Result<(), HardlinkError> {
        {
            let mut st = guard(&self.st);
            if let Some(code) = Self::take_fault(&mut st, MockPoint::RemoveLink) {
                return Err(HardlinkError::Os {
                    code,
                    op: HardlinkOp::Unlink,
                });
            }
            let p = s(path);
            let Some(&(_, id)) = st.names.get(&key(&p)) else {
                return Err(HardlinkError::Observe {
                    which: Which::Replace,
                    error: ObserveError::NotFound,
                });
            };
            if id != expect || volume_serial != st.serial {
                return Err(HardlinkError::Mismatch(SkipCode::IdentityChanged));
            }
            if Self::link_count(&st, id) < 2 {
                return Err(HardlinkError::Mismatch(SkipCode::LinkCountUnknown));
            }
            if let (Some(u), Some(f)) = (unchanged, st.files.get(&id)) {
                u.check(f.content.len() as u64, f.modified)
                    .map_err(HardlinkError::Mismatch)?;
            }
            if st.held.contains(&id) || st.files.get(&id).is_some_and(|f| f.in_use) {
                return Err(HardlinkError::Os {
                    code: ERROR_SHARING_VIOLATION,
                    op: HardlinkOp::Unlink,
                });
            }
            st.names.remove(&key(&p));
            st.events.push(format!("unlink {p}"));
        }
        self.crash_point(MockPoint::RemoveLink);
        Ok(())
    }

    fn rename_file(
        &self,
        from: &Path,
        to: &Path,
        expect: FsId,
        volume_serial: u64,
    ) -> Result<(), HardlinkError> {
        {
            let mut st = guard(&self.st);
            if let Some(code) = Self::take_fault(&mut st, MockPoint::RenameFile) {
                return Err(HardlinkError::Os {
                    code,
                    op: HardlinkOp::Rename,
                });
            }
            let f = s(from);
            let Some(&(_, id)) = st.names.get(&key(&f)) else {
                return Err(HardlinkError::Observe {
                    which: Which::Replace,
                    error: ObserveError::NotFound,
                });
            };
            if id != expect || volume_serial != st.serial {
                return Err(HardlinkError::Mismatch(SkipCode::IdentityChanged));
            }
            if st.held.contains(&id) {
                return Err(HardlinkError::Os {
                    code: ERROR_SHARING_VIOLATION,
                    op: HardlinkOp::Rename,
                });
            }
            Self::move_name(&mut st, &f, &s(to), HardlinkOp::Rename)?;
        }
        self.crash_point(MockPoint::RenameFile);
        Ok(())
    }
}

impl RecycleBin for MockLinkFs {
    fn volume_bin(&self, volume: &str) -> VolumeBin {
        VolumeBin {
            volume: volume.to_owned(),
            drive: DriveType::Fixed,
            volume_size: Some(1 << 40),
            nuke_on_delete: false,
            capacity: Some(1 << 36),
            capacity_source: CapacitySource::Volume,
            used: Some(0),
            bin_dir_len: Some(40),
            mount_path: None,
        }
    }

    fn recycle(&self, items: &[BatchItem], cancel: &CancelToken) -> BatchReport {
        let mut outcomes = Vec::new();
        let mut stop = None;
        for it in items {
            if stop.is_some() {
                outcomes.push(Outcome::NotRun {
                    reason: NotRunReason::Aborted,
                });
                continue;
            }
            if cancel.is_cancelled() {
                outcomes.push(Outcome::NotRun {
                    reason: NotRunReason::Cancelled,
                });
                stop = Some(StopReason::Cancelled);
                continue;
            }
            let p = s(&it.path);
            let mut st = guard(&self.st);
            if Self::take(&mut st, &MockFault::RecycleRefused) {
                outcomes.push(Outcome::Skipped {
                    reason: crate::recycle::SKIP_NOT_RECYCLABLE.into(),
                });
                stop = Some(StopReason::Refused);
                continue;
            }
            if let Some(code) = Self::take_fault(&mut st, MockPoint::Recycle) {
                outcomes.push(Outcome::Failed {
                    code,
                    message: None,
                });
                continue;
            }
            let lies = st
                .faults
                .iter()
                .position(|f| matches!(f, MockFault::RecycleMovesThenFails(_)));
            if let Some(pos) = lies
                && let MockFault::RecycleMovesThenFails(code) = st.faults.remove(pos)
            {
                if let Some(entry) = st.names.remove(&key(&p)) {
                    st.next_bin += 1;
                    let rid = format!("$R{:06}", st.next_bin);
                    st.bin.insert(rid, entry);
                    st.events.push(format!("recycle {p}"));
                }
                outcomes.push(Outcome::Failed {
                    code,
                    message: None,
                });
                continue;
            }
            let Some(o) = Self::observe_locked(&st, &p) else {
                outcomes.push(Outcome::Skipped {
                    reason: SkipCode::Missing.code().into(),
                });
                continue;
            };
            if let Some(identity) = &it.identity
                && let Err(c) = identity.check(&o)
            {
                outcomes.push(Outcome::Skipped {
                    reason: c.code().into(),
                });
                continue;
            }
            let Some((display, id)) = st.names.remove(&key(&p)) else {
                continue;
            };
            st.next_bin += 1;
            let rid = format!("$R{:06}", st.next_bin);
            st.bin.insert(rid.clone(), (display, id));
            st.events.push(format!("recycle {p}"));
            drop(st);
            outcomes.push(Outcome::succeeded(Some(rid)));
            self.crash_point(MockPoint::Recycle);
        }
        BatchReport { outcomes, stop }
    }

    fn delete_permanently(
        &self,
        items: &[BatchItem],
        _consent: PermanentDeleteConsent,
        _cancel: &CancelToken,
    ) -> BatchReport {
        guard(&self.st).events.push("PERMANENT DELETE".into());
        BatchReport {
            outcomes: vec![
                Outcome::Failed {
                    code: ERROR_ACCESS_DENIED,
                    message: None,
                };
                items.len()
            ],
            stop: None,
        }
    }

    fn restore(
        &self,
        recycle_id: &str,
        original: &Path,
        check: &RestoreCheck<'_>,
    ) -> Result<PathBuf, RestoreError> {
        {
            let mut st = guard(&self.st);
            if let Some(code) = Self::take_fault(&mut st, MockPoint::Restore) {
                return Err(RestoreError::Os { code });
            }
            let o = s(original);
            let Some((display, id)) = st.bin.get(recycle_id).cloned() else {
                return Err(RestoreError::NotInRecycleBin);
            };
            if key(&display) != key(&o) {
                return Err(RestoreError::Mismatch);
            }
            if st.names.contains_key(&key(&o)) {
                return Err(RestoreError::Conflict);
            }
            check.check(&Self::canon(&st, &o))?;
            st.bin.remove(recycle_id);
            st.names.insert(key(&o), (o.clone(), id));
            st.events.push(format!("restore {o}"));
        }
        self.crash_point(MockPoint::Restore);
        Ok(original.to_path_buf())
    }
}

impl Revalidator for MockLinkFs {
    fn observe(&self, path: &Path) -> Result<Observed, ObserveError> {
        Self::observe_locked(&guard(&self.st), &s(path)).ok_or(ObserveError::NotFound)
    }

    fn list_dir(&self, _path: &Path) -> Result<Vec<String>, ObserveError> {
        Err(ObserveError::Other(1))
    }

    fn hardlink_names(&self, path: &Path) -> Result<Vec<CanonicalPath>, ObserveError> {
        let st = guard(&self.st);
        let id = st
            .names
            .get(&key(&s(path)))
            .ok_or(ObserveError::NotFound)?
            .1;
        Ok(st
            .names
            .values()
            .filter(|e| e.1 == id)
            .map(|e| Self::canon(&st, &e.0))
            .collect())
    }
}

impl FreeSpace for MockLinkFs {
    fn free_bytes(&self, _path: &Path) -> Option<u64> {
        Some(1000)
    }
}
