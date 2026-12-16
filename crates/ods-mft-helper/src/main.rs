//! Elevated helper (`ods-mft-helper.exe`) that reads the raw `$MFT` of one volume and streams
//! its records to the non-elevated UI over a secured named pipe (spec §4.1).
//!
//! The executable carries a `requireAdministrator` manifest (see `build.rs`) and is started
//! by the UI with `ShellExecuteExW("runas")`. It:
//!
//! 0. restricts DLL loading to System32 and enables the image-load mitigation policy
//!    (together with the static CRT and `/DEPENDENTLOADFLAG` from `build.rs`, nothing is
//!    ever loaded from the helper's own directory);
//! 1. validates its five arguments strictly and exits with code 2 on anything unexpected,
//!    before touching any system object;
//! 2. verifies the UI process named on the command line (creation time, user SID, and that
//!    it runs `opendisksaver.exe` from the helper's own directory), creates the pipe (first
//!    instance only, DACL = the UI user's SID only, medium no-read-up label, no remote
//!    clients), accepts exactly one client whose PID is the UI's, and checks the nonce;
//! 3. opens the requested volume **read-only**, checks that it is a mounted NTFS volume and
//!    streams the `$MFT` entries;
//! 4. exits when the scan is done, on cancel, as soon as the UI disconnects or dies (even
//!    mid-read), or when the watchdog's runtime or no-progress cap expires.
//!
//! It never calls any API that changes files; all of its logic lives in
//! [`ods_win::mft_pipe`], which only opens a volume with `GENERIC_READ` and talks over the
//! pipe. All file-changing actions run in the non-elevated UI process.

// No console window: the helper is launched elevated with nobody to read its output.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use ods_win::mft_pipe::{
        EXIT_BAD_ARGS, HelperArgs, RawVolume, ServerConfig, harden_process, serve,
    };

    // First thing, before anything could load a DLL. A failure leaves the link-time
    // protections (static CRT, System32-only dependent loads) in place, so go on.
    let _ = harden_process();

    let argv: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let Ok(args) = HelperArgs::parse(&argv) else {
        return std::process::ExitCode::from(EXIT_BAD_ARGS);
    };
    // Hard exit on disconnect/watchdog, and only `opendisksaver.exe` next to this binary
    // may connect.
    let outcome = serve(&ServerConfig::for_helper(args), RawVolume::open);
    std::process::ExitCode::from(outcome.exit_code())
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("ods-mft-helper is only available on Windows");
    std::process::ExitCode::FAILURE
}
