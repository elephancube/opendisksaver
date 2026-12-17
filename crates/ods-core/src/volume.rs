//! Volume enumeration abstraction (M1-07): the [`VolumeProvider`] trait and a portable
//! fallback implementation.

use serde::{Deserialize, Serialize};

use crate::model::{FsKind, VolumeInfo};

/// Kind of drive as reported by the OS.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DriveType {
    /// Fixed (internal) disk.
    Fixed,
    /// Removable media (USB stick, card).
    Removable,
    /// Network drive.
    Network,
    /// Optical drive.
    CdRom,
    /// RAM disk.
    Ram,
    /// Unknown or unsupported.
    Unknown,
}

impl DriveType {
    /// Maps a Win32 `GetDriveType` return value.
    pub fn from_win32(value: u32) -> Self {
        match value {
            2 => Self::Removable,
            3 => Self::Fixed,
            4 => Self::Network,
            5 => Self::CdRom,
            6 => Self::Ram,
            _ => Self::Unknown,
        }
    }
}

/// A volume as presented to the UI: [`VolumeInfo`] plus where it is mounted.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeEntry {
    /// Volume details.
    pub info: VolumeInfo,
    /// Drive letter root (`C:\`) or mount path (`/`).
    pub mount_path: String,
    /// Drive type.
    pub drive_type: DriveType,
    /// `true` if the volume is locked (BitLocker) or otherwise unreadable; `info` is partial.
    pub locked: bool,
    /// The cloud service whose virtual drive this is (Google Drive streaming, §9.4). Such a
    /// drive lists cloud content on demand and is never scanned.
    #[serde(default)]
    pub cloud_drive: Option<crate::cloud::CloudService>,
}

/// Error from volume enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumeError {
    /// The OS call failed.
    Os(String),
}

impl std::error::Error for VolumeError {}

impl std::fmt::Display for VolumeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Os(m) => write!(f, "volume enumeration failed: {m}"),
        }
    }
}

/// Lists the volumes available for scanning.
pub trait VolumeProvider {
    /// Returns all readable or locked volumes; media-less drives are omitted.
    fn list(&self) -> Result<Vec<VolumeEntry>, VolumeError>;
}

/// Portable fallback: reports only `/`.
///
/// `ods-core` forbids `unsafe`, so total/free are reported as 0 (unknown) here.
#[derive(Debug, Default, Clone, Copy)]
pub struct StdVolumeProvider;

impl VolumeProvider for StdVolumeProvider {
    fn list(&self) -> Result<Vec<VolumeEntry>, VolumeError> {
        Ok(vec![VolumeEntry {
            info: VolumeInfo {
                guid: "/".into(),
                serial: 0,
                fs_kind: FsKind::Other(String::new()),
                fs_id_stable: false,
                label: String::new(),
                total: 0,
                free: 0,
            },
            mount_path: "/".into(),
            drive_type: DriveType::Fixed,
            locked: false,
            cloud_drive: None,
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drive_type_mapping() {
        assert_eq!(DriveType::from_win32(3), DriveType::Fixed);
        assert_eq!(DriveType::from_win32(2), DriveType::Removable);
        assert_eq!(DriveType::from_win32(4), DriveType::Network);
        assert_eq!(DriveType::from_win32(5), DriveType::CdRom);
        assert_eq!(DriveType::from_win32(6), DriveType::Ram);
        assert_eq!(DriveType::from_win32(0), DriveType::Unknown);
        assert_eq!(DriveType::from_win32(1), DriveType::Unknown);
    }

    #[test]
    fn std_provider_lists_root_and_serializes() {
        let v = StdVolumeProvider.list().unwrap();
        assert_eq!(v.len(), 1);
        let json = serde_json::to_string(&v[0]).unwrap();
        assert!(json.contains("\"mountPath\":\"/\""));
        assert!(json.contains("\"driveType\":\"fixed\""));
        assert_eq!(serde_json::from_str::<VolumeEntry>(&json).unwrap(), v[0]);
    }
}
