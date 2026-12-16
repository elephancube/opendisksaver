//! Checks that the helper executable cannot be replaced by the (non-elevated) current user
//! before the UI asks Windows to run it elevated.
//!
//! If the user could write the helper or its directory, any process running as that user
//! could swap the executable or plant a DLL next to it and get it started with
//! administrator rights by the next UAC prompt the user accepts. A per-machine install under
//! `Program Files` passes; a per-user install or a build directory (`target\`) does not.
//!
//! The check evaluates the DACLs with the current (non-elevated) token through
//! `AccessCheck`, which accounts for group memberships, deny ACEs, implicit owner rights and
//! mandatory labels:
//!
//! - the helper file: no write, append, extended-attribute write, `DELETE`, `WRITE_DAC` or
//!   `WRITE_OWNER` access;
//! - its directory: no adding files or subdirectories, no `FILE_DELETE_CHILD`, `DELETE`,
//!   `WRITE_DAC` or `WRITE_OWNER` (so nothing can be planted or renamed in it);
//! - every further ancestor up to the volume root: no `FILE_DELETE_CHILD`, `DELETE`,
//!   `WRITE_DAC` or `WRITE_OWNER` (so the directory cannot be renamed away and recreated).
//!
//! The path is canonicalized first (links and junctions resolved) and the canonical path is
//! the one that gets launched; paths that do not end up on a local drive letter are refused.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
use windows::Win32::Security::{
    AccessCheck, DACL_SECURITY_INFORMATION, DuplicateToken, GENERIC_MAPPING,
    GROUP_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PRIVILEGE_SET, PSECURITY_DESCRIPTOR, SecurityIdentification, TOKEN_DUPLICATE, TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ALL_ACCESS, FILE_APPEND_DATA,
    FILE_DELETE_CHILD, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE,
    FILE_WRITE_DATA, FILE_WRITE_EA, WRITE_DAC, WRITE_OWNER,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::HSTRING;

/// `MAXIMUM_ALLOWED` access mask bit (ask `AccessCheck` for everything that would be granted).
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;

/// Rights on the helper file that would let the user change or replace it.
const FILE_FORBIDDEN: u32 = FILE_WRITE_DATA.0
    | FILE_APPEND_DATA.0
    | FILE_WRITE_EA.0
    | DELETE.0
    | WRITE_DAC.0
    | WRITE_OWNER.0;

/// Rights on the helper's directory that would let the user plant or swap files in it.
const DIR_FORBIDDEN: u32 = FILE_ADD_FILE.0
    | FILE_ADD_SUBDIRECTORY.0
    | FILE_DELETE_CHILD.0
    | DELETE.0
    | WRITE_DAC.0
    | WRITE_OWNER.0;

/// Rights on further ancestors that would let the user rename the directory away.
const ANCESTOR_FORBIDDEN: u32 = FILE_DELETE_CHILD.0 | DELETE.0 | WRITE_DAC.0 | WRITE_OWNER.0;

/// Why a helper location was refused.
#[derive(Debug)]
pub(crate) enum Unsafe {
    /// The file does not exist (or cannot be resolved).
    NotFound,
    /// The user has `rights` on `path`.
    Writable { path: PathBuf, rights: u32 },
    /// Anything else (not a local drive, security query failed, …).
    Other(String),
}

/// Verifies `helper` (see the module docs) and returns the canonical path to launch.
pub(crate) fn verify_helper_location(helper: &Path) -> Result<PathBuf, Unsafe> {
    let canonical = std::fs::canonicalize(helper).map_err(|_| Unsafe::NotFound)?;
    let path = strip_verbatim(&canonical)
        .ok_or_else(|| Unsafe::Other(format!("{} is not on a local drive", canonical.display())))?;
    if !path.is_file() {
        return Err(Unsafe::Other(format!("{} is not a file", path.display())));
    }
    let token = identification_token().map_err(|e| Unsafe::Other(e.to_string()))?;
    check(&token, &path, FILE_FORBIDDEN)?;
    let mut forbidden = DIR_FORBIDDEN;
    for dir in path.ancestors().skip(1) {
        check(&token, dir, forbidden)?;
        forbidden = ANCESTOR_FORBIDDEN;
    }
    Ok(path)
}

fn check(token: &OwnedHandle, path: &Path, forbidden: u32) -> Result<(), Unsafe> {
    let granted = granted_access(token, path)
        .map_err(|e| Unsafe::Other(format!("cannot check access to {}: {e}", path.display())))?;
    if granted & forbidden != 0 {
        return Err(Unsafe::Writable {
            path: path.to_owned(),
            rights: granted & forbidden,
        });
    }
    Ok(())
}

/// `\\?\C:\…` → `C:\…`; `None` for UNC (`\\?\UNC\…`), device or volume-GUID paths.
fn strip_verbatim(p: &Path) -> Option<PathBuf> {
    let s = p.to_str()?;
    let rest = s.strip_prefix(r"\\?\")?;
    let b = rest.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\')
        .then(|| PathBuf::from(rest))
}

/// An identification-level duplicate of the current process token, as `AccessCheck` needs
/// an impersonation token.
fn identification_token() -> io::Result<OwnedHandle> {
    let mut primary = HANDLE::default();
    // SAFETY: pseudo-handle of the current process; `primary` is a valid out pointer.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_DUPLICATE,
            &mut primary,
        )
    }?;
    // SAFETY: a new token handle owned by nobody else; closed when dropped.
    let primary = unsafe { OwnedHandle::from_raw_handle(primary.0 as RawHandle) };
    let mut dup = HANDLE::default();
    // SAFETY: `primary` is a valid token opened with TOKEN_DUPLICATE; `dup` is a valid out
    // pointer.
    unsafe {
        DuplicateToken(
            HANDLE(primary.as_raw_handle()),
            SecurityIdentification,
            &mut dup,
        )
    }?;
    // SAFETY: a new token handle owned by nobody else; closed when dropped.
    Ok(unsafe { OwnedHandle::from_raw_handle(dup.0 as RawHandle) })
}

/// Security descriptor allocated by `GetNamedSecurityInfoW`.
struct LocalSd(PSECURITY_DESCRIPTOR);

impl Drop for LocalSd {
    fn drop(&mut self) {
        // SAFETY: allocated with LocalAlloc by GetNamedSecurityInfoW; freed exactly once,
        // after its last use.
        let _ = unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// The access `token` would be granted to `path` (`MAXIMUM_ALLOWED` access check).
fn granted_access(token: &OwnedHandle, path: &Path) -> io::Result<u32> {
    let wide = HSTRING::from(path.as_os_str());
    let mut psd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: `wide` is a valid NUL-terminated path; only the descriptor out pointer is
    // requested (the component pointers would point into it).
    let r = unsafe {
        GetNamedSecurityInfoW(
            &wide,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION
                | GROUP_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | LABEL_SECURITY_INFORMATION,
            None,
            None,
            None,
            None,
            &mut psd,
        )
    };
    if r != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(r.0 as i32));
    }
    let sd = LocalSd(psd);
    let mapping = GENERIC_MAPPING {
        GenericRead: FILE_GENERIC_READ.0,
        GenericWrite: FILE_GENERIC_WRITE.0,
        GenericExecute: FILE_GENERIC_EXECUTE.0,
        GenericAll: FILE_ALL_ACCESS.0,
    };
    // Room for a PRIVILEGE_SET with a few entries (none are used for MAXIMUM_ALLOWED).
    let mut privs = [0u64; 16];
    let mut privs_len = size_of_val(&privs) as u32;
    let mut granted = 0u32;
    let mut status = windows::core::BOOL(0);
    // SAFETY: `sd` is a valid self-relative descriptor with owner, group and DACL; `token`
    // is an impersonation (identification) token with TOKEN_QUERY; `mapping` and the out
    // buffers are valid for the call, and `privs` is suitably aligned for PRIVILEGE_SET.
    unsafe {
        AccessCheck(
            sd.0,
            HANDLE(token.as_raw_handle()),
            MAXIMUM_ALLOWED,
            &mapping,
            Some(privs.as_mut_ptr().cast::<PRIVILEGE_SET>()),
            &mut privs_len,
            &mut granted,
            &mut status,
        )
    }?;
    // With MAXIMUM_ALLOWED, a failed status just means nothing was granted.
    Ok(if status.as_bool() { granted } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_writable_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("ods-mft-helper.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        match verify_helper_location(&exe) {
            Err(Unsafe::Writable { rights, .. }) => assert_ne!(rights, 0),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn system32_binary_is_accepted() {
        if crate::elevation::is_elevated() {
            // Administrators may modify System32; the check only matters for filtered tokens.
            return;
        }
        let windir = std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into());
        let cmd = PathBuf::from(windir).join("System32").join("cmd.exe");
        let ok = verify_helper_location(&cmd).expect("System32 is not user-writable");
        assert!(ok.is_absolute());
        assert!(!ok.to_string_lossy().starts_with(r"\\?\"));
    }

    #[test]
    fn missing_file_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            verify_helper_location(&dir.path().join("missing.exe")),
            Err(Unsafe::NotFound)
        ));
    }

    #[test]
    fn verbatim_prefix_handling() {
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\C:\Program Files\x.exe")),
            Some(PathBuf::from(r"C:\Program Files\x.exe"))
        );
        assert_eq!(strip_verbatim(Path::new(r"\\?\UNC\srv\share\x.exe")), None);
        assert_eq!(strip_verbatim(Path::new(r"\\?\Volume{1234}\x.exe")), None);
        assert_eq!(strip_verbatim(Path::new(r"C:\x.exe")), None);
    }
}
