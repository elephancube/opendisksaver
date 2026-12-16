//! OS-independent protocol between the elevated MFT helper
//! (`ods-mft-helper.exe`, server) and the non-elevated UI process (client).
//!
//! The API works over any [`std::io::Read`] / [`std::io::Write`]; the named
//! pipe transport lives in `ods-win` / the helper (M2-04).
//!
//! # Wire format
//!
//! A connection is a sequence of frames in each direction:
//!
//! ```text
//! +----------------------+-----------------------------+
//! | len: u32 little-end. | payload: postcard(message)  |
//! +----------------------+-----------------------------+
//! ```
//!
//! `len` is 1..=limit, where the limit is [`MAX_SERVER_FRAME_LEN`] (2 MiB)
//! for helper → UI and [`MAX_CLIENT_FRAME_LEN`] (4 KiB) for UI → helper.
//! A payload must decode to exactly one message with no trailing bytes.
//!
//! # Session
//!
//! ```text
//! UI                                   helper
//!  | Hello{magic, version, nonce}  -->  |   (nonce also given on the cmd line)
//!  |  <-- HelloAck{magic, version, helper_version, nonce echo}
//!  | StartScan{volume, options}    -->  |
//!  |  <-- ScanStarted{serial, cluster, record size, total}
//!  |  <-- RecordBatch / Progress / Warning  (any number, any order)
//!  | Cancel (optional, any time)   -->  |
//!  |  <-- Done{stats} | Error{kind, detail}   (exactly one; then close)
//! ```
//!
//! Use [`client_handshake`] / [`client_start_scan`] / [`ScanTracker`] on the
//! UI side and [`server_handshake`] / [`server_await_start`] /
//! [`server_next_control`] / [`BatchWriter`] on the helper side.
//!
//! # Threat model
//!
//! * The transport (M2-04) authenticates the endpoints: random pipe name,
//!   `FILE_FLAG_FIRST_PIPE_INSTANCE`, DACL limited to the UI user's SID,
//!   `PIPE_REJECT_REMOTE_CLIENTS`, and client/server PID checks. This layer
//!   assumes those checks happened but does **not** trust the peer.
//! * The nonce binds the session to one helper launch: the UI picks 32
//!   random bytes, passes them on the helper's command line and in `Hello`;
//!   the helper rejects a `Hello` whose nonce differs and echoes it in
//!   `HelloAck`, which the UI checks. This catches stale/foreign peers and
//!   mixed-up sessions. It is *not* cryptographic authentication: command
//!   lines are readable by other processes of the same user, so the nonce is
//!   not a secret. Real authentication is the ACL + PID checks.
//! * Version and magic are checked exactly on both sides; the `Hello` /
//!   `HelloAck` layout is frozen so mismatched builds fail clearly.
//! * The UI treats everything from the helper as untrusted: frame length is
//!   checked before reading the payload and the buffer grows only with bytes
//!   actually received; sequence lengths are checked against hard caps
//!   ([`MAX_RECORDS_PER_BATCH`], [`MAX_NAMES_PER_RECORD`],
//!   [`MAX_NAME_UNITS`]) *before* allocation and preallocation is bounded,
//!   so decoding a frame allocates at most a small constant factor of the
//!   frame length: below 16x (measured ~11x for frames of minimal 3-byte
//!   names, each decoding into a 32-byte `WireName` plus a heap buffer, i.e.
//!   ~24 MiB transient for a 2 MiB frame; ~14x for frames of minimal
//!   records, capped at ~3 MiB by [`MAX_RECORDS_PER_BATCH`]). Length
//!   prefixes without backing bytes allocate nothing. Verified by the
//!   `decode_alloc` test with a counting allocator. Strings are capped;
//!   decoding never panics (proptest); [`ScanTracker`] enforces message
//!   order, monotonic progress, `records ≤ MFT slots`, a per-scan record cap
//!   and that `Done.records_sent` matches what arrived.
//! * Numeric record fields (sizes, timestamps, FRNs) are passed through
//!   unchecked: consumers must use saturating arithmetic and must not trust
//!   parent links to form a tree (cycles, dangling parents are possible).
//! * The helper treats the UI as untrusted too: 4 KiB frame limit, strict
//!   message order, and [`VolumeSpec`] restricted to a drive letter or a
//!   volume GUID so the elevated process can only ever open a volume.
//! * Timeouts and cancellation of blocking reads are the transport's job.

#![forbid(unsafe_code)]

mod batch;
mod bounded;
mod error;
mod frame;
mod msg;
mod session;

pub use batch::{BatchWriter, DEFAULT_BATCH_TARGET, MAX_BATCH_TARGET};
pub use error::{ProtocolError, Result};
pub use frame::{FRAME_HEADER_LEN, FrameReader, FrameWriter, MessageReader, MessageWriter};
pub use msg::{
    ClientMsg, ErrorKind, Hello, HelloAck, MAGIC, MAX_CLIENT_FRAME_LEN, MAX_ERROR_DETAIL_LEN,
    MAX_HELPER_VERSION_LEN, MAX_NAME_UNITS, MAX_NAMES_PER_RECORD, MAX_RECORD_WIRE_LEN,
    MAX_RECORDS_PER_BATCH, MAX_SERVER_FRAME_LEN, Message, NONCE_LEN, Nonce, PROTOCOL_VERSION,
    Progress, RecordBatch, RemoteError, ScanOptions, ScanStarted, ScanStats, ServerMsg, StartScan,
    VolumeSpec, Warning, WarningKind, WireName, WireRecord, decode,
};
pub use session::{
    ClientLimits, Control, ScanFlow, ScanTracker, StartRequest, client_handshake,
    client_start_scan, server_await_start, server_handshake, server_next_control,
};

#[cfg(test)]
mod tests;
