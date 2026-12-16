//! Helper-side batching of records into [`ServerMsg::RecordBatch`] frames.

use std::io::Write;

use crate::error::{ProtocolError, Result};
use crate::frame::MessageWriter;
use crate::msg::{
    MAX_RECORD_WIRE_LEN, MAX_RECORDS_PER_BATCH, MAX_SERVER_FRAME_LEN, RECORD_BATCH_VARIANT,
    ServerMsg, WireRecord,
};

/// Default target payload size of one batch (256 KiB): large enough to
/// amortize per-frame cost, small enough to keep UI-side decode memory low
/// and progress smooth.
pub const DEFAULT_BATCH_TARGET: usize = 256 * 1024;

/// Bytes of the batch header (variant index + record count varints).
const BATCH_HEADER_MAX: usize = 5 + 10;

/// Largest accepted batch target: a full batch plus one worst-case record
/// must still fit into [`MAX_SERVER_FRAME_LEN`].
pub const MAX_BATCH_TARGET: usize = MAX_SERVER_FRAME_LEN - MAX_RECORD_WIRE_LEN - BATCH_HEADER_MAX;

const _: () = assert!(DEFAULT_BATCH_TARGET <= MAX_BATCH_TARGET);

/// Accumulates encoded records and sends a batch whenever adding the next
/// record would exceed the target size, or the batch holds
/// [`MAX_RECORDS_PER_BATCH`] records.
///
/// Records are encoded once, straight into the batch buffer; the batch
/// message is assembled by hand in postcard's wire format (identical to
/// encoding `ServerMsg::RecordBatch`, checked by a test).
#[derive(Debug)]
pub struct BatchWriter {
    body: Vec<u8>,
    scratch: Vec<u8>,
    header: Vec<u8>,
    count: usize,
    target: usize,
    records_sent: u64,
}

impl Default for BatchWriter {
    fn default() -> Self {
        Self::new()
    }
}

impl BatchWriter {
    /// Creates a writer with [`DEFAULT_BATCH_TARGET`].
    pub fn new() -> Self {
        Self::with_target(DEFAULT_BATCH_TARGET)
    }

    /// Creates a writer with a custom target, clamped to
    /// `1..=`[`MAX_BATCH_TARGET`].
    pub fn with_target(target: usize) -> Self {
        Self {
            body: Vec::new(),
            scratch: Vec::new(),
            header: Vec::with_capacity(BATCH_HEADER_MAX),
            count: 0,
            target: target.clamp(1, MAX_BATCH_TARGET),
            records_sent: 0,
        }
    }

    /// Adds a record, sending the pending batch first if needed.
    ///
    /// A record violating the caps (too many names, empty or overlong name)
    /// is rejected with an error and not added; the writer stays usable, so
    /// the helper can count it as a warning and continue.
    pub fn push<W: Write>(
        &mut self,
        record: &WireRecord,
        out: &mut MessageWriter<W, ServerMsg>,
    ) -> Result<()> {
        record.validate()?;
        self.scratch.clear();
        let scratch = std::mem::take(&mut self.scratch);
        self.scratch = postcard::to_extend(record, scratch).map_err(ProtocolError::Encode)?;
        if self.scratch.len() > MAX_RECORD_WIRE_LEN {
            // Unreachable for a validated record; kept as a hard guard.
            return Err(ProtocolError::LimitExceeded {
                what: "record size",
            });
        }
        if self.count > 0 && self.body.len() + self.scratch.len() > self.target {
            self.flush(out)?;
        }
        self.body.extend_from_slice(&self.scratch);
        self.count += 1;
        if self.count >= MAX_RECORDS_PER_BATCH {
            self.flush(out)?;
        }
        Ok(())
    }

    /// Sends the pending batch, if any.
    pub fn flush<W: Write>(&mut self, out: &mut MessageWriter<W, ServerMsg>) -> Result<()> {
        if self.count == 0 {
            return Ok(());
        }
        self.header.clear();
        push_varint(&mut self.header, u64::from(RECORD_BATCH_VARIANT));
        push_varint(&mut self.header, self.count as u64);
        out.send_raw(&[&self.header, &self.body])?;
        self.records_sent += self.count as u64;
        self.count = 0;
        self.body.clear();
        Ok(())
    }

    /// Records sent so far (for [`crate::ScanStats::records_sent`]).
    pub fn records_sent(&self) -> u64 {
        self.records_sent
    }

    /// Records waiting for the next flush.
    pub fn pending(&self) -> usize {
        self.count
    }
}

/// Appends an unsigned LEB128 varint (postcard's integer encoding).
fn push_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}
