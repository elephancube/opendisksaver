//! Volume description (§5.1).

use serde::{Deserialize, Serialize};

/// File system kind of a volume.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FsKind {
    /// NTFS.
    Ntfs,
    /// ReFS (including Dev Drive).
    Refs,
    /// exFAT.
    ExFat,
    /// FAT32.
    Fat32,
    /// FAT12/FAT16.
    Fat,
    /// APFS (macOS).
    Apfs,
    /// Any other file system, by its reported name.
    Other(String),
}

impl FsKind {
    /// Parses a file system name as reported by `GetVolumeInformationW` (case-insensitive).
    pub fn from_fs_name(name: &str) -> Self {
        match name.to_ascii_uppercase().as_str() {
            "NTFS" => Self::Ntfs,
            "REFS" => Self::Refs,
            "EXFAT" => Self::ExFat,
            "FAT32" => Self::Fat32,
            "FAT" | "FAT12" | "FAT16" => Self::Fat,
            "APFS" => Self::Apfs,
            _ => Self::Other(name.to_owned()),
        }
    }

    /// `true` if file IDs are stable on this file system (NTFS FRN, ReFS `FILE_ID_128`), so
    /// `(serial, fs_id)` can identify a file across hardlinks and re-validation.
    pub fn has_stable_ids(&self) -> bool {
        matches!(self, Self::Ntfs | Self::Refs)
    }
}

/// Description of one volume being scanned.
#[derive(ts_rs::TS)]
#[ts(export)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VolumeInfo {
    /// Volume GUID path (e.g. `\\?\Volume{…}\`), the canonical volume identity.
    pub guid: String,
    /// Volume serial number (64-bit to fit ReFS; NTFS/FAT values are zero-extended).
    pub serial: u64,
    /// File system kind.
    pub fs_kind: FsKind,
    /// Whether `fs_id` values are trustworthy on this volume (NTFS/ReFS local volumes only).
    pub fs_id_stable: bool,
    /// Volume label (may be empty).
    pub label: String,
    /// Total size in bytes.
    pub total: u64,
    /// Free bytes available.
    pub free: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_kind_parse() {
        assert_eq!(FsKind::from_fs_name("NTFS"), FsKind::Ntfs);
        assert_eq!(FsKind::from_fs_name("ReFS"), FsKind::Refs);
        assert_eq!(FsKind::from_fs_name("exFAT"), FsKind::ExFat);
        assert_eq!(FsKind::from_fs_name("odd"), FsKind::Other("odd".into()));
        assert!(FsKind::Ntfs.has_stable_ids());
        assert!(!FsKind::Fat32.has_stable_ids());
    }

    #[test]
    fn volume_info_serde() {
        let v = VolumeInfo {
            guid: r"\\?\Volume{00000000-0000-0000-0000-000000000000}\".into(),
            serial: 0x1234_ABCD,
            fs_kind: FsKind::Ntfs,
            fs_id_stable: true,
            label: "OS".into(),
            total: 1 << 40,
            free: 1 << 30,
        };
        let json = serde_json::to_string(&v).unwrap();
        assert!(json.contains("\"fsKind\":\"ntfs\""));
        assert!(json.contains("\"fsIdStable\":true"));
        assert_eq!(serde_json::from_str::<VolumeInfo>(&json).unwrap(), v);
    }
}
