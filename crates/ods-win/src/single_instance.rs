//! Per-user single-instance enforcement (spec §4.1).
//!
//! A named mutex `Local\OpenDiskSaver.{SID}` is created at startup. If it already exists, another
//! instance of the app is running for the same user in the same session.

use std::fmt;

use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL, LocalFree,
};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::{HSTRING, PWSTR};

/// Title of the main window, used to locate an already running instance.
pub const WINDOW_TITLE: &str = "OpenDiskSaver";

const MUTEX_PREFIX: &str = "OpenDiskSaver";

/// Error returned by [`acquire`].
#[derive(Debug)]
pub enum AcquireError {
    /// Another instance already holds the mutex.
    AlreadyRunning,
    /// A Windows API call failed.
    Os(windows::core::Error),
}

impl fmt::Display for AcquireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => f.write_str("another instance is already running"),
            Self::Os(e) => write!(f, "single-instance check failed: {e}"),
        }
    }
}

impl std::error::Error for AcquireError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::AlreadyRunning => None,
            Self::Os(e) => Some(e),
        }
    }
}

impl From<windows::core::Error> for AcquireError {
    fn from(e: windows::core::Error) -> Self {
        Self::Os(e)
    }
}

/// Holds the single-instance mutex; releases it when dropped.
#[derive(Debug)]
pub struct InstanceGuard {
    handle: HANDLE,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        // SAFETY: `handle` is a valid mutex handle returned by `CreateMutexW` and owned
        // exclusively by this guard; it is closed exactly once here.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// Acquires the per-user single-instance mutex `Local\OpenDiskSaver.{SID}`.
pub fn acquire() -> Result<InstanceGuard, AcquireError> {
    let sid = current_user_sid()?;
    acquire_named(&format!("{MUTEX_PREFIX}.{sid}"))
}

/// Acquires a mutex named `Local\{name}`. Exposed for tests that must not collide with a
/// running app instance.
pub fn acquire_named(name: &str) -> Result<InstanceGuard, AcquireError> {
    let full = HSTRING::from(format!("Local\\{name}"));
    // SAFETY: `full` is a valid NUL-terminated wide string that outlives the call; default
    // security attributes are used.
    let handle = unsafe { CreateMutexW(None, false, &full) }?;
    // SAFETY: reads the calling thread's last-error value, set by `CreateMutexW` just above.
    let last = unsafe { GetLastError() };
    let guard = InstanceGuard { handle };
    if last == ERROR_ALREADY_EXISTS {
        // Dropping the guard closes our handle to the existing mutex.
        drop(guard);
        return Err(AcquireError::AlreadyRunning);
    }
    Ok(guard)
}

/// Returns the string SID (e.g. `S-1-5-21-...`) of the user owning the current process token.
pub fn current_user_sid() -> Result<String, windows::core::Error> {
    struct TokenHandle(HANDLE);
    impl Drop for TokenHandle {
        fn drop(&mut self) {
            // SAFETY: the token handle was opened by `OpenProcessToken` and is closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    let mut raw = HANDLE::default();
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle; `raw` is a valid out pointer.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw) }?;
    let token = TokenHandle(raw);

    let mut len = 0u32;
    // SAFETY: size query with no buffer; `len` is a valid out pointer. The call is expected to
    // fail with ERROR_INSUFFICIENT_BUFFER, so its result is ignored and `len` is checked.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut len) };
    if len == 0 {
        return Err(windows::core::Error::from_thread());
    }
    // u64 elements give 8-byte alignment, enough for TOKEN_USER.
    let mut buf = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
    // SAFETY: `buf` is writable, suitably aligned and at least `len` bytes long.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
    }?;
    // SAFETY: on success the buffer starts with a TOKEN_USER whose SID points into `buf`,
    // which stays alive until the SID has been converted below.
    let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };

    let mut sid_str = PWSTR::null();
    // SAFETY: `user.User.Sid` is a valid SID; `sid_str` is a valid out pointer.
    unsafe { ConvertSidToStringSidW(user.User.Sid, &mut sid_str) }?;
    // SAFETY: on success `sid_str` is a NUL-terminated wide string allocated by the system.
    let result = unsafe { sid_str.to_string() };
    // SAFETY: `sid_str` was allocated with `LocalAlloc` by `ConvertSidToStringSidW` and is
    // freed exactly once; it is not used afterwards.
    let _ = unsafe { LocalFree(Some(HLOCAL(sid_str.0.cast()))) };
    result.map_err(|_| windows::core::Error::from_thread())
}

/// Best-effort: brings the existing instance's main window to the foreground.
pub fn focus_existing_window() {
    let title = HSTRING::from(WINDOW_TITLE);
    // SAFETY: `title` is a valid NUL-terminated wide string that outlives the call.
    let Ok(hwnd) = (unsafe { FindWindowW(None, &title) }) else {
        return;
    };
    // SAFETY: `hwnd` was just returned by `FindWindowW`; these calls tolerate a window that
    // has meanwhile been destroyed (they fail harmlessly).
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_name(tag: &str) -> String {
        format!(
            "OpenDiskSaver.test.{tag}.{}.{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        )
    }

    #[test]
    fn second_acquire_reports_already_running() {
        let name = unique_name("second");
        let first = acquire_named(&name).expect("first acquire succeeds");
        let second = acquire_named(&name);
        assert!(matches!(second, Err(AcquireError::AlreadyRunning)));
        drop(second);
        drop(first);
        let again = acquire_named(&name).expect("acquire succeeds after release");
        drop(again);
    }

    #[test]
    fn current_user_sid_looks_like_a_sid() {
        let sid = current_user_sid().expect("sid");
        assert!(sid.starts_with("S-1-"), "unexpected SID: {sid}");
    }
}
