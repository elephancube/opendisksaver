//! Rule variables (`%LOCALAPPDATA%`, …) on Windows (spec §7.3).
//!
//! Variables resolve to the canonical paths of the [`SystemLocations`] gathered for the
//! denylist (Known Folders and `GetTempPath2W`, already canonical), never to raw environment
//! strings: a rule is anchored at exactly the folder the denylist reasons about. A variable
//! whose location is unknown resolves to `None`, which disables the rule (never widens it).
//! Drive letters are canonicalized on demand.

use std::collections::HashMap;
use std::path::Path;

use ods_core::canon::CanonicalPath;
use ods_core::denylist::SystemLocations;
use ods_core::rules::PathVars;

use crate::canon::canonicalize;

/// [`PathVars`] backed by [`SystemLocations`].
#[derive(Debug, Clone, Default)]
pub struct WinPathVars {
    vars: HashMap<&'static str, CanonicalPath>,
}

impl WinPathVars {
    /// Variables for these locations (see the module docs for the names).
    pub fn new(loc: &SystemLocations) -> Self {
        let mut vars = HashMap::new();
        let mut put = |names: &[&'static str], p: &Option<CanonicalPath>| {
            if let Some(p) = p {
                for n in names {
                    vars.insert(*n, p.clone());
                }
            }
        };
        put(&["localappdata"], &loc.local_app_data);
        put(&["appdata"], &loc.roaming_app_data);
        put(&["temp", "tmp"], &loc.user_temp);
        put(&["userprofile"], &loc.current_profile);
        put(&["systemroot", "windir"], &loc.windows);
        put(&["programdata", "allusersprofile"], &loc.program_data);
        put(&["programfiles"], &loc.program_files);
        put(&["programfiles(x86)"], &loc.program_files_x86);
        Self { vars }
    }
}

impl PathVars for WinPathVars {
    fn resolve(&self, name: &str) -> Option<CanonicalPath> {
        self.vars.get(name.to_ascii_lowercase().as_str()).cloned()
    }

    fn resolve_drive(&self, letter: char) -> Option<CanonicalPath> {
        if !letter.is_ascii_alphabetic() {
            return None;
        }
        let root = format!("{}:\\", letter.to_ascii_uppercase());
        canonicalize(Path::new(&root)).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(rel: &str) -> CanonicalPath {
        CanonicalPath::new("{c}", rel)
    }

    #[test]
    fn maps_locations_case_insensitively() {
        let loc = SystemLocations {
            windows: Some(c("Windows")),
            local_app_data: Some(c("Users/Me/AppData/Local")),
            user_temp: Some(c("Users/Me/AppData/Local/Temp")),
            ..SystemLocations::default()
        };
        let v = WinPathVars::new(&loc);
        assert_eq!(v.resolve("LOCALAPPDATA"), Some(c("Users/Me/AppData/Local")));
        assert_eq!(v.resolve("windir"), Some(c("Windows")));
        assert_eq!(v.resolve("SystemRoot"), Some(c("Windows")));
        assert_eq!(v.resolve("TMP"), v.resolve("temp"));
        // Unknown locations disable rules.
        assert_eq!(v.resolve("appdata"), None);
        assert_eq!(v.resolve("PATH"), None);
        assert_eq!(v.resolve_drive('1'), None);
    }

    #[test]
    fn real_system_drive_and_builtin_rules() {
        let loc = crate::canon::system_locations();
        let v = WinPathVars::new(&loc);
        let windows = loc.windows.clone().expect("Windows folder");
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
        let letter = drive.chars().next().unwrap();
        assert_eq!(
            v.resolve_drive(letter).map(|p| p.volume().to_owned()),
            Some(windows.volume().to_owned())
        );
        // The bundled rules load and every variable they use resolves on a real system
        // (test paths on other drives depend on the machine and are not checked here).
        let rules = ods_core::rules::RuleSet::builtin_windows(&v).unwrap();
        assert!(!rules.rules().is_empty());
        assert_eq!(rules.disabled(), &[]);
    }
}
