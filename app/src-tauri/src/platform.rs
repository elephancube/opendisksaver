//! Thin OS selection layer: elevation, volume enumeration and the scanner for a volume.

use std::path::Path;
use std::sync::Arc;

use ods_core::model::VolumeInfo;
use ods_core::scan::{ScanError, Scanner};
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

/// Cloud caches outside sync folders (Google Drive streaming cache, §9.4). May walk a cache
/// folder: call off the async workers.
pub fn cloud_caches() -> ods_core::cloud::CloudCaches {
    #[cfg(windows)]
    {
        use ods_core::cloud::CloudState;
        ods_win::cloud::WinCloudState.local_caches()
    }
    #[cfg(not(windows))]
    {
        ods_core::cloud::CloudCaches::default()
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

/// The native handle of `window` as an integer (`HWND`), for parenting the UAC prompt.
pub fn window_handle(window: &tauri::WebviewWindow) -> Option<isize> {
    #[cfg(windows)]
    {
        window.hwnd().ok().map(|h| h.0 as isize)
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

/// The fast scanner (elevated MFT helper) for `volume`, or `None` where it does not exist.
/// `parent_window` is the native window handle the permission prompt attaches to.
pub fn mft_scanner(volume: VolumeInfo, parent_window: Option<isize>) -> Option<Arc<dyn Scanner>> {
    #[cfg(windows)]
    {
        Some(Arc::new(ods_win::mft_scanner::MftScanner::new(
            volume,
            parent_window,
        )))
    }
    #[cfg(not(windows))]
    {
        let _ = (volume, parent_window);
        None
    }
}

/// If `e` means "the fast scan is not possible, use the walk scan instead", the reason code
/// (`uacDeclined`, `helperMissing`, `helperUnsafeLocation`, `helperFailed`, `unsupportedVolume`) shown to the user.
pub fn fallback_reason(e: &ScanError) -> Option<&'static str> {
    #[cfg(windows)]
    {
        ods_win::mft_scanner::MftFailure::from_scan_error(e).map(|f| f.reason_code())
    }
    #[cfg(not(windows))]
    {
        let _ = e;
        None
    }
}
