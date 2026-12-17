//! Settings persistence: `%APPDATA%\OpenDiskSaver\settings.json` (spec 13).
//!
//! The directory is injected so tests can use a temp dir. Writes are atomic (temp file,
//! flush, rename). A file that cannot be parsed is renamed to `settings.json.bak-<unix ts>`
//! and defaults are used; logs never contain paths.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use ods_core::settings::Settings;
use serde::Serialize;
use tauri::State;
use ts_rs::TS;

use crate::scan_service::ErrorPayload;

const FILE_NAME: &str = "settings.json";

/// Default settings directory for the current platform.
pub fn default_settings_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("OpenDiskSaver")
    }
    #[cfg(target_os = "macos")]
    {
        match std::env::var_os("HOME") {
            Some(h) => PathBuf::from(h).join("Library/Application Support/OpenDiskSaver"),
            None => std::env::temp_dir().join("OpenDiskSaver"),
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(std::env::temp_dir);
        base.join("opendisksaver")
    }
}

/// Whether the effective dry-run is forced on regardless of the setting. Until the cloud
/// features (M4) are done, release builds never change files (plan M3 risk).
///
/// TODO(M4, M4-05): lift this only once sync-folder discovery is complete for every
/// provider the spec names (§9.5: Google Drive mirroring via M4-05, legacy Dropbox, …).
/// Until then a sync folder that discovery misses is not protected: its files may be
/// classified and recycled like local files. Execution already refuses to run when discovery
/// reported a warning (`ExecuteError::SyncDiscoveryIncomplete`), but a provider discovery
/// does not know at all produces no warning.
pub fn dry_run_forced() -> bool {
    !cfg!(debug_assertions)
}

/// What `get_settings` / `update_settings` return.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SettingsView {
    /// The stored settings (the user's dry-run choice is kept even when forced).
    pub settings: Settings,
    /// Dry-run is forced on by this build; the toggle must be shown disabled.
    pub dry_run_forced: bool,
    /// What actually applies: `dry_run_forced || settings.dry_run`.
    pub effective_dry_run: bool,
}

impl SettingsView {
    fn new(settings: Settings) -> Self {
        let forced = dry_run_forced();
        Self {
            effective_dry_run: forced || settings.dry_run,
            dry_run_forced: forced,
            settings,
        }
    }
}

/// The settings held in memory, backed by one file.
pub struct SettingsStore {
    path: PathBuf,
    current: Mutex<Settings>,
}

impl SettingsStore {
    /// Loads the settings from `dir`, recovering from a missing or corrupt file.
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        let settings = match std::fs::read_to_string(&path) {
            Ok(text) => match Settings::from_json_str(&text) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("settings file is corrupt ({e}); using defaults");
                    backup_corrupt(&path);
                    Settings::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(e) => {
                tracing::warn!("settings file could not be read ({:?})", e.kind());
                Settings::default()
            }
        };
        Self {
            path,
            current: Mutex::new(settings),
        }
    }

    /// The current settings.
    pub fn get(&self) -> Settings {
        self.current.lock().expect("settings lock").clone()
    }

    /// Sanitizes, persists and adopts `new`; returns what was stored. On a write error the
    /// in-memory settings are unchanged.
    pub fn update(&self, mut new: Settings) -> std::io::Result<Settings> {
        new.sanitize();
        write_atomic(&self.path, new.to_json_string().as_bytes())?;
        *self.current.lock().expect("settings lock") = new.clone();
        Ok(new)
    }
}

#[tauri::command]
pub fn get_settings(store: State<'_, SettingsStore>) -> SettingsView {
    SettingsView::new(store.get())
}

#[tauri::command]
pub fn get_default_settings() -> SettingsView {
    SettingsView::new(Settings::default())
}

/// Validates (clamps) and saves; returns what was stored.
#[tauri::command]
pub fn update_settings(
    store: State<'_, SettingsStore>,
    settings: Settings,
) -> Result<SettingsView, ErrorPayload> {
    store.update(settings).map(SettingsView::new).map_err(|e| {
        tracing::warn!("saving settings failed ({:?})", e.kind());
        ErrorPayload::new("settings.saveFailed", serde_json::json!({}))
    })
}

fn backup_corrupt(path: &Path) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".bak-{ts}"));
    if std::fs::rename(path, path.with_file_name(name)).is_err() {
        tracing::warn!("could not back up the corrupt settings file");
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        // Replaces an existing file on Windows and Unix.
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use ods_core::settings::LanguageSetting;

    fn backups(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("settings.json.bak-"))
            .collect()
    }

    #[test]
    fn missing_file_gives_defaults_without_creating_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(dir.path());
        assert_eq!(store.get(), Settings::default());
        assert!(!dir.path().join(FILE_NAME).exists());
    }

    #[test]
    fn update_persists_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(&dir.path().join("sub"));
        let mut s = Settings {
            language: LanguageSetting::Ja,
            ..Settings::default()
        };
        s.bulk.count = 5;
        store.update(s.clone()).unwrap();
        assert_eq!(SettingsStore::load(&dir.path().join("sub")).get(), s);
        assert_eq!(store.get(), s);
    }

    #[test]
    fn update_sanitizes() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(dir.path());
        let mut s = Settings::default();
        s.bulk.count = 0;
        assert_eq!(store.update(s).unwrap().bulk.count, 1);
        assert_eq!(SettingsStore::load(dir.path()).get().bulk.count, 1);
    }

    #[test]
    fn corrupt_file_is_backed_up_and_defaults_used() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE_NAME), "{ broken").unwrap();
        let store = SettingsStore::load(dir.path());
        assert_eq!(store.get(), Settings::default());
        assert!(!dir.path().join(FILE_NAME).exists());
        let found = backups(dir.path());
        assert_eq!(found.len(), 1);
        assert_eq!(
            std::fs::read_to_string(dir.path().join(&found[0])).unwrap(),
            "{ broken"
        );
        // A later save works normally.
        store.update(Settings::default()).unwrap();
        assert!(dir.path().join(FILE_NAME).exists());
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        write_atomic(&path, b"one").unwrap();
        write_atomic(&path, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn failed_write_keeps_the_old_settings() {
        let dir = tempfile::tempdir().unwrap();
        let store = SettingsStore::load(dir.path());
        // A directory in the file's place makes the rename fail.
        std::fs::create_dir(dir.path().join(FILE_NAME)).unwrap();
        let s = Settings {
            dry_run: true,
            ..Settings::default()
        };
        assert!(store.update(s).is_err());
        assert!(!store.get().dry_run);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}
