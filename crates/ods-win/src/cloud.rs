//! Sync-folder discovery on Windows (plan M3-04, spec §9.1, §9.5).
//!
//! M3 only needs the folders, not the per-file state (M4). Sources, all read-only and in the
//! user's (non-elevated) process:
//!
//! - **Cloud Files sync roots** (registered): the registry key
//!   `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager\<id>` with the
//!   value named after the current user's SID under `UserSyncRoots` (the folder). The service
//!   is the prefix of `<id>` before `!` (`OneDrive!S-1-5-…!Personal|…`, `Dropbox!…`; spec
//!   §9.1: the `ProviderId` of non-packaged callers is all zeros, so the id prefix is used);
//!   the display name is `DisplayNameResource` unless it is an indirect `@…` resource string.
//!   (`StorageProviderSyncRootManager.GetCurrentSyncRoots()` reads the same registration;
//!   the registry avoids a WinRT dependency in M3.)
//! - **OneDrive** environment variables `OneDrive`, `OneDriveConsumer`, `OneDriveCommercial`.
//! - **Dropbox** `info.json` in `%APPDATA%\Dropbox` and `%LOCALAPPDATA%\Dropbox`: the `path`
//!   of every account object (`personal`, `business`).
//! - Google Drive (DriveFS) mirroring: TODO(M4-05).
//!
//! A folder found only through the environment or `info.json` is **unregistered** (§9.5)
//! unless the same canonical path is also a registered sync root ([`SyncRoots::new`] merges
//! them). Every path is canonicalized with [`canonicalize_target`], so a sync root registered
//! under a junction is recorded at the junction's target, where a scan finds its files; when
//! the junction's own path differs it is recorded as well.
//!
//! Nothing is written, no file is opened for data except Dropbox's `info.json` (a small
//! settings file outside any sync folder), and no sync root folder is enumerated.
//!
//! [`SyncRoots::new`]: ods_core::cloud::SyncRoots::new

use std::path::{Path, PathBuf};

use ods_core::cloud::{CloudState, DiscoveryWarning, SyncRoot, SyncRootDiscovery, SyncRootSource};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RegEnumKeyExW, RegOpenKeyExW,
};
use windows::core::{HSTRING, PWSTR};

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
        registered_roots(&mut d);
        onedrive_env_roots(&mut d);
        dropbox_roots(&mut d);
        // TODO(M4-05): Google Drive (DriveFS) mirroring folders (unregistered, §9.4).
        d
    }
}

fn warn(d: &mut SyncRootDiscovery, source: SyncRootSource, message: String) {
    tracing::warn!("sync folder discovery ({source:?}): {message}");
    d.warnings.push(DiscoveryWarning { source, message });
}

/// Adds the folder at `path` (and its junction path, if different) as a sync root.
fn add_root(
    d: &mut SyncRootDiscovery,
    path: &Path,
    provider: &str,
    display_name: &str,
    registered: bool,
    source: SyncRootSource,
) {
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
        let provider = provider_of(&id).to_owned();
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
                    add_root(d, &path, "Dropbox", &name, false, src);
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
