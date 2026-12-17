//! Hardcoded system denylist (§7.2): locations that are never touched, whatever the rules or
//! settings say. A denied path is always `Keep` (§7.1 step 1) and is skipped again at
//! re-validation (§10.1 step 3).
//!
//! The list is built from [`SystemLocations`] (Known Folders and the registry `ProfileList`,
//! resolved to [`CanonicalPath`]s by the platform layer) plus fixed names. All matching is on
//! canonical paths: volume key + path from the volume root, case-insensitive
//! ([`CanonicalPath::folded`]), long names only.
//!
//! # What is denied
//!
//! On every volume:
//! - the volume root itself ([`DenyReason::VolumeRoot`]);
//! - `$Recycle.Bin` (also the legacy `RECYCLER` / `RECYCLED`) and `System Volume Information`
//!   at the root, and these two names at any depth (wider than needed, costs nothing);
//! - every root-level entry whose name starts with `$`: NTFS metafiles (`$MFT`, `$Extend`, …)
//!   and Windows setup/rollback folders (`$WinREAgent`, `$Windows.~BT`, `$Windows.~WS`,
//!   `$GetCurrent`, `$SysReset`) that must be removed by Windows itself, never by us;
//! - root-level `pagefile.sys`, `hiberfil.sys`, `swapfile.sys` and `DumpStack.log(.tmp)` (a
//!   paging file may live on any volume);
//! - root-level `Config.Msi` (Windows Installer rollback data);
//! - a root-level component that looks like an unresolved DOS 8.3 alias (`PROGRA~1`), with
//!   everything below it: the platform layer resolves aliases, so one that survives may alias
//!   a protected name ([`DenyReason::UnresolvedShortName`]).
//!
//! On the boot volume (the one holding `%SystemRoot%`):
//! - every entry directly in the root, files **and** folders (the spec requires files; denying
//!   the folder entry as a whole too keeps root folders from being recycled in one piece while
//!   their contents stay subject to the other rules);
//! - boot and recovery folders with everything below them: `Boot`, `Recovery`, `EFI`,
//!   `System.sav` (OEM recovery), `Windows.old` (previous installation: removed via Windows'
//!   own cleanup, which handles its ACLs and the rollback window), `PerfLogs`, `MSOCache`
//!   (Office repair source), `Documents and Settings` (legacy junction);
//! - the default names `Windows`, `Program Files`, `Program Files (x86)`, `Program Files (Arm)`
//!   and `ProgramData`, in addition to the Known Folder locations (in case those were
//!   relocated, the default folders usually still hold system files).
//!
//! From [`SystemLocations`]:
//! - `%SystemRoot%`, all Program Files folders and `ProgramData`, with everything below;
//! - other users' profiles: every `ProfileList` entry except the current user's, and every
//!   child of the profiles folder (`C:\Users\*`) except the current user's profile. The
//!   latter covers `Public`, `Default` and folders of deleted accounts, which belong to
//!   other people or to new accounts.
//!
//! The current user's profile folder and its `AppData\Local`, `AppData\Roaming` and `Temp`
//! folders are denied as entries ([`DenyReason::ProfileFolder`]) so that they are never
//! recycled in one piece; their contents are not denied.
//!
//! A folder that *contains* a protected location is denied too
//! ([`DenyReason::ContainsProtected`], e.g. `C:\Users`), because acting on a folder acts on its
//! whole content.
//!
//! Network locations (volume keys starting with [`NETWORK_VOLUME_PREFIX`]) are denied as a
//! whole in v1.0: the server's protected locations cannot be known (e.g. `\\localhost\C$`
//! reaches the local `C:\Windows`), and nothing there can be recycled anyway. Volume keys that
//! are neither a volume GUID nor a network key are denied as unknown.
//!
//! # Exceptions
//!
//! A few folders inside `%SystemRoot%` / `ProgramData` hold only disposable data. They are
//! listed explicitly in [`DenyException`]. An exception only **lifts the denylist** so that the
//! rule DB may classify the path; it never makes anything `SafeToDelete` on its own. Folder
//! exceptions cover the folder's *contents*, never the folder itself, and they never lift a
//! denial other than "inside `%SystemRoot%` / `ProgramData`" (e.g. not another user's profile).
//!
//! # Unknown locations (fail-safe)
//!
//! - `%SystemRoot%` unknown: the boot volume is unknown, so **every path is denied**.
//! - Program Files, Program Files (x86) or ProgramData unknown: the whole boot volume is
//!   denied.
//! - `ProfileList` unreadable: everything outside the current user's profile is denied (other
//!   profiles may be anywhere); with the current profile unknown as well, everything.
//! - Current profile unknown: no child of the profiles folder is exempt, i.e. the whole
//!   profiles folder is denied.
//! - Profiles folder unknown: only the `ProfileList` entries are denied.
//!
//! # Hardlinks
//!
//! A file with several names is denied if **any** of its names is denied
//! ([`Denylist::decide_names`]): `WinSxS` files are hardlinked into `System32`, and a link
//! outside the denylist must not make the system copy deletable.

mod locations;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};

use crate::canon::{CanonicalPath, NETWORK_VOLUME_PREFIX, looks_like_short_name};

pub use locations::SystemLocations;

/// Why a path is on the system denylist. Shown in the UI as the reason for `Keep`.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DenyReason {
    /// The root folder of a volume.
    VolumeRoot,
    /// A network location (UNC path or network drive).
    NetworkLocation,
    /// The volume could not be identified.
    UnknownVolume,
    /// A system location could not be determined; denied as a precaution.
    SystemLocationsUnknown,
    /// `$Recycle.Bin` (or a legacy Recycle Bin folder).
    RecycleBin,
    /// `System Volume Information` (restore points, shadow copies, indexes).
    SystemVolumeInformation,
    /// Paging, hibernation or swap file (or its crash-dump companion).
    PagingFile,
    /// Root-level entry whose name starts with `$` (NTFS metafiles, Windows setup folders).
    NtfsMetafile,
    /// Other root-level system folder (`Config.Msi`).
    SystemFolder,
    /// Entry directly in the root of the boot volume.
    BootVolumeRootEntry,
    /// Boot or recovery folder of the boot volume (`Boot`, `Recovery`, `EFI`, `Windows.old`, …).
    BootFolder,
    /// A path component looks like an unresolved DOS 8.3 alias (`PROGRA~1`).
    UnresolvedShortName,
    /// Another user's profile (or a profile folder that is not the current user's).
    OtherUserProfile,
    /// The current user's profile folder or one of its AppData / Temp folders as a whole
    /// (their contents are not denied by this).
    ProfileFolder,
    /// Inside `%SystemRoot%` (`C:\Windows`).
    SystemRoot,
    /// Inside a Program Files folder.
    ProgramFiles,
    /// Inside `ProgramData`.
    ProgramData,
    /// A folder that contains a protected location.
    ContainsProtected,
    /// No name of the file is known.
    NoKnownName,
}

/// Explicit exceptions inside denied areas: disposable data that rules may classify. See the
/// [module docs](self#exceptions).
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DenyException {
    /// Contents of `%SystemRoot%\Temp` (system temporary files).
    WindowsTemp,
    /// Contents of `%SystemRoot%\Minidump` (small crash dumps).
    WindowsMinidump,
    /// Contents of `%SystemRoot%\LiveKernelReports` (live kernel dumps; can be several GB).
    WindowsLiveKernelReports,
    /// The file `%SystemRoot%\MEMORY.DMP` (full crash dump).
    WindowsMemoryDump,
    /// Contents of `%ProgramData%\Microsoft\Windows\WER\ReportArchive` (sent error reports).
    WerReportArchive,
    /// Contents of `%ProgramData%\Microsoft\Windows\WER\ReportQueue` (queued error reports).
    WerReportQueue,
}

/// Result of a denylist lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenyDecision {
    /// Not on the denylist.
    Allowed,
    /// Inside a denied area but covered by an explicit exception: rules may classify it.
    Exception(DenyException),
    /// Denied: always `Keep`, never actionable.
    Denied(DenyReason),
}

impl DenyDecision {
    /// `true` for [`DenyDecision::Denied`].
    pub fn is_denied(self) -> bool {
        matches!(self, Self::Denied(_))
    }

    /// The reason if denied.
    pub fn reason(self) -> Option<DenyReason> {
        match self {
            Self::Denied(r) => Some(r),
            _ => None,
        }
    }
}

/// Root-level names that are Recycle Bins on any volume.
const RECYCLE_BIN_NAMES: &[&str] = &["$recycle.bin", "recycler", "recycled"];
/// Root-level paging / hibernation / swap files (and crash-dump companions) on any volume.
const PAGING_FILE_NAMES: &[&str] = &[
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
    "dumpstack.log",
    "dumpstack.log.tmp",
];
/// Other root-level system folders on any volume.
const SYSTEM_FOLDER_NAMES: &[&str] = &["config.msi"];
/// Boot / recovery folders at the root of the boot volume.
const BOOT_FOLDER_NAMES: &[&str] = &[
    "boot",
    "recovery",
    "efi",
    "system.sav",
    "windows.old",
    "perflogs",
    "msocache",
    "documents and settings",
];
/// Default system folder names at the root of the boot volume, protected in addition to the
/// Known Folder locations.
const DEFAULT_SYSTEM_DIRS: &[(&str, DenyReason)] = &[
    ("windows", DenyReason::SystemRoot),
    ("program files", DenyReason::ProgramFiles),
    ("program files (x86)", DenyReason::ProgramFiles),
    ("program files (arm)", DenyReason::ProgramFiles),
    ("programdata", DenyReason::ProgramData),
];
const SVI: &str = "system volume information";

/// Whether an exception covers a folder's contents or one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Everything strictly below the folder.
    Contents,
    /// Exactly this file.
    File,
}

/// Exceptions relative to their base location.
const WINDOWS_EXCEPTIONS: &[(&str, DenyException, Scope)] = &[
    ("Temp", DenyException::WindowsTemp, Scope::Contents),
    ("Minidump", DenyException::WindowsMinidump, Scope::Contents),
    (
        "LiveKernelReports",
        DenyException::WindowsLiveKernelReports,
        Scope::Contents,
    ),
    ("MEMORY.DMP", DenyException::WindowsMemoryDump, Scope::File),
];
const PROGRAM_DATA_EXCEPTIONS: &[(&str, DenyException, Scope)] = &[
    (
        "Microsoft/Windows/WER/ReportArchive",
        DenyException::WerReportArchive,
        Scope::Contents,
    ),
    (
        "Microsoft/Windows/WER/ReportQueue",
        DenyException::WerReportQueue,
        Scope::Contents,
    ),
];

/// A protected subtree: the folded root and the reason. `liftable` subtrees may be lifted by an
/// exception (only `%SystemRoot%` and `ProgramData`).
#[derive(Debug, Clone)]
struct Subtree {
    folded: String,
    reason: DenyReason,
    liftable: bool,
}

#[derive(Debug, Clone)]
struct Exception {
    folded: String,
    id: DenyException,
    scope: Scope,
}

/// Global fail-safe states derived from unknown locations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lockdown {
    /// Nothing is unknown.
    None,
    /// `%SystemRoot%` unknown: deny everything.
    All,
    /// `ProfileList` unreadable: deny everything outside the current profile.
    OutsideCurrentProfile,
}

/// The compiled system denylist. Build once per scan from [`SystemLocations`]; lookups are
/// pure and cheap (a handful of string prefix tests).
#[derive(Debug, Clone)]
pub struct Denylist {
    lockdown: Lockdown,
    /// Folded boot volume key (empty when unknown, with `lockdown == All`).
    boot_volume: String,
    /// Required boot-volume locations unknown: deny the whole boot volume.
    boot_volume_denied: bool,
    current_profile: Option<String>,
    profiles_root: Option<String>,
    /// Folded folders of the current user denied as entries (not their contents).
    profile_folders: Vec<String>,
    /// Checked first; never lifted by exceptions.
    hard: Vec<Subtree>,
    /// `%SystemRoot%` / `ProgramData` (and other subtrees, `liftable == false`).
    soft: Vec<Subtree>,
    /// Folded roots whose ancestors are denied as [`DenyReason::ContainsProtected`].
    anchors: Vec<String>,
    exceptions: Vec<Exception>,
}

/// `true` if folded path `f` is `prefix` or lies below it (component boundary).
fn under(f: &str, prefix: &str) -> bool {
    if prefix.ends_with('/') {
        return f.starts_with(prefix);
    }
    f.len() >= prefix.len()
        && f.starts_with(prefix)
        && (f.len() == prefix.len() || f.as_bytes()[prefix.len()] == b'/')
}

/// `true` if `f` lies strictly below `prefix`.
fn strictly_under(f: &str, prefix: &str) -> bool {
    f != prefix && under(f, prefix)
}

impl Denylist {
    /// Compiles the denylist for these locations.
    pub fn new(loc: &SystemLocations) -> Self {
        let folded = |p: &CanonicalPath| p.folded();
        let Some(windows) = &loc.windows else {
            return Self {
                lockdown: Lockdown::All,
                boot_volume: String::new(),
                boot_volume_denied: true,
                current_profile: None,
                profiles_root: None,
                profile_folders: Vec::new(),
                hard: Vec::new(),
                soft: Vec::new(),
                anchors: Vec::new(),
                exceptions: Vec::new(),
            };
        };
        let boot = windows.volume().to_owned();

        let lockdown = if loc.other_profiles.is_none() {
            Lockdown::OutsideCurrentProfile
        } else {
            Lockdown::None
        };
        let boot_volume_denied = loc.program_files.is_none()
            || loc.program_files_x86.is_none()
            || loc.program_data.is_none();

        let mut hard = Vec::new();
        let mut soft = Vec::new();
        let sub = |p: &CanonicalPath, reason, liftable| Subtree {
            folded: folded(p),
            reason,
            liftable,
        };

        for p in loc.other_profiles.iter().flatten() {
            hard.push(sub(p, DenyReason::OtherUserProfile, false));
        }
        for p in [&loc.program_files, &loc.program_files_x86]
            .into_iter()
            .flatten()
            .chain(&loc.additional_program_files)
        {
            hard.push(sub(p, DenyReason::ProgramFiles, false));
        }
        soft.push(sub(windows, DenyReason::SystemRoot, true));
        if let Some(pd) = &loc.program_data {
            soft.push(sub(pd, DenyReason::ProgramData, true));
        }
        for (name, reason) in DEFAULT_SYSTEM_DIRS {
            let p = CanonicalPath::new(&boot, name);
            let liftable = matches!(reason, DenyReason::SystemRoot | DenyReason::ProgramData);
            soft.push(sub(&p, *reason, liftable));
        }

        let mut exceptions = Vec::new();
        let mut add_exceptions = |base: &CanonicalPath, list: &[(&str, DenyException, Scope)]| {
            for (rel, id, scope) in list {
                let mut p = base.clone();
                for c in rel.split('/') {
                    p = p.join(c);
                }
                exceptions.push(Exception {
                    folded: folded(&p),
                    id: *id,
                    scope: *scope,
                });
            }
        };
        add_exceptions(windows, WINDOWS_EXCEPTIONS);
        if let Some(pd) = &loc.program_data {
            add_exceptions(pd, PROGRAM_DATA_EXCEPTIONS);
        }

        let profiles_root = loc.user_profiles_root.as_ref().map(folded);
        let mut anchors: Vec<String> = hard.iter().chain(&soft).map(|s| s.folded.clone()).collect();
        anchors.extend(profiles_root.iter().cloned());
        for name in BOOT_FOLDER_NAMES {
            anchors.push(CanonicalPath::new(&boot, name).folded());
        }

        Self {
            lockdown,
            boot_volume: boot,
            boot_volume_denied,
            current_profile: loc.current_profile.as_ref().map(folded),
            profiles_root,
            profile_folders: [
                &loc.current_profile,
                &loc.local_app_data,
                &loc.roaming_app_data,
                &loc.user_temp,
            ]
            .into_iter()
            .flatten()
            .map(folded)
            .collect(),
            hard,
            soft,
            anchors,
            exceptions,
        }
    }

    /// Looks up one canonical path.
    pub fn decide(&self, path: &CanonicalPath) -> DenyDecision {
        self.decide_folded(&path.folded())
    }

    /// Like [`decide`](Self::decide) for an already folded path ([`CanonicalPath::folded`]);
    /// bulk classification builds folded paths incrementally and calls this.
    pub fn decide_folded(&self, folded: &str) -> DenyDecision {
        match self.denial(folded) {
            Ok(None) => DenyDecision::Allowed,
            Ok(Some(e)) => DenyDecision::Exception(e),
            Err(r) => DenyDecision::Denied(r),
        }
    }

    /// The reason if `path` is denied (exceptions count as not denied).
    pub fn check(&self, path: &CanonicalPath) -> Option<DenyReason> {
        self.decide(path).reason()
    }

    /// Looks up all names of one file (hardlinks): denied if **any** name is denied (the first
    /// denied name's reason is returned); otherwise an exception if any name is covered by one;
    /// otherwise allowed. No names at all is denied ([`DenyReason::NoKnownName`]).
    pub fn decide_names<'a>(
        &self,
        names: impl IntoIterator<Item = &'a CanonicalPath>,
    ) -> DenyDecision {
        let mut out = None;
        for p in names {
            match self.decide(p) {
                d @ DenyDecision::Denied(_) => return d,
                d @ DenyDecision::Exception(_) => {
                    if !matches!(out, Some(DenyDecision::Exception(_))) {
                        out = Some(d);
                    }
                }
                DenyDecision::Allowed => {
                    out.get_or_insert(DenyDecision::Allowed);
                }
            }
        }
        out.unwrap_or(DenyDecision::Denied(DenyReason::NoKnownName))
    }

    /// Denial of a whole subtree, for bulk classification: `Some(reason)` if the folder with
    /// folded path `folded` is denied **and every path below it is denied too**, so a caller
    /// may mark the subtree `Keep` without looking at each path. `None` if the folder is not
    /// denied or some path below it might not be (exceptions, protected locations nested
    /// inside, entries denied only as entries). Conservative: `None` is always correct.
    ///
    /// Paths below the folder may be denied for a different, more specific reason (e.g.
    /// `$Recycle.Bin` inside `Program Files`); the folder's reason is returned.
    pub fn subtree_denied(&self, folded: &str) -> Option<DenyReason> {
        use DenyReason as R;
        let reason = self.denial(folded).err()?;
        let f = folded;
        // No path below `f` can be inside the current profile (which escapes the
        // "outside the current profile" and "other profiles" denials).
        let profile_not_below = || self.current_profile.as_deref().is_none_or(|c| !under(c, f));
        let uniform = match reason {
            // Entries denied only as entries, or folders denied because of something inside.
            R::VolumeRoot
            | R::PagingFile
            | R::BootVolumeRootEntry
            | R::ProfileFolder
            | R::ContainsProtected
            | R::NoKnownName => false,
            // Decided by the volume or by a component every descendant shares.
            R::NetworkLocation
            | R::UnknownVolume
            | R::RecycleBin
            | R::SystemVolumeInformation
            | R::NtfsMetafile
            | R::SystemFolder
            | R::BootFolder => true,
            R::SystemLocationsUnknown => {
                let volume = f.split_once('/').map_or(f, |(v, _)| v);
                self.lockdown == Lockdown::All
                    || (self.boot_volume_denied && volume == self.boot_volume)
                    || profile_not_below()
            }
            R::OtherUserProfile | R::UnresolvedShortName => profile_not_below(),
            // Protected subtrees: uniform unless an exception overlaps the folder.
            R::SystemRoot | R::ProgramFiles | R::ProgramData => {
                profile_not_below()
                    && !self
                        .exceptions
                        .iter()
                        .any(|e| under(&e.folded, f) || under(f, &e.folded))
            }
        };
        uniform.then_some(reason)
    }

    /// `Err(reason)` if denied, `Ok(Some(exception))` if lifted, `Ok(None)` if allowed.
    fn denial(&self, f: &str) -> Result<Option<DenyException>, DenyReason> {
        use DenyReason as R;
        if self.lockdown == Lockdown::All {
            return Err(R::SystemLocationsUnknown);
        }
        // `f` is `CanonicalPath::folded()`: volume keys never contain `/`.
        let (volume, rel) = f.split_once('/').unwrap_or((f, ""));
        if volume.starts_with(NETWORK_VOLUME_PREFIX) {
            return Err(R::NetworkLocation);
        }
        if !(volume.starts_with('{') && volume.ends_with('}')) {
            return Err(R::UnknownVolume);
        }
        // Components are already folded (folding the whole `rel` equals folding each
        // component: `/` is neither cased nor case-ignorable).
        let comps: Vec<&str> = rel.split('/').filter(|c| !c.is_empty()).collect();
        if comps.is_empty() {
            return Err(R::VolumeRoot);
        }
        if self.lockdown == Lockdown::OutsideCurrentProfile
            && !self.current_profile.as_deref().is_some_and(|c| under(f, c))
        {
            return Err(R::SystemLocationsUnknown);
        }

        let first = comps[0];
        let depth = comps.len();

        // Fixed names on every volume.
        if RECYCLE_BIN_NAMES.contains(&first) || comps.contains(&"$recycle.bin") {
            return Err(R::RecycleBin);
        }
        if comps.contains(&SVI) {
            return Err(R::SystemVolumeInformation);
        }
        if first.starts_with('$') {
            return Err(R::NtfsMetafile);
        }
        if depth == 1 && PAGING_FILE_NAMES.contains(&first) {
            return Err(R::PagingFile);
        }
        if SYSTEM_FOLDER_NAMES.contains(&first) {
            return Err(R::SystemFolder);
        }
        if looks_like_short_name(first) {
            return Err(R::UnresolvedShortName);
        }

        // Boot volume.
        let on_boot = volume == self.boot_volume;
        if on_boot {
            if self.boot_volume_denied {
                return Err(R::SystemLocationsUnknown);
            }
            if BOOT_FOLDER_NAMES.contains(&first) {
                return Err(R::BootFolder);
            }
        }

        // Other users' profiles.
        if let Some(root) = &self.profiles_root
            && strictly_under(f, root)
            && !self.current_profile.as_deref().is_some_and(|c| under(f, c))
        {
            // The first component below the profiles folder.
            let child = f[root.len()..].trim_start_matches('/');
            let child = child.split('/').next().unwrap_or("");
            if looks_like_short_name(child) {
                return Err(R::UnresolvedShortName);
            }
            return Err(R::OtherUserProfile);
        }
        if let Some(s) = self.hard.iter().find(|s| under(f, &s.folded)) {
            return Err(s.reason);
        }

        // %SystemRoot% / ProgramData and the default system folders.
        let soft = self.soft.iter().find(|s| under(f, &s.folded));

        // Folders containing protected locations (never lifted by an exception).
        if self.anchors.iter().any(|a| strictly_under(a, f)) {
            return Err(soft.map_or(R::ContainsProtected, |s| s.reason));
        }

        if let Some(s) = soft {
            if s.liftable
                && let Some(e) = self.exceptions.iter().find(|e| match e.scope {
                    Scope::Contents => strictly_under(f, &e.folded),
                    Scope::File => f == e.folded,
                })
            {
                // An exception never lifts a denial from another, non-liftable subtree.
                if !self.soft.iter().any(|o| !o.liftable && under(f, &o.folded)) {
                    return Ok(Some(e.id));
                }
            }
            return Err(s.reason);
        }

        if self.profile_folders.iter().any(|p| p == f) {
            return Err(R::ProfileFolder);
        }
        if on_boot && depth == 1 {
            return Err(R::BootVolumeRootEntry);
        }
        Ok(None)
    }
}
