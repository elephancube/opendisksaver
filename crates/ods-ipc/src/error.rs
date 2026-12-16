//! Error type shared by every layer of the protocol.

use std::io;

/// Everything that can go wrong while talking to the peer.
///
/// Any error is fatal for the connection: callers must drop the pipe and must
/// not try to resynchronize, because the byte stream position is unknown.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProtocolError {
    /// The transport failed.
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// A frame header announced more bytes than the receiver accepts. Raised
    /// before any payload byte is read or allocated.
    #[error("frame length {len} exceeds the limit of {max} bytes")]
    FrameTooLarge {
        /// Announced (or attempted) payload length.
        len: usize,
        /// Receiver's limit.
        max: usize,
    },
    /// A frame header announced a zero-length payload.
    #[error("empty frame")]
    EmptyFrame,
    /// The peer closed the connection in the middle of a frame.
    #[error("connection closed mid-frame ({got} of {expected} bytes)")]
    Truncated {
        /// Bytes the current part (header or payload) should have had.
        expected: usize,
        /// Bytes actually received.
        got: usize,
    },
    /// The peer closed the connection cleanly where a message was required.
    #[error("connection closed by peer")]
    ConnectionClosed,
    /// The payload is not a valid encoding of the expected message type.
    #[error("malformed message: {0}")]
    Decode(postcard::Error),
    /// Encoding an outgoing message failed.
    #[error("failed to encode message: {0}")]
    Encode(postcard::Error),
    /// The payload decoded successfully but bytes were left over.
    #[error("{0} trailing bytes after message")]
    TrailingBytes(usize),
    /// The peer does not speak this protocol at all.
    #[error("peer is not an OpenDiskSaver MFT endpoint (bad magic)")]
    BadMagic,
    /// Both sides speak this protocol, but different versions of it.
    #[error("protocol version mismatch: local {local}, remote {remote}")]
    VersionMismatch {
        /// Version of this build.
        local: u32,
        /// Version announced by the peer.
        remote: u32,
    },
    /// The handshake nonce does not match the expected one.
    #[error("handshake nonce mismatch")]
    NonceMismatch,
    /// A well-formed message arrived in a state where it is not allowed.
    #[error("unexpected {got} message while {state}")]
    UnexpectedMessage {
        /// Protocol state of the receiver.
        state: &'static str,
        /// Kind of the offending message.
        got: &'static str,
    },
    /// A field holds a value outside its allowed domain.
    #[error("invalid {field}: {reason}")]
    InvalidField {
        /// Field name.
        field: &'static str,
        /// What is wrong with it.
        reason: &'static str,
    },
    /// A count or size cap was exceeded.
    #[error("{what} limit exceeded")]
    LimitExceeded {
        /// The cap that was hit.
        what: &'static str,
    },
}

/// Short alias used throughout the crate.
pub type Result<T, E = ProtocolError> = std::result::Result<T, E>;
