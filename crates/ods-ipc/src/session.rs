//! Handshake and message-order state machines for both ends.

use std::io::{Read, Write};

use crate::error::{ProtocolError, Result};
use crate::frame::{MessageReader, MessageWriter};
use crate::msg::{
    ClientMsg, Hello, HelloAck, MAGIC, Message, Nonce, PROTOCOL_VERSION, ScanStarted, ServerMsg,
    StartScan,
};

/// Compares two nonces without an early exit.
fn nonce_eq(a: &Nonce, b: &Nonce) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn unexpected(state: &'static str, got: &'static str) -> ProtocolError {
    ProtocolError::UnexpectedMessage { state, got }
}

// ---------------------------------------------------------------------------
// Client (UI) side
// ---------------------------------------------------------------------------

/// UI side of the handshake: sends [`Hello`] with `nonce` and waits for a
/// [`HelloAck`] with matching magic, version and nonce echo.
///
/// The transport must already have verified the server process (M2-04);
/// call this with a read timeout in place.
pub fn client_handshake<R: Read, W: Write>(
    reader: &mut MessageReader<R, ServerMsg>,
    writer: &mut MessageWriter<W, ClientMsg>,
    nonce: &Nonce,
) -> Result<HelloAck> {
    writer.send(&ClientMsg::Hello(Hello::new(*nonce)))?;
    let ack = match reader.recv_required()? {
        ServerMsg::HelloAck(ack) => ack,
        other => return Err(unexpected("awaiting HelloAck", other.kind())),
    };
    if ack.magic != MAGIC {
        return Err(ProtocolError::BadMagic);
    }
    if ack.protocol_version != PROTOCOL_VERSION {
        return Err(ProtocolError::VersionMismatch {
            local: PROTOCOL_VERSION,
            remote: ack.protocol_version,
        });
    }
    if !nonce_eq(&ack.nonce, nonce) {
        return Err(ProtocolError::NonceMismatch);
    }
    Ok(ack)
}

/// Sends the scan request (after a successful [`client_handshake`]).
pub fn client_start_scan<W: Write>(
    writer: &mut MessageWriter<W, ClientMsg>,
    request: StartScan,
) -> Result<()> {
    writer.send(&ClientMsg::StartScan(request))
}

/// Caps the UI applies to a scan, independent of what the helper claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClientLimits {
    /// Maximum number of records accepted for one scan. The core indexes
    /// nodes with `u32`, so the default leaves room below `u32::MAX`.
    pub max_records: u64,
}

impl Default for ClientLimits {
    fn default() -> Self {
        Self {
            max_records: u64::from(u32::MAX - 1),
        }
    }
}

/// What the caller should do after [`ScanTracker::on_message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanFlow {
    /// Keep reading.
    Continue,
    /// A terminal message (`Done` or `Error`) arrived; stop reading.
    Finished,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackerState {
    AwaitingStart,
    Streaming,
    Finished,
}

/// Validates the order and consistency of helper messages after the
/// handshake. Feed every received message to [`Self::on_message`] before
/// using it; an error means the helper is broken or hostile and the
/// connection (and the partial scan) must be discarded.
///
/// Expected sequence: `ScanStarted`, then any mix of `RecordBatch`,
/// `Progress` and `Warning`, then exactly one `Done` or `Error`. `Error` is
/// also accepted instead of `ScanStarted`.
#[derive(Debug, Clone)]
pub struct ScanTracker {
    state: TrackerState,
    limits: ClientLimits,
    started: Option<ScanStarted>,
    records_received: u64,
    last_records_read: u64,
    warnings: u64,
}

impl ScanTracker {
    /// Creates a tracker for one scan.
    pub fn new(limits: ClientLimits) -> Self {
        Self {
            state: TrackerState::AwaitingStart,
            limits,
            started: None,
            records_received: 0,
            last_records_read: 0,
            warnings: 0,
        }
    }

    /// Checks `msg` against the protocol state and the limits.
    pub fn on_message(&mut self, msg: &ServerMsg) -> Result<ScanFlow> {
        let state_name = match self.state {
            TrackerState::AwaitingStart => "awaiting ScanStarted",
            TrackerState::Streaming => "streaming records",
            TrackerState::Finished => "finished",
        };
        match (self.state, msg) {
            (TrackerState::AwaitingStart, ServerMsg::ScanStarted(s)) => {
                if s.bytes_per_cluster == 0 || s.bytes_per_record == 0 {
                    return Err(ProtocolError::InvalidField {
                        field: "ScanStarted",
                        reason: "zero cluster or record size",
                    });
                }
                self.started = Some(*s);
                self.state = TrackerState::Streaming;
                Ok(ScanFlow::Continue)
            }
            (TrackerState::AwaitingStart | TrackerState::Streaming, ServerMsg::Error(_)) => {
                self.state = TrackerState::Finished;
                Ok(ScanFlow::Finished)
            }
            (TrackerState::Streaming, ServerMsg::RecordBatch(b)) => {
                let total = self.records_total();
                let n = b.records.len() as u64;
                let received = self.records_received.saturating_add(n);
                if received > self.limits.max_records {
                    return Err(ProtocolError::LimitExceeded {
                        what: "records per scan",
                    });
                }
                if received > total {
                    return Err(ProtocolError::InvalidField {
                        field: "RecordBatch",
                        reason: "more records than MFT slots",
                    });
                }
                self.records_received = received;
                Ok(ScanFlow::Continue)
            }
            (TrackerState::Streaming, ServerMsg::Progress(p)) => {
                if p.records_total != self.records_total()
                    || p.records_read > p.records_total
                    || p.records_read < self.last_records_read
                {
                    return Err(ProtocolError::InvalidField {
                        field: "Progress",
                        reason: "inconsistent counters",
                    });
                }
                self.last_records_read = p.records_read;
                Ok(ScanFlow::Continue)
            }
            (TrackerState::Streaming, ServerMsg::Warning(w)) => {
                self.warnings = self.warnings.saturating_add(w.count);
                Ok(ScanFlow::Continue)
            }
            (TrackerState::Streaming, ServerMsg::Done(stats)) => {
                if stats.records_sent != self.records_received {
                    return Err(ProtocolError::InvalidField {
                        field: "Done",
                        reason: "records_sent does not match records received",
                    });
                }
                self.state = TrackerState::Finished;
                Ok(ScanFlow::Finished)
            }
            (_, other) => Err(unexpected(state_name, other.kind())),
        }
    }

    /// Call when the stream ended cleanly; errors unless a terminal message
    /// was already received.
    pub fn on_eof(&self) -> Result<()> {
        if self.state == TrackerState::Finished {
            Ok(())
        } else {
            Err(ProtocolError::ConnectionClosed)
        }
    }

    /// Volume facts from `ScanStarted`, once received.
    pub fn started(&self) -> Option<&ScanStarted> {
        self.started.as_ref()
    }

    /// Records accepted so far.
    pub fn records_received(&self) -> u64 {
        self.records_received
    }

    /// Sum of all warning counts so far (saturating).
    pub fn warnings(&self) -> u64 {
        self.warnings
    }

    /// Whether a terminal message was received.
    pub fn is_finished(&self) -> bool {
        self.state == TrackerState::Finished
    }

    fn records_total(&self) -> u64 {
        self.started.map_or(0, |s| s.records_total)
    }
}

// ---------------------------------------------------------------------------
// Server (helper) side
// ---------------------------------------------------------------------------

/// Helper side of the handshake.
///
/// Reads [`Hello`]; on a version mismatch it still answers with its own
/// version (so the UI can report the mismatch) and then fails. If
/// `expected_nonce` is given (the nonce the UI passed on the command line)
/// and differs, it fails without answering. On success it echoes the nonce
/// in [`HelloAck`] and returns it.
pub fn server_handshake<R: Read, W: Write>(
    reader: &mut MessageReader<R, ClientMsg>,
    writer: &mut MessageWriter<W, ServerMsg>,
    expected_nonce: Option<&Nonce>,
    helper_version: &str,
) -> Result<Nonce> {
    let hello = match reader.recv_required()? {
        ClientMsg::Hello(h) => h,
        other => return Err(unexpected("awaiting Hello", other.kind())),
    };
    if hello.magic != MAGIC {
        return Err(ProtocolError::BadMagic);
    }
    if let Some(expected) = expected_nonce
        && !nonce_eq(expected, &hello.nonce)
    {
        return Err(ProtocolError::NonceMismatch);
    }
    let version: String = helper_version
        .chars()
        .scan(0usize, |len, c| {
            *len += c.len_utf8();
            (*len <= crate::msg::MAX_HELPER_VERSION_LEN).then_some(c)
        })
        .collect();
    writer.send(&ServerMsg::HelloAck(HelloAck {
        magic: MAGIC,
        protocol_version: PROTOCOL_VERSION,
        helper_version: version,
        nonce: hello.nonce,
    }))?;
    if hello.protocol_version != PROTOCOL_VERSION {
        return Err(ProtocolError::VersionMismatch {
            local: PROTOCOL_VERSION,
            remote: hello.protocol_version,
        });
    }
    Ok(hello.nonce)
}

/// What the UI asked for after the handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRequest {
    /// Scan this volume (already validated).
    Start(StartScan),
    /// The UI cancelled before starting.
    Cancelled,
    /// The UI closed the pipe.
    Disconnected,
}

/// Waits for the scan request after [`server_handshake`].
pub fn server_await_start<R: Read>(
    reader: &mut MessageReader<R, ClientMsg>,
) -> Result<StartRequest> {
    match reader.recv()? {
        None => Ok(StartRequest::Disconnected),
        Some(ClientMsg::StartScan(s)) => Ok(StartRequest::Start(s)),
        Some(ClientMsg::Cancel) => Ok(StartRequest::Cancelled),
        Some(other) => Err(unexpected("awaiting StartScan", other.kind())),
    }
}

/// Control events the helper watches for while scanning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// The UI sent [`ClientMsg::Cancel`].
    Cancel,
    /// The UI closed the pipe; stop and exit.
    Disconnected,
}

/// Blocks until the UI cancels or disconnects (run this on a reader thread
/// while the scan writes records). Any other message is a protocol error,
/// which the helper should also treat as "stop".
pub fn server_next_control<R: Read>(reader: &mut MessageReader<R, ClientMsg>) -> Result<Control> {
    match reader.recv()? {
        None => Ok(Control::Disconnected),
        Some(ClientMsg::Cancel) => Ok(Control::Cancel),
        Some(other) => Err(unexpected("scanning", other.kind())),
    }
}
