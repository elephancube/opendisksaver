//! Volume enumeration for Windows (M1-07).
//!
//! The volume serial is the 32-bit value from `GetVolumeInformationW`, zero-extended to `u64`.
//! A 64-bit serial (`GetVolumeInformationByHandleW` / ReFS) is not queried yet.

use ods_core::model::{FsKind, VolumeInfo};
use ods_core::volume::{DriveType, VolumeEntry, VolumeError, VolumeProvider};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, QueryDosDeviceW,
};
use windows::core::HSTRING;

/// Win32 `ERROR_NOT_READY`: no media in the drive (or the volume is not ready).
const ERROR_NOT_READY: u32 = 21;

/// Enumerates volumes via the Win32 drive APIs.
#[derive(Debug, Default, Clone, Copy)]
pub struct WinVolumeProvider;

fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// HRESULT low word (Win32 code) of a `windows` error, if it is a Win32-facility error.
fn win32_code(e: &windows::core::Error) -> u32 {
    (e.code().0 as u32) & 0xFFFF
}

/// Whether file ids on this volume may be trusted for hardlink merging and identity.
///
/// Only local fixed / removable volumes with a file system that has stable ids qualify. Network
/// drives are excluded even when they report "NTFS" (SMB servers often do, but the ids are the
/// server's and may be synthesized or unstable), as are `subst` drives (an alias of a folder,
/// not a volume), RAM disks, optical and unknown drives, and locked volumes.
fn fs_id_stable_for(drive_type: DriveType, fs_kind: &FsKind, locked: bool, subst: bool) -> bool {
    !locked
        && !subst
        && matches!(drive_type, DriveType::Fixed | DriveType::Removable)
        && fs_kind.has_stable_ids()
}

/// `true` if the drive letter is a `subst` alias: its DOS device target is `\??\<path>`
/// rather than a `\Device\...` volume.
pub(crate) fn is_subst(letter: char) -> bool {
    let dev = HSTRING::from(format!("{letter}:").as_str());
    let mut buf = [0u16; 1024];
    // SAFETY: `dev` is a valid NUL-terminated wide string; `buf` is writable and its length is
    // passed implicitly.
    let n = unsafe { QueryDosDeviceW(&dev, Some(&mut buf)) } as usize;
    n > 0 && wide_to_string(&buf[..n.min(buf.len())]).starts_with(r"\??\")
}

fn query(letter: char) -> Option<VolumeEntry> {
    let root_s = format!("{letter}:\\");
    let root = HSTRING::from(root_s.as_str());
    // SAFETY: `root` is a valid NUL-terminated wide string that outlives the call.
    let drive_type = DriveType::from_win32(unsafe { GetDriveTypeW(&root) });

    let mut guid_buf = [0u16; 64];
    // SAFETY: `root` is valid; `guid_buf` is a writable buffer whose length is passed implicitly.
    let guid = unsafe { GetVolumeNameForVolumeMountPointW(&root, &mut guid_buf) }
        .map(|()| wide_to_string(&guid_buf))
        .unwrap_or_default();

    let mut label_buf = [0u16; 261];
    let mut fs_buf = [0u16; 261];
    let mut serial = 0u32;
    // SAFETY: `root` is valid; all out buffers/pointers are writable and live for the call.
    let info = unsafe {
        GetVolumeInformationW(
            &root,
            Some(&mut label_buf),
            Some(&mut serial),
            None,
            None,
            Some(&mut fs_buf),
        )
    };

    let (mut total, mut free) = (0u64, 0u64);
    let mut locked = false;
    match info {
        Ok(()) => {
            // SAFETY: `root` is valid; out pointers are valid `u64`s (null is allowed for the
            // unused first one).
            let _ = unsafe { GetDiskFreeSpaceExW(&root, None, Some(&mut total), Some(&mut free)) };
        }
        Err(e) => {
            let code = win32_code(&e);
            // Removable/optical drives without media are not volumes we can show.
            if code == ERROR_NOT_READY
                && matches!(drive_type, DriveType::Removable | DriveType::CdRom)
            {
                return None;
            }
            if drive_type == DriveType::Unknown && guid.is_empty() {
                return None;
            }
            // BitLocker-locked (FVE_* errors) or otherwise unreadable.
            locked = true;
        }
    }

    let fs_name = wide_to_string(&fs_buf);
    let fs_kind = if fs_name.is_empty() {
        FsKind::Other(String::new())
    } else {
        FsKind::from_fs_name(&fs_name)
    };
    let fs_id_stable = fs_id_stable_for(drive_type, &fs_kind, locked, is_subst(letter));
    let label = wide_to_string(&label_buf);
    let cloud_drive = ods_core::cloud::cloud_virtual_drive(&label, &fs_kind);
    Some(VolumeEntry {
        info: VolumeInfo {
            guid,
            serial: u64::from(serial),
            fs_kind,
            fs_id_stable,
            label,
            total,
            free,
        },
        mount_path: root_s,
        drive_type,
        locked,
        cloud_drive,
    })
}

impl VolumeProvider for WinVolumeProvider {
    fn list(&self) -> Result<Vec<VolumeEntry>, VolumeError> {
        // SAFETY: no arguments; returns a bitmask of drives.
        let mask = unsafe { GetLogicalDrives() };
        if mask == 0 {
            return Err(VolumeError::Os(
                windows::core::Error::from_thread().to_string(),
            ));
        }
        Ok((0..26u8)
            .filter(|i| mask & (1 << i) != 0)
            .filter_map(|i| query(char::from(b'A' + i)))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_id_stable_only_for_local_unlocked_volumes() {
        let ntfs = FsKind::Ntfs;
        assert!(fs_id_stable_for(DriveType::Fixed, &ntfs, false, false));
        assert!(fs_id_stable_for(
            DriveType::Removable,
            &FsKind::Refs,
            false,
            false
        ));
        // Mapped SMB shares often report "NTFS".
        assert!(!fs_id_stable_for(DriveType::Network, &ntfs, false, false));
        for t in [DriveType::CdRom, DriveType::Ram, DriveType::Unknown] {
            assert!(!fs_id_stable_for(t, &ntfs, false, false), "{t:?}");
        }
        assert!(!fs_id_stable_for(DriveType::Fixed, &ntfs, true, false));
        assert!(!fs_id_stable_for(DriveType::Fixed, &ntfs, false, true));
        assert!(!fs_id_stable_for(
            DriveType::Fixed,
            &FsKind::from_fs_name("FAT32"),
            false,
            false
        ));
    }

    #[test]
    fn c_drive_is_listed_with_expected_properties() {
        let vols = WinVolumeProvider.list().expect("list");
        let c = vols
            .iter()
            .find(|v| v.mount_path.eq_ignore_ascii_case("C:\\"))
            .expect("C: present");
        assert!(matches!(c.info.fs_kind, FsKind::Ntfs | FsKind::Refs));
        assert!(c.info.guid.starts_with("\\\\?\\Volume{") && c.info.guid.ends_with("}\\"));
        assert!(c.info.fs_id_stable);
        assert!(!is_subst('C'));
        assert!(!c.locked);
        assert_eq!(c.drive_type, DriveType::Fixed);
        assert!(c.info.total > c.info.free && c.info.free > 0);
    }
}
