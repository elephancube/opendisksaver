//! Reading file contents for duplicate detection (spec §8.1): [`WinContentReader`] implements
//! [`ods_core::duplicates::ContentReader`], and [`storage_kind`] tells hard disks from SSDs
//! for the read concurrency.
//!
//! # Opening a file (never hydrates)
//!
//! 1. `PHCM_EXPOSE_PLACEHOLDERS` for the process and the calling thread, so cloud
//!    placeholders show their reparse tags and attributes. If it cannot be set, nothing is
//!    read ([`ReadError::Unsafe`]).
//! 2. An attribute-only handle (`FILE_READ_ATTRIBUTES`, all sharing modes,
//!    `FILE_FLAG_OPEN_REPARSE_POINT`): the file must not carry any cloud marker
//!    (`RECALL_ON_DATA_ACCESS`, `RECALL_ON_OPEN`, `PINNED`, `UNPINNED`, placeholder tags) or
//!    `OFFLINE`, must not be a directory or reparse point, and must still have the scanned
//!    size, last write time and file id. A `RECALL_ON_OPEN` file is thus never opened for
//!    data.
//! 3. The data handle: `GENERIC_READ`, sharing read, write and delete (other programs are not
//!    blocked; changes are detected instead), `FILE_FLAG_SEQUENTIAL_SCAN`,
//!    `FILE_FLAG_OPEN_REPARSE_POINT` (never follows a link that replaced the file) and
//!    `FILE_FLAG_OPEN_NO_RECALL` (a file that became a placeholder after the checks above is
//!    not recalled: the read fails instead). The same
//!    checks run again on this handle, and its file id must equal the first handle's (the
//!    same file).
//! 4. After reading, [`ContentFile::verify_unchanged`] re-reads size and last write time on
//!    the data handle.
//!
//! The last access time may be updated by reading, as with any reader (NTFS updates it
//! lazily, if enabled).

use std::fs::File;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::Path;

use ods_core::attrs::FileAttrs;
use ods_core::cloud::has_cloud_markers;
use ods_core::duplicates::{
    ContentFile, ContentReader, ExpectedFile, FileIdentity, ReadError, StorageKind,
};
use ods_core::pipeline::{ObserveError, Observed};
use windows::Win32::Foundation::{GENERIC_READ, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_FLAG_SEQUENTIAL_SCAN,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{
    DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
    STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
};
use windows::core::PCWSTR;

use crate::canon::verbatim;
use crate::cloudfiles::expose_placeholders_on_this_thread;
use crate::revalidate::observe_handle;

/// `ERROR_SHARING_VIOLATION`.
const ERROR_SHARING_VIOLATION: u32 = 32;
/// `ERROR_LOCK_VIOLATION`.
const ERROR_LOCK_VIOLATION: u32 = 33;

/// The Windows content reader. Stateless.
#[derive(Debug, Clone, Copy, Default)]
pub struct WinContentReader;

fn code_of(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xFFFF
}

fn read_error(code: u32) -> ReadError {
    match code {
        ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION => ReadError::AccessDenied,
        c => from_observe(crate::revalidate::observe_error(c)),
    }
}

fn from_observe(e: ObserveError) -> ReadError {
    match e {
        ObserveError::NotFound | ObserveError::VolumeGone => ReadError::NotFound,
        ObserveError::AccessDenied => ReadError::AccessDenied,
        ObserveError::Other(c) => ReadError::Os(c),
    }
}

fn wide_nul(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    verbatim(path)
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn open(
    path: &Path,
    access: u32,
    flags: FILE_FLAGS_AND_ATTRIBUTES,
) -> Result<OwnedHandle, ReadError> {
    let w = wide_nul(path);
    // SAFETY: `w` is NUL-terminated and outlives the call; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            flags,
            None,
        )
    }
    .map_err(|e| read_error(code_of(&e)))?;
    // SAFETY: a new valid handle owned from here on, closed exactly once on drop.
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) })
}

/// The checks of steps 2 and 3 (see the module docs) on an observation.
fn check(o: &Observed, expect: &ExpectedFile) -> Result<(), ReadError> {
    if has_cloud_markers(o.attrs, o.reparse_tag) || o.attrs.intersects(FileAttrs::OFFLINE) {
        return Err(ReadError::CloudFile);
    }
    if o.attrs.is_dir() || o.attrs.contains(FileAttrs::REPARSE_POINT) || o.reparse_tag.is_some() {
        return Err(ReadError::NotRegular);
    }
    if o.size != expect.size || (expect.modified != 0 && o.modified != expect.modified) {
        return Err(ReadError::Changed);
    }
    if let (Some(want), Some(have)) = (expect.fs_id, o.fs_id)
        && want != have
    {
        return Err(ReadError::Changed);
    }
    Ok(())
}

struct WinFile {
    file: File,
    identity: Option<FileIdentity>,
    expect: ExpectedFile,
}

impl ContentReader for WinContentReader {
    fn open(&self, path: &Path, expect: &ExpectedFile) -> Result<Box<dyn ContentFile>, ReadError> {
        let guard = expose_placeholders_on_this_thread();
        if !(crate::walk::expose_placeholders() || guard.is_set()) {
            return Err(ReadError::Unsafe);
        }
        let attrs_handle = open(path, FILE_READ_ATTRIBUTES.0, FILE_FLAG_OPEN_REPARSE_POINT)?;
        let first = observe_handle(&attrs_handle).map_err(from_observe)?;
        check(&first, expect)?;

        let data = open(
            path,
            GENERIC_READ.0,
            FILE_FLAG_SEQUENTIAL_SCAN | FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL,
        )?;
        let second = observe_handle(&data).map_err(from_observe)?;
        check(&second, expect)?;
        if first.fs_id != second.fs_id || first.volume_serial != second.volume_serial {
            return Err(ReadError::Changed);
        }
        drop(attrs_handle);
        drop(guard);
        let identity = match (second.volume_serial, second.fs_id) {
            (Some(volume_serial), Some(fs_id)) => Some(FileIdentity {
                volume_serial,
                fs_id,
            }),
            _ => None,
        };
        Ok(Box::new(WinFile {
            file: File::from(data),
            identity,
            expect: *expect,
        }))
    }
}

impl ContentFile for WinFile {
    fn identity(&self) -> Option<FileIdentity> {
        self.identity
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        self.file
            .seek_read(buf, offset)
            .map_err(|e| match e.raw_os_error() {
                Some(c) => read_error(c as u32),
                None => ReadError::Os(0),
            })
    }

    fn verify_unchanged(&mut self) -> Result<(), ReadError> {
        // SAFETY: the handle is owned by `self.file` and stays open for the call.
        let h = unsafe { OwnedHandle::from_raw_handle(self.file.as_raw_handle()) };
        let observed = observe_handle(&h);
        // Do not close the handle owned by `self.file`.
        std::mem::forget(h);
        let o = observed.map_err(from_observe)?;
        check(&o, &self.expect)?;
        if o.fs_id != self.identity.map(|i| i.fs_id) && self.identity.is_some() {
            return Err(ReadError::Changed);
        }
        Ok(())
    }
}

/// Seek penalty of the storage under `path`'s volume (`IOCTL_STORAGE_QUERY_PROPERTY`,
/// `StorageDeviceSeekPenaltyProperty`). The volume is opened without any access right (only
/// the query is made). Anything that fails is [`StorageKind::Unknown`].
pub fn storage_kind(path: &Path) -> StorageKind {
    volume_device(path).map_or(StorageKind::Unknown, |dev| query_seek_penalty(&dev))
}

/// `\\?\Volume{GUID}` (no trailing backslash) of the volume holding `path`.
fn volume_device(path: &Path) -> Option<Vec<u16>> {
    let w = wide_nul(path);
    let mut mount = vec![0u16; w.len() + 2];
    // SAFETY: `w` is NUL-terminated; `mount` is writable, its length passed by the wrapper.
    unsafe { GetVolumePathNameW(PCWSTR(w.as_ptr()), &mut mount) }.ok()?;
    let mut guid = [0u16; 64];
    // SAFETY: `mount` was NUL-terminated by the call; `guid` is writable.
    unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(mount.as_ptr()), &mut guid) }.ok()?;
    let end = guid.iter().position(|&c| c == 0)?;
    let mut dev: Vec<u16> = guid[..end].to_vec();
    if dev.last() == Some(&u16::from(b'\\')) {
        dev.pop();
    }
    dev.push(0);
    Some(dev)
}

fn query_seek_penalty(dev: &[u16]) -> StorageKind {
    // SAFETY: `dev` is NUL-terminated; no access rights (query only); no template.
    let h = match unsafe {
        CreateFileW(
            PCWSTR(dev.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    } {
        // SAFETY: a new valid handle owned from here on.
        Ok(h) => unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) },
        Err(_) => return StorageKind::Unknown,
    };
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let mut out = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut returned = 0u32;
    // SAFETY: synchronous query on a valid handle; input and output buffers are the structs
    // above with their exact sizes; `returned` is a valid out pointer.
    let ok = unsafe {
        DeviceIoControl(
            HANDLE(h.as_raw_handle()),
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some((&raw const query).cast()),
            size_of::<STORAGE_PROPERTY_QUERY>() as u32,
            Some((&raw mut out).cast()),
            size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
            Some(&mut returned),
            None,
        )
    }
    .is_ok();
    if !ok || (returned as usize) < size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() {
        return StorageKind::Unknown;
    }
    if out.IncursSeekPenalty != 0 {
        StorageKind::Rotational
    } else {
        StorageKind::SolidState
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect_of(path: &Path) -> ExpectedFile {
        let h = open(path, FILE_READ_ATTRIBUTES.0, FILE_FLAG_OPEN_REPARSE_POINT).unwrap();
        let o = observe_handle(&h).unwrap();
        ExpectedFile {
            size: o.size,
            modified: o.modified,
            fs_id: o.fs_id,
        }
    }

    fn read_all(f: &mut dyn ContentFile, len: usize) -> Vec<u8> {
        let mut buf = vec![0u8; len];
        let mut pos = 0;
        while pos < len {
            let n = f.read_at(pos as u64, &mut buf[pos..]).unwrap();
            assert!(n > 0);
            pos += n;
        }
        buf
    }

    #[test]
    fn reads_a_plain_file_and_reports_its_identity() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bin");
        let data: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&p, &data).unwrap();
        let e = expect_of(&p);
        let mut f = WinContentReader.open(&p, &e).unwrap();
        assert!(f.identity().is_some());
        assert_eq!(read_all(f.as_mut(), data.len()), data);
        let mut tail = [0u8; 10];
        assert_eq!(f.read_at(data.len() as u64 - 10, &mut tail).unwrap(), 10);
        assert_eq!(&tail, &data[data.len() - 10..]);
        f.verify_unchanged().unwrap();
        // Other programs are not blocked while the file is open.
        std::fs::OpenOptions::new().append(true).open(&p).unwrap();
    }

    #[test]
    fn hardlinks_share_an_identity() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.bin");
        let b = dir.path().join("b.bin");
        let c = dir.path().join("c.bin");
        std::fs::write(&a, b"same").unwrap();
        std::fs::hard_link(&a, &b).unwrap();
        std::fs::write(&c, b"same").unwrap();
        let id = |p: &Path| WinContentReader.open(p, &expect_of(p)).unwrap().identity();
        assert_eq!(id(&a), id(&b));
        assert_ne!(id(&a), id(&c));
    }

    #[test]
    fn refuses_a_file_that_changed_since_the_scan() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bin");
        std::fs::write(&p, b"0123456789").unwrap();
        let e = expect_of(&p);
        let bigger = ExpectedFile { size: 11, ..e };
        assert_eq!(
            WinContentReader.open(&p, &bigger).err(),
            Some(ReadError::Changed)
        );
        let older = ExpectedFile {
            modified: e.modified - 1,
            ..e
        };
        assert_eq!(
            WinContentReader.open(&p, &older).err(),
            Some(ReadError::Changed)
        );
        let other = ExpectedFile {
            fs_id: Some(ods_core::model::FsId(12345)),
            ..e
        };
        assert_eq!(
            WinContentReader.open(&p, &other).err(),
            Some(ReadError::Changed)
        );
    }

    #[test]
    fn detects_a_change_while_reading() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bin");
        std::fs::write(&p, b"0123456789").unwrap();
        let e = expect_of(&p);
        let mut f = WinContentReader.open(&p, &e).unwrap();
        let mut buf = [0u8; 4];
        f.read_at(0, &mut buf).unwrap();
        {
            use std::io::Write;
            let mut w = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            w.write_all(b"more").unwrap();
        }
        assert_eq!(f.verify_unchanged().err(), Some(ReadError::Changed));
    }

    #[test]
    fn refuses_directories_links_and_cloud_attributes() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().join("sub");
        std::fs::create_dir(&d).unwrap();
        let e = ExpectedFile {
            size: 0,
            modified: 0,
            fs_id: None,
        };
        assert!(WinContentReader.open(&d, &e).is_err());

        // A file marked offline / pinned (attributes only: no sync engine involved).
        let p = dir.path().join("pinned.bin");
        std::fs::write(&p, b"x").unwrap();
        set_attrs(&p, FileAttrs::PINNED.0 | FileAttrs::ARCHIVE.0);
        let e = expect_of(&p);
        assert_eq!(
            WinContentReader.open(&p, &e).err(),
            Some(ReadError::CloudFile)
        );
        let q = dir.path().join("offline.bin");
        std::fs::write(&q, b"x").unwrap();
        set_attrs(&q, FileAttrs::OFFLINE.0);
        let e = expect_of(&q);
        assert_eq!(
            WinContentReader.open(&q, &e).err(),
            Some(ReadError::CloudFile)
        );
    }

    fn set_attrs(p: &Path, attrs: u32) {
        use windows::Win32::Storage::FileSystem::SetFileAttributesW;
        let w = wide_nul(p);
        // SAFETY: NUL-terminated path.
        unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), FILE_FLAGS_AND_ATTRIBUTES(attrs)) }
            .unwrap();
    }

    #[test]
    fn storage_kind_of_the_temp_volume_does_not_fail() {
        let dir = tempfile::tempdir().unwrap();
        let k = storage_kind(dir.path());
        assert!(k.read_concurrency(8) >= 1);
    }

    #[test]
    fn finds_duplicates_among_temp_files() {
        use ods_core::duplicates::{DuplicateOptions, DuplicateProgress, find_duplicates};
        use ods_core::pipeline::mock::TestScan;
        use ods_core::scan::CancelToken;
        use ods_core::scan::mock::{dir, file};

        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("Users").join("Me").join("data");
        std::fs::create_dir_all(&data).unwrap();
        let same: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        let mut other = same.clone();
        other[150_000] ^= 1;
        std::fs::write(data.join("a.bin"), &same).unwrap();
        std::fs::write(data.join("b.bin"), &same).unwrap();
        std::fs::hard_link(data.join("a.bin"), data.join("a-link.bin")).unwrap();
        std::fs::write(data.join("c.bin"), &other).unwrap();
        let n = same.len() as u64;
        // The scan root is named after the temp folder, so display paths are real paths.
        let root = tmp.path().to_str().unwrap().to_owned();
        let scan = TestScan::new(dir(
            root.as_str(),
            [dir(
                "Users",
                [dir(
                    "Me",
                    [dir(
                        "data",
                        [
                            file("a.bin", n),
                            file("a-link.bin", n),
                            file("b.bin", n),
                            file("c.bin", n),
                        ],
                    )],
                )],
            )],
        ));
        let rep = find_duplicates(
            &scan.ctx(),
            &WinContentReader,
            DuplicateOptions {
                min_size: 1,
                concurrency: storage_kind(tmp.path()).read_concurrency(4),
            },
            &DuplicateProgress::new(),
            &CancelToken::new(),
        )
        .unwrap();
        assert_eq!(rep.groups().len(), 1, "{rep:?}");
        let g = &rep.groups()[0];
        // `a.bin` and `a-link.bin` are one physical file; `b.bin` is the copy.
        assert_eq!(g.files.len(), 2);
        assert!(g.files.iter().any(|f| f.path.ends_with("b.bin")));
        assert!(g.files.iter().any(|f| f.other_paths.len() == 1));
        assert_eq!(rep.summary().changed, 0);
    }
}
