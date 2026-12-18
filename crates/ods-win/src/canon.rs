//! Canonical paths on Windows (M3-01, spec §7.2): OS paths → [`CanonicalPath`], the system
//! locations the denylist is built from, and all hardlink names of a file.
//!
//! # Resolution
//!
//! [`canonicalize`] accepts drive paths (`C:\…`, relative paths are made absolute), verbatim
//! (`\\?\C:\…`, `\\?\Volume{GUID}\…`, `\\?\UNC\…`), NT (`\??\…`) and device (`\\.\C:\…`)
//! forms and UNC paths. Win32 normalization (`/`, `.`, `..`, trailing dots and spaces) is
//! applied to non-verbatim input only, as the OS does when opening it; in verbatim input `.`
//! and `..` are still resolved lexically (NTFS cannot store such names).
//!
//! For a local path the longest **existing** prefix is opened with no data access
//! (`FILE_FLAG_OPEN_REPARSE_POINT`, so cloud placeholders are never recalled) and its final
//! path is read with `GetFinalPathNameByHandleW(FILE_NAME_NORMALIZED | VOLUME_NAME_GUID)`.
//! That one call:
//! - replaces the drive letter, mount point or `subst` alias by the volume GUID (also for
//!   volumes mounted in a folder of another volume);
//! - turns DOS 8.3 aliases (`PROGRA~1`) into long names and fixes the case of every name;
//! - resolves junctions, symlinks and mount points in the intermediate components, so that
//!   `C:\Documents and Settings\Other\…` or a user junction into `C:\Windows` cannot evade the
//!   denylist.
//!
//! The last component itself is not followed (the canonical path of a junction is the
//! junction's own path: acting on it acts on the link only). When the full path does not
//! exist, an existing ancestor is resolved instead and the missing tail is appended as given;
//! intermediate ancestors that are name-surrogate reparse points (junctions, symlinks, mount
//! points) are followed, cloud placeholders are not opened through. A missing tail cannot
//! contain links, but it may contain 8.3-looking names that cannot be resolved: the denylist
//! treats root-level ones as possibly aliasing a protected name.
//!
//! If nothing on the path can be opened (not even the volume root), the volume is found with
//! `GetVolumePathNameW` + `GetVolumeNameForVolumeMountPointW` and the path is kept lexically.
//!
//! # Volume keys
//!
//! - Local volumes: the lower-cased `{GUID}` of `\\?\Volume{GUID}\`.
//! - Network: `unc:{server}:{share}` (lower-cased) for UNC paths, `unc:drive:{letter}` for
//!   mapped network drives. Nothing is opened over the network to resolve these: network
//!   locations are never actionable in v1.0 and the denylist denies them as a whole
//!   ([`NETWORK_VOLUME_PREFIX`]).
//! - A local volume without a GUID (some RAM disks) is an error. Callers treat every
//!   [`CanonError`] as "denied" (fail-safe).
//!
//! # Scan trees
//!
//! Canonicalize the scan root once with [`canonicalize`] and build node paths from the tree
//! with [`ods_core::canon::node_path`] / [`node_paths`](ods_core::canon::node_paths): no OS call
//! per node.

use std::fmt;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};

use ods_core::canon::{CanonicalPath, NETWORK_VOLUME_PREFIX};
use ods_core::denylist::SystemLocations;
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileAttributeTagInfo, FindClose, FindFirstFileNameW,
    FindNextFileNameW, GETFINALPATHNAMEBYHANDLE_FLAGS, GetDriveTypeW, GetFileInformationByHandleEx,
    GetFinalPathNameByHandleW, GetTempPath2W, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNameW, OPEN_EXISTING, VOLUME_NAME_DOS, VOLUME_NAME_GUID,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
use windows::Win32::System::Threading::{GetCurrentProcessId, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles,
    FOLDERID_ProgramFilesCommon, FOLDERID_ProgramFilesCommonX86, FOLDERID_ProgramFilesX86,
    FOLDERID_Public, FOLDERID_RoamingAppData, FOLDERID_UserProfiles, FOLDERID_Windows,
    KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath,
};
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};

/// `GetDriveTypeW`: network drive.
const DRIVE_REMOTE: u32 = 4;
/// Reparse tags with this bit name another file (junctions, symlinks, mount points).
const NAME_SURROGATE_BIT: u32 = 0x2000_0000;
/// Win32 `ERROR_HANDLE_EOF`: end of a `FindNextFileNameW` enumeration.
const ERROR_HANDLE_EOF: u32 = 38;
const BS: u16 = b'\\' as u16;
const SLASH: u16 = b'/' as u16;
const COLON: u16 = b':' as u16;

/// Why a path could not be canonicalized. Callers must treat the path as denied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonError {
    /// The path form is not supported (`\\?\GLOBALROOT\…`, shadow copies, empty paths, …).
    Unsupported(String),
    /// The volume of the path could not be identified (no GUID, drive not present).
    NoVolume(String),
    /// An OS call failed with this Win32 error code.
    Os {
        /// The failing operation.
        op: &'static str,
        /// Win32 error code.
        code: u32,
    },
}

impl fmt::Display for CanonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(p) => write!(f, "unsupported path form: {p}"),
            Self::NoVolume(p) => write!(f, "volume not identifiable: {p}"),
            Self::Os { op, code } => write!(f, "{op} failed with Win32 error {code}"),
        }
    }
}

impl std::error::Error for CanonError {}

fn os_err(op: &'static str, e: &windows::core::Error) -> CanonError {
    CanonError::Os {
        op,
        code: (e.code().0 as u32) & 0xFFFF,
    }
}

// ---------------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------------

/// The volume part of a parsed path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Root {
    /// `X:` (upper-case ASCII letter).
    Drive(u16),
    /// `Volume{GUID}`: the lower-cased `{GUID}`.
    Guid(String),
    /// `\\server\share`.
    Unc { server: Vec<u16>, share: Vec<u16> },
}

/// An absolute path split into its volume part and normalized components.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Parsed {
    root: Root,
    comps: Vec<Vec<u16>>,
}

fn starts_with_ci(s: &[u16], prefix: &str) -> bool {
    let p: Vec<u16> = prefix.encode_utf16().collect();
    s.len() >= p.len()
        && s[..p.len()]
            .iter()
            .zip(&p)
            .all(|(a, b)| ascii_lower(*a) == ascii_lower(*b))
}

fn ascii_lower(c: u16) -> u16 {
    if (u16::from(b'A')..=u16::from(b'Z')).contains(&c) {
        c + 32
    } else {
        c
    }
}

pub(crate) fn lossy(s: &[u16]) -> String {
    String::from_utf16_lossy(s)
}

/// Parses `path` into volume part and components. Non-verbatim paths are made absolute and
/// normalized by Win32 rules (`GetFullPathNameW` via [`std::path::absolute`]).
fn parse(path: &Path) -> Result<Parsed, CanonError> {
    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    if raw.is_empty() {
        return Err(CanonError::Unsupported(String::new()));
    }
    let body: Vec<u16> = if starts_with_ci(&raw, r"\\?\") || starts_with_ci(&raw, r"\??\") {
        raw[4..].to_vec()
    } else {
        let abs: Vec<u16> = std::path::absolute(path)
            .map_err(|e| CanonError::Os {
                op: "GetFullPathNameW",
                code: e.raw_os_error().unwrap_or(0) as u32,
            })?
            .as_os_str()
            .encode_wide()
            .collect();
        if starts_with_ci(&abs, r"\\?\") || starts_with_ci(&abs, r"\\.\") {
            abs[4..].to_vec()
        } else if starts_with_ci(&abs, r"\\") {
            let mut b: Vec<u16> = r"UNC\".encode_utf16().collect();
            b.extend_from_slice(&abs[2..]);
            b
        } else {
            abs
        }
    };
    parse_body(&body).ok_or_else(|| CanonError::Unsupported(lossy(&raw)))
}

/// Parses the part after a `\\?\` / `\\.\` prefix: `C:\…`, `Volume{…}\…` or `UNC\srv\share\…`.
fn parse_body(body: &[u16]) -> Option<Parsed> {
    let mut parts = body
        .split(|&c| c == BS || c == SLASH)
        .filter(|c| !c.is_empty());
    let first = parts.next()?;
    let root = if first.len() == 2
        && first[1] == COLON
        && char::from_u32(u32::from(first[0])).is_some_and(|c| c.is_ascii_alphabetic())
    {
        Root::Drive(first[0] & !0x20)
    } else if starts_with_ci(first, "Volume{") && first.last() == Some(&u16::from(b'}')) {
        Root::Guid(lossy(&first[6..]).to_lowercase())
    } else if starts_with_ci(first, "UNC") && first.len() == 3 {
        let server = parts.next()?.to_vec();
        let share = parts.next()?.to_vec();
        Root::Unc { server, share }
    } else {
        return None;
    };
    let mut comps: Vec<Vec<u16>> = Vec::new();
    for c in parts {
        match c {
            [0x2E] => {}
            [0x2E, 0x2E] => {
                comps.pop();
            }
            _ => comps.push(c.to_vec()),
        }
    }
    Some(Parsed { root, comps })
}

/// `\\?\X:\` or `\\?\Volume{…}\` (local roots only).
fn root_wide(root: &Root) -> Vec<u16> {
    let mut out: Vec<u16> = r"\\?\".encode_utf16().collect();
    match root {
        Root::Drive(l) => {
            out.push(*l);
            out.push(COLON);
        }
        Root::Guid(g) => {
            out.extend("Volume".encode_utf16());
            out.extend(g.encode_utf16());
        }
        Root::Unc { .. } => unreachable!("network roots are never opened"),
    }
    out.push(BS);
    out
}

fn join_wide(mut base: Vec<u16>, comps: &[Vec<u16>]) -> Vec<u16> {
    for (i, c) in comps.iter().enumerate() {
        if i > 0 || base.last() != Some(&BS) {
            base.push(BS);
        }
        base.extend_from_slice(c);
    }
    base
}

fn rel_of(comps: &[Vec<u16>]) -> String {
    comps.iter().map(|c| lossy(c)).collect::<Vec<_>>().join("/")
}

fn unc_key(server: &[u16], share: &[u16]) -> String {
    format!("{NETWORK_VOLUME_PREFIX}{}:{}", lossy(server), lossy(share)).to_lowercase()
}

/// Parses a final path `\\?\Volume{GUID}\rest` into `(key, rest)`.
fn split_guid_path(s: &str) -> Option<(String, String)> {
    let rest = s.strip_prefix(r"\\?\")?;
    if !starts_with_ci(&rest.encode_utf16().collect::<Vec<_>>(), "Volume{") {
        return None;
    }
    let close = rest.find('}')?;
    let key = rest[6..=close].to_lowercase();
    let tail = rest[close + 1..].trim_start_matches('\\');
    Some((key, tail.to_owned()))
}

// ---------------------------------------------------------------------------------------------
// OS resolution
// ---------------------------------------------------------------------------------------------

pub(crate) fn nul(p: &[u16]) -> Vec<u16> {
    let mut v = p.to_vec();
    v.push(0);
    v
}

/// Opens `p` (NUL-terminated) with `access` only (no data access) and backup semantics.
fn open(p: &[u16], access: u32, follow: bool) -> Result<OwnedHandle, CanonError> {
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if !follow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    // SAFETY: `p` is a NUL-terminated UTF-16 string that outlives the call; no security
    // attributes or template handle are passed.
    let h = unsafe {
        CreateFileW(
            PCWSTR(p.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    }
    .map_err(|e| os_err("CreateFileW", &e))?;
    // SAFETY: a new handle owned by nobody else.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) })
}

/// Opens `p` without following its last component, preferring `FILE_READ_ATTRIBUTES`.
fn open_no_follow(p: &[u16]) -> Result<OwnedHandle, CanonError> {
    open(p, FILE_READ_ATTRIBUTES.0, false).or_else(|_| open(p, 0, false))
}

/// Reparse tag of an open handle, `Some(0)` if it is not a reparse point.
fn reparse_tag(h: &OwnedHandle) -> Option<u32> {
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: valid handle; `info` is a writable struct whose exact size is passed.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(h.as_raw_handle()),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    }
    .ok()?;
    Some(
        if info.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            info.ReparseTag
        } else {
            0
        },
    )
}

/// `GetFinalPathNameByHandleW` with `flags` (`FILE_NAME_NORMALIZED`, value 0, is implied:
/// long names, no 8.3 aliases).
fn final_path(
    h: &OwnedHandle,
    flags: GETFINALPATHNAMEBYHANDLE_FLAGS,
) -> Result<String, CanonError> {
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: valid handle; `buf` is writable and its length is passed by the wrapper.
        let n = unsafe {
            GetFinalPathNameByHandleW(
                HANDLE(h.as_raw_handle()),
                &mut buf,
                GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_NORMALIZED.0 | flags.0),
            )
        } as usize;
        if n == 0 {
            return Err(os_err(
                "GetFinalPathNameByHandleW",
                &windows::core::Error::from_thread(),
            ));
        }
        if n < buf.len() {
            return Ok(lossy(&buf[..n]));
        }
        buf.resize(n + 1, 0);
    }
}

/// Canonical form of an open handle's path.
/// Canonical path of an open handle (`GetFinalPathNameByHandleW` with `VOLUME_NAME_GUID`,
/// falling back to the DOS name for network files). Junctions and links on the way are
/// resolved; the handle's own last component is whatever was opened.
pub fn canonical_of_handle(h: &OwnedHandle) -> Result<CanonicalPath, CanonError> {
    match final_path(h, VOLUME_NAME_GUID) {
        Ok(s) => {
            let (key, rel) = split_guid_path(&s).ok_or_else(|| CanonError::NoVolume(s.clone()))?;
            Ok(CanonicalPath::new(key, rel))
        }
        Err(e) => {
            // No volume GUID: a network file reached through a local name, or a volume that
            // is not registered with the mount manager.
            let dos = final_path(h, VOLUME_NAME_DOS).map_err(|_| e.clone())?;
            match parse_body(
                dos.strip_prefix(r"\\?\")
                    .unwrap_or(&dos)
                    .encode_utf16()
                    .collect::<Vec<_>>()
                    .as_slice(),
            ) {
                Some(Parsed {
                    root: Root::Unc { server, share },
                    comps,
                }) => Ok(CanonicalPath::new(unc_key(&server, &share), rel_of(&comps))),
                _ => Err(CanonError::NoVolume(dos)),
            }
        }
    }
}

/// Resolves an existing path; `follow` follows a name-surrogate last component (used for
/// ancestors of a missing tail). Never opens through a cloud placeholder.
fn resolve_existing(p: &[u16], follow: bool) -> Result<CanonicalPath, CanonError> {
    let pn = nul(p);
    let h = open_no_follow(&pn)?;
    if !follow {
        return canonical_of_handle(&h);
    }
    match reparse_tag(&h) {
        Some(0) => canonical_of_handle(&h),
        Some(tag) if tag & NAME_SURROGATE_BIT != 0 => {
            drop(h);
            canonical_of_handle(&open(&pn, 0, true)?)
        }
        // Another reparse point (cloud placeholder, dedup, WOF, …): its children are what the
        // path says; resolve the item itself.
        Some(_) => canonical_of_handle(&h),
        None => Err(CanonError::Os {
            op: "GetFileInformationByHandleEx",
            code: 0,
        }),
    }
}

pub(crate) fn wide_buf_string(buf: &[u16]) -> Vec<u16> {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    buf[..end].to_vec()
}

/// Volume key and number of components of `parsed` that the volume's mount point spans,
/// without opening anything on the path (fallback when nothing can be opened).
fn volume_by_mount_point(parsed: &Parsed) -> Result<(String, usize), CanonError> {
    let full = nul(&join_wide(root_wide(&parsed.root), &parsed.comps));
    let mut vp = vec![0u16; full.len() + 2];
    // SAFETY: `full` is NUL-terminated; `vp` is writable, its length passed by the wrapper.
    unsafe { GetVolumePathNameW(PCWSTR(full.as_ptr()), &mut vp) }
        .map_err(|e| os_err("GetVolumePathNameW", &e))?;
    let vp = wide_buf_string(&vp);
    let mut guid = [0u16; 64];
    // SAFETY: `vp` NUL-terminated by `nul`; `guid` is writable.
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(nul(&vp).as_ptr()), &mut guid) }
        .map_err(|e| os_err("GetVolumeNameForVolumeMountPointW", &e))?;
    let g = lossy(&wide_buf_string(&guid));
    let (key, _) = split_guid_path(&g).ok_or(CanonError::NoVolume(g.clone()))?;
    let mount = parse_body(&vp[if starts_with_ci(&vp, r"\\?\") { 4 } else { 0 }..])
        .ok_or_else(|| CanonError::NoVolume(lossy(&vp)))?;
    Ok((key, mount.comps.len()))
}

/// `path` with a `\\?\` prefix if it is an absolute drive path (`C:\…`), so that the Win32
/// path normalization (trailing dots and spaces removed, device names) does not apply: the
/// name is taken as it is on disk. Other forms are returned unchanged.
pub(crate) fn verbatim(path: &Path) -> PathBuf {
    let raw: Vec<u16> = path.as_os_str().encode_wide().collect();
    let drive = raw.len() >= 3
        && raw[1] == COLON
        && (raw[2] == BS || raw[2] == SLASH)
        && char::from_u32(u32::from(raw[0])).is_some_and(|c| c.is_ascii_alphabetic());
    if !drive {
        return path.to_path_buf();
    }
    let mut w: Vec<u16> = r"\\?\".encode_utf16().collect();
    w.extend(raw.iter().map(|&c| if c == SLASH { BS } else { c }));
    PathBuf::from(std::ffi::OsString::from_wide(&w))
}

/// [`canonicalize`] of the [`verbatim`] form: an absolute drive path's names are taken as on
/// disk (`C:\a\foo.` is `foo.`, not `foo`).
pub fn canonicalize_verbatim(path: &Path) -> Result<CanonicalPath, CanonError> {
    canonicalize(&verbatim(path))
}

/// Resolves an OS path to its [`CanonicalPath`]. See the [module docs](self) for the rules.
/// Opens at most a few handles with no data access; never touches the network.
pub fn canonicalize(path: &Path) -> Result<CanonicalPath, CanonError> {
    let parsed = parse(path)?;
    if let Root::Unc { server, share } = &parsed.root {
        return Ok(CanonicalPath::new(
            unc_key(server, share),
            rel_of(&parsed.comps),
        ));
    }
    if let Root::Drive(l) = parsed.root {
        let r = HSTRING::from(format!(
            "{}:\\",
            char::from_u32(u32::from(l)).unwrap_or('?')
        ));
        // SAFETY: `r` is a valid NUL-terminated wide string.
        if unsafe { GetDriveTypeW(&r) } == DRIVE_REMOTE {
            return Ok(CanonicalPath::new(
                format!(
                    "{NETWORK_VOLUME_PREFIX}drive:{}",
                    char::from_u32(u32::from(l)).unwrap_or('?')
                ),
                rel_of(&parsed.comps),
            ));
        }
    }
    let root = root_wide(&parsed.root);
    for k in (0..=parsed.comps.len()).rev() {
        let p = join_wide(root.clone(), &parsed.comps[..k]);
        if let Ok(base) = resolve_existing(&p, k < parsed.comps.len()) {
            return Ok(append(base, &parsed.comps[k..]));
        }
    }
    // Nothing could be opened: identify the volume by its mount point.
    match &parsed.root {
        Root::Guid(g) => Ok(CanonicalPath::new(g, rel_of(&parsed.comps))),
        _ => {
            let (key, skip) = volume_by_mount_point(&parsed)?;
            Ok(CanonicalPath::new(
                key,
                rel_of(&parsed.comps[skip.min(parsed.comps.len())..]),
            ))
        }
    }
}

/// Like [`canonicalize`], but a junction, symlink or mount point in the **last** component is
/// followed too: the canonical path of the folder the link points to. Used for sync roots,
/// which may be registered under a junction (e.g. `Dropbox (個人用)`) while a scan, which
/// never follows links, finds their files under the real path. Cloud placeholders are never
/// opened through. Falls back to [`canonicalize`] when the target cannot be opened.
pub fn canonicalize_target(path: &Path) -> Result<CanonicalPath, CanonError> {
    let lexical = canonicalize(path)?;
    if lexical.volume().starts_with(NETWORK_VOLUME_PREFIX) {
        return Ok(lexical);
    }
    let parsed = parse(path)?;
    let full = join_wide(root_wide(&parsed.root), &parsed.comps);
    Ok(resolve_existing(&full, true).unwrap_or(lexical))
}

fn append(mut base: CanonicalPath, tail: &[Vec<u16>]) -> CanonicalPath {
    for c in tail {
        let name = lossy(c);
        base = base.join(&name.replace(['/', '\\'], "\u{FFFD}"));
    }
    base
}

/// All hardlink names of the file at `path` (`FindFirstFileNameW` / `FindNextFileNameW`) as
/// canonical paths on its volume, in the order the file system reports them. Used by
/// re-validation (§10.1 step 3) when a file has two or more links.
///
/// The file must exist and must not be a junction or symbolic link (whose names would be the
/// target's); cloud placeholders are fine (nothing is recalled).
pub fn hardlink_names(path: &Path) -> Result<Vec<CanonicalPath>, CanonError> {
    // Verbatim: the re-validated item is `foo.` itself, never its sibling `foo`.
    let parsed = parse(&verbatim(path))?;
    if matches!(parsed.root, Root::Unc { .. }) {
        return Err(CanonError::Unsupported(path.display().to_string()));
    }
    let wide = join_wide(root_wide(&parsed.root), &parsed.comps);
    let wn = nul(&wide);
    let h = open_no_follow(&wn)?;
    match reparse_tag(&h) {
        Some(t) if t & NAME_SURROGATE_BIT != 0 => {
            return Err(CanonError::Unsupported(format!(
                "{} is a link",
                path.display()
            )));
        }
        None => {
            return Err(CanonError::Os {
                op: "GetFileInformationByHandleEx",
                code: 0,
            });
        }
        _ => {}
    }
    let volume = canonical_of_handle(&h)?.volume().to_owned();
    if volume.starts_with(NETWORK_VOLUME_PREFIX) {
        return Err(CanonError::Unsupported(path.display().to_string()));
    }
    drop(h);

    let mut names = Vec::new();
    let mut buf = vec![0u16; 512];
    let mut len = buf.len() as u32;
    // SAFETY: `wn` is NUL-terminated; `buf` is writable for `len` characters.
    let find = loop {
        match unsafe {
            FindFirstFileNameW(PCWSTR(wn.as_ptr()), 0, &mut len, PWSTR(buf.as_mut_ptr()))
        } {
            Ok(h) => break h,
            Err(e) if (e.code().0 as u32) & 0xFFFF == ERROR_MORE_DATA.0 => {
                buf.resize(len as usize + 1, 0);
                len = buf.len() as u32;
            }
            Err(e) => return Err(os_err("FindFirstFileNameW", &e)),
        }
    };
    // SAFETY: a new find handle owned by this guard; closed exactly once on drop.
    let guard = FindGuard(find);
    names.push(CanonicalPath::new(&volume, lossy(&wide_buf_string(&buf))));
    loop {
        len = buf.len() as u32;
        // SAFETY: valid find handle; `buf` is writable for `len` characters.
        match unsafe { FindNextFileNameW(guard.0, &mut len, PWSTR(buf.as_mut_ptr())) } {
            Ok(()) => names.push(CanonicalPath::new(&volume, lossy(&wide_buf_string(&buf)))),
            Err(e) => {
                let code = (e.code().0 as u32) & 0xFFFF;
                if code == ERROR_MORE_DATA.0 {
                    buf.resize(len as usize + 1, 0);
                } else if code == ERROR_HANDLE_EOF {
                    break;
                } else {
                    return Err(os_err("FindNextFileNameW", &e));
                }
            }
        }
    }
    Ok(names)
}

struct FindGuard(HANDLE);

impl Drop for FindGuard {
    fn drop(&mut self) {
        // SAFETY: a find handle from FindFirstFileNameW, closed exactly once.
        let _ = unsafe { FindClose(self.0) };
    }
}

// ---------------------------------------------------------------------------------------------
// System locations
// ---------------------------------------------------------------------------------------------

/// Path of a Known Folder (`SHGetKnownFolderPath`, not verified to exist).
pub fn known_folder(id: &GUID) -> Option<PathBuf> {
    // SAFETY: `id` is a valid GUID; no token (current user).
    let p = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None) }.ok()?;
    // SAFETY: on success `p` is a NUL-terminated wide string allocated with CoTaskMemAlloc.
    let path = PathBuf::from(std::ffi::OsString::from_wide(unsafe { p.as_wide() }));
    // SAFETY: freed once with the matching allocator; not used afterwards.
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    Some(path)
}

/// The Windows folder (`%SystemRoot%`), e.g. to start `explorer.exe` by full path.
pub fn windows_folder() -> Option<PathBuf> {
    known_folder(&FOLDERID_Windows)
}

/// The current user's Downloads folder (follows a relocated folder).
pub fn downloads_folder() -> Option<PathBuf> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Downloads)
}

fn known(id: &GUID, what: &str) -> Option<CanonicalPath> {
    let p = known_folder(id)?;
    canonicalize(&p)
        .inspect_err(|e| tracing::warn!("cannot canonicalize {what} ({}): {e}", p.display()))
        .ok()
}

fn windows_dir() -> Option<CanonicalPath> {
    known(&FOLDERID_Windows, "Windows").or_else(|| {
        let mut buf = [0u16; 1024];
        // SAFETY: `buf` is writable; its length is passed by the wrapper.
        let n = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
        (n > 0 && n < buf.len())
            .then(|| canonicalize(&PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]))).ok())
            .flatten()
    })
}

fn temp_dir() -> Option<CanonicalPath> {
    let mut buf = vec![0u16; 1024];
    // SAFETY: `buf` is writable; its length is passed by the wrapper.
    let n = unsafe { GetTempPath2W(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    canonicalize(&PathBuf::from(std::ffi::OsString::from_wide(&buf[..n]))).ok()
}

/// RAII registry key.
pub(crate) struct Key(pub(crate) HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: an open key owned by this value, closed exactly once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// A `REG_SZ` / `REG_EXPAND_SZ` value (environment strings expanded), `Ok(None)` if absent.
pub(crate) fn reg_string(
    key: &Key,
    subkey: Option<&[u16]>,
    value: &str,
) -> Result<Option<PathBuf>, u32> {
    let value = HSTRING::from(value);
    let sub = subkey.map(nul);
    let sub_p = sub.as_ref().map_or(PCWSTR::null(), |s| PCWSTR(s.as_ptr()));
    let mut buf = vec![0u16; 260];
    loop {
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: valid key; `sub_p` is null or NUL-terminated; `buf` is writable for `bytes`.
        let r = unsafe {
            RegGetValueW(
                key.0,
                sub_p,
                &value,
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if r == ERROR_SUCCESS {
            let s = wide_buf_string(&buf[..(bytes as usize / 2).min(buf.len())]);
            return Ok(Some(PathBuf::from(std::ffi::OsString::from_wide(&s))));
        }
        if r == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if r == ERROR_MORE_DATA {
            buf.resize(bytes as usize / 2 + 1, 0);
            continue;
        }
        return Err(r.0);
    }
}

/// Raw `ProfileList` contents.
struct ProfileList {
    /// `(SID, ProfileImagePath)` of every account subkey that has a path.
    entries: Vec<(String, PathBuf)>,
    /// `ProfilesDirectory`, `Default` and `Public` values of the key itself.
    profiles_directory: Option<PathBuf>,
    shared: Vec<PathBuf>,
}

fn read_profile_list() -> Result<ProfileList, u32> {
    let path = HSTRING::from(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\ProfileList");
    let mut hkey = HKEY::default();
    // SAFETY: valid predefined key and path; `hkey` is a valid out pointer.
    let r = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, &path, None, KEY_READ, &mut hkey) };
    if r != ERROR_SUCCESS {
        return Err(r.0);
    }
    let key = Key(hkey);
    let mut entries = Vec::new();
    let mut name = [0u16; 256];
    for i in 0.. {
        let mut len = name.len() as u32;
        // SAFETY: valid key; `name` is writable for `len` characters; other outputs unused.
        let r = unsafe {
            RegEnumKeyExW(
                key.0,
                i,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r != ERROR_SUCCESS {
            return Err(r.0);
        }
        let sid = &name[..len as usize];
        if let Some(p) = reg_string(&key, Some(sid), "ProfileImagePath")? {
            entries.push((lossy(sid), p));
        }
    }
    let profiles_directory = reg_string(&key, None, "ProfilesDirectory")?;
    let mut shared = Vec::new();
    for v in ["Default", "Public"] {
        shared.extend(reg_string(&key, None, v)?);
    }
    Ok(ProfileList {
        entries,
        profiles_directory,
        shared,
    })
}

pub(crate) fn current_user_sid() -> Option<String> {
    // SAFETY: no arguments.
    let pid = unsafe { GetCurrentProcessId() };
    let h = crate::mft_pipe::process::open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
    crate::mft_pipe::process::user_sid(&h).ok()
}

/// Profiles of all other accounts (and the shared `Default` / `Public` profiles). `None` if
/// the list cannot be read completely (the denylist then fails safe).
fn other_profiles(
    list: &ProfileList,
    sid: &str,
    current: Option<&CanonicalPath>,
) -> Option<Vec<CanonicalPath>> {
    let mut out = Vec::new();
    let paths = list
        .entries
        .iter()
        .filter(|(s, _)| !s.eq_ignore_ascii_case(sid))
        .map(|(_, p)| p)
        .chain(&list.shared);
    for p in paths {
        match canonicalize(p) {
            Ok(c) if Some(&c) == current => {} // e.g. a `.bak` entry of the current profile
            Ok(c) => out.push(c),
            Err(e) => {
                tracing::warn!("cannot canonicalize profile {}: {e}", p.display());
                return None;
            }
        }
    }
    Some(out)
}

/// Gathers the system locations (Known Folders, temp folder, registry `ProfileList`) as
/// canonical paths. Anything that cannot be determined is `None` and handled fail-safe by the
/// denylist. Non-elevated, read-only; a few dozen OS calls.
pub fn system_locations() -> SystemLocations {
    let current_profile = known(&FOLDERID_Profile, "Profile");
    let list = read_profile_list()
        .inspect_err(|e| tracing::warn!("cannot read ProfileList: Win32 error {e}"))
        .ok();
    let sid = current_user_sid();
    if sid.is_none() {
        tracing::warn!("cannot determine the current user's SID");
    }
    let other_profiles = match (&list, &sid) {
        (Some(l), Some(s)) => other_profiles(l, s, current_profile.as_ref()),
        _ => None,
    };
    let user_profiles_root = known(&FOLDERID_UserProfiles, "UserProfiles").or_else(|| {
        list.as_ref()
            .and_then(|l| l.profiles_directory.as_ref())
            .and_then(|p| canonicalize(p).ok())
    });
    let mut additional_program_files: Vec<CanonicalPath> = [
        (&FOLDERID_ProgramFilesCommon, "ProgramFilesCommon"),
        (&FOLDERID_ProgramFilesCommonX86, "ProgramFilesCommonX86"),
    ]
    .into_iter()
    .filter_map(|(id, what)| known(id, what))
    .collect();
    if let Some(arm) = std::env::var_os("ProgramFiles(Arm)") {
        additional_program_files.extend(canonicalize(Path::new(&arm)).ok());
    }
    let mut other = other_profiles;
    if let (Some(o), Some(public)) = (other.as_mut(), known(&FOLDERID_Public, "Public"))
        && Some(&public) != current_profile.as_ref()
        && !o.contains(&public)
    {
        o.push(public);
    }

    SystemLocations {
        windows: windows_dir(),
        program_files: known(&FOLDERID_ProgramFiles, "ProgramFiles"),
        program_files_x86: known(&FOLDERID_ProgramFilesX86, "ProgramFilesX86"),
        additional_program_files,
        program_data: known(&FOLDERID_ProgramData, "ProgramData"),
        user_profiles_root,
        current_profile,
        other_profiles: other,
        local_app_data: known(&FOLDERID_LocalAppData, "LocalAppData"),
        roaming_app_data: known(&FOLDERID_RoamingAppData, "RoamingAppData"),
        user_temp: temp_dir(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn rel(p: &Parsed) -> String {
        rel_of(&p.comps)
    }

    #[test]
    fn canon_parse_prefix_forms() {
        let p = parse_body(&w(r"C:\Windows\System32")).unwrap();
        assert_eq!(p.root, Root::Drive(u16::from(b'C')));
        assert_eq!(rel(&p), "Windows/System32");

        let p = parse_body(&w(r"c:\a\.\b\..\c\")).unwrap();
        assert_eq!(p.root, Root::Drive(u16::from(b'C')));
        assert_eq!(rel(&p), "a/c");

        let p = parse_body(&w(r"Volume{AbC-1}\x")).unwrap();
        assert_eq!(p.root, Root::Guid("{abc-1}".into()));
        assert_eq!(rel(&p), "x");

        let p = parse_body(&w(r"unc\Srv\Share\a\b")).unwrap();
        assert_eq!(
            p.root,
            Root::Unc {
                server: w("Srv"),
                share: w("Share")
            }
        );
        assert_eq!(rel(&p), "a/b");

        assert!(parse_body(&w(r"GLOBALROOT\Device\HarddiskVolumeShadowCopy1\x")).is_none());
        assert!(parse_body(&w(r"UNC\srv")).is_none());
        assert!(parse_body(&w("")).is_none());
        // `..` never climbs above the volume root.
        assert_eq!(rel(&parse_body(&w(r"C:\..\..\x")).unwrap()), "x");
    }

    #[test]
    fn canon_parse_verbatim_and_device() {
        let p = parse(Path::new(r"\\?\C:\Windows.\x")).unwrap();
        // Verbatim: trailing dots are kept (it names a different file).
        assert_eq!(rel(&p), "Windows./x");
        let p = parse(Path::new(r"C:\Windows.\x")).unwrap();
        // Win32: trailing dots are stripped, as when the OS opens it.
        assert_eq!(rel(&p), "Windows/x");
        let p = parse(Path::new(r"\??\C:\a")).unwrap();
        assert_eq!(rel(&p), "a");
        let p = parse(Path::new(r"\\.\C:\a\..\b")).unwrap();
        assert_eq!(p.root, Root::Drive(u16::from(b'C')));
        assert_eq!(rel(&p), "b");
        let p = parse(Path::new(r"\\srv\share\x")).unwrap();
        assert!(matches!(p.root, Root::Unc { .. }));
        let p = parse(Path::new(r"\\?\UNC\srv\share\x")).unwrap();
        assert!(matches!(p.root, Root::Unc { .. }));
        assert!(parse(Path::new(r"\\?\GLOBALROOT\Device\X")).is_err());
    }

    #[test]
    fn canon_verbatim_forms() {
        assert_eq!(
            verbatim(Path::new(r"C:\a\foo.")),
            PathBuf::from(r"\\?\C:\a\foo.")
        );
        assert_eq!(
            verbatim(Path::new("C:/a/b ")),
            PathBuf::from(r"\\?\C:\a\b ")
        );
        for kept in [r"\\?\C:\a", r"\\srv\share\a", r"relative\x", r"C:x"] {
            assert_eq!(verbatim(Path::new(kept)), PathBuf::from(kept));
        }
        assert_eq!(
            rel(&parse(&verbatim(Path::new(r"C:\a\foo."))).unwrap()),
            "a/foo."
        );
    }

    /// H1: the hardlink names of `foo.` are its own, never those of its sibling `foo`.
    #[test]
    fn hardlink_names_of_a_trailing_dot_name() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().to_path_buf();
        let v = |rel: &str| PathBuf::from(format!(r"\\?\{}\{rel}", base.display()));
        std::fs::write(base.join("foo"), b"plain").unwrap();
        std::fs::write(v("foo."), b"dot").unwrap();
        std::fs::hard_link(v("foo."), base.join("other")).unwrap();
        let names = hardlink_names(&base.join("foo.")).unwrap();
        let mut leaf: Vec<String> = names
            .iter()
            .map(|n| n.file_name().unwrap().to_owned())
            .collect();
        leaf.sort();
        assert_eq!(leaf, ["foo.", "other"]);
        assert_eq!(
            canonicalize_verbatim(&base.join("foo."))
                .unwrap()
                .file_name(),
            Some("foo.")
        );
        std::fs::remove_file(v("foo.")).unwrap();
    }

    #[test]
    fn canon_split_guid_path() {
        assert_eq!(
            split_guid_path(r"\\?\Volume{ABC}\Windows\System32"),
            Some(("{abc}".into(), r"Windows\System32".into()))
        );
        assert_eq!(
            split_guid_path(r"\\?\Volume{ABC}\"),
            Some(("{abc}".into(), String::new()))
        );
        assert_eq!(split_guid_path(r"\\?\C:\x"), None);
    }

    #[test]
    fn canon_unc_never_opened() {
        // A server that does not exist: resolution must not touch the network.
        let c = canonicalize(Path::new(r"\\ods-no-such-server\Share$\Dir\f.txt")).unwrap();
        assert_eq!(c.volume(), "unc:ods-no-such-server:share$");
        assert_eq!(c.rel(), "Dir/f.txt");
        let v = canonicalize(Path::new(r"\\?\UNC\ods-no-such-server\share$\Dir\f.txt")).unwrap();
        assert_eq!(v, c);
    }
}
