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
//! 4. B is renamed to the temporary name through **B's handle**
//!    (`SetFileInformationByHandle(FileRenameInfo)`, never replacing).
//! 5. `CreateHardLinkW(B, A)` creates the name B for A's file. A is resolved by path, but it
//!    is held with delete sharing denied, so it cannot be renamed or replaced meanwhile (the
//!    core verifies B's file id afterwards anyway).
//! 6. Roll back: the new name B is removed through a handle that checks it is A's file with
//!    at least two links ([`HardlinkOps::remove_link`]), then B's file is renamed back through
//!    B's handle.
//!
//! Removing a name uses `FileDispositionInfoEx` with `DELETE | POSIX_SEMANTICS |
//! IGNORE_READONLY_ATTRIBUTE` on a handle verified to be the expected file with at least
//! two names — the file's data stays reachable through its other name; nothing here ever
//! deletes data. The temporary file goes to the Recycle Bin through the existing
//! `IFileOperation` executor after B's handle is closed.
//!
//! [`WinHardlinkOps::with_hook`] lets tests inject failures or pause between steps.

use std::mem::{offset_of, size_of};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;

use ods_core::hardlink::{
    HardlinkError, HardlinkOp, HardlinkOps, HardlinkRefusal, HeldFile, HeldPair, SecurityInfo,
    Which,
};
use ods_core::model::FsId;
use ods_core::pipeline::{ObserveError, Observed, Revalidator, SkipCode};
use ods_core::scan::CancelToken;
use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{GetSecurityInfo, SE_FILE_OBJECT};
use windows::Win32::Security::{
    ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, GetAce, GetLengthSid, GetSecurityDescriptorControl,
    OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, CreateHardLinkW, DELETE, FILE_ACCESS_RIGHTS, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
    FILE_DISPOSITION_INFO_EX, FILE_DISPOSITION_INFO_EX_FLAGS, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_RENAME_INFO, FILE_SHARE_READ, FILE_STREAM_INFO,
    FileDispositionInfoEx, FileRenameInfo, FileStreamInfo, GetFileInformationByHandleEx,
    GetVolumeInformationByHandleW, OPEN_EXISTING, READ_CONTROL, ReadFile, SYNCHRONIZE,
    SetFileInformationByHandle,
};
use windows::Win32::System::IO::OVERLAPPED;
use windows::core::PCWSTR;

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
    /// Before `CreateHardLinkW`.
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
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: valid handle (opened with READ_CONTROL); out pointers are writable.
    let r = unsafe {
        GetSecurityInfo(
            raw(h),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            Some(&mut dacl),
            None,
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
        // SAFETY: a valid ACL inside the descriptor.
        let count = unsafe { (*dacl).AceCount };
        let mut aces = Vec::with_capacity(usize::from(count));
        for i in 0..u32::from(count) {
            let mut ace: *mut core::ffi::c_void = ptr::null_mut();
            // SAFETY: `i < AceCount`; `ace` is writable.
            unsafe { GetAce(dacl, i, &mut ace) }.ok()?;
            // SAFETY: every ACE starts with an ACE_HEADER whose AceSize covers the ACE.
            let size = unsafe { (*ace.cast::<ACE_HEADER>()).AceSize } as usize;
            // SAFETY: as above.
            aces.push(unsafe { std::slice::from_raw_parts(ace.cast::<u8>(), size) }.to_vec());
        }
        Some(aces)
    };
    Some(SecurityInfo {
        owner: owner_bytes,
        dacl,
        dacl_protected: control & SE_DACL_PROTECTED.0 != 0,
    })
}

fn held_file(h: &OwnedHandle, which: Which) -> Result<HeldFile, HardlinkError> {
    Ok(HeldFile {
        observed: observed(h, which)?,
        fs_name: fs_name(h)?,
        alternate_streams: alternate_streams(h),
        security: security(h),
    })
}

/// Renames the file behind `h` to `to` (verbatim path; never replacing).
fn rename_handle(h: &OwnedHandle, to: &Path) -> Result<(), u32> {
    let mut name = verbatim_wide(to);
    name.pop(); // the NUL terminator is not part of FileName
    let hdr = offset_of!(FILE_RENAME_INFO, FileName);
    let size = hdr + name.len() * 2 + 2;
    let mut buf = vec![0u64; size.div_ceil(8)];
    let info = buf.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `buf` is zeroed, 8-byte aligned and large enough for the header plus the name
    // and a terminating NUL; `ReplaceIfExists`/`Flags` stay 0 (never replace) and
    // `RootDirectory` stays null (absolute name).
    unsafe {
        (*info).FileNameLength = u32::try_from(name.len() * 2).map_err(|_| 206u32)?;
        ptr::copy_nonoverlapping(
            name.as_ptr(),
            buf.as_mut_ptr().cast::<u8>().add(hdr).cast::<u16>(),
            name.len(),
        );
    }
    // SAFETY: valid handle with DELETE access; `buf` holds a FILE_RENAME_INFO of `size`
    // bytes.
    unsafe {
        SetFileInformationByHandle(
            raw(h),
            FileRenameInfo,
            buf.as_ptr().cast(),
            u32::try_from(size).map_err(|_| 206u32)?,
        )
    }
    .map_err(|e| code_of(&e))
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

/// A and B held open (see the module docs).
struct WinPair<'a> {
    ops: &'a WinHardlinkOps,
    keep_path: PathBuf,
    replace_path: PathBuf,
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
        rename_handle(&self.b, temp).map_err(|code| HardlinkError::Os {
            code,
            op: HardlinkOp::Rename,
        })
    }

    fn link(&mut self) -> Result<(), HardlinkError> {
        self.ops.hook(HookPoint::Link, HardlinkOp::Link)?;
        let new = verbatim_wide(&self.replace_path);
        let existing = verbatim_wide(&self.keep_path);
        // SAFETY: both strings are NUL-terminated and outlive the call; no security
        // attributes (the new name shares the file's security descriptor).
        unsafe { CreateHardLinkW(PCWSTR(new.as_ptr()), PCWSTR(existing.as_ptr()), None) }.map_err(
            |e| HardlinkError::Os {
                code: code_of(&e),
                op: HardlinkOp::Link,
            },
        )
    }

    fn rename_back(&mut self) -> Result<(), HardlinkError> {
        self.ops.hook(HookPoint::RenameBack, HardlinkOp::Rename)?;
        rename_handle(&self.b, &self.replace_path).map_err(|code| HardlinkError::Os {
            code,
            op: HardlinkOp::Rename,
        })
    }

    fn release_keep(&mut self) {
        self.a = None;
    }
}

impl HardlinkOps for WinHardlinkOps {
    fn open_pair(
        &self,
        keep: &Path,
        replace: &Path,
    ) -> Result<Box<dyn HeldPair + '_>, HardlinkError> {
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
        Ok(Box::new(WinPair {
            ops: self,
            keep_path: keep.to_path_buf(),
            replace_path: replace.to_path_buf(),
            a: Some(a),
            b,
            keep: keep_info,
            replace: replace_info,
        }))
    }

    fn inspect(&self, path: &Path) -> Result<Option<Observed>, HardlinkError> {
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
    ) -> Result<(), HardlinkError> {
        self.hook(HookPoint::RemoveLink, HardlinkOp::Unlink)?;
        let h = open_single(path, HardlinkOp::Unlink)?;
        let o = observed(&h, Which::Replace)?;
        if o.attrs.is_dir()
            || o.reparse_tag.is_some()
            || o.fs_id != Some(expect)
            || o.volume_serial != Some(volume_serial)
        {
            return Err(HardlinkError::Mismatch(SkipCode::IdentityChanged));
        }
        if o.link_count.is_none_or(|n| n < 2) {
            return Err(HardlinkError::Mismatch(SkipCode::LinkCountUnknown));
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
        let h = open_single(from, HardlinkOp::Rename)?;
        let o = observed(&h, Which::Replace)?;
        if o.attrs.is_dir()
            || o.reparse_tag.is_some()
            || o.fs_id != Some(expect)
            || o.volume_serial != Some(volume_serial)
        {
            return Err(HardlinkError::Mismatch(SkipCode::IdentityChanged));
        }
        rename_handle(&h, to).map_err(|code| HardlinkError::Os {
            code,
            op: HardlinkOp::Rename,
        })
    }
}
