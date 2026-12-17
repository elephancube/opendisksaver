//! Re-validation hooks of the action pipeline (§10.1 step 3) and free-space measurement:
//! [`WinRevalidator`] implements [`ods_core::pipeline::Revalidator`] and
//! [`ods_core::pipeline::FreeSpace`].
//!
//! - **observe**: `CreateFileW` with `FILE_READ_ATTRIBUTES` only, all sharing modes,
//!   `FILE_FLAG_OPEN_REPARSE_POINT` (the last component is never followed, so a junction is
//!   seen as a junction and a cloud placeholder is never recalled) and
//!   `FILE_FLAG_BACKUP_SEMANTICS` (folders). Then `GetFileInformationByHandle` (attributes,
//!   size, last write time, 32-bit volume serial as in `VolumeInfo::serial`, link count),
//!   `FileAttributeTagInfo` (reparse tag), `FileIdInfo` (128-bit file id; the 64-bit file
//!   index when unsupported) and the handle's final path ([`canonical_of_handle`]). No data
//!   is ever read.
//! - **list_dir**: `FindFirstFileExW(FindExInfoBasic)` on the folder; entries are not opened.
//!   The pipeline never lists a folder whose observation carried cloud markers.
//! - **hardlink_names**: [`hardlink_names`] (`FindFirstFileNameW`).
//! - **free_bytes**: `GetDiskFreeSpaceExW` (bytes available to the user).

use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;
use std::ptr;

use ods_core::attrs::{FileAttrs, ReparseTag};
use ods_core::canon::CanonicalPath;
use ods_core::model::FsId;
use ods_core::pipeline::{FreeSpace, ObserveError, Observed, Revalidator};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH,
    FileAttributeTagInfo, FileIdInfo, FindClose, FindExInfoBasic, FindExSearchNameMatch,
    FindFirstFileExW, FindNextFileW, GetDiskFreeSpaceExW, GetFileInformationByHandle,
    GetFileInformationByHandleEx, OPEN_EXISTING, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

use crate::canon::{CanonError, canonical_of_handle, hardlink_names};

/// The Windows re-validation and free-space hooks. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct WinRevalidator;

fn code_of(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xFFFF
}

/// Maps a Win32 error code.
pub(crate) fn observe_error(code: u32) -> ObserveError {
    match code {
        // FILE_NOT_FOUND, PATH_NOT_FOUND, BAD_NETPATH, INVALID_NAME, DIRECTORY (a component
        // is a file now)
        2 | 3 | 53 | 123 | 267 => ObserveError::NotFound,
        5 => ObserveError::AccessDenied,
        // INVALID_DRIVE, NOT_READY, DEV_NOT_EXIST, DEVICE_NOT_CONNECTED, UNRECOGNIZED_VOLUME,
        // DEVICE_REMOVED, NO_MEDIA_IN_DRIVE
        15 | 21 | 55 | 1167 | 1005 | 1617 | 1112 => ObserveError::VolumeGone,
        c => ObserveError::Other(c),
    }
}

/// `\\?\`-prefixed, NUL-terminated wide form of a drive path (so `MAX_PATH` does not apply);
/// other forms are passed as given.
fn wide(path: &Path) -> Vec<u16> {
    let s = path.as_os_str().to_string_lossy();
    let b = s.as_bytes();
    let drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    let mut w: Vec<u16> = if drive {
        r"\\?\".encode_utf16().collect()
    } else {
        Vec::new()
    };
    use std::os::windows::ffi::OsStrExt;
    w.extend(path.as_os_str().encode_wide());
    w.push(0);
    w
}

fn filetime(lo: u32, hi: u32) -> i64 {
    i64::try_from((u64::from(hi) << 32) | u64::from(lo)).unwrap_or(i64::MAX)
}

fn open_attrs(path: &Path) -> Result<OwnedHandle, ObserveError> {
    let w = wide(path);
    // SAFETY: `w` is NUL-terminated and outlives the call; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            FILE_READ_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|e| observe_error(code_of(&e)))?;
    // SAFETY: a new valid handle owned from here on, closed exactly once on drop.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) })
}

/// What an open handle shows (attributes, reparse tag, size, last write time, file id,
/// volume serial, link count, final path). Reads no data.
pub(crate) fn observe_handle(h: &OwnedHandle) -> Result<Observed, ObserveError> {
    {
        let raw = HANDLE(h.as_raw_handle());
        let mut bhfi = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: valid handle; `bhfi` is writable.
        unsafe { GetFileInformationByHandle(raw, &mut bhfi) }
            .map_err(|e| observe_error(code_of(&e)))?;
        let attrs = FileAttrs(bhfi.dwFileAttributes);

        let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
        // SAFETY: valid handle; `tag` is a writable struct of the passed size.
        let reparse_tag = match unsafe {
            GetFileInformationByHandleEx(
                raw,
                FileAttributeTagInfo,
                ptr::from_mut(&mut tag).cast(),
                size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        } {
            Ok(()) if tag.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 => {
                ReparseTag(tag.ReparseTag)
            }
            Ok(()) => ReparseTag::NONE,
            // A reparse point whose tag cannot be read is treated as an unknown tag.
            Err(_) if attrs.contains(FileAttrs::REPARSE_POINT) => ReparseTag(u32::MAX),
            Err(_) => ReparseTag::NONE,
        };

        let mut id = FILE_ID_INFO::default();
        // SAFETY: valid handle; `id` is a writable struct of the passed size.
        let fs_id = match unsafe {
            GetFileInformationByHandleEx(
                raw,
                FileIdInfo,
                ptr::from_mut(&mut id).cast(),
                size_of::<FILE_ID_INFO>() as u32,
            )
        } {
            Ok(()) => u128::from_le_bytes(id.FileId.Identifier),
            Err(_) => (u128::from(bhfi.nFileIndexHigh) << 32) | u128::from(bhfi.nFileIndexLow),
        };
        let fs_id = (fs_id != 0 && fs_id != u128::MAX && fs_id != u128::from(u64::MAX))
            .then_some(FsId(fs_id));

        let is_dir = attrs.is_dir();
        Ok(Observed {
            attrs,
            reparse_tag,
            size: if is_dir {
                0
            } else {
                (u64::from(bhfi.nFileSizeHigh) << 32) | u64::from(bhfi.nFileSizeLow)
            },
            modified: filetime(
                bhfi.ftLastWriteTime.dwLowDateTime,
                bhfi.ftLastWriteTime.dwHighDateTime,
            ),
            fs_id,
            volume_serial: Some(u64::from(bhfi.dwVolumeSerialNumber)),
            link_count: Some(bhfi.nNumberOfLinks),
            final_path: canonical_of_handle(h).ok(),
        })
    }
}

impl Revalidator for WinRevalidator {
    fn observe(&self, path: &Path) -> Result<Observed, ObserveError> {
        observe_handle(&open_attrs(path)?)
    }

    fn list_dir(&self, path: &Path) -> Result<Vec<String>, ObserveError> {
        let mut pattern = wide(path);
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
            // An empty folder without `.` / `..` entries (volume roots).
            Err(e) if code_of(&e) == 2 => return Ok(Vec::new()),
            Err(e) => return Err(observe_error(code_of(&e))),
        };
        let mut names = Vec::new();
        loop {
            let len = data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(data.cFileName.len());
            let name = &data.cFileName[..len];
            if name != [u16::from(b'.')] && name != [u16::from(b'.'), u16::from(b'.')] {
                names.push(String::from_utf16_lossy(name));
            }
            // SAFETY: valid find handle; `data` is writable.
            match unsafe { FindNextFileW(h.0, &mut data) } {
                Ok(()) => {}
                Err(e) if code_of(&e) == 18 => break, // ERROR_NO_MORE_FILES
                Err(e) => return Err(observe_error(code_of(&e))),
            }
        }
        Ok(names)
    }

    fn hardlink_names(&self, path: &Path) -> Result<Vec<CanonicalPath>, ObserveError> {
        hardlink_names(path).map_err(|e| match e {
            CanonError::Os { code, .. } => observe_error(code),
            _ => ObserveError::Other(0),
        })
    }
}

impl FreeSpace for WinRevalidator {
    fn free_bytes(&self, path: &Path) -> Option<u64> {
        let w = wide(path);
        let mut free = 0u64;
        // SAFETY: `w` is NUL-terminated; the out pointer is valid.
        unsafe { GetDiskFreeSpaceExW(PCWSTR(w.as_ptr()), Some(&mut free), None, None) }
            .ok()
            .map(|()| free)
    }
}

struct FindGuard(HANDLE);

impl Drop for FindGuard {
    fn drop(&mut self) {
        // SAFETY: a find handle from FindFirstFileExW, closed exactly once.
        let _ = unsafe { FindClose(self.0) };
    }
}
