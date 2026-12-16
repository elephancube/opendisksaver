//! Error type of volume-level operations.

use std::io;

/// Fatal errors of [`crate::MftReader`] and the streaming parser.
///
/// Problems with individual records are never errors: they are counted in
/// [`crate::MftStats`] and the record is skipped.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum MftError {
    /// The volume could not be read.
    #[error("volume read failed: {0}")]
    Io(#[from] io::Error),
    /// The boot sector does not carry the `NTFS    ` OEM id.
    #[error("not an NTFS volume")]
    NotNtfs,
    /// The boot sector has the NTFS id but invalid geometry.
    #[error("invalid NTFS boot sector: {0}")]
    BootSector(&'static str),
    /// Record 0 (`$MFT` itself) or one of its extension records is unusable.
    #[error("unusable $MFT record: {0}")]
    MftRecord(&'static str),
    /// The `$MFT` data runs are inconsistent or cannot be resolved.
    #[error("invalid $MFT layout: {0}")]
    MftLayout(&'static str),
    /// The input is not a sequence of MFT records (standalone parsing).
    #[error("invalid MFT data: {0}")]
    InvalidData(&'static str),
    /// The sink asked to stop ([`std::ops::ControlFlow::Break`]).
    #[error("scan aborted by the consumer")]
    Aborted,
}
