//! Hardlink replacement on NTFS (§8.3): [`WinHardlinkOps`] implements
//! [`ods_core::hardlink::HardlinkOps`]. The step sequence, journaling and recovery live in
//! `ods_core::hardlink`; this module only touches the file system, always through handles
//! where the procedure allows it (measured in M2-07 spike 7):
//!
//! 1. **A** (kept) is opened with `FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL |
//!    SYNCHRONIZE`, **B** (replaced) with the same plus `DELETE`; both share **read only**, so
//!    while they are held nobody can open either for writing, renaming or deleting (a file
//!    that someone already has open that way fails with a sharing violation: "in use").
//!    `FILE_FLAG_OPEN_REPARSE_POINT` (a link is opened as the link, then refused),
//!    `FILE_FLAG_OPEN_NO_RECALL` (a placeholder is never recalled) and
//!    `FILE_FLAG_BACKUP_SEMANTICS` (a folder opens, and is then refused as a type change).
//!    Paths are verbatim (`\\?\C:\…`), so Win32 name normalization never applies.
//! 2. On those handles: attributes, size, last write time, file id, volume serial, link
//!    count and final path ([`observe_handle`]); the file system name
//!    (`GetVolumeInformationByHandleW`); the data streams (`FileStreamInfo`; every stream
//!    other than `::$DATA` counts as alternate); owner and DACL (`GetSecurityInfo`).
//! 3. The byte comparison reads both files through the held handles, 1 MiB at a time, from
//!    offset 0 to the end of both (never a hash).
//!    Also held from step 1: **B's folder** (`FILE_READ_ATTRIBUTES`, all sharing modes, so
//!    nobody is blocked), verified to be the folder of B's handle (its final path is the
//!    parent of B's final path). Every name created or changed below is given **relative to
//!    this handle** (`RootDirectory` + a single name), never as a path: a junction or mount
//!    point on the way that is retargeted meanwhile cannot redirect it.
//! 4. B is renamed to the temporary name through **B's handle**
//!    (`NtSetInformationFile(FileRenameInformation)` relative to the folder, never
//!    replacing).
//! 5. The name B is created for A's file through **A's handle**
//!    (`NtSetInformationFile(FileLinkInformation)` relative to the folder, never replacing).
//!    A is held with delete sharing denied, so it cannot be renamed or replaced meanwhile (the
//!    core verifies B's file id afterwards anyway).
//! 6. Roll back: the new name B is removed through a handle that checks it is A's file with
//!    at least two links and unchanged size and last write time
//!    ([`HardlinkOps::remove_link`]), then B's file is renamed back through B's handle,
//!    relative to the folder. [`HardlinkOps::rename_file`] (recovery, undo) likewise opens the
//!    target's folder, requires it to be the folder of the source's handle and renames
//!    relative to it.
//!
//! The extended attributes are read with `NtQueryInformationFile(FileEaInformation)` and the
//! mandatory integrity label with `GetSecurityInfo(LABEL_SECURITY_INFORMATION)` (needs only
//! `READ_CONTROL`). Every open runs with `PHCM_EXPOSE_PLACEHOLDERS` on the calling thread, so
//! cloud placeholders show their attributes and are refused rather than recalled; if that
//! mode cannot be set, nothing is opened for data.
//!
//! Removing a name uses `FileDispositionInfoEx` with `DELETE | POSIX_SEMANTICS |
//! IGNORE_READONLY_ATTRIBUTE` on a handle verified to be the expected file with at least
//! two names — the file's data stays reachable through its other name; nothing here ever
//! deletes data. The temporary file goes to the Recycle Bin through the existing
//! `IFileOperation` executor after B's handle is closed.
//!
//! [`WinHardlinkOps::with_hook`] lets tests inject failures or pause between steps.

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, OnceLock};

use ods_core::canon::CanonicalPath;
use ods_core::hardlink::{
    HardlinkError, HardlinkOp, HardlinkOps, HardlinkRefusal, HeldFile, HeldPair, LinkedState,
    SecurityInfo, Which,
};
use ods_core::model::FsId;
use ods_core::pipeline::{ObserveError, Observed, Revalidator, SkipCode};
use ods_core::scan::CancelToken;
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows::Win32::Security::{
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetLengthSid, GetSecurityDescriptorControl,
    LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SE_DACL_PROTECTED,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, DELETE, FILE_ACCESS_RIGHTS, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_STREAM_INFO, FileDispositionInfoEx, FileStreamInfo,
    GetFileInformationByHandleEx, GetVolumeInformationByHandleW, OPEN_EXISTING, READ_CONTROL,
    ReadFile, SYNCHRONIZE, SetFileInformationByHandle,
};
use windows::Win32::System::IO::OVERLAPPED;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::core::{PCWSTR, s, w};

use crate::cloudfiles::{ExposeGuard, expose_placeholders_on_this_thread};
use crate::recycle::path::verbatim_wide;
use crate::revalidate::{WinRevalidator, observe_error, observe_handle};

#[cfg(test)]
mod tests;

/// Win32 `ERROR_SHARING_VIOLATION`.
const ERROR_SHARING_VIOLATION: u32 = 32;
/// Win32 `ERROR_LOCK_VIOLATION`.
const ERROR_LOCK_VIOLATION: u32 = 33;
/// Win32 `ERROR_HANDLE_EOF`.
const ERROR_HANDLE_EOF: u32 = 38;
/// Win32 `ERROR_INVALID_HANDLE`.
const ERROR_INVALID_HANDLE: u32 = 6;
/// Win32 `ERROR_INSUFFICIENT_BUFFER`.
const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
/// Win32 `ERROR_MORE_DATA`.
const ERROR_MORE_DATA: u32 = 234;
/// Win32 `ERROR_PROC_NOT_FOUND` (an ntdll export is missing).
const ERROR_PROC_NOT_FOUND: u32 = 127;
/// Win32 `ERROR_FILENAME_EXCED_RANGE`.
const ERROR_FILENAME_EXCED_RANGE: u32 = 206;
/// `FILE_INFORMATION_CLASS::FileEaInformation`.
const FILE_EA_INFORMATION: u32 = 7;
/// `FILE_INFORMATION_CLASS::FileRenameInformation`.
const FILE_RENAME_INFORMATION: u32 = 10;
/// `FILE_INFORMATION_CLASS::FileLinkInformation`.
const FILE_LINK_INFORMATION: u32 = 11;
/// `SYSTEM_MANDATORY_LABEL_ACE_TYPE`.
const MANDATORY_LABEL_ACE: u8 = 0x11;
/// Bytes compared per read.
const CHUNK: usize = 1 << 20;
/// Largest stream-list buffer tried.
const MAX_STREAM_BUFFER: usize = 4 << 20;

/// Where a test hook runs: right before the named step (nothing done yet).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookPoint {
    /// Before the byte comparison.
    Compare,
    /// Before B is renamed to the temporary name.
    Rename,
    /// Before the link is created.
    Link,
    /// Before B's file is renamed back (rollback).
    RenameBack,
    /// Before a name is removed ([`HardlinkOps::remove_link`]).
    RemoveLink,
    /// Before a by-path rename ([`HardlinkOps::rename_file`]).
    RenameFile,
}

/// A test hook: `Some(code)` fails the step with that Win32 code before it acts.
pub type Hook = Arc<dyn Fn(HookPoint) -> Option<u32> + Send + Sync>;

/// The Windows hardlink operations. Stateless apart from the optional test hook.
#[derive(Clone, Default)]
pub struct WinHardlinkOps {
    hook: Option<Hook>,
}

impl std::fmt::Debug for WinHardlinkOps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WinHardlinkOps")
            .field("hook", &self.hook.is_some())
            .finish()
    }
}

impl WinHardlinkOps {
    /// The real operations.
    pub fn new() -> Self {
        Self::default()
    }

    /// With a hook run before each step (tests: fault injection, pausing for a kill).
    pub fn with_hook(hook: Hook) -> Self {
        Self { hook: Some(hook) }
    }

    fn hook(&self, at: HookPoint, op: HardlinkOp) -> Result<(), HardlinkError> {
        match self.hook.as_ref().and_then(|h| h(at)) {
            Some(code) => Err(HardlinkError::Os { code, op }),
            None => Ok(()),
        }
    }
}

fn code_of(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xFFFF
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

// ---------------------------------------------------------------------------------------------
// ntdll (resolved at run time, like the placeholder compatibility mode)
// ---------------------------------------------------------------------------------------------

/// `IO_STATUS_BLOCK` (status/pointer union, information).
type IoStatusBlock = [usize; 2];
type NtSetInformationFileFn =
    unsafe extern "system" fn(HANDLE, *mut IoStatusBlock, *const c_void, u32, u32) -> i32;
type NtQueryInformationFileFn =
    unsafe extern "system" fn(HANDLE, *mut IoStatusBlock, *mut c_void, u32, u32) -> i32;
type RtlNtStatusToDosErrorFn = unsafe extern "system" fn(i32) -> u32;

struct Ntdll {
    set: NtSetInformationFileFn,
    query: NtQueryInformationFileFn,
    to_dos: RtlNtStatusToDosErrorFn,
}

fn ntdll() -> Option<&'static Ntdll> {
    static F: OnceLock<Option<Ntdll>> = OnceLock::new();
    F.get_or_init(|| {
        // SAFETY: ntdll is always loaded; the name is a static NUL-terminated wide string.
        let m = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.ok()?;
        // SAFETY: valid module handle; static NUL-terminated names.
        let set = unsafe { GetProcAddress(m, s!("NtSetInformationFile")) }?;
        // SAFETY: as above.
        let query = unsafe { GetProcAddress(m, s!("NtQueryInformationFile")) }?;
        // SAFETY: as above.
        let to_dos = unsafe { GetProcAddress(m, s!("RtlNtStatusToDosError")) }?;
        type Farproc = unsafe extern "system" fn() -> isize;
        // SAFETY: the documented signatures of these ntdll exports; fn pointer types of the
        // same ABI.
        unsafe {
            Some(Ntdll {
                set: std::mem::transmute::<Farproc, NtSetInformationFileFn>(set),
                query: std::mem::transmute::<Farproc, NtQueryInformationFileFn>(query),
                to_dos: std::mem::transmute::<Farproc, RtlNtStatusToDosErrorFn>(to_dos),
            })
        }
    })
    .as_ref()
}

/// A `FILE_RENAME_INFORMATION` / `FILE_LINK_INFORMATION` (same layout as `FILE_RENAME_INFO`)
/// naming `name` in the folder `root`, never replacing. Returns the 8-byte aligned buffer and
/// its size in bytes.
fn name_info(root: &OwnedHandle, name: &[u16]) -> Result<(Vec<u64>, u32), u32> {
    let hdr = offset_of!(FILE_RENAME_INFO, FileName);
    let size = hdr + name.len() * 2 + 2;
    let mut buf = vec![0u64; size.div_ceil(8)];
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buf` is zeroed, 8-byte aligned and large enough for the header, the name and a
    // terminating NUL; `ReplaceIfExists` stays 0 (never replace).
    unsafe {
        (*info).RootDirectory = raw(root);
        (*info).FileNameLength =
            u32::try_from(name.len() * 2).map_err(|_| ERROR_FILENAME_EXCED_RANGE)?;
        ptr::copy_nonoverlapping(
            name.as_ptr(),
            buf.as_mut_ptr().cast::<u8>().add(hdr).cast::<u16>(),
            name.len(),
        );
    }
    Ok((
        buf,
        u32::try_from(size).map_err(|_| ERROR_FILENAME_EXCED_RANGE)?,
    ))
}

/// `NtSetInformationFile` with a name-info buffer; the Win32 error code on failure.
fn set_name_info(h: &OwnedHandle, class: u32, root: &OwnedHandle, name: &[u16]) -> Result<(), u32> {
    let nt = ntdll().ok_or(ERROR_PROC_NOT_FOUND)?;
    let (buf, size) = name_info(root, name)?;
    let mut iosb: IoStatusBlock = [0; 2];
    // SAFETY: valid handles (the folder handle outlives the call); `buf` holds a structure of
    // `size` bytes; `iosb` is writable.
    let status = unsafe { (nt.set)(raw(h), &mut iosb, buf.as_ptr().cast(), size, class) };
    if status >= 0 {
        Ok(())
    } else {
        // SAFETY: plain conversion of a status code.
        Err(unsafe { (nt.to_dos)(status) })
    }
}

/// Size of the file's extended attributes (`FileEaInformation`), `None` if unreadable.
fn ea_size(h: &OwnedHandle) -> Option<u32> {
    let nt = ntdll()?;
    let mut size = 0u32;
    let mut iosb: IoStatusBlock = [0; 2];
    // SAFETY: valid handle; `size` is a writable FILE_EA_INFORMATION (one ULONG).
    let status = unsafe {
        (nt.query)(
            raw(h),
            &mut iosb,
            ptr::from_mut(&mut size).cast(),
            4,
            FILE_EA_INFORMATION,
        )
    };
    (status >= 0).then_some(size)
}

/// The last component of `path` as UTF-16 (`None` for a root or `..`).
fn name_of(path: &Path) -> Option<Vec<u16>> {
    Some(path.file_name()?.encode_wide().collect())
}

/// Exposes cloud placeholders on this thread for the guard's lifetime; `Err` if neither the
/// process nor the thread mode could be set (then a placeholder could look like a plain file).
fn expose() -> Result<ExposeGuard, HardlinkError> {
    let g = expose_placeholders_on_this_thread();
    if crate::walk::expose_placeholders() || g.is_set() {
        Ok(g)
    } else {
        Err(HardlinkError::Mismatch(SkipCode::CloudPlaceholder))
    }
}

/// Opens the folder `dir` (attribute access only, all sharing modes) and verifies it is the
/// folder holding the file observed as `file` (same volume, final path = the file's parent).
fn held_folder(dir: &Path, file: &Observed) -> Result<OwnedHandle, HardlinkError> {
    let w = verbatim_wide(dir);
    // SAFETY: `w` is NUL-terminated and outlives the call; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|e| HardlinkError::Observe {
        which: Which::Replace,
        error: observe_error(code_of(&e)),
    })?;
    // SAFETY: a new valid handle, owned from here on and closed once on drop.
    let h = unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) };
    let o = observed(&h, Which::Replace)?;
    let want = file.final_path.as_ref().and_then(CanonicalPath::parent);
    match (&o.final_path, want) {
        (Some(got), Some(want))
            if o.attrs.is_dir()
                && o.volume_serial == file.volume_serial
                && got.folded() == want.folded() =>
        {
            Ok(h)
        }
        _ => Err(HardlinkError::Mismatch(SkipCode::PathChanged)),
    }
}

/// Renames the file behind `h` to `name` in the folder `dir` (never replacing).
fn rename_in(h: &OwnedHandle, dir: &OwnedHandle, name: &[u16]) -> Result<(), HardlinkError> {
    set_name_info(h, FILE_RENAME_INFORMATION, dir, name).map_err(|code| HardlinkError::Os {
        code,
        op: HardlinkOp::Rename,
    })
}

/// Opens `path` sharing read only, without following a reparse point or recalling data.
fn open(path: &Path, access: FILE_ACCESS_RIGHTS) -> Result<OwnedHandle, u32> {
    let w = verbatim_wide(path);
    // SAFETY: `w` is NUL-terminated and outlives the call; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            access.0 | SYNCHRONIZE.0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS
                | FILE_FLAG_OPEN_REPARSE_POINT
                | FILE_FLAG_OPEN_NO_RECALL
                | FILE_FLAG_SEQUENTIAL_SCAN,
            None,
        )
    }
    .map_err(|e| code_of(&e))?;
    // SAFETY: a new valid handle, owned from here on and closed once on drop.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) })
}

/// [`open`] with the errors of an open in the pair: sharing conflicts are "in use".
fn open_held(
    path: &Path,
    access: FILE_ACCESS_RIGHTS,
    which: Which,
) -> Result<OwnedHandle, HardlinkError> {
    open(path, access).map_err(|code| match code {
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => {
            HardlinkError::Refused(HardlinkRefusal::InUse)
        }
        c => HardlinkError::Observe {
            which,
            error: observe_error(c),
        },
    })
}

/// [`open`] for a single-name operation (`remove_link`, `rename_file`).
fn open_single(path: &Path, op: HardlinkOp) -> Result<OwnedHandle, HardlinkError> {
    open(path, DELETE | FILE_READ_ATTRIBUTES).map_err(|code| match observe_error(code) {
        ObserveError::NotFound => HardlinkError::Observe {
            which: Which::Replace,
            error: ObserveError::NotFound,
        },
        ObserveError::VolumeGone => HardlinkError::Observe {
            which: Which::Replace,
            error: ObserveError::VolumeGone,
        },
        _ => HardlinkError::Os { code, op },
    })
}

fn observed(h: &OwnedHandle, which: Which) -> Result<Observed, HardlinkError> {
    observe_handle(h).map_err(|error| HardlinkError::Observe { which, error })
}

fn fs_name(h: &OwnedHandle) -> Result<String, HardlinkError> {
    let mut buf = [0u16; 64];
    // SAFETY: valid handle; `buf` is writable for its length.
    unsafe { GetVolumeInformationByHandleW(raw(h), None, None, None, None, Some(&mut buf)) }
        .map_err(|e| HardlinkError::Os {
            code: code_of(&e),
            op: HardlinkOp::Query,
        })?;
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(String::from_utf16_lossy(&buf[..n]))
}

/// Number of data streams other than the unnamed `::$DATA`, or `None` if they cannot be
/// listed.
fn alternate_streams(h: &OwnedHandle) -> Option<u32> {
    let mut len = 64 * 1024;
    loop {
        let mut buf = vec![0u64; len / 8];
        // SAFETY: valid handle; `buf` is writable for `len` bytes and 8-byte aligned.
        let r = unsafe {
            GetFileInformationByHandleEx(
                raw(h),
                FileStreamInfo,
                buf.as_mut_ptr().cast(),
                u32::try_from(len).ok()?,
            )
        };
        match r {
            Ok(()) => return count_alternate(&buf, len),
            Err(e) if code_of(&e) == ERROR_HANDLE_EOF => return Some(0),
            Err(e)
                if matches!(code_of(&e), ERROR_MORE_DATA | ERROR_INSUFFICIENT_BUFFER)
                    && len < MAX_STREAM_BUFFER =>
            {
                len *= 4;
            }
            Err(_) => return None,
        }
    }
}

fn count_alternate(buf: &[u64], len: usize) -> Option<u32> {
    let base = buf.as_ptr().cast::<u8>();
    let name_at = offset_of!(FILE_STREAM_INFO, StreamName);
    let default: Vec<u16> = "::$DATA".encode_utf16().collect();
    let mut off = 0usize;
    let mut count = 0u32;
    loop {
        if off + name_at > len {
            return None;
        }
        // SAFETY: `off + name_at <= len`, inside `buf`; entries are 8-byte aligned.
        let entry = unsafe { &*base.add(off).cast::<FILE_STREAM_INFO>() };
        let name_len = entry.StreamNameLength as usize;
        if off + name_at + name_len > len || !name_len.is_multiple_of(2) {
            return None;
        }
        // SAFETY: the name lies inside `buf` (checked above) and is 2-byte aligned.
        let name = unsafe {
            std::slice::from_raw_parts(base.add(off + name_at).cast::<u16>(), name_len / 2)
        };
        if name != default.as_slice() {
            count += 1;
        }
        if entry.NextEntryOffset == 0 {
            return Some(count);
        }
        off += entry.NextEntryOffset as usize;
    }
}

/// Frees a security descriptor returned by `GetSecurityInfo`.
struct LocalSd(PSECURITY_DESCRIPTOR);

impl Drop for LocalSd {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: allocated by `GetSecurityInfo` with LocalAlloc, freed once here.
            unsafe {
                LocalFree(Some(HLOCAL(self.0.0)));
            }
        }
    }
}

/// Owner SID, the DACL's ACEs exactly as stored, and the DACL protection flag.
fn security(h: &OwnedHandle) -> Option<SecurityInfo> {
    let mut owner = PSID::default();
    let mut dacl: *mut ACL = ptr::null_mut();
    let mut sacl: *mut ACL = ptr::null_mut();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid handle (opened with READ_CONTROL, which suffices for the label); out
    // pointers are writable.
    let r = unsafe {
        GetSecurityInfo(
            raw(h),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | LABEL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            Some(&mut sacl),
            Some(&mut sd),
        )
    };
    let sd = LocalSd(sd);
    if r != ERROR_SUCCESS || sd.0.0.is_null() || owner.0.is_null() {
        return None;
    }
    // SAFETY: `owner` points into the descriptor kept alive by `sd`.
    let owner_len = unsafe { GetLengthSid(owner) } as usize;
    // SAFETY: a valid SID of `owner_len` bytes inside the descriptor.
    let owner_bytes =
        unsafe { std::slice::from_raw_parts(owner.0.cast::<u8>(), owner_len) }.to_vec();
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: valid descriptor; out pointers are writable.
    unsafe { GetSecurityDescriptorControl(sd.0, &mut control, &mut revision) }.ok()?;
    let dacl = if dacl.is_null() {
        None
    } else {
        Some(aces(dacl)?)
    };
    let label = if sacl.is_null() {
        Vec::new()
    } else {
        aces(sacl)?
            .into_iter()
            .filter(|a| a.first() == Some(&MANDATORY_LABEL_ACE))
            .collect()
    };
    Some(SecurityInfo {
        owner: owner_bytes,
        dacl,
        dacl_protected: control & SE_DACL_PROTECTED.0 != 0,
        label,
    })
}

/// The ACEs of `acl`, each exactly as stored.
fn aces(acl: *mut ACL) -> Option<Vec<Vec<u8>>> {
    // SAFETY: a valid ACL inside a descriptor the caller keeps alive.
    let count = unsafe { (*acl).AceCount };
    let mut out = Vec::with_capacity(usize::from(count));
    for i in 0..u32::from(count) {
        let mut ace: *mut c_void = ptr::null_mut();
        // SAFETY: `i < AceCount`; `ace` is writable.
        unsafe { GetAce(acl, i, &mut ace) }.ok()?;
        // SAFETY: every ACE starts with an ACE_HEADER whose AceSize covers the ACE.
        let size = unsafe { (*ace.cast::<ACE_HEADER>()).AceSize } as usize;
        // SAFETY: as above.
        out.push(unsafe { std::slice::from_raw_parts(ace.cast::<u8>(), size) }.to_vec());
    }
    Some(out)
}

fn held_file(h: &OwnedHandle, which: Which) -> Result<HeldFile, HardlinkError> {
    Ok(HeldFile {
        observed: observed(h, which)?,
        fs_name: fs_name(h)?,
        alternate_streams: alternate_streams(h),
        extended_attributes: ea_size(h),
        security: security(h),
    })
}

/// Removes the name behind `h` (the file's other names and data stay).
fn unlink_handle(h: &OwnedHandle) -> Result<(), u32> {
    let ex = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_INFO_EX_FLAGS(
            FILE_DISPOSITION_FLAG_DELETE.0
                | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0
                | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE.0,
        ),
    };
    // SAFETY: valid handle with DELETE access; `ex` is a readable struct of the passed size.
    unsafe {
        SetFileInformationByHandle(
            raw(h),
            FileDispositionInfoEx,
            ptr::from_ref(&ex).cast(),
            size_of::<FILE_DISPOSITION_INFO_EX>() as u32,
        )
    }
    .map_err(|e| code_of(&e))
}

/// Reads up to `buf.len()` bytes at `offset`; fewer only at the end of the file.
fn read_at(h: &OwnedHandle, offset: u64, buf: &mut [u8]) -> Result<usize, u32> {
    let mut done = 0usize;
    while done < buf.len() {
        let at = offset + done as u64;
        let mut ov = OVERLAPPED::default();
        ov.Anonymous.Anonymous.Offset = at as u32;
        ov.Anonymous.Anonymous.OffsetHigh = (at >> 32) as u32;
        let mut n = 0u32;
        // SAFETY: valid synchronous handle with FILE_READ_DATA; the slice and `ov` are valid
        // for the duration of the (synchronous) call.
        match unsafe { ReadFile(raw(h), Some(&mut buf[done..]), Some(&mut n), Some(&mut ov)) } {
            Ok(()) if n == 0 => break,
            Ok(()) => done += n as usize,
            Err(e) if code_of(&e) == ERROR_HANDLE_EOF => break,
            Err(e) => return Err(code_of(&e)),
        }
    }
    Ok(done)
}

/// A and B held open, with B's folder (see the module docs).
struct WinPair<'a> {
    ops: &'a WinHardlinkOps,
    /// B's name in `dir`.
    replace_name: Vec<u16>,
    /// B's folder, verified to hold B.
    dir: OwnedHandle,
    a: Option<OwnedHandle>,
    b: OwnedHandle,
    keep: HeldFile,
    replace: HeldFile,
}

impl HeldPair for WinPair<'_> {
    fn keep(&self) -> &HeldFile {
        &self.keep
    }

    fn replace(&self) -> &HeldFile {
        &self.replace
    }

    fn contents_equal(&mut self, cancel: &CancelToken) -> Result<bool, HardlinkError> {
        self.ops.hook(HookPoint::Compare, HardlinkOp::Read)?;
        let Some(a) = self.a.as_ref() else {
            return Err(HardlinkError::Os {
                code: ERROR_INVALID_HANDLE,
                op: HardlinkOp::Read,
            });
        };
        let read_err = |code| HardlinkError::Os {
            code,
            op: HardlinkOp::Read,
        };
        let mut ba = vec![0u8; CHUNK];
        let mut bb = vec![0u8; CHUNK];
        let mut offset = 0u64;
        loop {
            if cancel.is_cancelled() {
                return Err(HardlinkError::Cancelled);
            }
            let na = read_at(a, offset, &mut ba).map_err(read_err)?;
            let nb = read_at(&self.b, offset, &mut bb).map_err(read_err)?;
            if na != nb || ba[..na] != bb[..nb] {
                return Ok(false);
            }
            if na < CHUNK {
                return Ok(true);
            }
            offset += na as u64;
        }
    }

    fn rename_replace(&mut self, temp: &Path) -> Result<(), HardlinkError> {
        self.ops.hook(HookPoint::Rename, HardlinkOp::Rename)?;
        // T is a name in B's folder: only its last component is used, relative to `dir`.
        let name = name_of(temp).ok_or(HardlinkError::Mismatch(SkipCode::PathChanged))?;
        rename_in(&self.b, &self.dir, &name)
    }

    fn link(&mut self) -> Result<(), HardlinkError> {
        self.ops.hook(HookPoint::Link, HardlinkOp::Link)?;
        let Some(a) = self.a.as_ref() else {
            return Err(HardlinkError::Os {
                code: ERROR_INVALID_HANDLE,
                op: HardlinkOp::Link,
            });
        };
        set_name_info(a, FILE_LINK_INFORMATION, &self.dir, &self.replace_name).map_err(|code| {
            HardlinkError::Os {
                code,
                op: HardlinkOp::Link,
            }
        })
    }

    fn rename_back(&mut self) -> Result<(), HardlinkError> {
        self.ops.hook(HookPoint::RenameBack, HardlinkOp::Rename)?;
        rename_in(&self.b, &self.dir, &self.replace_name)
    }

    fn release_keep(&mut self) {
        self.a = None;
    }
}

/// Opens `path` for removing or renaming one name (`DELETE | FILE_READ_ATTRIBUTES`) and
/// checks on the handle that it is file `expect` on volume `volume_serial` (not a folder or
/// reparse point).
fn open_expected(
    path: &Path,
    op: HardlinkOp,
    expect: FsId,
    volume_serial: u64,
) -> Result<(OwnedHandle, Observed), HardlinkError> {
    let h = open_single(path, op)?;
    let o = observed(&h, Which::Replace)?;
    if o.attrs.is_dir()
        || o.reparse_tag.is_some()
        || o.fs_id != Some(expect)
        || o.volume_serial != Some(volume_serial)
    {
        return Err(HardlinkError::Mismatch(SkipCode::IdentityChanged));
    }
    Ok((h, o))
}

impl HardlinkOps for WinHardlinkOps {
    fn open_pair(
        &self,
        keep: &Path,
        replace: &Path,
    ) -> Result<Box<dyn HeldPair + '_>, HardlinkError> {
        let _expose = expose()?;
        let a = open_held(
            keep,
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL,
            Which::Keep,
        )?;
        let b = open_held(
            replace,
            FILE_READ_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | DELETE,
            Which::Replace,
        )?;
        let keep_info = held_file(&a, Which::Keep)?;
        let replace_info = held_file(&b, Which::Replace)?;
        let replace_name =
            name_of(replace).ok_or(HardlinkError::Mismatch(SkipCode::PathChanged))?;
        let parent = replace
            .parent()
            .ok_or(HardlinkError::Mismatch(SkipCode::PathChanged))?;
        let dir = held_folder(parent, &replace_info.observed)?;
        Ok(Box::new(WinPair {
            ops: self,
            replace_name,
            dir,
            a: Some(a),
            b,
            keep: keep_info,
            replace: replace_info,
        }))
    }

    fn inspect(&self, path: &Path) -> Result<Option<Observed>, HardlinkError> {
        let _expose = expose()?;
        match WinRevalidator.observe(path) {
            Ok(o) => Ok(Some(o)),
            Err(ObserveError::NotFound) => Ok(None),
            Err(error) => Err(HardlinkError::Observe {
                which: Which::Replace,
                error,
            }),
        }
    }

    fn remove_link(
        &self,
        path: &Path,
        expect: FsId,
        volume_serial: u64,
        unchanged: Option<LinkedState>,
    ) -> Result<(), HardlinkError> {
        self.hook(HookPoint::RemoveLink, HardlinkOp::Unlink)?;
        let _expose = expose()?;
        let (h, o) = open_expected(path, HardlinkOp::Unlink, expect, volume_serial)?;
        if o.link_count.is_none_or(|n| n < 2) {
            return Err(HardlinkError::Mismatch(SkipCode::LinkCountUnknown));
        }
        // The handle denies writing to others: the state checked here is the state removed.
        if let Some(u) = unchanged {
            u.check(o.size, o.modified)
                .map_err(HardlinkError::Mismatch)?;
        }
        unlink_handle(&h).map_err(|code| HardlinkError::Os {
            code,
            op: HardlinkOp::Unlink,
        })
    }

    fn rename_file(
        &self,
        from: &Path,
        to: &Path,
        expect: FsId,
        volume_serial: u64,
    ) -> Result<(), HardlinkError> {
        self.hook(HookPoint::RenameFile, HardlinkOp::Rename)?;
        let _expose = expose()?;
        let (h, o) = open_expected(from, HardlinkOp::Rename, expect, volume_serial)?;
        // Only within the folder that holds `from` (checked on handles), by name.
        let name = name_of(to).ok_or(HardlinkError::Mismatch(SkipCode::PathChanged))?;
        let parent = to
            .parent()
            .ok_or(HardlinkError::Mismatch(SkipCode::PathChanged))?;
        let dir = held_folder(parent, &o)?;
        rename_in(&h, &dir, &name)
    }
}
