//! Update-sequence ("fixup") verification of multi-sector records.
//!
//! NTFS writes an update sequence number (USN) into the last two bytes of every 512-byte
//! stride of a record and keeps the original bytes in the update sequence array. A torn
//! write leaves a stride whose last two bytes differ from the USN.

use crate::bytes::{span, u16_at};

/// Stride of the multi-sector protection (independent of the sector size).
pub(crate) const STRIDE: usize = 512;

/// Smallest valid update-sequence-array offset (NTFS 3.0 headers put it at 0x2A).
const MIN_USA_OFFSET: usize = 0x2A;

/// Verifies the update sequence of `rec` and restores the original stride tails in place.
///
/// Returns the end of the update sequence array on success. On failure `rec` may be
/// partly restored and must be discarded.
pub(crate) fn apply(rec: &mut [u8]) -> Result<usize, ()> {
    let usa_off = usize::from(u16_at(rec, 4).ok_or(())?);
    let usa_count = usize::from(u16_at(rec, 6).ok_or(())?);
    if rec.is_empty() || !rec.len().is_multiple_of(STRIDE) || usa_count != rec.len() / STRIDE + 1 {
        return Err(());
    }
    if usa_off < MIN_USA_OFFSET || !usa_off.is_multiple_of(2) {
        return Err(());
    }
    let usa = span(usa_off, usa_count * 2, rec.len()).ok_or(())?;
    // The array must not overlap the first protected tail.
    if usa.end > STRIDE - 2 {
        return Err(());
    }
    let usn = u16_at(rec, usa.start).ok_or(())?;
    for i in 1..usa_count {
        let tail = i * STRIDE - 2;
        if u16_at(rec, tail) != Some(usn) {
            return Err(());
        }
        let orig = u16_at(rec, usa.start + 2 * i).ok_or(())?;
        let dst = rec.get_mut(tail..tail + 2).ok_or(())?;
        dst.copy_from_slice(&orig.to_le_bytes());
    }
    Ok(usa.end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::protect;

    fn image(size: usize) -> Vec<u8> {
        let mut r = vec![0u8; size];
        r[0..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        r[6..8].copy_from_slice(&((size / STRIDE + 1) as u16).to_le_bytes());
        for (i, b) in r.iter_mut().enumerate().skip(0x50) {
            *b = (i % 251) as u8;
        }
        r
    }

    #[test]
    fn round_trip_restores_tails() {
        for size in [1024, 4096] {
            let orig = image(size);
            let mut rec = orig.clone();
            protect(&mut rec, 0x1234);
            assert_ne!(rec, orig);
            assert_eq!(apply(&mut rec), Ok(0x30 + 2 * (size / STRIDE + 1)));
            // Everything except the update sequence array itself matches.
            assert_eq!(rec[..0x30], orig[..0x30]);
            assert_eq!(rec[0x50..], orig[0x50..]);
        }
    }

    #[test]
    fn torn_stride_is_rejected() {
        let mut rec = image(1024);
        protect(&mut rec, 7);
        rec[1022] ^= 1;
        assert!(apply(&mut rec).is_err());
    }

    #[test]
    fn bad_array_geometry_is_rejected() {
        let mut rec = image(1024);
        protect(&mut rec, 7);
        let mut r = rec.clone();
        r[6] = 2; // wrong count
        assert!(apply(&mut r).is_err());
        let mut r = rec.clone();
        r[4..6].copy_from_slice(&0x31u16.to_le_bytes()); // odd offset
        assert!(apply(&mut r).is_err());
        let mut r = rec.clone();
        r[4..6].copy_from_slice(&0x1FEu16.to_le_bytes()); // overlaps the first tail
        assert!(apply(&mut r).is_err());
        let mut r = rec[..1000].to_vec(); // not a stride multiple
        assert!(apply(&mut r).is_err());
        assert!(apply(&mut []).is_err());
    }
}
