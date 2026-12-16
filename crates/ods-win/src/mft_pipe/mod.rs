//! Elevated MFT helper transport (spec §4.1): launching `ods-mft-helper.exe`, the secured
//! named pipe between it and the UI, and the helper's scan loop.
//!
//! # Sequence
//!
//! ```text
//! UI (not elevated)                              helper (elevated)
//! HelperArgs::generate: random pipe name + nonce
//!   (BCryptGenRandom), current user SID
//! ShellExecuteExW "runas" (blocks for UAC) ───►  parse args strictly, else exit 2
//!                                                OpenProcess(SYNCHRONIZE, client pid)
//!                                                CreateNamedPipeW (first instance, 1 inst.,
//!                                                  reject remote, DACL = user SID only)
//! CreateFileW retry loop (≤ 30 s; stops early      ConnectNamedPipe (≤ 30 s, or until the
//!   if the helper process exits)                     UI process exits)
//! GetNamedPipeServerProcessId == helper PID      GetNamedPipeClientProcessId == client pid
//! Hello{nonce} ─────────────────────────────►    nonce == command-line nonce (≤ 10 s)
//!            ◄──────────────────────── HelloAck
//! StartScan ────────────────────────────────►    open volume, MftReader::open
//!            ◄──── ScanStarted, RecordBatch*, Progress*, Warning*, Done | Error
//! (Cancel at any time ──────────────────────►    scan stops at the next record/chunk)
//! close pipe ───────────────────────────────►    exits (waits ≤ 10 s for this)
//! ```
//!
//! Reads and writes on both sides have timeouts and can be aborted from another thread
//! (see [`crate::pipe`]). A client disconnect aborts the helper's scan at once.
//!
//! # What the helper may do
//!
//! The helper only opens the requested volume with `GENERIC_READ` ([`RawVolume`]), reads it,
//! and talks over the pipe. It never calls a file-modifying API: the only `WriteFile` it
//! issues targets its own pipe handle, and the only other objects it opens are the pipe and
//! a `SYNCHRONIZE`-only handle to the UI process. All file actions stay in the non-elevated
//! UI process.

mod args;
mod client;
mod server;
mod volume;

pub use args::{ArgsError, HelperArgs, PIPE_ID_LEN, PIPE_PREFIX, is_canonical_sid};
pub use client::{
    ClientConfig, ClientError, HelperLauncher, MftSession, ScanCanceller, default_helper_path,
};
pub use server::{EXIT_BAD_ARGS, ServerConfig, ServerOutcome, map_mft_error, serve};
pub use volume::RawVolume;

/// File name of the helper executable, expected next to the UI executable.
pub const HELPER_EXE_NAME: &str = "ods-mft-helper.exe";

/// Version string the helper reports in the handshake.
pub const HELPER_VERSION: &str = concat!("ods-win ", env!("CARGO_PKG_VERSION"));
