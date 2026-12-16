//! Low-level directory enumeration: open a *directory* handle (list access only) and read all of
//! its entries in bulk. Nothing here ever opens a file: the only `CreateFileW` call is in
//! [`open_dir`], which callers use only for directories the traversal decision says to follow.

use std::mem::{offset_of, size_of};
use std::ptr;
use std::sync::atomic::{AtomicU8, Ordering};

use ods_core::model::Times;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_TAG_INFO, FILE_BASIC_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO, FILE_ID_EXTD_DIR_INFO,
    FILE_INFO_BY_HANDLE_CLASS, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, FileAttributeTagInfo,
    FileBasicInfo, FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo,
    FileIdExtdDirectoryInfo, FileIdExtdDirectoryRestartInfo, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetDiskFreeSpaceW,
    GetFileInformationByHandleEx, GetVolumePathNameW, OPEN_EXISTING, SYNCHRONIZE, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

use super::path;

/// `FILE_ATTRIBUTE_REPARSE_POINT`.
const ATTR_REPARSE_POINT: u32 = 0x400;
/// `FILE_ATTRIBUTE_OFFLINE`.
const ATTR_OFFLINE: u32 = 0x1000;
/// `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`.
const ATTR_RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
/// Win32 `ERROR_FILE_NOT_FOUND` (`FindFirstFileExW` on an empty root without `.`/`..`).
const ERROR_FILE_NOT_FOUND: u32 = 2;
/// Win32 `ERROR_INVALID_DATA`: the returned buffer is malformed.
const ERROR_INVALID_DATA: u32 = 13;
/// Win32 `ERROR_NO_MORE_FILES`: enumeration finished.
const ERROR_NO_MORE_FILES: u32 = 18;
/// Size of the enumeration buffer.
const BUF_BYTES: usize = 64 * 1024;

/// Win32 error code of a `windows` error (low word of the HRESULT).
pub(super) fn win32_code(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xFFFF
}

/// Owned kernel handle, closed on drop.
#[derive(Debug)]
pub(super) struct Handle(HANDLE);

// SAFETY: a kernel handle is a process-wide value with no thread affinity; it is only used by
// one thread at a time (it is moved, never shared).
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid handle owned by this value and closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Paths passed to [`open_dir`] / [`find_enumerate`] in tests (to check no file is opened).
#[cfg(test)]
pub(super) static OPENED: std::sync::Mutex<Vec<Vec<u16>>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn record_open(path_nul: &[u16]) {
    let p = path_nul.strip_suffix(&[0]).unwrap_or(path_nul).to_vec();
    OPENED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(p);
}

/// Opens a directory for listing only (`FILE_LIST_DIRECTORY | SYNCHRONIZE`, plus
/// `FILE_READ_ATTRIBUTES` if `read_attrs`), without following reparse points.
///
/// **Only call this for directories** (the scan root or entries whose traversal decision is
/// `Follow`); it never requests data access, but a directory is the only thing it should open.
/// `path_nul` is a NUL-terminated `\\?\` path.
pub(super) fn open_dir(path_nul: &[u16], read_attrs: bool) -> Result<Handle, u32> {
    debug_assert_eq!(path_nul.last(), Some(&0), "path must be NUL-terminated");
    #[cfg(test)]
    record_open(path_nul);
    let mut access = FILE_LIST_DIRECTORY.0 | SYNCHRONIZE.0;
    if read_attrs {
        access |= FILE_READ_ATTRIBUTES.0;
    }
    // SAFETY: `path_nul` is a NUL-terminated UTF-16 string that outlives the call; no security
    // attributes or template handle are passed.
    let h = unsafe {
        CreateFileW(
            PCWSTR(path_nul.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map_err(|e| win32_code(&e))?;
    Ok(Handle(h))
}

/// Attributes, reparse tag and times of an open handle (needs `FILE_READ_ATTRIBUTES`).
pub(super) fn handle_info(h: &Handle) -> Option<(u32, u32, Times)> {
    let mut basic = FILE_BASIC_INFO::default();
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `h` is a valid handle; the out pointers point to correctly sized, writable
    // structs whose sizes are passed.
    unsafe {
        GetFileInformationByHandleEx(
            h.0,
            FileBasicInfo,
            ptr::from_mut(&mut basic).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
        .ok()?;
        GetFileInformationByHandleEx(
            h.0,
            FileAttributeTagInfo,
            ptr::from_mut(&mut tag).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
        .ok()?;
    }
    let reparse = if tag.FileAttributes & ATTR_REPARSE_POINT != 0 {
        tag.ReparseTag
    } else {
        0
    };
    let times = Times {
        created: basic.CreationTime,
        modified: basic.LastWriteTime,
        accessed: basic.LastAccessTime,
    };
    Some((tag.FileAttributes, reparse, times))
}

/// One directory entry as read from the file system.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct DirEntry {
    /// `FILE_ATTRIBUTE_*` bits.
    pub attrs: u32,
    /// Reparse tag, 0 unless `FILE_ATTRIBUTE_REPARSE_POINT` is set.
    pub reparse_tag: u32,
    /// End of file.
    pub logical: u64,
    /// Allocation size (estimated with the `FindFirstFileExW` fallback, which cannot report
    /// it; see [`estimate_allocated`]).
    pub allocated: u64,
    /// Timestamps.
    pub times: Times,
    /// File ID (128-bit, or 64-bit zero-extended), `None` with `FindFirstFileExW` or when the
    /// file system reports an invalid id (0 / all ones).
    pub file_id: Option<u128>,
}

/// Enumeration method, from best to most compatible. Stored in an `AtomicU8` shared by a scan
/// so that once a volume rejects a method it is not retried for every directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(super) enum Method {
    /// `GetFileInformationByHandleEx(FileIdExtdDirectoryInfo)`: 128-bit id and reparse tag.
    Extd = 0,
    /// `GetFileInformationByHandleEx(FileIdBothDirectoryInfo)`: 64-bit id; the reparse tag is
    /// in `EaSize`.
    Both = 1,
    /// `FindFirstFileExW(FindExInfoBasic, LARGE_FETCH)`: no id, no allocation size; the reparse
    /// tag is in `dwReserved0`.
    Find = 2,
}

impl Method {
    pub(super) fn load(a: &AtomicU8) -> Self {
        match a.load(Ordering::Relaxed) {
            0 => Self::Extd,
            1 => Self::Both,
            _ => Self::Find,
        }
    }
}

/// Error codes meaning "this information class is not supported here".
fn is_unsupported(code: u32) -> bool {
    // ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_INVALID_PARAMETER, ERROR_INVALID_LEVEL
    matches!(code, 1 | 50 | 87 | 124)
}

/// Whether the caller wants more entries.
pub(super) type Visit<'a> = dyn FnMut(&[u16], &DirEntry) -> bool + 'a;

/// Enumerates the directory at `path_nul` (NUL-terminated `\\?\` path, no trailing `*`),
/// calling `visit` for each entry except `.` and `..` until it returns `false`.
///
/// `handle` may be a handle already opened with [`open_dir`]. `method` is the scan-wide
/// method; it is downgraded when the volume rejects an information class. `cluster` is the
/// volume's bytes per cluster (0 if unknown), used only to estimate allocation sizes with the
/// `FindFirstFileExW` fallback. Returns the Win32 error code on failure (possibly after some
/// entries were visited).
pub(super) fn enumerate(
    path_nul: &[u16],
    handle: Option<Handle>,
    method: &AtomicU8,
    cluster: u64,
    visit: &mut Visit<'_>,
) -> Result<(), u32> {
    let mut m = Method::load(method);
    if m < Method::Find {
        let h = match handle {
            Some(h) => h,
            None => open_dir(path_nul, false)?,
        };
        let mut buf = vec![0u64; BUF_BYTES / 8];
        loop {
            match handle_enumerate(&h, m, &mut buf, visit) {
                Err(HandleEnumError::Unsupported) if m == Method::Extd => {
                    m = Method::Both;
                    method.fetch_max(m as u8, Ordering::Relaxed);
                }
                Err(HandleEnumError::Unsupported) => {
                    method.fetch_max(Method::Find as u8, Ordering::Relaxed);
                    break;
                }
                Err(HandleEnumError::Failed(code)) => return Err(code),
                Ok(()) => return Ok(()),
            }
        }
    }
    find_enumerate(path_nul, cluster, visit)
}

enum HandleEnumError {
    /// The first call failed with an "unsupported class" code; nothing was visited.
    Unsupported,
    /// Any other failure.
    Failed(u32),
}

fn is_dot(name: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    matches!(name, [DOT] | [DOT, DOT])
}

/// Copies `bytes` bytes of a UTF-16 name at `src` into `out` (the source may be unaligned).
///
/// # Safety
/// `src..src + bytes` must be readable.
unsafe fn copy_name(src: *const u8, bytes: usize, out: &mut Vec<u16>) {
    let n = bytes / 2;
    out.clear();
    out.resize(n, 0);
    // SAFETY: the caller guarantees `bytes >= 2 * n` readable bytes at `src`; `out` has room
    // for `n` u16s; the regions do not overlap.
    unsafe { ptr::copy_nonoverlapping(src, out.as_mut_ptr().cast::<u8>(), n * 2) };
}

fn handle_enumerate(
    h: &Handle,
    m: Method,
    buf: &mut [u64],
    visit: &mut Visit<'_>,
) -> Result<(), HandleEnumError> {
    let (first, next): (FILE_INFO_BY_HANDLE_CLASS, FILE_INFO_BY_HANDLE_CLASS) = match m {
        Method::Extd => (FileIdExtdDirectoryRestartInfo, FileIdExtdDirectoryInfo),
        _ => (FileIdBothDirectoryRestartInfo, FileIdBothDirectoryInfo),
    };
    let len = buf.len() * 8;
    let mut name = Vec::with_capacity(260);
    let mut call = 0usize;
    loop {
        let class = if call == 0 { first } else { next };
        // SAFETY: `h` is a directory handle opened for listing; `buf` is a writable, 8-byte
        // aligned buffer of `len` bytes.
        let r = unsafe {
            GetFileInformationByHandleEx(h.0, class, buf.as_mut_ptr().cast(), len as u32)
        };
        if let Err(e) = r {
            let code = win32_code(&e);
            return match code {
                ERROR_NO_MORE_FILES => Ok(()),
                c if call == 0 && is_unsupported(c) => Err(HandleEnumError::Unsupported),
                c => Err(HandleEnumError::Failed(c)),
            };
        }
        call += 1;
        let base = buf.as_ptr().cast::<u8>();
        let mut off = 0usize;
        loop {
            let parsed = match m {
                Method::Extd => {
                    // SAFETY: `base..base + len` is the initialized buffer just filled.
                    unsafe { parse_extd(base, len, off, &mut name) }
                }
                _ => {
                    // SAFETY: as above.
                    unsafe { parse_both(base, len, off, &mut name) }
                }
            };
            let Some((entry, next_off)) = parsed else {
                return Err(HandleEnumError::Failed(ERROR_INVALID_DATA));
            };
            if !is_dot(&name) && !visit(&name, &entry) {
                return Ok(());
            }
            if next_off == 0 {
                break;
            }
            off += next_off as usize;
        }
    }
}

/// A 64-bit file id, or `None` for 0 and `FILE_INVALID_FILE_ID` (all ones).
fn valid_id64(id: u64) -> Option<u128> {
    (id != 0 && id != u64::MAX).then_some(u128::from(id))
}

/// A 128-bit file id, or `None` for 0 and the all-ones invalid id.
fn valid_id128(id: u128) -> Option<u128> {
    (id != 0 && id != u128::MAX).then_some(id)
}

fn reparse_of(attrs: u32, tag: u32) -> u32 {
    if attrs & ATTR_REPARSE_POINT != 0 {
        tag
    } else {
        0
    }
}

/// Parses the `FILE_ID_EXTD_DIR_INFO` at `off`; returns it and `NextEntryOffset`, or `None`
/// if it does not fit in the buffer.
///
/// # Safety
/// `base..base + len` must be readable.
unsafe fn parse_extd(
    base: *const u8,
    len: usize,
    off: usize,
    name: &mut Vec<u16>,
) -> Option<(DirEntry, u32)> {
    let name_at = off.checked_add(offset_of!(FILE_ID_EXTD_DIR_INFO, FileName))?;
    if off.checked_add(size_of::<FILE_ID_EXTD_DIR_INFO>())? > len {
        return None;
    }
    // SAFETY: bounds checked above; `read_unaligned` tolerates any alignment.
    let info: FILE_ID_EXTD_DIR_INFO = unsafe { ptr::read_unaligned(base.add(off).cast()) };
    let name_bytes = info.FileNameLength as usize;
    if name_at.checked_add(name_bytes)? > len {
        return None;
    }
    // SAFETY: `name_at..name_at + name_bytes` is within the buffer (checked above).
    unsafe { copy_name(base.add(name_at), name_bytes, name) };
    let entry = DirEntry {
        attrs: info.FileAttributes,
        reparse_tag: reparse_of(info.FileAttributes, info.ReparsePointTag),
        logical: info.EndOfFile.max(0) as u64,
        allocated: info.AllocationSize.max(0) as u64,
        times: Times {
            created: info.CreationTime,
            modified: info.LastWriteTime,
            accessed: info.LastAccessTime,
        },
        file_id: valid_id128(u128::from_le_bytes(info.FileId.Identifier)),
    };
    Some((entry, info.NextEntryOffset))
}

/// Parses the `FILE_ID_BOTH_DIR_INFO` at `off`. For reparse points `EaSize` holds the reparse
/// tag (extended attributes and reparse points are mutually exclusive on NTFS).
///
/// # Safety
/// `base..base + len` must be readable.
unsafe fn parse_both(
    base: *const u8,
    len: usize,
    off: usize,
    name: &mut Vec<u16>,
) -> Option<(DirEntry, u32)> {
    let name_at = off.checked_add(offset_of!(FILE_ID_BOTH_DIR_INFO, FileName))?;
    if off.checked_add(size_of::<FILE_ID_BOTH_DIR_INFO>())? > len {
        return None;
    }
    // SAFETY: bounds checked above; `read_unaligned` tolerates any alignment.
    let info: FILE_ID_BOTH_DIR_INFO = unsafe { ptr::read_unaligned(base.add(off).cast()) };
    let name_bytes = info.FileNameLength as usize;
    if name_at.checked_add(name_bytes)? > len {
        return None;
    }
    // SAFETY: `name_at..name_at + name_bytes` is within the buffer (checked above).
    unsafe { copy_name(base.add(name_at), name_bytes, name) };
    let entry = DirEntry {
        attrs: info.FileAttributes,
        reparse_tag: reparse_of(info.FileAttributes, info.EaSize),
        logical: info.EndOfFile.max(0) as u64,
        allocated: info.AllocationSize.max(0) as u64,
        times: Times {
            created: info.CreationTime,
            modified: info.LastWriteTime,
            accessed: info.LastAccessTime,
        },
        file_id: valid_id64(info.FileId as u64),
    };
    Some((entry, info.NextEntryOffset))
}

/// Find handle, closed on drop.
struct FindHandle(HANDLE);

impl Drop for FindHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid find handle owned by this value, closed exactly once.
        let _ = unsafe { FindClose(self.0) };
    }
}

fn filetime(ft: windows::Win32::Foundation::FILETIME) -> i64 {
    ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)) as i64
}

/// Allocation size estimate for the `FindFirstFileExW` fallback, which does not report it:
/// 0 for content that is not local (`RECALL_ON_DATA_ACCESS` / `OFFLINE`), otherwise `logical`
/// rounded up to the cluster size (`cluster == 0`: unknown, `logical` as is). Compressed,
/// sparse and MFT-resident files are over-estimated.
pub(super) fn estimate_allocated(attrs: u32, logical: u64, cluster: u64) -> u64 {
    if attrs & (ATTR_RECALL_ON_DATA_ACCESS | ATTR_OFFLINE) != 0 {
        return 0;
    }
    if cluster == 0 {
        return logical;
    }
    logical
        .div_ceil(cluster)
        .checked_mul(cluster)
        .unwrap_or(logical)
}

fn find_entry(d: &WIN32_FIND_DATAW, cluster: u64) -> DirEntry {
    let size = (u64::from(d.nFileSizeHigh) << 32) | u64::from(d.nFileSizeLow);
    DirEntry {
        attrs: d.dwFileAttributes,
        reparse_tag: reparse_of(d.dwFileAttributes, d.dwReserved0),
        logical: size,
        allocated: estimate_allocated(d.dwFileAttributes, size, cluster),
        times: Times {
            created: filetime(d.ftCreationTime),
            modified: filetime(d.ftLastWriteTime),
            accessed: filetime(d.ftLastAccessTime),
        },
        file_id: None,
    }
}

/// Enumerates with `FindFirstFileExW(path\*, FindExInfoBasic, FIND_FIRST_EX_LARGE_FETCH)`.
fn find_enumerate(path_nul: &[u16], cluster: u64, visit: &mut Visit<'_>) -> Result<(), u32> {
    #[cfg(test)]
    record_open(path_nul);
    let path = path_nul.strip_suffix(&[0]).unwrap_or(path_nul);
    let mut pattern = Vec::with_capacity(path.len() + 3);
    pattern.extend_from_slice(path);
    if path.last() != Some(&u16::from(b'\\')) {
        pattern.push(u16::from(b'\\'));
    }
    pattern.extend_from_slice(&[u16::from(b'*'), 0]);

    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: `pattern` is NUL-terminated and outlives the call; `data` is a writable
    // `WIN32_FIND_DATAW` as required by `FindExInfoBasic`.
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
        Ok(h) => FindHandle(h),
        Err(e) => {
            return match win32_code(&e) {
                ERROR_FILE_NOT_FOUND => Ok(()),
                c => Err(c),
            };
        }
    };
    loop {
        let end = data
            .cFileName
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(data.cFileName.len());
        let name = &data.cFileName[..end];
        if !is_dot(name) && !visit(name, &find_entry(&data, cluster)) {
            return Ok(());
        }
        // SAFETY: `h` is a valid find handle; `data` is writable.
        if let Err(e) = unsafe { FindNextFileW(h.0, &mut data) } {
            return match win32_code(&e) {
                ERROR_NO_MORE_FILES => Ok(()),
                c => Err(c),
            };
        }
    }
}

/// Reparse tag of the entry at `path` itself (no wildcard), read from the directory listing of
/// its parent with `FindFirstFileExW` (`dwReserved0`). Opens nothing at `path`, so a link is
/// not followed and a cloud folder is not recalled. `None` if the lookup fails or the entry is
/// not a reparse point.
pub(super) fn find_self_reparse_tag(path: &[u16]) -> Option<u32> {
    let mut p: Vec<u16> = path.strip_suffix(&[0]).unwrap_or(path).to_vec();
    while p.len() > 1 && p.last() == Some(&u16::from(b'\\')) {
        p.pop();
    }
    p.push(0);
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: `p` is NUL-terminated and outlives the call; `data` is a writable
    // `WIN32_FIND_DATAW` as required by `FindExInfoBasic`.
    let h = unsafe {
        FindFirstFileExW(
            PCWSTR(p.as_ptr()),
            FindExInfoBasic,
            ptr::from_mut(&mut data).cast(),
            FindExSearchNameMatch,
            None,
            Default::default(),
        )
    }
    .ok()?;
    drop(FindHandle(h));
    let tag = reparse_of(data.dwFileAttributes, data.dwReserved0);
    (tag != 0).then_some(tag)
}

/// Bytes per cluster of the volume containing `path` (`\\?\` path, with or without NUL), or 0
/// if unknown.
pub(super) fn cluster_size(path: &[u16]) -> u64 {
    let p = path::with_nul(path.strip_suffix(&[0]).unwrap_or(path));
    let mut root = [0u16; 1024];
    // SAFETY: `p` is NUL-terminated and outlives the call; `root` is writable and its length is
    // passed implicitly.
    if unsafe { GetVolumePathNameW(PCWSTR(p.as_ptr()), &mut root) }.is_err() {
        return 0;
    }
    let (mut sectors, mut bytes) = (0u32, 0u32);
    // SAFETY: `root` is NUL-terminated (written by the call above); the out pointers are valid
    // `u32`s, the unused ones are null.
    let ok = unsafe {
        GetDiskFreeSpaceW(
            PCWSTR(root.as_ptr()),
            Some(&mut sectors),
            Some(&mut bytes),
            None,
            None,
        )
    };
    if ok.is_err() {
        return 0;
    }
    u64::from(sectors) * u64::from(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_invalid_file_ids_are_none() {
        assert_eq!(valid_id64(0), None);
        assert_eq!(valid_id64(u64::MAX), None);
        assert_eq!(valid_id64(42), Some(42));
        assert_eq!(valid_id128(0), None);
        assert_eq!(valid_id128(u128::MAX), None);
        assert_eq!(
            valid_id128(u128::from(u64::MAX)),
            Some(u128::from(u64::MAX))
        );
    }

    #[test]
    fn walk_find_fallback_allocated_estimate() {
        assert_eq!(estimate_allocated(0x20, 1, 4096), 4096);
        assert_eq!(estimate_allocated(0x20, 4096, 4096), 4096);
        assert_eq!(estimate_allocated(0x20, 4097, 4096), 8192);
        assert_eq!(estimate_allocated(0x20, 0, 4096), 0);
        assert_eq!(estimate_allocated(0x20, 5, 0), 5);
        assert_eq!(estimate_allocated(0x20, u64::MAX, 4096), u64::MAX);
        assert_eq!(
            estimate_allocated(ATTR_RECALL_ON_DATA_ACCESS, 5000, 4096),
            0
        );
        assert_eq!(estimate_allocated(ATTR_OFFLINE, 5000, 4096), 0);
    }

    #[test]
    fn walk_cluster_size_and_self_tag() {
        let dir = tempfile::tempdir().unwrap();
        let path = super::super::path::verbatim(dir.path()).unwrap();
        let c = cluster_size(&path);
        assert!(c >= 512 && c.is_power_of_two(), "{c}");
        assert_eq!(find_self_reparse_tag(&path), None, "plain dir");
        std::fs::create_dir(dir.path().join("t")).unwrap();
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J", "j", "t"])
            .current_dir(dir.path())
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(ok, "mklink /J failed");
        let j = super::super::path::join(&path, &"j".encode_utf16().collect::<Vec<_>>());
        // IO_REPARSE_TAG_MOUNT_POINT
        assert_eq!(find_self_reparse_tag(&j), Some(0xA000_0003));
        let mut j_slash = j.clone();
        j_slash.push(u16::from(b'\\'));
        assert_eq!(find_self_reparse_tag(&j_slash), Some(0xA000_0003));
    }

    /// All three methods report the same names, attributes and logical sizes.
    #[test]
    fn walk_methods_agree() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let path = super::super::path::verbatim(dir.path()).unwrap();
        let path_nul: Vec<u16> = path.iter().copied().chain([0]).collect();
        let mut results = Vec::new();
        for m in [Method::Extd, Method::Both, Method::Find] {
            let a = AtomicU8::new(m as u8);
            let mut seen = Vec::new();
            enumerate(&path_nul, None, &a, 4096, &mut |n, e| {
                seen.push((String::from_utf16_lossy(n), e.attrs & 0x10 != 0, e.logical));
                true
            })
            .unwrap();
            seen.sort();
            assert_eq!(Method::load(&a), m, "method must not be downgraded on NTFS");
            results.push(seen);
        }
        assert_eq!(
            results[0],
            vec![("a.txt".into(), false, 5), ("sub".into(), true, 0)]
        );
        assert_eq!(results[0], results[1]);
        assert_eq!(results[0], results[2]);
    }
}
