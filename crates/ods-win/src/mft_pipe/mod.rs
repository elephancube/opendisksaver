//! Elevated MFT helper transport (spec §4.1): launching `ods-mft-helper.exe`, the secured
//! named pipe between it and the UI, and the helper's scan loop.
//!
//! # Sequence
//!
//! ```text
//! UI (not elevated)                              helper (elevated)
//! HelperArgs::generate: random pipe name + nonce
//!   (BCryptGenRandom), current user SID, UI
//!   process creation time
//! verify_helper_location (release): helper file,
//!   its directory and ancestors not modifiable
//!   by the current user
//! ShellExecuteExW "runas", cwd System32 ───────►  harden DLL loading; parse args strictly,
//!   (blocks for UAC)                                else exit 2
//!                                                OpenProcess(client pid): creation time,
//!                                                  user SID and image (opendisksaver.exe
//!                                                  next to the helper) must match
//!                                                CreateNamedPipeW (first instance, 1 inst.,
//!                                                  reject remote, DACL = user SID only,
//!                                                  owner READ_CONTROL only, ME NW+NR label)
//! CreateFileW retry loop (≤ 30 s; stops early      ConnectNamedPipe (≤ 30 s, or until the
//!   if the helper process exits)                     UI process exits)
//! GetNamedPipeServerProcessId == helper PID      GetNamedPipeClientProcessId == client pid
//! Hello{nonce} ─────────────────────────────►    nonce == command-line nonce (≤ 10 s per
//!            ◄──────────────────────── HelloAck    read, ≤ 20 s until StartScan)
//! StartScan ────────────────────────────────►    open volume (disk, NTFS), MftReader::open
//!            ◄──── ScanStarted, RecordBatch*, Progress*, Warning*, Done | Error
//! (Cancel at any time ──────────────────────►    scan stops at the next read/record/chunk)
//! close pipe ───────────────────────────────►    exits (waits ≤ 10 s for this); mid-scan:
//!                                                  exits at once (code 3)
//! ```
//!
//! Reads and writes on both sides have timeouts and can be aborted from another thread
//! (see [`crate::pipe`]). A client disconnect aborts the helper's scan at once, and a
//! watchdog caps the helper's runtime (30 min) and time without progress (2 min).
//!
//! # What the helper may do
//!
//! The helper only opens the requested volume with `GENERIC_READ` ([`RawVolume`]), reads it,
//! and talks over the pipe. It never calls a file-modifying API: the only `WriteFile` it
//! issues targets its own pipe handle, and the only other objects it opens are the pipe and
//! a `SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION` handle to the UI process (plus that
//! process's token for `TOKEN_QUERY`). All file actions stay in the non-elevated
//! UI process.

mod args;
mod client;
mod location;
pub(crate) mod process;
mod server;
mod volume;

pub use args::{ArgsError, HelperArgs, PIPE_ID_LEN, PIPE_PREFIX, is_canonical_sid};
pub use client::{
    ClientConfig, ClientError, HelperLauncher, MftSession, ScanCanceller, default_helper_path,
    verify_helper_location,
};
pub use process::harden_process;
pub use server::{
    EXIT_BAD_ARGS, EXIT_CLIENT_DISCONNECTED, EXIT_WATCHDOG, ServerConfig, ServerOutcome,
    map_mft_error, serve,
};
pub use volume::RawVolume;

/// File name of the helper executable, expected next to the UI executable.
pub const HELPER_EXE_NAME: &str = "ods-mft-helper.exe";

/// File name of the UI executable; the helper only serves this executable from its own
/// directory ([`ServerConfig::for_helper`]).
pub const UI_EXE_NAME: &str = "opendisksaver.exe";

/// Version string the helper reports in the handshake.
pub const HELPER_VERSION: &str = concat!("ods-win ", env!("CARGO_PKG_VERSION"));
