//! Process elevation detection (UAC): is the current process running with an elevated token?

use std::mem::size_of;

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// `true` if the current process token is elevated (running as administrator with UAC
/// elevation). Any failure to query the token is treated as "not elevated".
pub fn is_elevated() -> bool {
    let mut token = HANDLE::default();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that needs no cleanup; `token` is a
    // valid out-pointer that receives a token handle on success.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
        return false;
    }
    let mut elevation = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    // SAFETY: `token` is a valid token handle opened with TOKEN_QUERY; the buffer is a
    // `TOKEN_ELEVATION` of exactly the size passed, and `returned` is a valid out-pointer.
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    }
    .is_ok();
    // SAFETY: `token` was opened above and is closed exactly once.
    let _ = unsafe { CloseHandle(token) };
    ok && elevation.TokenIsElevated != 0
}

#[cfg(test)]
mod tests {
    #[test]
    fn query_does_not_panic() {
        // The value depends on how the tests are run; only the call itself is checked.
        let _ = super::is_elevated();
    }
}
