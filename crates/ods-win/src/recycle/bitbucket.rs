//! Facts about a volume's Recycle Bin for the current user (§10.2): drive type, the
//! `BitBucket` settings, policies and the current usage.
//!
//! # Where the settings live (Windows Vista and later)
//!
//! - Per volume: `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume\{GUID}`
//!   with `NukeOnDelete` (DWORD, 1 = "Don't move files to the Recycle Bin") and `MaxCapacity`
//!   (DWORD, MiB). `{GUID}` is the volume GUID of `\\?\Volume{GUID}\`. Windows creates the key
//!   with the default capacity the first time the bin of a volume is used; until then both
//!   values may be absent (defaults: not nuked, [`default_capacity`]).
//! - Policies (Group Policy "Do not move deleted files to the Recycle Bin" and "Maximum allowed
//!   Recycle Bin size"): `Software\Microsoft\Windows\CurrentVersion\Policies\Explorer`, values
//!   `NoRecycleFiles` (DWORD, non-zero = never recycle) and `RecycleBinSize` (DWORD, percent of
//!   the volume). They override the per-volume settings. They are user policies (HKCU); HKLM is
//!   read too and the stricter value wins.
//! - The pre-Vista global keys (`HKLM\…\Explorer\BitBucket` with `UseGlobalSettings`,
//!   `Percent`, `NukeOnDelete`) are not used by current Windows and are ignored.
//! - Folders redirected to another volume (Known Folder redirection) have their own bins under
//!   `BitBucket\KnownFolder\{FOLDERID}`; items are assessed by the volume they are on, which is
//!   where `IFileOperation` puts them for non-redirected locations. Redirected Known Folders
//!   are rare on home PCs and not special-cased.
//!
//! The usage is `SHQueryRecycleBinW` for the volume root (the current user's bin on that
//! volume).

use std::os::windows::ffi::OsStringExt;

use ods_core::canon::NETWORK_VOLUME_PREFIX;
use ods_core::recycle::{CapacitySource, MIB, VolumeBin, default_capacity};
use ods_core::volume::DriveType;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumePathNamesForVolumeNameW,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
};
use windows::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
use windows::core::{HSTRING, PCWSTR};

const BITBUCKET_VOLUME: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
const POLICIES_EXPLORER: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";

/// A DWORD registry value, `None` if absent or unreadable.
fn reg_dword(root: HKEY, subkey: &str, value: &str) -> Option<u32> {
    let sub = HSTRING::from(subkey);
    let val = HSTRING::from(value);
    let mut data = 0u32;
    let mut len = size_of::<u32>() as u32;
    // SAFETY: valid strings; `data` is writable for `len` bytes.
    let r = unsafe {
        RegGetValueW(
            root,
            &sub,
            &val,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut data).cast()),
            Some(&mut len),
        )
    };
    (r == ERROR_SUCCESS).then_some(data)
}

/// Raw settings read from the registry.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct BinSettings {
    /// Per-volume `NukeOnDelete`.
    pub nuke_on_delete: Option<u32>,
    /// Per-volume `MaxCapacity` (MiB).
    pub max_capacity_mib: Option<u32>,
    /// Policy `NoRecycleFiles` (HKCU or HKLM, max).
    pub policy_no_recycle: Option<u32>,
    /// Policy `RecycleBinSize` percent (HKCU or HKLM, min).
    pub policy_size_percent: Option<u32>,
}

pub(crate) fn read_settings(volume_guid: &str) -> BinSettings {
    let sub = format!(r"{BITBUCKET_VOLUME}\{volume_guid}");
    let both = |v: &str| {
        [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .into_iter()
            .filter_map(|r| reg_dword(r, POLICIES_EXPLORER, v))
            .collect::<Vec<_>>()
    };
    BinSettings {
        nuke_on_delete: reg_dword(HKEY_CURRENT_USER, &sub, "NukeOnDelete"),
        max_capacity_mib: reg_dword(HKEY_CURRENT_USER, &sub, "MaxCapacity"),
        policy_no_recycle: both("NoRecycleFiles").into_iter().max(),
        policy_size_percent: both("RecycleBinSize").into_iter().min(),
    }
}

/// Combines the settings with the volume size: `(nuke, capacity, source)`.
pub(crate) fn effective(
    s: &BinSettings,
    volume_size: Option<u64>,
) -> (bool, Option<u64>, CapacitySource) {
    let nuke =
        s.policy_no_recycle.is_some_and(|v| v != 0) || s.nuke_on_delete.is_some_and(|v| v != 0);
    let (cap, src) = if let (Some(pct), Some(size)) = (s.policy_size_percent, volume_size) {
        let pct = u64::from(pct.min(100));
        (
            Some(((u128::from(size) * u128::from(pct)) / 100) as u64),
            CapacitySource::Policy,
        )
    } else if let Some(mib) = s.max_capacity_mib {
        (Some(u64::from(mib) * MIB), CapacitySource::Volume)
    } else if let Some(size) = volume_size {
        (Some(default_capacity(size)), CapacitySource::Default)
    } else {
        (None, CapacitySource::Unknown)
    };
    (nuke, cap, src)
}

/// First mount path (`C:\`) of a volume GUID path, if mounted anywhere.
fn mount_path(guid_root: &str) -> Option<String> {
    let name = HSTRING::from(guid_root);
    let mut buf = vec![0u16; 1024];
    let mut len = 0u32;
    // SAFETY: valid string; `buf` writable, length passed via the slice.
    unsafe { GetVolumePathNamesForVolumeNameW(&name, Some(&mut buf), &mut len) }.ok()?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
    (end > 0).then(|| {
        std::ffi::OsString::from_wide(&buf[..end])
            .to_string_lossy()
            .into_owned()
    })
}

/// Bytes in the current user's Recycle Bin of the volume at `root`.
pub(crate) fn query_used(root: &str) -> Option<u64> {
    let r = HSTRING::from(root);
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid string and a correctly sized out structure.
    unsafe { SHQueryRecycleBinW(PCWSTR(r.as_ptr()), &mut info) }.ok()?;
    u64::try_from(info.i64Size).ok()
}

/// `true` if `s` looks like a lower- or upper-case `{GUID}`.
fn is_guid_key(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 38
        && b[0] == b'{'
        && b[37] == b'}'
        && b[1..37].iter().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                *c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

/// Gathers the [`VolumeBin`] of a volume key (lower-case `{GUID}` or a `unc:` key).
pub(crate) fn query_volume_bin(volume: &str) -> VolumeBin {
    let mut bin = VolumeBin::unknown(volume);
    if volume.starts_with(NETWORK_VOLUME_PREFIX) {
        bin.drive = DriveType::Network;
        return bin;
    }
    if !is_guid_key(volume) {
        return bin;
    }
    let guid_root = format!(r"\\?\Volume{volume}\");
    let root = HSTRING::from(guid_root.as_str());
    // SAFETY: valid NUL-terminated string.
    bin.drive = DriveType::from_win32(unsafe { GetDriveTypeW(&root) });
    if bin.drive == DriveType::Unknown {
        return bin; // gone or not a volume (GetDriveTypeW: DRIVE_NO_ROOT_DIR)
    }
    let mut total = 0u64;
    // SAFETY: valid string and out pointer.
    if unsafe { GetDiskFreeSpaceExW(&root, None, Some(&mut total), None) }.is_ok() {
        bin.volume_size = Some(total);
    }
    let s = read_settings(volume);
    let (nuke, cap, src) = effective(&s, bin.volume_size);
    bin.nuke_on_delete = nuke;
    bin.capacity = cap;
    bin.capacity_source = src;
    let mount = mount_path(&guid_root);
    bin.used = mount
        .as_deref()
        .and_then(query_used)
        .or_else(|| query_used(&guid_root));
    bin.bin_dir_len = super::restore::current_user_sid()
        .map(|sid| bin_dir_len(mount.as_deref().unwrap_or(&guid_root), sid));
    bin.mount_path = mount;
    bin
}

/// Length of `<root>\$Recycle.Bin\<sid>` in UTF-16 units.
fn bin_dir_len(root: &str, sid: &str) -> u32 {
    let root = root.trim_end_matches('\\');
    (root.encode_utf16().count() + 1 + super::restore::RECYCLE_BIN_DIR.len() + 1 + sid.len()) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    const GIB: u64 = 1024 * MIB;

    #[test]
    fn guid_keys() {
        assert!(is_guid_key("{910eb7c4-9504-42ab-af5f-a33048dabeda}"));
        assert!(is_guid_key("{910EB7C4-9504-42AB-AF5F-A33048DABEDA}"));
        assert!(!is_guid_key("910eb7c4-9504-42ab-af5f-a33048dabeda"));
        assert!(!is_guid_key(r"{910eb7c4-9504-42ab-af5f-a33048dabeda}\..\x"));
        assert!(!is_guid_key("{910eb7c4x9504-42ab-af5f-a33048dabeda}"));
    }

    #[test]
    fn effective_settings() {
        let size = Some(100 * GIB);
        let none = BinSettings::default();
        assert_eq!(
            effective(&none, size),
            (
                false,
                Some(default_capacity(100 * GIB)),
                CapacitySource::Default
            )
        );
        assert_eq!(
            effective(&none, None),
            (false, None, CapacitySource::Unknown)
        );
        let vol = BinSettings {
            nuke_on_delete: Some(0),
            max_capacity_mib: Some(1234),
            ..Default::default()
        };
        assert_eq!(
            effective(&vol, size),
            (false, Some(1234 * MIB), CapacitySource::Volume)
        );
        assert_eq!(
            effective(&vol, None),
            (false, Some(1234 * MIB), CapacitySource::Volume)
        );
        let nuked = BinSettings {
            nuke_on_delete: Some(1),
            ..vol
        };
        assert!(effective(&nuked, size).0);
        let policy = BinSettings {
            policy_no_recycle: Some(1),
            policy_size_percent: Some(3),
            ..vol
        };
        assert_eq!(
            effective(&policy, size),
            (true, Some(3 * GIB), CapacitySource::Policy)
        );
        // Policy percent without a known volume size falls back to the volume setting.
        assert_eq!(effective(&policy, None).2, CapacitySource::Volume);
        let silly = BinSettings {
            policy_size_percent: Some(500),
            ..Default::default()
        };
        assert_eq!(effective(&silly, size).1, Some(100 * GIB));
    }

    #[test]
    fn bin_dir_lengths() {
        assert_eq!(
            bin_dir_len(r"C:\", "S-1-5-21-1"),
            r"C:\$Recycle.Bin\S-1-5-21-1".len() as u32
        );
        assert_eq!(
            bin_dir_len(r"D:\mnt\x\", "S"),
            r"D:\mnt\x\$Recycle.Bin\S".len() as u32
        );
    }

    #[test]
    fn network_and_bogus_keys() {
        assert_eq!(query_volume_bin("unc:srv:share").drive, DriveType::Network);
        assert_eq!(query_volume_bin("garbage").drive, DriveType::Unknown);
        let gone = query_volume_bin("{00000000-0000-0000-0000-000000000000}");
        assert_eq!(gone.drive, DriveType::Unknown);
        assert_eq!(gone.capacity, None);
    }
}
