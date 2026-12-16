//! Exposing cloud placeholders to this process (spec §6.3).
//!
//! By default Windows hides Cloud Files placeholders from processes other than the sync
//! engine: they look like ordinary files and their `IO_REPARSE_TAG_CLOUD_*` tags are not
//! reported. `RtlSetProcessPlaceholderCompatibilityMode(PHCM_EXPOSE_PLACEHOLDERS)` makes the
//! tags visible so the traversal decision can see them. The function lives in ntdll and is
//! resolved dynamically (it is not in the import libraries of every SDK).

use std::sync::OnceLock;

use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::core::{s, w};

/// `PHCM_EXPOSE_PLACEHOLDERS`.
const PHCM_EXPOSE_PLACEHOLDERS: i8 = 2;

type SetModeFn = unsafe extern "system" fn(mode: i8) -> i8;

static EXPOSED: OnceLock<bool> = OnceLock::new();

/// Sets the process placeholder compatibility mode to `PHCM_EXPOSE_PLACEHOLDERS` (once per
/// process; later calls return the cached result). Failure is logged and otherwise ignored.
pub fn expose_placeholders() -> bool {
    *EXPOSED.get_or_init(|| {
        let ok = set_mode();
        if ok {
            tracing::debug!("placeholder compatibility mode set to PHCM_EXPOSE_PLACEHOLDERS");
        } else {
            tracing::warn!(
                "could not set PHCM_EXPOSE_PLACEHOLDERS; cloud placeholders may look like plain files"
            );
        }
        ok
    })
}

fn set_mode() -> bool {
    // SAFETY: ntdll is always loaded; the name is a static NUL-terminated wide string.
    let Ok(ntdll) = (unsafe { GetModuleHandleW(w!("ntdll.dll")) }) else {
        return false;
    };
    // SAFETY: `ntdll` is a valid module handle; the name is a static NUL-terminated string.
    let Some(proc) =
        (unsafe { GetProcAddress(ntdll, s!("RtlSetProcessPlaceholderCompatibilityMode")) })
    else {
        return false;
    };
    // SAFETY: the documented signature is `CHAR RtlSetProcessPlaceholderCompatibilityMode(CHAR)`
    // with the default (`system`) calling convention; transmuting between fn pointer types of
    // the same ABI is sound.
    let f: SetModeFn =
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, SetModeFn>(proc) };
    // SAFETY: `f` points to the ntdll export with the signature above.
    let prev = unsafe { f(PHCM_EXPOSE_PLACEHOLDERS) };
    // Returns the previous mode (>= 0) or PHCM_ERROR_INVALID_PARAMETER / PHCM_ERROR_NO_TEB (< 0).
    prev >= 0
}
