//! System locations the denylist is built from (filled by the platform layer).

use crate::canon::CanonicalPath;

/// Canonical paths of the Windows system locations used by the denylist (§7.2) and by rule
/// variable expansion. Filled by `ods_win::canon::system_locations`; plain data so that tests
/// and other platforms can build it.
///
/// `None` means the location could not be determined. The denylist treats unknown locations
/// fail-safe (see [`Denylist`](super::Denylist)); [`SystemLocations::default`] (everything
/// unknown) denies every path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemLocations {
    /// `FOLDERID_Windows` (`%SystemRoot%`). Its volume is the boot volume.
    pub windows: Option<CanonicalPath>,
    /// `FOLDERID_ProgramFiles`.
    pub program_files: Option<CanonicalPath>,
    /// `FOLDERID_ProgramFilesX86` (the same as `program_files` on 32-bit systems).
    pub program_files_x86: Option<CanonicalPath>,
    /// Further program folders that are protected when present but not required: e.g.
    /// `FOLDERID_ProgramFilesCommon` / `CommonX86` when relocated outside Program Files, and
    /// `Program Files (Arm)` on Arm64.
    pub additional_program_files: Vec<CanonicalPath>,
    /// `FOLDERID_ProgramData`.
    pub program_data: Option<CanonicalPath>,
    /// `FOLDERID_UserProfiles` (the folder holding the profiles, e.g. `C:\Users`).
    pub user_profiles_root: Option<CanonicalPath>,
    /// `FOLDERID_Profile` of the logged-on user running the app.
    pub current_profile: Option<CanonicalPath>,
    /// Profile folders of all other accounts from the registry `ProfileList` (current user's
    /// SID excluded). `None` if the list could not be read.
    pub other_profiles: Option<Vec<CanonicalPath>>,
    /// `FOLDERID_LocalAppData` of the current user (rule variable `LOCALAPPDATA`).
    pub local_app_data: Option<CanonicalPath>,
    /// `FOLDERID_RoamingAppData` of the current user (rule variable `APPDATA`).
    pub roaming_app_data: Option<CanonicalPath>,
    /// The current user's temporary folder (`GetTempPath2W`, rule variable `TEMP`).
    pub user_temp: Option<CanonicalPath>,
}

impl SystemLocations {
    /// Volume key of the boot volume (the one holding `%SystemRoot%`), if known.
    pub fn boot_volume(&self) -> Option<&str> {
        self.windows.as_ref().map(CanonicalPath::volume)
    }
}
