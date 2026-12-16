//! Read-only raw volume access for the elevated helper.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

use ods_ipc::{ErrorKind, RemoteError, VolumeSpec};
use ods_mft::VolumeRead;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_INVALID_NAME, ERROR_NOT_READY,
    ERROR_PATH_NOT_FOUND, GENERIC_READ, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_TYPE_DISK, GetFileType, OPEN_EXISTING, ReadFile,
};
use windows::Win32::System::IO::{DeviceIoControl, OVERLAPPED};
use windows::Win32::System::Ioctl::{FSCTL_GET_NTFS_VOLUME_DATA, NTFS_VOLUME_DATA_BUFFER};
use windows::core::HSTRING;

/// Largest single `ReadFile` request.
const MAX_READ: usize = 16 * 1024 * 1024;

/// A volume opened with `GENERIC_READ` only, read with explicit offsets.
///
/// Only paths produced by [`VolumeSpec::device_path`] (`\\.\X:` or `\\?\Volume{GUID}`) are
/// ever opened. Reads are synchronous and buffered (no `FILE_FLAG_NO_BUFFERING`), because
/// the parser's buffers are ordinary `Vec<u8>`s; the parser keeps offsets and lengths
/// sector-aligned as raw volume handles require.
#[derive(Debug)]
pub struct RawVolume {
    handle: OwnedHandle,
}

impl RawVolume {
    /// Opens `spec` for raw reading. Errors are mapped to the protocol's [`ErrorKind`].
    ///
    /// The handle must refer to a disk device (`FILE_TYPE_DISK`) whose file system answers
    /// `FSCTL_GET_NTFS_VOLUME_DATA`, i.e. a mounted NTFS volume; anything else is refused
    /// before a single byte is read.
    pub fn open(spec: &VolumeSpec) -> Result<Self, RemoteError> {
        let volume = Self::open_raw(spec)?;
        volume.verify_ntfs()?;
        Ok(volume)
    }

    fn verify_ntfs(&self) -> Result<(), RemoteError> {
        let h = HANDLE(self.handle.as_raw_handle());
        // SAFETY: valid handle owned by `self`.
        if unsafe { GetFileType(h) } != FILE_TYPE_DISK {
            return Err(RemoteError::new(
                ErrorKind::UnsupportedVolume,
                "not a disk volume",
            ));
        }
        let mut data = NTFS_VOLUME_DATA_BUFFER::default();
        let mut returned = 0u32;
        // SAFETY: synchronous query on a valid handle; no input buffer; the output buffer is
        // `data` with its exact size, and `returned` is a valid out pointer.
        unsafe {
            DeviceIoControl(
                h,
                FSCTL_GET_NTFS_VOLUME_DATA,
                None,
                0,
                Some((&raw mut data).cast()),
                size_of::<NTFS_VOLUME_DATA_BUFFER>() as u32,
                Some(&mut returned),
                None,
            )
        }
        .map_err(|e| {
            RemoteError::new(
                ErrorKind::NotNtfs,
                &format!("not a mounted NTFS volume: {e}"),
            )
        })
    }

    fn open_raw(spec: &VolumeSpec) -> Result<Self, RemoteError> {
        spec.validate()
            .map_err(|e| RemoteError::new(ErrorKind::BadRequest, &e.to_string()))?;
        let path = spec.device_path();
        let wide = HSTRING::from(path.as_str());
        // SAFETY: `wide` is a valid NUL-terminated path; read-only access with full sharing
        // so the live volume keeps working; no security attributes or template.
        let res = unsafe {
            CreateFileW(
                &wide,
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        match res {
            // SAFETY: a new handle owned by nobody else.
            Ok(h) => Ok(Self {
                handle: unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) },
            }),
            Err(e) => {
                let kind = if e.code() == ERROR_ACCESS_DENIED.to_hresult() {
                    ErrorKind::AccessDenied
                } else if [
                    ERROR_FILE_NOT_FOUND,
                    ERROR_PATH_NOT_FOUND,
                    ERROR_INVALID_NAME,
                    ERROR_NOT_READY,
                ]
                .iter()
                .any(|c| e.code() == c.to_hresult())
                {
                    ErrorKind::VolumeNotFound
                } else {
                    ErrorKind::Io
                };
                Err(RemoteError::new(kind, &format!("cannot open {path}: {e}")))
            }
        }
    }
}

impl VolumeRead for RawVolume {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let h = HANDLE(self.handle.as_raw_handle());
        let mut done = 0usize;
        while done < buf.len() {
            let want = (buf.len() - done).min(MAX_READ);
            let pos = offset
                .checked_add(done as u64)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "offset overflow"))?;
            let mut ov = OVERLAPPED::default();
            ov.Anonymous.Anonymous.Offset = pos as u32;
            ov.Anonymous.Anonymous.OffsetHigh = (pos >> 32) as u32;
            let mut n = 0u32;
            // SAFETY: synchronous handle: the call returns only after the read finished, so
            // the buffer slice and `ov` (used only for its offset) outlive the operation.
            unsafe {
                ReadFile(
                    h,
                    Some(&mut buf[done..done + want]),
                    Some(&mut n),
                    Some(&mut ov),
                )
            }
            .map_err(io::Error::from)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "short read from the volume",
                ));
            }
            done += n as usize;
        }
        Ok(())
    }
}
