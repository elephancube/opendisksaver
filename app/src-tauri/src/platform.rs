//! Thin OS selection layer: elevation, volume enumeration and the scanner for a volume.

use std::path::Path;
use std::sync::Arc;

use ods_core::model::VolumeInfo;
use ods_core::scan::Scanner;
use ods_core::volume::{VolumeEntry, VolumeError, VolumeProvider};

/// `true` if the process runs elevated (always `false` off Windows).
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        ods_win::elevation::is_elevated()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Name of the operating system family (`windows`, `macos`, `linux`).
pub fn os_name() -> &'static str {
    std::env::consts::OS
}

/// Lists the volumes of this machine.
pub fn list_volumes() -> Result<Vec<VolumeEntry>, VolumeError> {
    #[cfg(windows)]
    {
        ods_win::volume::WinVolumeProvider.list()
    }
    #[cfg(not(windows))]
    {
        ods_core::volume::StdVolumeProvider.list()
    }
}

/// The directory-walk scanner for `volume` mounted at `mount`.
pub fn walk_scanner(volume: VolumeInfo, mount: &Path) -> Arc<dyn Scanner> {
    #[cfg(windows)]
    {
        let _ = mount;
        Arc::new(ods_win::walk::WalkScanner::new(volume))
    }
    #[cfg(not(windows))]
    {
        Arc::new(ods_core::scan::StdWalkScanner::for_root(mount).with_volume(volume))
    }
}
