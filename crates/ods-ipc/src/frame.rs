//! Length-prefixed framing: `u32` little-endian payload length, then the
//! postcard-encoded payload.

use std::io::{self, Read, Write};
use std::marker::PhantomData;

use crate::error::{ProtocolError, Result};
use crate::msg::{Message, decode};

/// Size of the length prefix.
pub const FRAME_HEADER_LEN: usize = 4;

/// Reads frames from a byte stream, reusing one buffer.
#[derive(Debug)]
pub struct FrameReader<R> {
    inner: R,
    buf: Vec<u8>,
    max_len: usize,
}

impl<R: Read> FrameReader<R> {
    /// Creates a reader that rejects payloads longer than `max_len` bytes.
    pub fn new(inner: R, max_len: usize) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            max_len,
        }
    }

    /// Reads the next frame payload.
    ///
    /// Returns `Ok(None)` if the stream ends cleanly on a frame boundary.
    /// A header announcing zero bytes or more than the limit is rejected
    /// before any payload is read; the buffer only grows as payload bytes
    /// actually arrive, so a lying header cannot force a large allocation.
    pub fn read_frame(&mut self) -> Result<Option<&[u8]>> {
        let mut header = [0u8; FRAME_HEADER_LEN];
        let got = read_full(&mut self.inner, &mut header)?;
        if got == 0 {
            return Ok(None);
        }
        if got < FRAME_HEADER_LEN {
            return Err(ProtocolError::Truncated {
                expected: FRAME_HEADER_LEN,
                got,
            });
        }
        let len = u32::from_le_bytes(header) as usize;
        if len == 0 {
            return Err(ProtocolError::EmptyFrame);
        }
        if len > self.max_len {
            return Err(ProtocolError::FrameTooLarge {
                len,
                max: self.max_len,
            });
        }
        self.buf.clear();
        // `len <= max_len`, which fits in memory by construction.
        let got = (&mut self.inner)
            .take(len as u64)
            .read_to_end(&mut self.buf)?;
        if got < len {
            return Err(ProtocolError::Truncated { expected: len, got });
        }
        Ok(Some(&self.buf))
    }

    /// Borrows the underlying stream.
    pub fn get_ref(&self) -> &R {
        &self.inner
    }

    /// Returns the underlying stream.
    pub fn into_inner(self) -> R {
        self.inner
    }
}

/// Reads until `buf` is full or EOF; returns the number of bytes read.
fn read_full<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

/// Writes frames to a byte stream, reusing one buffer. Each frame is passed
/// to the stream in a single `write_all` call, followed by `flush`.
#[derive(Debug)]
pub struct FrameWriter<W> {
    inner: W,
    buf: Vec<u8>,
    max_len: usize,
}

impl<W: Write> FrameWriter<W> {
    /// Creates a writer that refuses payloads longer than `max_len` bytes
    /// (use the receiver's limit so oversized frames fail at the sender).
    pub fn new(inner: W, max_len: usize) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            max_len,
        }
    }

    /// Writes one frame whose payload is the concatenation of `parts`.
    pub fn write_frame(&mut self, parts: &[&[u8]]) -> Result<()> {
        let len: usize = parts.iter().map(|p| p.len()).sum();
        self.buf.clear();
        self.buf.extend_from_slice(&[0; FRAME_HEADER_LEN]);
        for p in parts {
            self.buf.extend_from_slice(p);
        }
        self.finish_frame(len)
    }

    /// Encodes `msg` with postcard and writes it as one frame.
    pub fn write_encoded<T: serde::Serialize + ?Sized>(&mut self, msg: &T) -> Result<()> {
        self.buf.clear();
        self.buf.extend_from_slice(&[0; FRAME_HEADER_LEN]);
        let buf = std::mem::take(&mut self.buf);
        self.buf = postcard::to_extend(msg, buf).map_err(ProtocolError::Encode)?;
        let len = self.buf.len() - FRAME_HEADER_LEN;
        self.finish_frame(len)
    }

    fn finish_frame(&mut self, len: usize) -> Result<()> {
        if len == 0 {
            return Err(ProtocolError::EmptyFrame);
        }
        if len > self.max_len {
            return Err(ProtocolError::FrameTooLarge {
                len,
                max: self.max_len,
            });
        }
        let header = u32::try_from(len)
            .map_err(|_| ProtocolError::FrameTooLarge {
                len,
                max: self.max_len,
            })?
            .to_le_bytes();
        self.buf[..FRAME_HEADER_LEN].copy_from_slice(&header);
        self.inner.write_all(&self.buf)?;
        self.inner.flush()?;
        Ok(())
    }

    /// Borrows the underlying stream.
    pub fn get_ref(&self) -> &W {
        &self.inner
    }

    /// Returns the underlying stream.
    pub fn into_inner(self) -> W {
        self.inner
    }
}

/// Typed reader for messages of type `M` (e.g. the UI uses
/// `MessageReader<_, ServerMsg>`). Enforces `M::MAX_FRAME_LEN`, decodes and
/// validates every message.
#[derive(Debug)]
pub struct MessageReader<R, M> {
    frames: FrameReader<R>,
    _msg: PhantomData<fn() -> M>,
}

impl<R: Read, M: Message> MessageReader<R, M> {
    /// Wraps a byte stream.
    pub fn new(inner: R) -> Self {
        Self {
            frames: FrameReader::new(inner, M::MAX_FRAME_LEN),
            _msg: PhantomData,
        }
    }

    /// Receives the next message, or `Ok(None)` on a clean end of stream.
    pub fn recv(&mut self) -> Result<Option<M>> {
        match self.frames.read_frame()? {
            None => Ok(None),
            Some(payload) => decode::<M>(payload).map(Some),
        }
    }

    /// Receives the next message; a clean end of stream is
    /// [`ProtocolError::ConnectionClosed`].
    pub fn recv_required(&mut self) -> Result<M> {
        self.recv()?.ok_or(ProtocolError::ConnectionClosed)
    }

    /// Returns the underlying stream.
    pub fn into_inner(self) -> R {
        self.frames.into_inner()
    }
}

/// Typed writer for messages of type `M`. Validates every message before
/// sending it, so a sender cannot produce frames the receiver will reject.
#[derive(Debug)]
pub struct MessageWriter<W, M> {
    frames: FrameWriter<W>,
    _msg: PhantomData<fn(M)>,
}

impl<W: Write, M: Message> MessageWriter<W, M> {
    /// Wraps a byte stream.
    pub fn new(inner: W) -> Self {
        Self {
            frames: FrameWriter::new(inner, M::MAX_FRAME_LEN),
            _msg: PhantomData,
        }
    }

    /// Validates, encodes and sends one message.
    pub fn send(&mut self, msg: &M) -> Result<()> {
        msg.validate()?;
        self.frames.write_encoded(msg)
    }

    /// Sends a pre-encoded payload (used by the batch writer).
    pub(crate) fn send_raw(&mut self, parts: &[&[u8]]) -> Result<()> {
        self.frames.write_frame(parts)
    }

    /// Returns the underlying stream.
    pub fn into_inner(self) -> W {
        self.frames.into_inner()
    }
}
