//! Elevated helper (`ods-mft-helper.exe`) that reads the raw `$MFT` of one volume and streams
//! its records to the non-elevated UI over a secured named pipe (spec §4.1).
//!
//! The executable carries a `requireAdministrator` manifest (see `build.rs`) and is started
//! by the UI with `ShellExecuteExW("runas")`. It:
//!
//! 1. validates its four arguments strictly and exits with code 2 on anything unexpected,
//!    before touching any system object;
//! 2. creates the pipe (first instance only, DACL = the UI user's SID only, no remote
//!    clients), accepts exactly one client whose PID is the UI's, and checks the nonce;
//! 3. opens the requested volume **read-only** and streams the `$MFT` entries;
//! 4. exits when the scan is done, on cancel, or as soon as the UI disconnects or dies.
//!
//! It never calls any API that changes files; all of its logic lives in
//! [`ods_win::mft_pipe`], which only opens a volume with `GENERIC_READ` and talks over the
//! pipe. All file-changing actions run in the non-elevated UI process.

// No console window: the helper is launched elevated with nobody to read its output.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    use ods_win::mft_pipe::{EXIT_BAD_ARGS, HelperArgs, RawVolume, ServerConfig, serve};

    let argv: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    let Ok(args) = HelperArgs::parse(&argv) else {
        return std::process::ExitCode::from(EXIT_BAD_ARGS);
    };
    let outcome = serve(&ServerConfig::new(args), RawVolume::open);
    std::process::ExitCode::from(outcome.exit_code())
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("ods-mft-helper is only available on Windows");
    std::process::ExitCode::FAILURE
}
