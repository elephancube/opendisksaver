//! Cloud Files primitives for making files online-only (spec §9.3):
//! [`WinOnlineOnly`] implements [`ods_core::online_only::OnlineOnlyOps`].
//!
//! - Every item is opened with `FILE_READ_ATTRIBUTES` only, all sharing modes,
//!   `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS`, through its `\\?\` form. No
//!   data is read, so nothing is ever hydrated (M2-07: this access is enough for
//!   `CfSetPinState`). Paths with a component Win32 would alter are refused.
//! - Placeholders are exposed to the calling thread and the process
//!   (`PHCM_EXPOSE_PLACEHOLDERS`); otherwise the reparse attribute and tag of in-sync
//!   placeholders are hidden (M2-07 item 2).
//! - `check`: [`observe_handle`] (attributes, tag, size, mtime, file id, volume serial, final
//!   path) + `CfGetPlaceholderInfo(STANDARD)` on the same handle + the parent folder's
//!   attributes.
//! - `unpin_file`: one handle; the state is read on it, the eligibility rules
//!   ([`PlaceholderCheck::unpin_refusal`]) are applied, and `CfSetPinState(UNPINNED)` is called
//!   on that same handle. `CfSetPinState` also succeeds on non-placeholders and unsynced files
//!   (M2-07), so this in-handle check is what keeps them safe.
//! - **Attribute fallback**: only when `CfSetPinState` fails with "not supported"
//!   ([`is_unsupported`]: `ERROR_INVALID_FUNCTION`, `ERROR_NOT_SUPPORTED`,
//!   `ERROR_CALL_NOT_IMPLEMENTED`, `ERROR_PROC_NOT_FOUND`, `ERROR_CLOUD_FILE_NOT_SUPPORTED`),
//!   the file attributes are set to `+UNPINNED −PINNED` (what Explorer's "Free up space" does).
//!   That needs `FILE_WRITE_ATTRIBUTES`, so a second handle is opened; it must show the same
//!   file id and volume serial as the first (still open) handle and pass the same checks
//!   before `SetFileInformationByHandle(FileBasicInfo)` is called. Errors such as access denied
//!   or "in use" never fall back.
//! - `repin` (undo): same handle discipline; restores the recorded previous state only while the
//!   file is the same one and still `UNPINNED`.
//! - Folders are never unpinned with `CF_SET_PIN_FLAG_RECURSE` (it overwrites pinned and
//!   excluded children); see [`ods_core::online_only`].

use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

use ods_core::attrs::{FileAttrs, ReparseTag};
use ods_core::online_only::{
    DirEntry, OnlineOnlyError, OnlineOnlyOps, OsOp, PinRecord, PinState, PlaceholderCheck,
    PlaceholderInfo, PlaceholderStatus, UnpinMethod, UnpinPolicy, UnpinnedItem,
    path_has_unsupported_name, repin_refusal,
};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::CloudFilters::{
    CF_IN_SYNC_STATE_IN_SYNC, CF_PIN_STATE, CF_PIN_STATE_UNPINNED, CF_PLACEHOLDER_INFO_STANDARD,
    CF_PLACEHOLDER_STANDARD_INFO, CF_SET_PIN_FLAG_NONE, CfGetPlaceholderInfo, CfSetPinState,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ACCESS_RIGHTS, FILE_BASIC_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES,
    FIND_FIRST_EX_LARGE_FETCH, FileBasicInfo, FindClose, FindExInfoBasic, FindExSearchNameMatch,
    FindFirstFileExW, FindNextFileW, GetFileInformationByHandle, OPEN_EXISTING,
    SetFileInformationByHandle, WIN32_FIND_DATAW,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::core::{PCWSTR, s, w};

use crate::canon::verbatim;
use crate::revalidate::{observe_error, observe_handle};

/// The Windows Cloud Files implementation. See the [module docs](self).
#[derive(Debug, Clone, Copy, Default)]
pub struct WinOnlineOnly {
    attributes_only: bool,
}

impl WinOnlineOnly {
    /// The normal implementation (`CfSetPinState`, attribute fallback when unsupported).
    pub fn new() -> Self {
        Self::default()
    }

    /// Always uses the attribute fallback (for tests of that path).
    pub fn attributes_only() -> Self {
        Self {
            attributes_only: true,
        }
    }
}

fn code_of(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xFFFF
}

/// `true` for the error codes after which the attribute fallback is used: the pin-state API
/// itself is not available, as opposed to a problem with this file.
pub fn is_unsupported(code: u32) -> bool {
    // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_CALL_NOT_IMPLEMENTED,
    // ERROR_PROC_NOT_FOUND, ERROR_CLOUD_FILE_NOT_SUPPORTED
    matches!(code, 1 | 50 | 120 | 127 | 379)
}

/// `ERROR_NOT_A_CLOUD_FILE`.
const ERROR_NOT_A_CLOUD_FILE: u32 = 376;
/// `ERROR_MORE_DATA` (the fixed part is filled; the file identity did not fit).
const ERROR_MORE_DATA: u32 = 234;
/// `PHCM_EXPOSE_PLACEHOLDERS`.
const PHCM_EXPOSE_PLACEHOLDERS: i8 = 2;
/// `FILE_ATTRIBUTE_NORMAL`: "no attributes" for `FileBasicInfo` (0 means "unchanged").
const ATTR_NORMAL: u32 = 0x80;
/// Attribute bits `SetFileAttributes` accepts (others are owned by the file system).
const SETTABLE: u32 = FileAttrs::READONLY.0
    | FileAttrs::HIDDEN.0
    | FileAttrs::SYSTEM.0
    | FileAttrs::ARCHIVE.0
    | FileAttrs::TEMPORARY.0
    | FileAttrs::OFFLINE.0
    | FileAttrs::NOT_CONTENT_INDEXED.0
    | FileAttrs::PINNED.0
    | FileAttrs::UNPINNED.0;

type SetModeFn = unsafe extern "system" fn(mode: i8) -> i8;

fn thread_mode_fn() -> Option<SetModeFn> {
    static F: OnceLock<Option<SetModeFn>> = OnceLock::new();
    *F.get_or_init(|| {
        // SAFETY: ntdll is always loaded; the name is a static NUL-terminated wide string.
        let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.ok()?;
        // SAFETY: valid module handle; static NUL-terminated name.
        let proc =
            unsafe { GetProcAddress(ntdll, s!("RtlSetThreadPlaceholderCompatibilityMode")) }?;
        // SAFETY: documented as `CHAR RtlSetThreadPlaceholderCompatibilityMode(CHAR)`; fn
        // pointer types of the same ABI.
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, SetModeFn>(proc)
        })
    })
}

/// Sets `PHCM_EXPOSE_PLACEHOLDERS` for the process (once) and the calling thread (a thread
/// mode set elsewhere would override the process mode). Returns `false` if the thread mode
/// could not be set.
pub fn expose_placeholders_on_this_thread() -> bool {
    crate::walk::expose_placeholders();
    match thread_mode_fn() {
        // SAFETY: the ntdll export with the signature above.
        Some(f) => (unsafe { f(PHCM_EXPOSE_PLACEHOLDERS) }) >= 0,
        None => false,
    }
}

fn wide_nul(path: &Path) -> Vec<u16> {
    verbatim(path)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn open(path: &Path, access: FILE_ACCESS_RIGHTS) -> Result<OwnedHandle, OnlineOnlyError> {
    let w = wide_nul(path);
    // SAFETY: `w` is NUL-terminated and outlives the call; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            access.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|e| OnlineOnlyError::Observe(observe_error(code_of(&e))))?;
    // SAFETY: a new valid handle owned from here on, closed exactly once on drop.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) })
}

fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// `CfGetPlaceholderInfo(STANDARD)` on an open handle.
fn placeholder_status(h: &OwnedHandle) -> PlaceholderStatus {
    // 512 bytes: the fixed part plus a small file identity; a larger identity gives
    // ERROR_MORE_DATA with the fixed part filled.
    let mut buf = [0u64; 64];
    // SAFETY: valid handle; `buf` is writable for the given length.
    let r = unsafe {
        CfGetPlaceholderInfo(
            raw(h),
            CF_PLACEHOLDER_INFO_STANDARD,
            buf.as_mut_ptr().cast(),
            size_of::<[u64; 64]>() as u32,
            None,
        )
    };
    match r {
        Ok(()) => {}
        Err(e) if code_of(&e) == ERROR_MORE_DATA => {}
        Err(e) if code_of(&e) == ERROR_NOT_A_CLOUD_FILE => {
            return PlaceholderStatus::NotPlaceholder;
        }
        Err(e) => {
            return PlaceholderStatus::Unknown { code: code_of(&e) };
        }
    }
    // SAFETY: the buffer is 8-byte aligned, large enough and was filled with a
    // CF_PLACEHOLDER_STANDARD_INFO (plain integers, any bit pattern is valid).
    let i = unsafe { ptr::read(buf.as_ptr().cast::<CF_PLACEHOLDER_STANDARD_INFO>()) };
    let (Ok(on_disk), Ok(validated)) = (
        u64::try_from(i.OnDiskDataSize),
        u64::try_from(i.ValidatedDataSize),
    ) else {
        return PlaceholderStatus::Unknown { code: 0 };
    };
    PlaceholderStatus::Placeholder(PlaceholderInfo {
        pin: PinState::from_raw(i.PinState.0),
        in_sync: i.InSyncState == CF_IN_SYNC_STATE_IN_SYNC,
        on_disk_bytes: on_disk,
        validated_bytes: validated,
    })
}

fn attrs_of(h: &OwnedHandle) -> Option<FileAttrs> {
    let mut bhfi = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: valid handle; `bhfi` is writable.
    unsafe { GetFileInformationByHandle(raw(h), &mut bhfi) }
        .ok()
        .map(|()| FileAttrs(bhfi.dwFileAttributes))
}

fn parent_attrs(path: &Path) -> Option<FileAttrs> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty())?;
    attrs_of(&open(parent, FILE_READ_ATTRIBUTES).ok()?)
}

fn check_handle(h: &OwnedHandle, path: &Path) -> Result<PlaceholderCheck, OnlineOnlyError> {
    let observed = observe_handle(h).map_err(OnlineOnlyError::Observe)?;
    Ok(PlaceholderCheck {
        observed,
        placeholder: placeholder_status(h),
        parent_attrs: parent_attrs(path),
    })
}

fn set_pin_state(h: &OwnedHandle, state: PinState) -> Result<(), u32> {
    // SAFETY: valid handle; synchronous call (no OVERLAPPED).
    unsafe {
        CfSetPinState(
            raw(h),
            CF_PIN_STATE(state.raw()),
            CF_SET_PIN_FLAG_NONE,
            None,
        )
    }
    .map_err(|e| code_of(&e))
}

/// The attribute fallback: opens a second handle with `FILE_WRITE_ATTRIBUTES`, requires the
/// same file as `first`, runs `validate` on its fresh state, then sets the pin bits to `pin`.
fn set_pin_attributes(
    path: &Path,
    first: &PlaceholderCheck,
    pin: PinState,
    validate: impl Fn(&PlaceholderCheck) -> Option<OnlineOnlyError>,
) -> Result<(), OnlineOnlyError> {
    let bits = match pin {
        PinState::Unspecified => 0,
        PinState::Pinned => FileAttrs::PINNED.0,
        PinState::Unpinned => FileAttrs::UNPINNED.0,
        other => return Err(OnlineOnlyError::CannotRestore(other)),
    };
    let h2 = open(path, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES)?;
    let second = check_handle(&h2, path)?;
    let (a, b) = (&first.observed, &second.observed);
    if a.fs_id.is_none()
        || a.fs_id != b.fs_id
        || a.volume_serial.is_none()
        || a.volume_serial != b.volume_serial
    {
        return Err(OnlineOnlyError::IdentityChanged);
    }
    if let Some(e) = validate(&second) {
        return Err(e);
    }
    let cur = second.observed.attrs.0;
    let mut new = (cur & SETTABLE & !(FileAttrs::PINNED.0 | FileAttrs::UNPINNED.0)) | bits;
    if new == 0 {
        new = ATTR_NORMAL;
    }
    let info = FILE_BASIC_INFO {
        CreationTime: 0,
        LastAccessTime: 0,
        LastWriteTime: 0,
        ChangeTime: 0,
        FileAttributes: new,
    };
    // SAFETY: valid handle; `info` is a FILE_BASIC_INFO of the passed size. Zero times mean
    // "unchanged".
    unsafe {
        SetFileInformationByHandle(
            raw(&h2),
            FileBasicInfo,
            ptr::from_ref(&info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    }
    .map_err(|e| OnlineOnlyError::Os {
        op: OsOp::SetAttributes,
        code: code_of(&e),
    })
}

impl OnlineOnlyOps for WinOnlineOnly {
    fn check(&self, path: &Path) -> Result<PlaceholderCheck, OnlineOnlyError> {
        if path_has_unsupported_name(path) {
            return Err(OnlineOnlyError::NameNotSupported);
        }
        expose_placeholders_on_this_thread();
        let h = open(path, FILE_READ_ATTRIBUTES)?;
        check_handle(&h, path)
    }

    fn unpin_file(
        &self,
        path: &Path,
        policy: UnpinPolicy,
    ) -> Result<UnpinnedItem, OnlineOnlyError> {
        if path_has_unsupported_name(path) {
            return Err(OnlineOnlyError::NameNotSupported);
        }
        expose_placeholders_on_this_thread();
        let h = open(path, FILE_READ_ATTRIBUTES)?;
        let c = check_handle(&h, path)?;
        let refusal = |c: &PlaceholderCheck| {
            if c.observed.attrs.is_dir() {
                return Some(OnlineOnlyError::TypeChanged);
            }
            c.unpin_refusal(policy).map(OnlineOnlyError::Refused)
        };
        if let Some(e) = refusal(&c) {
            return Err(e);
        }
        let previous = c.info().map_or(PinState::Unspecified, |i| i.pin);
        let method = if self.attributes_only {
            set_pin_attributes(path, &c, PinState::Unpinned, refusal)?;
            UnpinMethod::Attributes
        } else {
            match set_pin_state(&h, PinState::Unpinned) {
                Ok(()) => UnpinMethod::PinState,
                Err(code) if is_unsupported(code) => {
                    tracing::info!(
                        code,
                        "CfSetPinState not supported; using the attribute fallback"
                    );
                    set_pin_attributes(path, &c, PinState::Unpinned, refusal)?;
                    UnpinMethod::Attributes
                }
                Err(code) => {
                    return Err(OnlineOnlyError::Os {
                        op: OsOp::SetPinState,
                        code,
                    });
                }
            }
        };
        debug_assert_eq!(CF_PIN_STATE_UNPINNED.0, PinState::Unpinned.raw());
        Ok(UnpinnedItem {
            path: path.to_path_buf(),
            record: PinRecord {
                previous,
                fs_id: c.observed.fs_id,
                volume_serial: c.observed.volume_serial,
                method,
            },
        })
    }

    fn repin(&self, path: &Path, record: &PinRecord) -> Result<(), OnlineOnlyError> {
        if path_has_unsupported_name(path) {
            return Err(OnlineOnlyError::NameNotSupported);
        }
        expose_placeholders_on_this_thread();
        let h = open(path, FILE_READ_ATTRIBUTES)?;
        let c = check_handle(&h, path)?;
        let validate = |c: &PlaceholderCheck| repin_refusal(c, record);
        if let Some(e) = validate(&c) {
            return Err(e);
        }
        if self.attributes_only || record.method == UnpinMethod::Attributes {
            return set_pin_attributes(path, &c, record.previous, validate);
        }
        match set_pin_state(&h, record.previous) {
            Ok(()) => Ok(()),
            Err(code) if is_unsupported(code) => {
                set_pin_attributes(path, &c, record.previous, validate)
            }
            Err(code) => Err(OnlineOnlyError::Os {
                op: OsOp::SetPinState,
                code,
            }),
        }
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<DirEntry>, OnlineOnlyError> {
        if path_has_unsupported_name(path) {
            return Err(OnlineOnlyError::NameNotSupported);
        }
        expose_placeholders_on_this_thread();
        let os = |code| OnlineOnlyError::Os {
            op: OsOp::ListDir,
            code,
        };
        let mut pattern = wide_nul(path);
        pattern.pop();
        if pattern.last() != Some(&u16::from(b'\\')) {
            pattern.push(u16::from(b'\\'));
        }
        pattern.extend_from_slice(&[u16::from(b'*'), 0]);
        let mut data = WIN32_FIND_DATAW::default();
        // SAFETY: `pattern` is NUL-terminated; `data` is a writable WIN32_FIND_DATAW as
        // required by FindExInfoBasic.
        let h = unsafe {
            FindFirstFileExW(
                PCWSTR(pattern.as_ptr()),
                FindExInfoBasic,
                ptr::from_mut(&mut data).cast(),
                FindExSearchNameMatch,
                None,
                FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        let h = match h {
            Ok(h) => FindGuard(h),
            Err(e) if code_of(&e) == 2 => return Ok(Vec::new()),
            Err(e) => return Err(os(code_of(&e))),
        };
        let mut out = Vec::new();
        loop {
            let len = data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(data.cFileName.len());
            let name = &data.cFileName[..len];
            if name != [u16::from(b'.')] && name != [u16::from(b'.'), u16::from(b'.')] {
                let attrs = FileAttrs(data.dwFileAttributes);
                out.push(DirEntry {
                    // Unpaired surrogates become U+FFFD, which `win32_alters_name` does not
                    // catch; such a name would not open, so the item fails its check.
                    name: String::from_utf16_lossy(name),
                    attrs,
                    reparse_tag: if attrs.contains(FileAttrs::REPARSE_POINT) {
                        ReparseTag(data.dwReserved0)
                    } else {
                        ReparseTag::NONE
                    },
                });
            }
            // SAFETY: valid find handle; `data` is writable.
            match unsafe { FindNextFileW(h.0, &mut data) } {
                Ok(()) => {}
                Err(e) if code_of(&e) == 18 => break, // ERROR_NO_MORE_FILES
                Err(e) => return Err(os(code_of(&e))),
            }
        }
        Ok(out)
    }
}

struct FindGuard(HANDLE);

impl Drop for FindGuard {
    fn drop(&mut self) {
        // SAFETY: a find handle from FindFirstFileExW, closed exactly once.
        let _ = unsafe { FindClose(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_only_for_unsupported_errors() {
        for code in [1, 50, 120, 127, 379] {
            assert!(is_unsupported(code), "{code}");
        }
        // Access denied, sharing violation, not a cloud file, provider not running, in use.
        for code in [5, 32, 376, 362, 391, 0] {
            assert!(!is_unsupported(code), "{code}");
        }
    }

    #[test]
    fn plain_temp_file_is_not_a_placeholder_and_not_unpinned() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("plain.bin");
        std::fs::write(&f, b"data").unwrap();
        let ops = WinOnlineOnly::new();
        let c = ops.check(&f).unwrap();
        assert_eq!(c.placeholder, PlaceholderStatus::NotPlaceholder);
        assert!(c.observed.fs_id.is_some());
        assert!(c.parent_attrs.is_some());
        assert_eq!(
            ops.unpin_file(&f, UnpinPolicy { allow_pinned: true }),
            Err(OnlineOnlyError::Refused(
                ods_core::online_only::Refusal::NotPlaceholder
            ))
        );
        let a = std::fs::metadata(&f).unwrap();
        use std::os::windows::fs::MetadataExt;
        assert_eq!(
            a.file_attributes() & (FileAttrs::UNPINNED.0 | FileAttrs::PINNED.0),
            0
        );
    }

    #[test]
    fn missing_and_altered_names() {
        let dir = tempfile::tempdir().unwrap();
        let ops = WinOnlineOnly::new();
        assert!(matches!(
            ops.check(&dir.path().join("nope")),
            Err(OnlineOnlyError::Observe(
                ods_core::pipeline::ObserveError::NotFound
            ))
        ));
        assert_eq!(
            ops.check(&dir.path().join("x.")),
            Err(OnlineOnlyError::NameNotSupported)
        );
    }
}
