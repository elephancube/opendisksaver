//! Undo: restoring a Recycle Bin item to its original location (§10.4, M3-08), and reading the
//! current user's Recycle Bin.
//!
//! # Layout of the Recycle Bin (Windows Vista and later)
//!
//! Each volume has `<root>\$Recycle.Bin\<user SID>\`. A recycled item is renamed to
//! `$R<random><ext>` there (files and whole directory trees alike), and a small `$I<same>` file
//! next to it records the original path, the size and the deletion time. The recycle id
//! recorded from `PostDeleteItem` is the file-system path of the `$R…` item.
//!
//! # How restoring works
//!
//! Restoring is a rename of the `$R…` item back to the original path (`MoveFileExW` without
//! `MOVEFILE_REPLACE_EXISTING` and without `MOVEFILE_COPY_ALLOWED`: atomic, same volume, never
//! overwrites — an existing item at the target fails the call, which closes the race between
//! the conflict check and the move), followed by deleting the `$I…` file, which is what
//! Explorer's "Restore" does. Missing parent folders are recreated, as Explorer does.
//! Then the inherited permissions, which the shell replaced by the bin's when it recycled the
//! item, are computed again from the original folder ([`super::inherit`]).
//!
//! Using Explorer's "Restore" verb through the Recycle Bin shell folder was rejected: it shows
//! its own "replace or skip" dialog on conflicts (we must refuse without asking) and needs a
//! UI thread with a message loop.
//!
//! Safety checks before touching anything: the id must be a `$R…` entry directly in the
//! **current user's** `$Recycle.Bin\<SID>` folder of a volume root; if the `$I…` file exists,
//! the original path it records must match the path in the journal (otherwise the id now
//! belongs to another deleted item: [`RestoreError::Mismatch`]).
//!
//! Where the item would land is checked too ([`RestoreCheck`]): the target is canonicalized
//! (parent folders resolved through junctions and mount points, names taken verbatim) and
//! must equal the canonical path recorded in the journal ([`RestoreError::PathChanged`]: a
//! parent folder was replaced by a junction, or the volume mounted elsewhere), and must not be
//! inside the system denylist or a sync root ([`RestoreError::Protected`]). The check runs
//! before missing parents are recreated and again right before the rename. What remains is
//! the window between that second check and the rename.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use ods_core::recycle::{RestoreCheck, RestoreError};
use windows::Win32::Storage::FileSystem::{MOVE_FILE_FLAGS, MoveFileExW};
use windows::Win32::System::Threading::{GetCurrentProcessId, PROCESS_QUERY_LIMITED_INFORMATION};
use windows::core::PCWSTR;

use super::mapping::{is_volume_gone_win32, path_key};
use super::path::verbatim_wide;

/// Name of the per-volume Recycle Bin folder.
pub const RECYCLE_BIN_DIR: &str = "$Recycle.Bin";

/// Contents of a `$I…` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoFile {
    /// Size of the item in bytes as recorded at deletion.
    pub size: u64,
    /// Deletion time (`FILETIME`, 100 ns since 1601-01-01 UTC).
    pub deleted: u64,
    /// Original full path.
    pub original: PathBuf,
}

/// Parses a `$I…` file: version 1 (Vista–8.1: fixed 260-character path) or version 2
/// (Windows 10 and later: length-prefixed path). `None` for anything else.
pub fn parse_info_file(b: &[u8]) -> Option<InfoFile> {
    let u64_at = |o: usize| Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?));
    let version = u64_at(0)?;
    let size = u64_at(8)?;
    let deleted = u64_at(16)?;
    let name: Vec<u16> = match version {
        1 => b.get(24..24 + 520)?,
        2 => {
            let n = u32::from_le_bytes(b.get(24..28)?.try_into().ok()?) as usize;
            if n == 0 || n > 32 * 1024 {
                return None;
            }
            b.get(28..28 + n * 2)?
        }
        _ => return None,
    }
    .chunks_exact(2)
    .map(|c| u16::from_le_bytes([c[0], c[1]]))
    .take_while(|&c| c != 0)
    .collect();
    if name.is_empty() {
        return None;
    }
    use std::os::windows::ffi::OsStringExt;
    Some(InfoFile {
        size,
        deleted,
        original: PathBuf::from(std::ffi::OsString::from_wide(&name)),
    })
}

/// String SID of the current user (cached).
pub(crate) fn current_user_sid() -> Option<&'static str> {
    static SID: OnceLock<Option<String>> = OnceLock::new();
    SID.get_or_init(|| {
        use crate::mft_pipe::process::{open_process, user_sid};
        // SAFETY: trivial query of the current process id.
        let pid = unsafe { GetCurrentProcessId() };
        let h = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION).ok()?;
        user_sid(&h).ok()
    })
    .as_deref()
}

/// The `$I…` path belonging to a `$R…` path.
fn info_path_of(r: &Path) -> Option<PathBuf> {
    let name = r.file_name()?.to_str()?;
    let rest = name.get(2..)?;
    Some(r.with_file_name(format!("$I{rest}")))
}

/// Validates a recycle id against `sid`: `<volume root>\$Recycle.Bin\<sid>\$R…`.
pub(crate) fn validate_id(id: &str, sid: &str) -> Result<(PathBuf, PathBuf), RestoreError> {
    let r = PathBuf::from(id);
    if !r.is_absolute() {
        return Err(RestoreError::InvalidId);
    }
    let comps: Vec<Component<'_>> = r.components().collect();
    // Prefix, RootDir, $Recycle.Bin, SID, $R…
    let ok = comps.len() == 5
        && matches!(comps[0], Component::Prefix(_))
        && matches!(comps[1], Component::RootDir)
        && matches!(comps[2], Component::Normal(n) if n.eq_ignore_ascii_case(RECYCLE_BIN_DIR))
        && matches!(comps[3], Component::Normal(n) if n.eq_ignore_ascii_case(sid))
        && matches!(comps[4], Component::Normal(n)
            if n.to_str().is_some_and(|s| s.len() > 2 && s.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("$R"))));
    if !ok {
        return Err(RestoreError::InvalidId);
    }
    let i = info_path_of(&r).ok_or(RestoreError::InvalidId)?;
    Ok((r, i))
}

fn os_err(e: &io::Error) -> RestoreError {
    match e.raw_os_error() {
        Some(c) if is_volume_gone_win32(c as u32) => RestoreError::VolumeUnavailable,
        Some(c) => RestoreError::Os { code: c as u32 },
        None => RestoreError::Os { code: 0x8000_4005 },
    }
}

/// `true` if two paths name the same location (shell-style key, else canonical form).
fn same_location(a: &Path, b: &Path) -> bool {
    if path_key(&a.to_string_lossy()) == path_key(&b.to_string_lossy()) {
        return true;
    }
    match (crate::canon::canonicalize(a), crate::canon::canonicalize(b)) {
        (Ok(x), Ok(y)) => x.folded() == y.folded(),
        _ => false,
    }
}

/// Where restoring to `target` would land, checked against `check`.
fn check_target(target: &Path, check: &RestoreCheck<'_>) -> Result<(), RestoreError> {
    let resolved = crate::canon::canonicalize(target).map_err(|e| {
        tracing::warn!(%e, "restore target cannot be resolved");
        RestoreError::PathChanged
    })?;
    check.check(&resolved)
}

/// Restores `recycle_id` to `original`. See the [module docs](self).
pub fn restore(
    recycle_id: &str,
    original: &Path,
    check: &RestoreCheck<'_>,
) -> Result<PathBuf, RestoreError> {
    let sid = current_user_sid().ok_or(RestoreError::Os { code: 0x8000_4005 })?;
    let (r, i) = validate_id(recycle_id, sid)?;
    match std::fs::symlink_metadata(&r) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(RestoreError::NotInRecycleBin),
        Err(e) => return Err(os_err(&e)),
    }
    let target = match std::fs::read(&i) {
        Ok(bytes) => {
            let info = parse_info_file(&bytes).ok_or(RestoreError::Mismatch)?;
            if !same_location(&info.original, original) {
                return Err(RestoreError::Mismatch);
            }
            info.original
        }
        // `$R` without `$I`: Explorer no longer lists it, but the data is there; the journal's
        // path is the only record of where it came from.
        Err(e) if e.kind() == io::ErrorKind::NotFound => original.to_path_buf(),
        Err(e) => return Err(os_err(&e)),
    };
    // Verbatim from here on: the name as recorded, without Win32 normalization.
    let target_v = crate::canon::verbatim(&target);
    match std::fs::symlink_metadata(&target_v) {
        Ok(_) => return Err(RestoreError::Conflict),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(os_err(&e)),
    }
    check_target(&target_v, check)?;
    if let Some(parent) = target_v.parent() {
        std::fs::create_dir_all(parent).map_err(|e| os_err(&e))?;
    }
    // Again, now that the parents exist (one may have been swapped meanwhile).
    check_target(&target_v, check)?;
    let from = verbatim_wide(&r);
    let to = verbatim_wide(&target);
    // SAFETY: both NUL-terminated; flags 0 = no replace, no copy across volumes.
    if let Err(e) = unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVE_FILE_FLAGS(0),
        )
    } {
        let code = (e.code().0 as u32) & 0xFFFF;
        return Err(match code {
            80 | 183 => RestoreError::Conflict, // ERROR_FILE_EXISTS, ERROR_ALREADY_EXISTS
            2 | 3 => RestoreError::NotInRecycleBin,
            c if is_volume_gone_win32(c) => RestoreError::VolumeUnavailable,
            _ => RestoreError::Os {
                code: e.code().0 as u32,
            },
        });
    }
    // The data is back; wrong permissions are reported but do not undo the restore.
    let acl = super::inherit::reinherit(&target_v);
    if acl.failed > 0 {
        tracing::warn!(
            updated = acl.updated,
            failed = acl.failed,
            "could not restore all inherited permissions"
        );
    }
    if let Err(e) = std::fs::remove_file(&i)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(
            code = e.raw_os_error(),
            "could not remove $I file after restore"
        );
    }
    Ok(target)
}

/// One item in the current user's Recycle Bin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinEntry {
    /// Recycle id (path of the `$R…` item).
    pub recycle_id: PathBuf,
    /// Parsed `$I…` file.
    pub info: InfoFile,
}

/// Lists the current user's Recycle Bin on the volume mounted at `volume_root` (`C:\`) by
/// reading the `$I…` files only. Read-only.
pub fn list_bin(volume_root: &Path) -> io::Result<Vec<BinEntry>> {
    let sid = current_user_sid().ok_or_else(|| io::Error::other("current user SID unavailable"))?;
    let dir = volume_root.join(RECYCLE_BIN_DIR).join(sid);
    let mut out = Vec::new();
    for e in std::fs::read_dir(&dir)? {
        let e = e?;
        let name = e.file_name();
        let Some(n) = name.to_str() else { continue };
        if !(n.len() > 2 && n[..2].eq_ignore_ascii_case("$I")) {
            continue;
        }
        let Ok(bytes) = std::fs::read(e.path()) else {
            continue;
        };
        let Some(info) = parse_info_file(&bytes) else {
            continue;
        };
        out.push(BinEntry {
            recycle_id: dir.join(format!("$R{}", &n[2..])),
            info,
        });
    }
    Ok(out)
}

/// Permanently removes one item from the current user's Recycle Bin (its `$R…` item, a
/// directory tree included, and its `$I…` file). Validated like `restore`. Used to clean up
/// after tests and for items the app itself put there; never empties the whole bin.
pub fn purge_from_bin(recycle_id: &str) -> Result<(), RestoreError> {
    let sid = current_user_sid().ok_or(RestoreError::Os { code: 0x8000_4005 })?;
    let (r, i) = validate_id(recycle_id, sid)?;
    let md = match std::fs::symlink_metadata(&r) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(os_err(&e)),
    };
    if let Some(md) = md {
        if md.is_dir() {
            std::fs::remove_dir_all(&r)
        } else {
            super::permanent::remove_file_forced(&r)
        }
        .map_err(|e| os_err(&e))?;
    }
    match std::fs::remove_file(&i) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(os_err(&e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v2(path: &str, size: u64) -> Vec<u8> {
        let w: Vec<u16> = path.encode_utf16().chain([0]).collect();
        let mut b = Vec::new();
        b.extend(2u64.to_le_bytes());
        b.extend(size.to_le_bytes());
        b.extend(0x01DA_0000_0000_0000u64.to_le_bytes());
        b.extend((w.len() as u32).to_le_bytes());
        for c in w {
            b.extend(c.to_le_bytes());
        }
        b
    }

    #[test]
    fn info_v2() {
        let p = format!(r"C:\Users\a\{}\é.txt", "d".repeat(300));
        let i = parse_info_file(&v2(&p, 42)).unwrap();
        assert_eq!(i.original, PathBuf::from(&p));
        assert_eq!(i.size, 42);
        assert_eq!(i.deleted, 0x01DA_0000_0000_0000);
    }

    #[test]
    fn info_v1() {
        let mut b = Vec::new();
        b.extend(1u64.to_le_bytes());
        b.extend(7u64.to_le_bytes());
        b.extend(9u64.to_le_bytes());
        let mut name = [0u16; 260];
        for (i, c) in r"D:\x\y.bin".encode_utf16().enumerate() {
            name[i] = c;
        }
        for c in name {
            b.extend(c.to_le_bytes());
        }
        let i = parse_info_file(&b).unwrap();
        assert_eq!(i.original, PathBuf::from(r"D:\x\y.bin"));
        assert_eq!((i.size, i.deleted), (7, 9));
    }

    #[test]
    fn info_rejects_garbage() {
        assert_eq!(parse_info_file(&[]), None);
        assert_eq!(parse_info_file(&[0; 40]), None);
        let mut b = v2(r"C:\a", 1);
        b.truncate(b.len() - 2);
        assert_eq!(parse_info_file(&b), None, "truncated name");
        let mut b = v2("", 1);
        b[24] = 1;
        assert_eq!(parse_info_file(&b), None, "empty name");
        let mut b = v2(r"C:\a", 1);
        b[0] = 3;
        assert_eq!(parse_info_file(&b), None, "unknown version");
    }

    #[test]
    fn ids() {
        let sid = "S-1-5-21-1-2-3-1001";
        let (r, i) = validate_id(r"C:\$Recycle.Bin\S-1-5-21-1-2-3-1001\$RAB12CD.txt", sid).unwrap();
        assert_eq!(
            r,
            PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-2-3-1001\$RAB12CD.txt")
        );
        assert_eq!(
            i,
            PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1-2-3-1001\$IAB12CD.txt")
        );
        assert!(validate_id(r"\\?\D:\$RECYCLE.BIN\s-1-5-21-1-2-3-1001\$rX", sid).is_ok());
        for bad in [
            r"C:\$Recycle.Bin\S-1-5-21-9\$RAB12CD.txt", // other user
            r"C:\$Recycle.Bin\S-1-5-21-1-2-3-1001\$IAB12CD.txt", // $I, not $R
            r"C:\$Recycle.Bin\S-1-5-21-1-2-3-1001\$R",  // empty tail
            r"C:\$Recycle.Bin\S-1-5-21-1-2-3-1001\$RX\inner", // inside an item
            r"C:\x\$Recycle.Bin\S-1-5-21-1-2-3-1001\$RX", // not at the root
            r"C:\Users\a\file.txt",
            r"$Recycle.Bin\S-1-5-21-1-2-3-1001\$RX", // relative
            r"C:\$Recycle.Bin\S-1-5-21-1-2-3-1001\..\$RX",
            "",
        ] {
            assert_eq!(validate_id(bad, sid), Err(RestoreError::InvalidId), "{bad}");
        }
    }

    #[test]
    fn current_sid_is_available() {
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
    }
}
