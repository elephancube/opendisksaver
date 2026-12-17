//! Sync-folder discovery on Windows (plans M3-04, M4-01, M4-05; spec §9.1, §9.4, §9.5).
//!
//! Sources, all read-only and in the user's (non-elevated) process:
//!
//! - **Cloud Files sync roots** (registered): first
//!   `StorageProviderSyncRootManager::GetCurrentSyncRoots()` (WinRT; works from a non-packaged
//!   exe, M2-07), and when that fails (or an entry cannot be read) also the registry key
//!   `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager\<id>` with
//!   the value named after the current user's SID under `UserSyncRoots`. The service is the
//!   prefix of `<id>` before `!` (`OneDrive!S-1-5-…!Personal|…`, `Dropbox!…`; the `ProviderId`
//!   of non-packaged callers is all zeros), else the `ProviderName` reported by
//!   `CfGetSyncRootInfoByPath`; the display name is `DisplayNameResource` unless it is an
//!   indirect `@…` resource string.
//! - **OneDrive** environment variables `OneDrive`, `OneDriveConsumer`, `OneDriveCommercial`.
//! - **Dropbox** `info.json` in `%APPDATA%\Dropbox` and `%LOCALAPPDATA%\Dropbox`: the `path`
//!   of every account object (`personal`, `business`). Registered (new Cloud Files sync) if
//!   `CfGetSyncRootInfoByPath` knows the folder, otherwise legacy sync = unregistered (§9.4).
//! - **Google Drive** (DriveFS) mirroring folders ([`drivefs`]), always unregistered.
//!
//! A configured folder that does not exist (a stale `OneDrive*` variable, a leftover
//! `info.json` path, a registration whose folder was deleted, a drive that is not present)
//! holds nothing to protect: it is skipped and logged at debug level, without a
//! [`DiscoveryWarning`]. Warnings (which block real actions) are kept for failures that may
//! hide an existing sync folder: access denied, unreadable or unparsable settings, other
//! errors.
//!
//! A folder found only through the environment, `info.json` or DriveFS is **unregistered**
//! (§9.5) unless the same canonical path is also a registered sync root ([`SyncRoots::new`]
//! merges them). Every path is canonicalized with [`canonicalize_target`] (final path), so a
//! sync root registered under a junction (e.g. Dropbox's `Dropbox (Personal)` link) is
//! recorded at the junction's target, where a scan finds its files; when the junction's own
//! path differs it is recorded as well.
//!
//! Nothing is written, no file is opened for data except small settings files outside any
//! sync folder (Dropbox's `info.json`, DriveFS's settings database), and no sync folder is
//! enumerated.
//!
//! [`SyncRoots::new`]: ods_core::cloud::SyncRoots::new

mod drivefs;
mod sqlite;

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use ods_core::cloud::{
    CloudCaches, CloudService, CloudState, DiscoveryWarning, SyncRoot, SyncRootDiscovery,
    SyncRootSource,
};
use windows::Storage::IStorageItem;
use windows::Storage::Provider::StorageProviderSyncRootManager;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::Storage::CloudFilters::{
    CF_SYNC_ROOT_INFO_STANDARD, CF_SYNC_ROOT_STANDARD_INFO, CfGetSyncRootInfoByPath,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegEnumKeyExW, RegOpenKeyExW,
};
use windows::core::{HSTRING, Interface, PCWSTR, PWSTR};

use crate::canon::{Key, canonicalize, canonicalize_target, current_user_sid, lossy, reg_string};

const SYNC_ROOT_MANAGER: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
const ONEDRIVE_VARS: [&str; 3] = ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"];

/// The Windows [`CloudState`]: discovers the current user's sync folders on each call.
#[derive(Debug, Clone, Copy, Default)]
pub struct WinCloudState;

impl CloudState for WinCloudState {
    fn discover_sync_roots(&self) -> SyncRootDiscovery {
        let mut d = SyncRootDiscovery::default();
        if !winrt_roots(&mut d) {
            registered_roots(&mut d);
        }
        onedrive_env_roots(&mut d);
        dropbox_roots(&mut d);
        drivefs::mirror_roots(&mut d);
        d
    }

    fn local_caches(&self) -> CloudCaches {
        let mut c = CloudCaches::default();
        drivefs::cache_info(&mut c);
        c
    }
}

pub(crate) fn warn(d: &mut SyncRootDiscovery, source: SyncRootSource, message: String) {
    tracing::warn!("sync folder discovery ({source:?}): {message}");
    d.warnings.push(DiscoveryWarning { source, message });
}

/// `true` if `e` says that a path (or its drive) does not exist: `ERROR_FILE_NOT_FOUND`,
/// `ERROR_PATH_NOT_FOUND`, `ERROR_INVALID_DRIVE`.
pub(crate) fn is_not_found(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound || matches!(e.raw_os_error(), Some(2 | 3 | 15))
}

/// Adds the folder at `path` (and its junction path, if different) as a sync root. A folder
/// that does not exist is skipped without a warning (nothing to protect, see the
/// [module docs](self)).
pub(crate) fn add_root(
    d: &mut SyncRootDiscovery,
    path: &Path,
    provider: &str,
    display_name: &str,
    registered: bool,
    source: SyncRootSource,
) {
    match std::fs::symlink_metadata(path) {
        Err(e) if is_not_found(&e) => {
            tracing::debug!(
                "sync folder discovery ({source:?}): configured folder does not exist; skipped"
            );
            return;
        }
        // Exists, or cannot be checked (e.g. access denied): resolved below, which warns on
        // failure.
        _ => {}
    }
    let target = match canonicalize_target(path) {
        Ok(p) => p,
        Err(e) => {
            warn(
                d,
                source,
                format!("cannot resolve sync folder {}: {e}", path.display()),
            );
            return;
        }
    };
    let link = canonicalize(path).ok().filter(|l| *l != target);
    for p in std::iter::once(target).chain(link) {
        d.roots.push(SyncRoot {
            path: p,
            display_path: path.display().to_string(),
            provider: provider.to_owned(),
            display_name: display_name.to_owned(),
            registered,
            source,
        });
    }
}

fn open_hklm(path: &str) -> Result<Key, u32> {
    let path = HSTRING::from(path);
    let mut hkey = HKEY::default();
    // SAFETY: valid predefined key and path; `hkey` is a valid out pointer.
    let r = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, &path, None, KEY_READ, &mut hkey) };
    if r == ERROR_SUCCESS {
        Ok(Key(hkey))
    } else {
        Err(r.0)
    }
}

/// Names of the direct subkeys of `key`.
fn subkeys(key: &Key) -> Result<Vec<Vec<u16>>, u32> {
    let mut out = Vec::new();
    let mut name = [0u16; 512];
    for i in 0.. {
        let mut len = name.len() as u32;
        // SAFETY: valid key; `name` is writable for `len` characters; other outputs unused.
        let r = unsafe {
            RegEnumKeyExW(
                key.0,
                i,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            )
        };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r != ERROR_SUCCESS {
            return Err(r.0);
        }
        out.push(name[..len as usize].to_vec());
    }
    Ok(out)
}

/// Fixed part of `CF_SYNC_ROOT_STANDARD_INFO` plus room for the variable identity blob.
const SYNC_ROOT_INFO_BYTES: usize = 8192;
/// `HRESULT_FROM_WIN32(ERROR_MORE_DATA)`: the fixed part was filled, the identity did not fit.
const HR_MORE_DATA: i32 = 0x8007_00EA_u32 as i32;

/// The `ProviderName` of the Cloud Files sync root containing `path`
/// (`CfGetSyncRootInfoByPath`; follows links). `Err` if `path` is in no registered sync root
/// (or cannot be opened).
pub fn sync_root_provider(path: &Path) -> windows::core::Result<String> {
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // u64 elements: aligned for the struct.
    let mut buf = vec![0u64; SYNC_ROOT_INFO_BYTES / 8];
    let mut returned = 0u32;
    // SAFETY: `wide` is NUL-terminated; `buf` is writable for the length passed and aligned
    // for `CF_SYNC_ROOT_STANDARD_INFO`; `returned` is a valid out pointer.
    let r = unsafe {
        CfGetSyncRootInfoByPath(
            PCWSTR(wide.as_ptr()),
            CF_SYNC_ROOT_INFO_STANDARD,
            buf.as_mut_ptr().cast(),
            SYNC_ROOT_INFO_BYTES as u32,
            Some(&mut returned),
        )
    };
    if let Err(e) = r
        && e.code().0 != HR_MORE_DATA
    {
        return Err(e);
    }
    const _: () = assert!(size_of::<CF_SYNC_ROOT_STANDARD_INFO>() <= SYNC_ROOT_INFO_BYTES);
    // SAFETY: the buffer is large enough and aligned (checked above) and was filled by the
    // call; every bit pattern is a valid value of this plain-data struct.
    let info = unsafe { &*buf.as_ptr().cast::<CF_SYNC_ROOT_STANDARD_INFO>() };
    let name = &info.ProviderName;
    let n = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Ok(String::from_utf16_lossy(&name[..n]))
}

/// Service string of a registered root: the id prefix, or the Cloud Files provider name when
/// the prefix is not a known service.
fn provider_for(id: &str, path: &Path) -> String {
    let p = provider_of(id);
    if CloudService::from_provider(p) != CloudService::Other {
        return p.to_owned();
    }
    match sync_root_provider(path) {
        Ok(name) if !name.trim().is_empty() => name,
        _ => p.to_owned(),
    }
}

/// One entry of `GetCurrentSyncRoots()`.
struct WinRtRoot {
    id: String,
    display: String,
    path: PathBuf,
}

/// Lists the current user's sync roots through WinRT. `Err` if the call fails; entries that
/// cannot be read are reported in the second value.
fn list_winrt_roots() -> windows::core::Result<(Vec<WinRtRoot>, Vec<String>)> {
    let v = StorageProviderSyncRootManager::GetCurrentSyncRoots()?;
    let mut roots = Vec::new();
    let mut errors = Vec::new();
    for i in 0..v.Size()? {
        let entry = (|| -> windows::core::Result<WinRtRoot> {
            let info = v.GetAt(i)?;
            let id = info.Id()?.to_string_lossy();
            let display = info
                .DisplayNameResource()
                .map(|s| s.to_string_lossy())
                .unwrap_or_default();
            let path = info
                .Path()?
                .cast::<IStorageItem>()?
                .Path()?
                .to_string_lossy();
            Ok(WinRtRoot {
                id,
                display,
                path: PathBuf::from(path),
            })
        })();
        match entry {
            Ok(r) if !r.path.as_os_str().is_empty() => roots.push(r),
            Ok(r) => errors.push(format!("sync root {} has no folder", r.id)),
            Err(e) => errors.push(format!("cannot read sync root #{i}: {e}")),
        }
    }
    Ok((roots, errors))
}

/// Adds the sync roots from `GetCurrentSyncRoots()`. Returns `false` if the registry must be
/// read as well (the call failed or an entry could not be read).
fn winrt_roots(d: &mut SyncRootDiscovery) -> bool {
    let src = SyncRootSource::CloudFiles;
    // A thread of its own: WinRT runs in the implicit MTA there, whatever COM apartment the
    // caller's thread is in.
    let result = std::thread::spawn(list_winrt_roots).join();
    let (roots, errors) = match result {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => {
            tracing::info!("GetCurrentSyncRoots failed ({e}); reading the registry instead");
            return false;
        }
        Err(_) => {
            tracing::warn!("GetCurrentSyncRoots panicked; reading the registry instead");
            return false;
        }
    };
    for r in &roots {
        let provider = provider_for(&r.id, &r.path);
        let display = display_name_of(Some(r.display.clone()), &provider);
        add_root(d, &r.path, &provider, &display, true, src);
    }
    for e in &errors {
        tracing::info!("{e}; reading the registry as well");
    }
    errors.is_empty()
}

/// Service name of a sync root id: the part before the first `!`.
fn provider_of(id: &str) -> &str {
    id.split('!').next().unwrap_or(id)
}

/// Display name from `DisplayNameResource`; indirect resource strings (`@dll,-id`) are not
/// resolved and fall back to the service name.
fn display_name_of(resource: Option<String>, provider: &str) -> String {
    match resource {
        Some(r) if !r.trim().is_empty() && !r.starts_with('@') => r,
        _ => provider.to_owned(),
    }
}

fn registered_roots(d: &mut SyncRootDiscovery) {
    let src = SyncRootSource::CloudFiles;
    let Some(sid) = current_user_sid() else {
        warn(d, src, "cannot determine the current user's SID".into());
        return;
    };
    let key = match open_hklm(SYNC_ROOT_MANAGER) {
        Ok(k) => k,
        // No sync root was ever registered on this machine.
        Err(e) if e == ERROR_FILE_NOT_FOUND.0 => return,
        Err(e) => {
            warn(
                d,
                src,
                format!("cannot open SyncRootManager: Win32 error {e}"),
            );
            return;
        }
    };
    let names = match subkeys(&key) {
        Ok(n) => n,
        Err(e) => {
            warn(d, src, format!("cannot list sync roots: Win32 error {e}"));
            return;
        }
    };
    for name in names {
        let id = lossy(&name);
        let mut sub: Vec<u16> = name.clone();
        sub.extend(r"\UserSyncRoots".encode_utf16());
        let path = match reg_string(&key, Some(&sub), &sid) {
            Ok(Some(p)) => p,
            // Another user's root, or a registration without folders.
            Ok(None) => continue,
            Err(e) if e == ERROR_FILE_NOT_FOUND.0 => continue,
            Err(e) => {
                warn(
                    d,
                    src,
                    format!("cannot read the folder of sync root {id}: Win32 error {e}"),
                );
                continue;
            }
        };
        let resource = reg_string(&key, Some(&name), "DisplayNameResource")
            .ok()
            .flatten()
            .map(|p| p.to_string_lossy().into_owned());
        let provider = provider_for(&id, &path);
        let display = display_name_of(resource, &provider);
        add_root(d, &path, &provider, &display, true, src);
    }
}

fn onedrive_env_roots(d: &mut SyncRootDiscovery) {
    for var in ONEDRIVE_VARS {
        let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) else {
            continue;
        };
        let path = PathBuf::from(v);
        let name = path.file_name().map_or_else(
            || "OneDrive".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        add_root(
            d,
            &path,
            "OneDrive",
            &name,
            false,
            SyncRootSource::OneDriveEnvironment,
        );
    }
}

/// Folder paths of every account in a Dropbox `info.json` (`{"personal": {"path": …}, …}`).
pub(crate) fn dropbox_paths(text: &str) -> Result<Vec<(String, PathBuf)>, String> {
    let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let obj = v
        .as_object()
        .ok_or_else(|| "info.json is not a JSON object".to_owned())?;
    Ok(obj
        .iter()
        .filter_map(|(account, a)| {
            let p = a.get("path")?.as_str()?;
            (!p.trim().is_empty()).then(|| (account.clone(), PathBuf::from(p)))
        })
        .collect())
}

fn dropbox_roots(d: &mut SyncRootDiscovery) {
    let src = SyncRootSource::DropboxInfo;
    for base in ["APPDATA", "LOCALAPPDATA"] {
        let Some(dir) = std::env::var_os(base) else {
            continue;
        };
        let file = PathBuf::from(dir).join("Dropbox").join("info.json");
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                warn(d, src, format!("cannot read {}: {e}", file.display()));
                continue;
            }
        };
        match dropbox_paths(&text) {
            Ok(paths) => {
                for (account, path) in paths {
                    let name = path.file_name().map_or_else(
                        || format!("Dropbox ({account})"),
                        |n| n.to_string_lossy().into_owned(),
                    );
                    // New Dropbox sync registers the folder with Cloud Files; legacy sync
                    // does not (§9.4) and is never touched (§9.5).
                    let registered = sync_root_provider(&path).is_ok();
                    add_root(d, &path, "Dropbox", &name, registered, src);
                }
            }
            Err(e) => warn(d, src, format!("cannot parse {}: {e}", file.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_and_display_names() {
        assert_eq!(provider_of("OneDrive!S-1-5-21-1!Personal|abc"), "OneDrive");
        assert_eq!(provider_of("Dropbox!S-1!dbid:x"), "Dropbox");
        assert_eq!(provider_of("Weird"), "Weird");
        assert_eq!(
            display_name_of(Some("Dropbox (個人)".into()), "Dropbox"),
            "Dropbox (個人)"
        );
        assert_eq!(
            display_name_of(Some("@C:\\x.dll,-101".into()), "OneDrive"),
            "OneDrive"
        );
        assert_eq!(display_name_of(None, "P"), "P");
    }

    #[test]
    fn placeholder_state_matches_the_real_api() {
        use ods_core::attrs::{FileAttrs, ReparseTag};
        use ods_core::cloud::placeholder_state;
        use windows::Win32::Storage::CloudFilters::CfGetPlaceholderStateFromAttributeTag;
        // Every cloud tag, a few other tags, and attribute sets built from the bits that
        // matter plus some that must not.
        let tags = (0..16u32).map(|n| 0x9000_001A | (n << 12)).chain([
            0,
            0xA000_0003,
            0xA000_000C,
            0x9000_001C,
            0x8000_0017,
            0x9001_001A,
        ]);
        let bits = [
            0x400, 0x40000, 0x400000, 0x80000, 0x100000, 0x1000, 0x10, 0x20, 0x200, 0x800,
        ];
        let mut checked = 0;
        for tag in tags {
            for m in 0u32..(1 << bits.len()) {
                let attrs = bits
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| m & (1 << i) != 0)
                    .fold(0u32, |a, (_, b)| a | b);
                // SAFETY: a pure function of its two integer arguments.
                let real = unsafe { CfGetPlaceholderStateFromAttributeTag(attrs, tag) }.0;
                let ours = placeholder_state(FileAttrs(attrs), ReparseTag(tag)).0;
                assert_eq!(ours, real, "attrs {attrs:#x} tag {tag:#x}");
                checked += 1;
            }
        }
        assert_eq!(checked, 22 * 1024);
    }

    #[test]
    fn plain_folder_is_not_a_sync_root() {
        let dir = tempfile::tempdir().unwrap();
        assert!(sync_root_provider(dir.path()).is_err());
        assert!(sync_root_provider(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn discovery_runs_read_only() {
        // WinRT / registry / environment / settings files of this machine; never fails.
        let d = WinCloudState.discover_sync_roots();
        for r in &d.roots {
            assert!(!r.provider.is_empty());
        }
        let _ = WinCloudState.local_caches();
    }

    #[test]
    fn dropbox_info_json() {
        let text = r#"{"personal": {"path": "C:\\Users\\Me\\Dropbox", "host": 1},
                       "business": {"path": "D:\\Work Dropbox"},
                       "other": {"no_path": true}, "broken": 3}"#;
        let mut p = dropbox_paths(text).unwrap();
        p.sort();
        assert_eq!(
            p,
            [
                ("business".to_owned(), PathBuf::from(r"D:\Work Dropbox")),
                ("personal".to_owned(), PathBuf::from(r"C:\Users\Me\Dropbox")),
            ]
        );
        assert!(dropbox_paths("[1]").is_err());
        assert!(dropbox_paths("not json").is_err());
        assert!(dropbox_paths("{}").unwrap().is_empty());
    }

    #[test]
    fn a_missing_configured_folder_is_skipped_without_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let mut d = SyncRootDiscovery::default();
        for p in [
            dir.path().join("deleted OneDrive"),
            dir.path().join("gone").join("Dropbox"),
        ] {
            add_root(
                &mut d,
                &p,
                "OneDrive",
                "N",
                false,
                SyncRootSource::OneDriveEnvironment,
            );
        }
        // A drive letter that is not present (best effort: skip if every letter exists).
        if let Some(letter) = ('D'..='Z')
            .rev()
            .find(|l| !Path::new(&format!("{l}:\\")).exists())
        {
            let p = PathBuf::from(format!("{letter}:\\Users\\Me\\Dropbox"));
            add_root(
                &mut d,
                &p,
                "Dropbox",
                "N",
                false,
                SyncRootSource::DropboxInfo,
            );
        }
        assert!(d.roots.is_empty());
        assert!(d.warnings.is_empty(), "{:?}", d.warnings);
    }

    #[test]
    fn not_found_errors() {
        let e = std::io::Error::from_raw_os_error(3);
        assert!(is_not_found(&e));
        assert!(is_not_found(&std::io::Error::from_raw_os_error(15)));
        assert!(!is_not_found(&std::io::Error::from_raw_os_error(5)));
        assert!(!is_not_found(&std::io::Error::from_raw_os_error(32)));
    }

    #[test]
    fn add_root_records_junction_and_target() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let mut d = SyncRootDiscovery::default();
        add_root(&mut d, &real, "P", "N", true, SyncRootSource::CloudFiles);
        assert_eq!(d.roots.len(), 1);
        assert!(d.warnings.is_empty());
        assert_eq!(d.roots[0].path, canonicalize(&real).unwrap());
        assert!(d.roots[0].path.rel().ends_with("real"));
    }

    #[test]
    fn add_root_follows_a_junction_root() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("target")).unwrap();
        let ok = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J", "link", "target"])
            .current_dir(dir.path())
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "mklink /J failed");
        let link = dir.path().join("link");
        let mut d = SyncRootDiscovery::default();
        add_root(&mut d, &link, "P", "N", false, SyncRootSource::DropboxInfo);
        let paths: Vec<_> = d.roots.iter().map(|r| r.path.clone()).collect();
        assert_eq!(
            paths,
            [
                canonicalize(&dir.path().join("target")).unwrap(),
                canonicalize(&link).unwrap()
            ]
        );
        assert_eq!(canonicalize_target(&link).unwrap(), paths[0]);
    }
}
