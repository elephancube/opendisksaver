//! Bounds-checked little-endian readers. Every accessor returns `None` instead of panicking.

/// Byte at `off`.
#[inline]
pub(crate) fn u8_at(b: &[u8], off: usize) -> Option<u8> {
    b.get(off).copied()
}

/// Little-endian `u16` at `off`.
#[inline]
pub(crate) fn u16_at(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off.checked_add(2)?)?;
    s.try_into().ok().map(u16::from_le_bytes)
}

/// Little-endian `u32` at `off`.
#[inline]
pub(crate) fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    s.try_into().ok().map(u32::from_le_bytes)
}

/// Little-endian `u64` at `off`.
#[inline]
pub(crate) fn u64_at(b: &[u8], off: usize) -> Option<u64> {
    let s = b.get(off..off.checked_add(8)?)?;
    s.try_into().ok().map(u64::from_le_bytes)
}

/// `off + len` as a range into a slice of length `total`, if it fits.
#[inline]
pub(crate) fn span(off: usize, len: usize, total: usize) -> Option<std::ops::Range<usize>> {
    let end = off.checked_add(len)?;
    (end <= total).then_some(off..end)
}

/// Rounds `v` up to a multiple of `align` (a power of two or any non-zero value).
#[inline]
pub(crate) fn align_up(v: u64, align: u64) -> Option<u64> {
    if align == 0 {
        return None;
    }
    let rem = v % align;
    if rem == 0 {
        Some(v)
    } else {
        v.checked_add(align - rem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers_are_bounds_checked() {
        let b = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(u8_at(&b, 7), Some(8));
        assert_eq!(u8_at(&b, 8), None);
        assert_eq!(u16_at(&b, 6), Some(0x0807));
        assert_eq!(u16_at(&b, 7), None);
        assert_eq!(u32_at(&b, 4), Some(0x0807_0605));
        assert_eq!(u32_at(&b, 5), None);
        assert_eq!(u64_at(&b, 0), Some(0x0807_0605_0403_0201));
        assert_eq!(u64_at(&b, 1), None);
        assert_eq!(u64_at(&b, usize::MAX), None);
        assert_eq!(span(4, 4, 8), Some(4..8));
        assert_eq!(span(4, 5, 8), None);
        assert_eq!(span(usize::MAX, 1, 8), None);
        assert_eq!(align_up(5, 4), Some(8));
        assert_eq!(align_up(8, 4), Some(8));
        assert_eq!(align_up(u64::MAX, 4), None);
        assert_eq!(align_up(1, 0), None);
    }
}
