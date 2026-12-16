//! Process-level helpers of the MFT transport: hardening the elevated helper process and
//! identifying the peer process (creation time, user SID, image path).

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{FILETIME, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::LibraryLoader::{
    LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, ProcessImageLoadPolicy, QueryFullProcessImageNameW,
    SetProcessMitigationPolicy,
};
use windows::core::PWSTR;

/// `PROCESS_MITIGATION_IMAGE_LOAD_POLICY` bits: `NoRemoteImages`, `NoLowMandatoryLabelImages`
/// and `PreferSystem32Images`.
const IMAGE_LOAD_POLICY_FLAGS: u32 = 0b111;

/// Hardens the DLL search of the current process. The elevated helper calls this first
/// thing in `main`:
///
/// - `SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32)`: later `LoadLibrary` calls
///   (also those made inside system DLLs) search System32 only, never the application
///   directory, the current directory or `PATH`;
/// - image-load mitigation policy: no images from remote shares, none carrying a low
///   mandatory label, and System32 copies preferred over same-named DLLs elsewhere.
///
/// Both are attempted; the first error is returned. Callers should log and continue: the
/// static imports are already pinned to System32 by the helper's `/DEPENDENTLOADFLAG`.
pub fn harden_process() -> io::Result<()> {
    // SAFETY: plain process-wide setting with a valid flag; no pointers involved.
    let dirs = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) };
    let flags = IMAGE_LOAD_POLICY_FLAGS;
    // SAFETY: `flags` is a valid PROCESS_MITIGATION_IMAGE_LOAD_POLICY (a single u32 bit
    // field) that outlives the call; the length passed is its exact size.
    let policy = unsafe {
        SetProcessMitigationPolicy(
            ProcessImageLoadPolicy,
            (&raw const flags).cast(),
            size_of::<u32>(),
        )
    };
    dirs.and(policy).map_err(io::Error::from)
}

/// Opens `pid` with `access`. The handle keeps the process object (and so its PID) alive.
pub(crate) fn open_process(
    pid: u32,
    access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS,
) -> windows::core::Result<OwnedHandle> {
    // SAFETY: plain OpenProcess call; on success the handle is new.
    let h = unsafe { OpenProcess(access, false, pid) }?;
    // SAFETY: a new handle owned by nobody else.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) })
}

fn raw(h: &impl AsRawHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// Creation time (raw `FILETIME`) of the process behind `process`, which needs
/// `PROCESS_QUERY_LIMITED_INFORMATION`.
pub(crate) fn creation_time(process: &OwnedHandle) -> io::Result<u64> {
    let (mut created, mut exited, mut kernel, mut user) = Default::default();
    // SAFETY: valid process handle and four valid FILETIME out pointers.
    unsafe {
        GetProcessTimes(
            raw(process),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    }?;
    let FILETIME {
        dwLowDateTime: lo,
        dwHighDateTime: hi,
    } = created;
    Ok(u64::from(hi) << 32 | u64::from(lo))
}

/// Creation time of process `pid` (see [`creation_time`]).
pub(crate) fn creation_time_of(pid: u32) -> io::Result<u64> {
    let h = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)?;
    creation_time(&h)
}

/// String SID of the user of the process behind `process` (`PROCESS_QUERY_LIMITED_INFORMATION`).
pub(crate) fn user_sid(process: &OwnedHandle) -> io::Result<String> {
    let mut token = HANDLE::default();
    // SAFETY: valid process handle; `token` is a valid out pointer.
    unsafe { OpenProcessToken(raw(process), TOKEN_QUERY, &mut token) }?;
    // SAFETY: a new token handle owned by nobody else; closed when `token` drops.
    let token = unsafe { OwnedHandle::from_raw_handle(token.0 as RawHandle) };

    let mut len = 0u32;
    // SAFETY: size query without a buffer; expected to fail with ERROR_INSUFFICIENT_BUFFER,
    // so only `len` is used.
    let _ = unsafe { GetTokenInformation(raw(&token), TokenUser, None, 0, &mut len) };
    if len == 0 {
        return Err(io::Error::last_os_error());
    }
    // u64 elements give 8-byte alignment, enough for TOKEN_USER.
    let mut buf = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
    // SAFETY: `buf` is writable, suitably aligned and at least `len` bytes long.
    unsafe {
        GetTokenInformation(
            raw(&token),
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
    }?;
    // SAFETY: on success the buffer starts with a TOKEN_USER whose SID points into `buf`,
    // which stays alive until the SID has been converted below.
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
    let mut s = PWSTR::null();
    // SAFETY: `user.User.Sid` is a valid SID; `s` is a valid out pointer.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut s) }?;
    // SAFETY: on success `s` is a NUL-terminated wide string allocated by the system.
    let out = unsafe { s.to_string() };
    // SAFETY: allocated with LocalAlloc by ConvertSidToStringSidW; freed once, not used after.
    let _ = unsafe { LocalFree(Some(HLOCAL(s.0.cast()))) };
    out.map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "SID is not valid UTF-16"))
}

/// Full Win32 path of the executable of the process behind `process`
/// (`PROCESS_QUERY_LIMITED_INFORMATION`).
pub(crate) fn image_path(process: &OwnedHandle) -> io::Result<PathBuf> {
    let mut buf = vec![0u16; 32 * 1024];
    let mut len = buf.len() as u32;
    // SAFETY: valid process handle; `buf` is writable for `len` UTF-16 units, and `len` is a
    // valid in/out pointer.
    unsafe {
        QueryFullProcessImageNameW(
            raw(process),
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }?;
    buf.truncate(len as usize);
    Ok(PathBuf::from(OsString::from_wide(&buf)))
}

/// `true` if `a` and `b` name the same existing file: both are canonicalized (symbolic links
/// and junctions resolved, `\\?\` form) and compared case-insensitively (ASCII and Unicode
/// simple case folding, as NTFS compares names for typical file names).
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => fold(&a) == fold(&b),
        _ => false,
    }
}

fn fold(p: &Path) -> String {
    p.to_string_lossy().to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_of_the_current_process() {
        let me = std::process::id();
        let h = open_process(me, PROCESS_QUERY_LIMITED_INFORMATION).unwrap();
        assert_eq!(
            user_sid(&h).unwrap(),
            crate::single_instance::current_user_sid().unwrap()
        );
        let exe = std::env::current_exe().unwrap();
        assert!(same_file(&image_path(&h).unwrap(), &exe));
        let t = creation_time(&h).unwrap();
        assert!(t > 0);
        assert_eq!(creation_time_of(me).unwrap(), t);
    }

    #[test]
    fn same_file_compares_canonically() {
        let exe = std::env::current_exe().unwrap();
        let upper = PathBuf::from(exe.to_string_lossy().to_uppercase());
        assert!(same_file(&exe, &upper));
        let dotted = exe
            .parent()
            .unwrap()
            .join(".")
            .join(exe.file_name().unwrap());
        assert!(same_file(&exe, &dotted));
        assert!(!same_file(&exe, &exe.with_extension("missing")));
        assert!(!same_file(&exe, exe.parent().unwrap()));
    }
}
