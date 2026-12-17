//! Google Drive for desktop (DriveFS), spec §9.4 / §9.5 (plan M4-05). Best effort; everything
//! here is read-only and outside any sync folder.
//!
//! - **Mirroring folders** (and "folders from your computer"): DriveFS does not register them
//!   with the Cloud Files API, so they are unregistered sync folders that are never touched.
//!   DriveFS keeps its sync roots in a per-account SQLite database,
//!   `<DriveFS data>\<account>\root_preference_sqlite.db`. Its schema is not documented, so
//!   every text column whose name contains `path` and whose value is an absolute local path
//!   (`X:\…`) of an existing folder counts as a sync folder. Extra folders only make the result
//!   more conservative (`Keep`); stale entries whose folder is gone are ignored. The database
//!   is read with Windows' own SQLite ([`super::sqlite`], no new dependency) from a private
//!   copy (including its write-ahead log, so a folder added a moment ago is seen); the
//!   original is never opened. If a DriveFS data folder exists but its settings cannot be
//!   found or read, or they mention local folders of which none was recognized as a sync
//!   folder (the schema may have changed), a
//!   [`DiscoveryWarning`](ods_core::cloud::DiscoveryWarning) says that sync folders may be
//!   missing. Registry keys left behind by an uninstalled Google Drive, without a data
//!   folder, are not a reason to warn: there is nothing to protect.
//! - **Streaming**: the virtual drive (FAT32, label "Google Drive") lists cloud content on
//!   demand and is never scanned ([`ods_core::cloud::cloud_virtual_drive`]); the space that
//!   streaming really uses is the local cache, measured here for information.
//!
//! The DriveFS data folder is `%LOCALAPPDATA%\Google\DriveFS`, or the `ContentCachePath`
//! value under `HKCU\Software\Google\DriveFS` / `HKLM\SOFTWARE\Policies\Google\DriveFS` when
//! the cache was moved. Not verified on a real machine yet (no Google Drive on the M2-07 PC).

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use ods_core::attrs::FileAttrs;
use ods_core::cloud::{
    CloudCacheInfo, CloudCaches, CloudService, GOOGLE_DRIVE, SyncRootDiscovery, SyncRootSource,
};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RegOpenKeyExW,
};
use windows::core::HSTRING;

use crate::canon::{Key, reg_string};

use super::{add_root, warn};

const SETTINGS_DB: &str = "root_preference_sqlite.db";
/// Rows read per table of the settings database.
const MAX_ROWS: usize = 10_000;
/// Settings databases larger than this are not read.
const MAX_DB_BYTES: u64 = 64 << 20;
/// Entries visited when measuring the cache.
const MAX_CACHE_ENTRIES: u64 = 2_000_000;

fn open_key(root: HKEY, path: &str) -> Option<Key> {
    let path = HSTRING::from(path);
    let mut hkey = HKEY::default();
    // SAFETY: valid predefined key and path; `hkey` is a valid out pointer.
    let r = unsafe { RegOpenKeyExW(root, &path, None, KEY_READ, &mut hkey) };
    (r == ERROR_SUCCESS).then_some(Key(hkey))
}

/// DriveFS data folders that exist, and whether Google Drive looks installed at all.
fn data_dirs() -> (Vec<PathBuf>, bool) {
    let mut dirs = Vec::new();
    let user_key = open_key(HKEY_CURRENT_USER, r"Software\Google\DriveFS");
    let installed_by_registry = user_key.is_some();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("Google").join("DriveFS"));
    }
    let policy_key = open_key(HKEY_LOCAL_MACHINE, r"SOFTWARE\Policies\Google\DriveFS");
    for key in [user_key, policy_key].into_iter().flatten() {
        if let Ok(Some(p)) = reg_string(&key, None, "ContentCachePath") {
            dirs.push(p.clone());
            dirs.push(p.join("DriveFS"));
        }
    }
    // Keep folders that exist, and (fail-safe) those whose existence cannot be checked: reading
    // them then fails and warns.
    dirs.retain(|d| match std::fs::metadata(d) {
        Ok(m) => m.is_dir(),
        Err(e) => !super::is_not_found(&e),
    });
    dirs.sort();
    dirs.dedup();
    let installed = installed_by_registry || !dirs.is_empty();
    (dirs, installed)
}

/// An absolute local path (`X:\…`, also `\\?\X:\…`) from a settings value.
pub(crate) fn local_path(value: &str) -> Option<PathBuf> {
    let v = value.trim().trim_end_matches('\0');
    let v = v.strip_prefix(r"\\?\").unwrap_or(v);
    let b = v.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        Some(PathBuf::from(v.replace('/', "\\")))
    } else {
        None
    }
}

/// Candidate sync folders from the text cells of a settings database (see the module docs).
pub(crate) fn mirror_candidates(cells: &[(String, String)]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = cells
        .iter()
        .filter(|(col, _)| col.to_ascii_lowercase().contains("path"))
        .filter_map(|(_, v)| local_path(v))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `true` if the settings mention a local folder outside the DriveFS data folders in a column
/// that [`mirror_candidates`] does not read: mirroring may be configured under a schema this
/// version does not understand.
pub(crate) fn unrecognized_local_paths(cells: &[(String, String)], data_dirs: &[PathBuf]) -> bool {
    cells
        .iter()
        .filter(|(col, _)| !col.to_ascii_lowercase().contains("path"))
        .filter_map(|(_, v)| local_path(v))
        .any(|p| !data_dirs.iter().any(|d| within(&p, d)))
}

/// `true` if `p` lies in `dir` (case-insensitive, component-wise).
fn within(p: &Path, dir: &Path) -> bool {
    let lower = |x: &Path| x.to_string_lossy().to_lowercase();
    let (p, d) = (lower(p), lower(dir));
    let d = d.trim_end_matches('\\');
    p == d || p.starts_with(&format!("{d}\\"))
}

/// Letters of cloud virtual drives (`G:\`), which must not even be touched by `is_dir`.
fn virtual_drive_roots() -> Vec<String> {
    use ods_core::volume::VolumeProvider;
    crate::volume::WinVolumeProvider
        .list()
        .unwrap_or_default()
        .into_iter()
        .filter(|v| v.cloud_drive.is_some())
        .map(|v| v.mount_path)
        .collect()
}

/// Adds Google Drive mirroring folders (unregistered sync folders) to `d`.
pub(super) fn mirror_roots(d: &mut SyncRootDiscovery) {
    let src = SyncRootSource::GoogleDriveMirror;
    let (dirs, installed) = data_dirs();
    if !installed {
        return;
    }
    if dirs.is_empty() {
        // Registry keys without a data folder (e.g. left by an uninstall): nothing to protect.
        tracing::debug!("Google Drive registry settings found but no data folder; skipped");
        return;
    }
    let virtual_drives = virtual_drive_roots();
    let mut dbs = Vec::new();
    for dir in &dirs {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in rd.flatten() {
            let db = e.path().join(SETTINGS_DB);
            if e.file_type().is_ok_and(|t| t.is_dir()) && db.is_file() {
                dbs.push(db);
            }
        }
    }
    if dbs.is_empty() {
        warn(
            d,
            src,
            "Google Drive is installed but its sync settings were not found; mirrored folders may be missed".into(),
        );
        return;
    }
    for db in dbs {
        if std::fs::metadata(&db).is_ok_and(|m| m.len() > MAX_DB_BYTES) {
            warn(d, src, format!("{} is too large to read", db.display()));
            continue;
        }
        let cells = match super::sqlite::read_text_cells(&db, MAX_ROWS) {
            Ok(c) => c,
            Err(e) => {
                warn(d, src, format!("cannot read {}: {e}", db.display()));
                continue;
            }
        };
        let candidates = mirror_candidates(&cells);
        if candidates.is_empty() && unrecognized_local_paths(&cells, &dirs) {
            warn(
                d,
                src,
                format!(
                    "{} mentions local folders but none was recognized as a sync folder; mirrored folders may be missed",
                    db.display()
                ),
            );
        }
        for p in candidates {
            if dirs.iter().any(|dir| within(&p, dir)) {
                continue;
            }
            let on_virtual = virtual_drives
                .iter()
                .any(|r| within(&p, Path::new(r.as_str())));
            if on_virtual {
                continue;
            }
            match std::fs::metadata(&p) {
                // A stale entry: the folder is gone.
                Err(e) if super::is_not_found(&e) => continue,
                Ok(m) if !m.is_dir() => continue,
                // A folder, or unknown (`add_root` warns if it cannot be resolved).
                _ => {}
            }
            let name = p.file_name().map_or_else(
                || "Google Drive".to_owned(),
                |n| n.to_string_lossy().into_owned(),
            );
            add_root(d, &p, GOOGLE_DRIVE, &name, false, src);
        }
    }
}

/// Size of the DriveFS data folders (streaming cache) and the virtual drive letters.
pub(super) fn cache_info(out: &mut CloudCaches) {
    let (dirs, installed) = data_dirs();
    let virtual_drives = virtual_drive_roots();
    if !installed && virtual_drives.is_empty() {
        return;
    }
    if dirs.is_empty() {
        out.caches.push(CloudCacheInfo {
            service: CloudService::GoogleDrive,
            path: String::new(),
            bytes: None,
            files: 0,
            partial: false,
            virtual_drives,
        });
        return;
    }
    for (i, dir) in dirs.iter().enumerate() {
        let (bytes, files, partial) = folder_size(dir, MAX_CACHE_ENTRIES);
        out.caches.push(CloudCacheInfo {
            service: CloudService::GoogleDrive,
            path: dir.display().to_string(),
            bytes: Some(bytes),
            files,
            partial,
            virtual_drives: if i == 0 {
                virtual_drives.clone()
            } else {
                Vec::new()
            },
        });
    }
}

/// Logical bytes and files below `dir` (no links followed, no placeholders entered; reads
/// directory listings only). Stops after `max_entries` entries (`partial`).
pub(crate) fn folder_size(dir: &Path, max_entries: u64) -> (u64, u64, bool) {
    let skip = FileAttrs::REPARSE_POINT
        | FileAttrs::RECALL_ON_OPEN
        | FileAttrs::RECALL_ON_DATA_ACCESS
        | FileAttrs::OFFLINE;
    let (mut bytes, mut files, mut seen) = (0u64, 0u64, 0u64);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            seen += 1;
            if seen > max_entries {
                return (bytes, files, true);
            }
            // `DirEntry::metadata` comes from the listing and does not follow links.
            let Ok(m) = e.metadata() else {
                continue;
            };
            if FileAttrs(m.file_attributes()).intersects(skip) {
                continue;
            }
            if m.is_dir() {
                stack.push(e.path());
            } else {
                bytes = bytes.saturating_add(m.file_size());
                files += 1;
            }
        }
    }
    (bytes, files, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_paths() {
        assert_eq!(
            local_path(r"C:\Users\Me\My Drive"),
            Some(PathBuf::from(r"C:\Users\Me\My Drive"))
        );
        assert_eq!(
            local_path(r"\\?\D:\Mirror"),
            Some(PathBuf::from(r"D:\Mirror"))
        );
        assert_eq!(
            local_path("D:/Mirror/x"),
            Some(PathBuf::from(r"D:\Mirror\x"))
        );
        assert_eq!(local_path("G"), None);
        assert_eq!(local_path(r"\\server\share"), None);
        assert_eq!(local_path("My Drive"), None);
        assert_eq!(local_path("C:"), None);
    }

    #[test]
    fn candidates_only_from_path_columns() {
        let cells = vec![
            ("root_path".to_owned(), r"C:\A".to_owned()),
            ("last_seen_absolute_path".to_owned(), r"C:\A".to_owned()),
            ("title".to_owned(), r"C:\NotAPathColumn".to_owned()),
            ("PATH".to_owned(), "relative".to_owned()),
            ("mount_path".to_owned(), r"D:\B".to_owned()),
        ];
        assert_eq!(
            mirror_candidates(&cells),
            [PathBuf::from(r"C:\A"), PathBuf::from(r"D:\B")]
        );
    }

    #[test]
    fn local_paths_outside_path_columns_are_noticed() {
        let data = vec![PathBuf::from(r"C:\Users\Me\AppData\Local\Google\DriveFS")];
        let cache = vec![(
            "value".to_owned(),
            r"C:\Users\Me\AppData\Local\Google\DriveFS\cache".to_owned(),
        )];
        assert!(!unrecognized_local_paths(&cache, &data));
        let mirror = vec![("root_location".to_owned(), r"D:\Photos".to_owned())];
        assert!(unrecognized_local_paths(&mirror, &data));
        assert!(mirror_candidates(&mirror).is_empty());
        let recognized = vec![("root_path".to_owned(), r"D:\Photos".to_owned())];
        assert!(!unrecognized_local_paths(&recognized, &data));
        assert!(!unrecognized_local_paths(
            &[("title".into(), "x".into())],
            &data
        ));
    }

    #[test]
    fn within_dirs() {
        assert!(within(
            Path::new(r"C:\X\DriveFS\a"),
            Path::new(r"c:\x\drivefs")
        ));
        assert!(within(
            Path::new(r"C:\X\DriveFS"),
            Path::new(r"C:\X\DriveFS\")
        ));
        assert!(!within(
            Path::new(r"C:\X\DriveFSx"),
            Path::new(r"C:\X\DriveFS")
        ));
        assert!(within(Path::new(r"G:\My Drive"), Path::new(r"G:\")));
    }

    #[test]
    fn folder_size_counts_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("a"), [0u8; 10]).unwrap();
        std::fs::write(dir.path().join("sub").join("b"), [0u8; 5]).unwrap();
        assert_eq!(folder_size(dir.path(), 100), (15, 2, false));
        assert!(folder_size(dir.path(), 1).2);
    }

    #[test]
    fn discovery_does_not_fail() {
        // Read-only on this machine: registry, the DriveFS folder if any.
        let mut d = SyncRootDiscovery::default();
        mirror_roots(&mut d);
        assert!(d.roots.iter().all(|r| !r.registered));
        let mut c = CloudCaches::default();
        cache_info(&mut c);
    }
}
