//! Message types exchanged over the pipe.
//!
//! **Wire stability:** the first variant of [`ClientMsg`] (`Hello`) and of
//! [`ServerMsg`] (`HelloAck`) and the layout of [`Hello`] / [`HelloAck`] must
//! never change, so that two different builds can always detect a version
//! mismatch instead of failing with a decode error. Anything else may change
//! freely as long as [`PROTOCOL_VERSION`] is bumped.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::bounded;
use crate::error::{ProtocolError, Result};

/// Version of this protocol. Both sides must match exactly (the helper ships
/// in the same package as the UI, so there is no negotiation).
pub const PROTOCOL_VERSION: u32 = 1;

/// Fixed marker at the start of [`Hello`] and [`HelloAck`].
pub const MAGIC: [u8; 8] = *b"ODS-MFT\0";

/// Length of the handshake nonce in bytes.
pub const NONCE_LEN: usize = 32;

/// Handshake nonce chosen by the UI.
pub type Nonce = [u8; NONCE_LEN];

/// Largest frame the UI accepts from the helper (2 MiB).
///
/// It must hold one batch (target [`crate::DEFAULT_BATCH_TARGET`]) plus one
/// worst-case record ([`MAX_RECORD_WIRE_LEN`], ~777 KiB: 1024 names of 255
/// UTF-16 units). 2 MiB keeps comfortable headroom over that while bounding
/// what a hostile or buggy helper can make the UI buffer and decode.
pub const MAX_SERVER_FRAME_LEN: usize = 2 * 1024 * 1024;

/// Largest frame the helper accepts from the UI (4 KiB). Client messages are
/// tiny; a small limit shrinks the attack surface of the elevated process.
pub const MAX_CLIENT_FRAME_LEN: usize = 4 * 1024;

/// Maximum number of names (hard links) per record. NTFS allows at most 1024
/// hard links per file.
pub const MAX_NAMES_PER_RECORD: usize = 1024;

/// Maximum length of one name in UTF-16 code units (NTFS limit).
pub const MAX_NAME_UNITS: usize = 255;

/// Maximum number of records in one [`ServerMsg::RecordBatch`].
pub const MAX_RECORDS_PER_BATCH: usize = 16 * 1024;

/// Maximum length of [`HelloAck::helper_version`] in bytes.
pub const MAX_HELPER_VERSION_LEN: usize = 64;

/// Maximum length of [`RemoteError::detail`] in bytes.
pub const MAX_ERROR_DETAIL_LEN: usize = 1024;

/// Maximum length of a [`VolumeSpec::Guid`] string (the canonical form is 36).
const GUID_STR_LEN: usize = 36;

/// Upper bound of the postcard encoding of one valid [`WireRecord`].
///
/// Fixed fields: 5 × u64 timestamps/sizes + frn + 2 × ADS u64 (10 bytes each
/// as varints), 4 × u32 (5 bytes each), bool (1), names length (3).
/// Per name: parent (10) + length (2) + 255 units × 3 bytes.
pub const MAX_RECORD_WIRE_LEN: usize =
    8 * 10 + 4 * 5 + 1 + 3 + MAX_NAMES_PER_RECORD * (10 + 2 + MAX_NAME_UNITS * 3);

/// Common behavior of the two message directions.
pub trait Message: Serialize + DeserializeOwned + Sized {
    /// Largest frame the receiver of this message type accepts.
    const MAX_FRAME_LEN: usize;

    /// Checks semantic constraints that serde cannot express. Called on every
    /// decoded message and before every send.
    fn validate(&self) -> Result<()>;

    /// Short name of the variant, for errors and logs.
    fn kind(&self) -> &'static str;
}

// ---------------------------------------------------------------------------
// UI -> helper
// ---------------------------------------------------------------------------

/// Messages sent by the UI (client) to the helper (server).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClientMsg {
    /// First message on the connection. Wire-stable.
    Hello(Hello),
    /// Request to scan one volume. Sent once, after the handshake.
    StartScan(StartScan),
    /// Asks the helper to stop scanning; it answers with
    /// [`ServerMsg::Error`] of kind [`ErrorKind::Cancelled`] (or `Done` if the
    /// scan had already finished).
    Cancel,
}

/// Opening message of the UI. Wire-stable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Must equal [`MAGIC`].
    pub magic: [u8; 8],
    /// Sender's [`PROTOCOL_VERSION`].
    pub protocol_version: u32,
    /// Fresh random value; also passed to the helper on its command line.
    pub nonce: Nonce,
}

impl Hello {
    /// Builds a hello for this build's protocol version.
    pub fn new(nonce: Nonce) -> Self {
        Self {
            magic: MAGIC,
            protocol_version: PROTOCOL_VERSION,
            nonce,
        }
    }
}

/// Scan request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartScan {
    /// Volume to read.
    pub volume: VolumeSpec,
    /// Tuning knobs.
    pub options: ScanOptions,
}

/// Identifies a local volume.
///
/// The helper opens this volume for raw reading with administrator rights,
/// so it is deliberately restricted to two strictly validated forms; it can
/// never name an arbitrary device or file path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeSpec {
    /// Drive letter, ASCII `A`..=`Z` (upper case).
    DriveLetter(u8),
    /// Volume GUID in canonical `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` form,
    /// without braces (hex digits of either case).
    Guid(String),
}

impl VolumeSpec {
    /// Parses `C:`, `C:\`, `\\?\Volume{GUID}` or `\\?\Volume{GUID}\`.
    pub fn parse(s: &str) -> Result<Self> {
        const BAD: ProtocolError = ProtocolError::InvalidField {
            field: "volume",
            reason: "not a drive letter or volume GUID path",
        };
        let bytes = s.as_bytes();
        if matches!(bytes.len(), 2 | 3)
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes.get(2).is_none_or(|&b| b == b'\\')
        {
            return Ok(Self::DriveLetter(bytes[0].to_ascii_uppercase()));
        }
        let rest = s.strip_prefix(r"\\?\Volume{").ok_or(BAD)?;
        let rest = rest.strip_suffix('\\').unwrap_or(rest);
        let guid = rest.strip_suffix('}').ok_or(BAD)?;
        let spec = Self::Guid(guid.to_owned());
        spec.validate().map_err(|_| BAD)?;
        Ok(spec)
    }

    /// Checks the strict format described on the variants.
    pub fn validate(&self) -> Result<()> {
        let ok = match self {
            Self::DriveLetter(c) => c.is_ascii_uppercase(),
            Self::Guid(g) => {
                g.len() == GUID_STR_LEN
                    && g.bytes().enumerate().all(|(i, b)| match i {
                        8 | 13 | 18 | 23 => b == b'-',
                        _ => b.is_ascii_hexdigit(),
                    })
            }
        };
        if ok {
            Ok(())
        } else {
            Err(ProtocolError::InvalidField {
                field: "volume",
                reason: "malformed volume spec",
            })
        }
    }

    /// Device path to open the volume with `CreateFileW`
    /// (`\\.\C:` or `\\?\Volume{GUID}`, no trailing backslash).
    /// Only meaningful for a spec that passed [`Self::validate`].
    pub fn device_path(&self) -> String {
        match self {
            Self::DriveLetter(c) => format!(r"\\.\{}:", char::from(*c)),
            Self::Guid(g) => format!(r"\\?\Volume{{{g}}}"),
        }
    }
}

/// Scan options. The helper clamps every value to a sane range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanOptions {
    /// Send a [`ServerMsg::Progress`] about every this many MFT records.
    pub progress_interval_records: u32,
}

impl ScanOptions {
    /// Smallest accepted progress interval.
    pub const MIN_PROGRESS_INTERVAL: u32 = 1024;
    /// Largest accepted progress interval.
    pub const MAX_PROGRESS_INTERVAL: u32 = 16 * 1024 * 1024;

    /// Progress interval clamped to the accepted range.
    pub fn effective_progress_interval(&self) -> u32 {
        self.progress_interval_records
            .clamp(Self::MIN_PROGRESS_INTERVAL, Self::MAX_PROGRESS_INTERVAL)
    }
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            progress_interval_records: 64 * 1024,
        }
    }
}

impl Message for ClientMsg {
    const MAX_FRAME_LEN: usize = MAX_CLIENT_FRAME_LEN;

    fn validate(&self) -> Result<()> {
        match self {
            Self::Hello(_) | Self::Cancel => Ok(()),
            Self::StartScan(s) => s.volume.validate(),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Hello(_) => "Hello",
            Self::StartScan(_) => "StartScan",
            Self::Cancel => "Cancel",
        }
    }
}

// ---------------------------------------------------------------------------
// helper -> UI
// ---------------------------------------------------------------------------

/// Messages sent by the helper (server) to the UI (client).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMsg {
    /// Answer to [`ClientMsg::Hello`]. Wire-stable; must stay variant 0.
    HelloAck(HelloAck),
    /// The volume was opened and the MFT located; records follow.
    ScanStarted(ScanStarted),
    /// A batch of file records. Never empty.
    RecordBatch(RecordBatch),
    /// Periodic progress.
    Progress(Progress),
    /// Records were skipped or partially read (delta count since the last
    /// warning of the same kind).
    Warning(Warning),
    /// Terminal: the scan failed or was cancelled.
    Error(RemoteError),
    /// Terminal: the scan finished.
    Done(ScanStats),
}

/// Answer to [`Hello`]. Wire-stable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloAck {
    /// Must equal [`MAGIC`].
    pub magic: [u8; 8],
    /// Helper's [`PROTOCOL_VERSION`].
    pub protocol_version: u32,
    /// Helper build version (e.g. the crate version), for display/logs only.
    pub helper_version: String,
    /// Echo of [`Hello::nonce`].
    pub nonce: Nonce,
}

/// Facts about the scanned volume, sent once before the first record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanStarted {
    /// NTFS volume serial number (combine with an FRN for a 128-bit file id).
    pub volume_serial: u64,
    /// Cluster size in bytes.
    pub bytes_per_cluster: u32,
    /// MFT record size in bytes.
    pub bytes_per_record: u32,
    /// Number of MFT record slots that will be read.
    pub records_total: u64,
}

/// A batch of records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordBatch {
    /// The records, at most [`MAX_RECORDS_PER_BATCH`].
    #[serde(deserialize_with = "bounded::vec::<_, _, MAX_RECORDS_PER_BATCH>")]
    pub records: Vec<WireRecord>,
}

/// One in-use base MFT record, with extension records already merged.
/// Field-for-field identical to `ods_mft::MftEntry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireRecord {
    /// File reference number (record index + sequence number).
    pub frn: u64,
    /// Directory flag.
    pub is_dir: bool,
    /// `FILE_ATTRIBUTE_*` bits from `$STANDARD_INFORMATION`.
    pub attrs: u32,
    /// Reparse tag, 0 if none.
    pub reparse_tag: u32,
    /// Logical size of the unnamed data stream.
    pub logical: u64,
    /// Allocated size of the unnamed data stream (compressed/sparse aware).
    pub allocated: u64,
    /// Creation time (FILETIME).
    pub created: u64,
    /// Last write time (FILETIME).
    pub modified: u64,
    /// Last access time (FILETIME).
    pub accessed: u64,
    /// Hard link count.
    pub link_count: u32,
    /// Number of named data streams.
    pub ads_count: u32,
    /// Sum of the logical sizes of named data streams.
    pub ads_logical: u64,
    /// Sum of the allocated sizes of named data streams.
    pub ads_allocated: u64,
    /// All Win32/POSIX names (8.3 names excluded), at most
    /// [`MAX_NAMES_PER_RECORD`].
    #[serde(deserialize_with = "bounded::vec::<_, _, MAX_NAMES_PER_RECORD>")]
    pub names: Vec<WireName>,
}

/// One name of a record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireName {
    /// FRN of the parent directory.
    pub parent_frn: u64,
    /// UTF-16 name (not necessarily valid UTF-16), 1..=[`MAX_NAME_UNITS`]
    /// units.
    #[serde(deserialize_with = "bounded::vec::<_, _, MAX_NAME_UNITS>")]
    pub name: Vec<u16>,
}

impl WireRecord {
    /// Checks the per-record caps.
    pub fn validate(&self) -> Result<()> {
        if self.names.len() > MAX_NAMES_PER_RECORD {
            return Err(ProtocolError::LimitExceeded {
                what: "names per record",
            });
        }
        for n in &self.names {
            if n.name.is_empty() {
                return Err(ProtocolError::InvalidField {
                    field: "name",
                    reason: "empty",
                });
            }
            if n.name.len() > MAX_NAME_UNITS {
                return Err(ProtocolError::LimitExceeded {
                    what: "name length",
                });
            }
        }
        Ok(())
    }
}

/// Progress report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    /// MFT record slots read so far.
    pub records_read: u64,
    /// Same as [`ScanStarted::records_total`].
    pub records_total: u64,
}

/// Count of records affected by a non-fatal problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    /// What happened.
    pub kind: WarningKind,
    /// How many records it happened to since the last report of this kind.
    pub count: u64,
}

/// Non-fatal problems while reading the MFT.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WarningKind {
    /// Update sequence (fixup) check failed; record skipped.
    BadFixup,
    /// Record structure could not be parsed; record skipped.
    CorruptRecord,
    /// Extension record whose base record was not found; ignored.
    OrphanExtension,
    /// A name exceeded the caps or was empty; the name was dropped.
    InvalidName,
    /// Part of the MFT could not be read from the volume.
    ReadError,
    /// Anything else.
    Other,
}

/// Fatal error reported by the helper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteError {
    /// Category, used by the UI to pick a localized message.
    pub kind: ErrorKind,
    /// Free text for logs (English, untrusted, at most
    /// [`MAX_ERROR_DETAIL_LEN`] bytes). Never shown as markup.
    pub detail: String,
}

impl RemoteError {
    /// Builds an error, truncating `detail` to [`MAX_ERROR_DETAIL_LEN`] bytes
    /// at a char boundary and replacing control characters with spaces.
    pub fn new(kind: ErrorKind, detail: &str) -> Self {
        let mut out = String::with_capacity(detail.len().min(MAX_ERROR_DETAIL_LEN));
        for c in detail.chars() {
            let c = if c.is_control() { ' ' } else { c };
            if out.len() + c.len_utf8() > MAX_ERROR_DETAIL_LEN {
                break;
            }
            out.push(c);
        }
        Self {
            kind,
            detail: out.trim_end().to_owned(),
        }
    }
}

/// Categories of fatal helper errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ErrorKind {
    /// The volume could not be opened for lack of rights.
    AccessDenied,
    /// The volume does not exist.
    VolumeNotFound,
    /// The volume is not NTFS.
    NotNtfs,
    /// NTFS, but a layout this reader does not support.
    UnsupportedVolume,
    /// The MFT itself is unreadable.
    CorruptMft,
    /// Other I/O failure.
    Io,
    /// The scan was cancelled by [`ClientMsg::Cancel`].
    Cancelled,
    /// The client sent an invalid request.
    BadRequest,
    /// Bug in the helper.
    Internal,
}

/// Final statistics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanStats {
    /// MFT record slots read.
    pub records_read: u64,
    /// Records sent in [`ServerMsg::RecordBatch`]es; the client checks this
    /// against what it received to detect loss.
    pub records_sent: u64,
    /// Records skipped (sum of all warnings).
    pub records_skipped: u64,
    /// Wall-clock duration of the scan in milliseconds.
    pub elapsed_ms: u64,
}

impl Message for ServerMsg {
    const MAX_FRAME_LEN: usize = MAX_SERVER_FRAME_LEN;

    fn validate(&self) -> Result<()> {
        match self {
            Self::HelloAck(a) => {
                if a.helper_version.len() > MAX_HELPER_VERSION_LEN {
                    return Err(ProtocolError::LimitExceeded {
                        what: "helper version length",
                    });
                }
                Ok(())
            }
            Self::RecordBatch(b) => {
                if b.records.is_empty() {
                    return Err(ProtocolError::InvalidField {
                        field: "record batch",
                        reason: "empty",
                    });
                }
                if b.records.len() > MAX_RECORDS_PER_BATCH {
                    return Err(ProtocolError::LimitExceeded {
                        what: "records per batch",
                    });
                }
                b.records.iter().try_for_each(WireRecord::validate)
            }
            Self::Error(e) => {
                if e.detail.len() > MAX_ERROR_DETAIL_LEN {
                    return Err(ProtocolError::LimitExceeded {
                        what: "error detail length",
                    });
                }
                Ok(())
            }
            Self::ScanStarted(_) | Self::Progress(_) | Self::Warning(_) | Self::Done(_) => Ok(()),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::HelloAck(_) => "HelloAck",
            Self::ScanStarted(_) => "ScanStarted",
            Self::RecordBatch(_) => "RecordBatch",
            Self::Progress(_) => "Progress",
            Self::Warning(_) => "Warning",
            Self::Error(_) => "Error",
            Self::Done(_) => "Done",
        }
    }
}

/// Postcard variant index of [`ServerMsg::RecordBatch`]; used by the batch
/// writer, which assembles that message by hand. Checked by a test.
pub(crate) const RECORD_BATCH_VARIANT: u32 = 2;

/// Decodes one frame payload into a message and validates it.
///
/// Never panics on arbitrary input; rejects trailing bytes. Memory use is
/// bounded by the payload length times a small constant (see crate docs).
pub fn decode<M: Message>(payload: &[u8]) -> Result<M> {
    if payload.len() > M::MAX_FRAME_LEN {
        return Err(ProtocolError::FrameTooLarge {
            len: payload.len(),
            max: M::MAX_FRAME_LEN,
        });
    }
    let (msg, rest) = postcard::take_from_bytes::<M>(payload).map_err(ProtocolError::Decode)?;
    if !rest.is_empty() {
        return Err(ProtocolError::TrailingBytes(rest.len()));
    }
    msg.validate()?;
    Ok(msg)
}
