//! Lossless UTF-16 ⇄ [WTF-8](https://simonsapin.github.io/wtf-8/) conversion.
//!
//! File names on NTFS (and Windows APIs in general) are sequences of UTF-16 code units that
//! may contain unpaired surrogates. WTF-8 is a superset of UTF-8 that encodes those unpaired
//! surrogates as three-byte sequences (`ED A0..BF 80..BF`), so every UTF-16 name round-trips
//! exactly. On Windows this is the same encoding `OsStr::as_encoded_bytes` uses.
//!
//! Valid UTF-8 is valid WTF-8, so names that are proper Unicode can be shown without copying;
//! [`to_string_lossy`] replaces each unpaired surrogate with one U+FFFD for display.

use std::borrow::Cow;
use std::fmt;

/// Error returned when a byte sequence is not well-formed WTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wtf8Error {
    /// Byte offset of the first invalid sequence.
    pub valid_up_to: usize,
}

impl fmt::Display for Wtf8Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid WTF-8 at byte offset {}", self.valid_up_to)
    }
}

impl std::error::Error for Wtf8Error {}

/// One decoded WTF-8 code point: a Unicode scalar value or an unpaired surrogate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodePoint {
    Scalar(char),
    Surrogate(u16),
}

/// Appends the WTF-8 encoding of `units` to `out`.
///
/// Surrogate pairs become 4-byte sequences; unpaired surrogates become 3-byte sequences.
pub fn encode_utf16_into(units: &[u16], out: &mut Vec<u8>) {
    out.reserve(units.len());
    for r in char::decode_utf16(units.iter().copied()) {
        match r {
            Ok(c) => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
            Err(e) => push_surrogate(e.unpaired_surrogate(), out),
        }
    }
}

/// Returns the WTF-8 encoding of `units`.
pub fn encode_utf16(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(units.len());
    encode_utf16_into(units, &mut out);
    out
}

fn push_surrogate(s: u16, out: &mut Vec<u8>) {
    // Generalized UTF-8 three-byte form; `s` is in D800..=DFFF so the lead byte is always 0xED.
    out.extend_from_slice(&[
        0xE0 | (s >> 12) as u8,
        0x80 | ((s >> 6) & 0x3F) as u8,
        0x80 | (s & 0x3F) as u8,
    ]);
}

/// Decodes the next code point at `bytes[i..]`, returning it and its encoded length.
fn next_code_point(bytes: &[u8], i: usize) -> Option<(CodePoint, usize)> {
    let b0 = *bytes.get(i)?;
    let cont = |k: usize| -> Option<u32> {
        let b = *bytes.get(i + k)?;
        (b & 0xC0 == 0x80).then_some(u32::from(b & 0x3F))
    };
    match b0 {
        0x00..=0x7F => Some((CodePoint::Scalar(char::from(b0)), 1)),
        0xC2..=0xDF => {
            let cp = (u32::from(b0 & 0x1F) << 6) | cont(1)?;
            Some((CodePoint::Scalar(char::from_u32(cp)?), 2))
        }
        0xE0..=0xEF => {
            let b1 = *bytes.get(i + 1)?;
            // Reject overlongs (E0 80..9F).
            if b0 == 0xE0 && b1 < 0xA0 {
                return None;
            }
            let cp = (u32::from(b0 & 0x0F) << 12) | (cont(1)? << 6) | cont(2)?;
            if (0xD800..=0xDFFF).contains(&cp) {
                // Surrogates are allowed in WTF-8; cp fits in u16.
                Some((CodePoint::Surrogate(cp as u16), 3))
            } else {
                Some((CodePoint::Scalar(char::from_u32(cp)?), 3))
            }
        }
        0xF0..=0xF4 => {
            let b1 = *bytes.get(i + 1)?;
            // Reject overlongs (F0 80..8F) and code points above U+10FFFF (F4 90..).
            if (b0 == 0xF0 && b1 < 0x90) || (b0 == 0xF4 && b1 > 0x8F) {
                return None;
            }
            let cp = (u32::from(b0 & 0x07) << 18) | (cont(1)? << 12) | (cont(2)? << 6) | cont(3)?;
            Some((CodePoint::Scalar(char::from_u32(cp)?), 4))
        }
        _ => None,
    }
}

/// Iterates code points, failing on ill-formed input (including a lead surrogate directly
/// followed by a trail surrogate, which well-formed WTF-8 must encode as one 4-byte sequence).
fn for_each_code_point(bytes: &[u8], mut f: impl FnMut(CodePoint)) -> Result<(), Wtf8Error> {
    let mut i = 0;
    let mut prev_lead = false;
    while i < bytes.len() {
        let (cp, len) = next_code_point(bytes, i).ok_or(Wtf8Error { valid_up_to: i })?;
        let is_lead = matches!(cp, CodePoint::Surrogate(s) if s < 0xDC00);
        let is_trail = matches!(cp, CodePoint::Surrogate(s) if s >= 0xDC00);
        if prev_lead && is_trail {
            return Err(Wtf8Error { valid_up_to: i - 3 });
        }
        prev_lead = is_lead;
        f(cp);
        i += len;
    }
    Ok(())
}

/// Returns `true` if `bytes` is well-formed WTF-8.
pub fn is_valid(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok() || for_each_code_point(bytes, |_| {}).is_ok()
}

/// Decodes WTF-8 back to the exact UTF-16 code units it was encoded from.
pub fn to_utf16(bytes: &[u8]) -> Result<Vec<u16>, Wtf8Error> {
    let mut out = Vec::with_capacity(bytes.len());
    for_each_code_point(bytes, |cp| match cp {
        CodePoint::Scalar(c) => {
            let mut buf = [0u16; 2];
            out.extend_from_slice(c.encode_utf16(&mut buf));
        }
        CodePoint::Surrogate(s) => out.push(s),
    })?;
    Ok(out)
}

/// Converts WTF-8 to a displayable string.
///
/// Valid UTF-8 is borrowed unchanged. Each unpaired surrogate becomes exactly one U+FFFD;
/// any other ill-formed byte sequence is replaced as by [`String::from_utf8_lossy`].
pub fn to_string_lossy(bytes: &[u8]) -> Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match next_code_point(bytes, i) {
            Some((CodePoint::Scalar(c), len)) => {
                out.push(c);
                i += len;
            }
            Some((CodePoint::Surrogate(_), len)) => {
                out.push(char::REPLACEMENT_CHARACTER);
                i += len;
            }
            None => {
                // Fall back to std's lossy rules for the rest of a malformed sequence.
                let end = bytes[i + 1..]
                    .iter()
                    .position(|b| b & 0xC0 != 0x80)
                    .map_or(bytes.len(), |p| i + 1 + p);
                out.push_str(&String::from_utf8_lossy(&bytes[i..end]));
                i = end;
            }
        }
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUNDTRIP_CASES: &[&[u16]] = &[
        &[],
        &[0x61, 0x62, 0x63],       // "abc"
        &[0x65E5, 0x672C, 0x8A9E], // "日本語"
        &[0xD83D, 0xDE00],         // U+1F600 as a valid pair
        &[0xD800],                 // lone lead
        &[0xDC00],                 // lone trail
        &[0x61, 0xD800, 0x62],     // lead in the middle
        &[0xDBFF, 0xDBFF, 0xDFFF], // lead, then a valid pair
        &[0xDFFF, 0xD800],         // trail then lead: two unpaired
        &[0xD800, 0x61, 0xDC00],   // separated halves stay unpaired
        &[0x0000, 0x007F, 0x0080, 0x07FF, 0x0800, 0xFFFF],
    ];

    #[test]
    fn utf16_roundtrip_including_unpaired_surrogates() {
        for &case in ROUNDTRIP_CASES {
            let w = encode_utf16(case);
            assert!(is_valid(&w), "{case:x?}");
            assert_eq!(to_utf16(&w).unwrap(), case, "{case:x?}");
        }
    }

    #[test]
    fn valid_utf16_encodes_as_plain_utf8() {
        let s = "a日😀";
        let units: Vec<u16> = s.encode_utf16().collect();
        assert_eq!(encode_utf16(&units), s.as_bytes());
    }

    #[test]
    fn unpaired_surrogate_encoding() {
        assert_eq!(encode_utf16(&[0xD800]), [0xED, 0xA0, 0x80]);
        assert_eq!(encode_utf16(&[0xDFFF]), [0xED, 0xBF, 0xBF]);
    }

    #[test]
    fn lossy_display() {
        assert!(matches!(to_string_lossy(b"plain"), Cow::Borrowed("plain")));
        let w = encode_utf16(&[0x61, 0xD800, 0x62, 0xDC00]);
        assert_eq!(to_string_lossy(&w), "a\u{FFFD}b\u{FFFD}");
        // Garbage bytes still produce something displayable.
        assert_eq!(to_string_lossy(&[0x61, 0xFF, 0x62]), "a\u{FFFD}b");
    }

    #[test]
    fn rejects_ill_formed() {
        // Encoded surrogate pair (must be a 4-byte sequence instead).
        let mut pair = encode_utf16(&[0xD83D]);
        pair.extend(encode_utf16(&[0xDE00]));
        assert!(!is_valid(&pair));
        assert_eq!(to_utf16(&pair), Err(Wtf8Error { valid_up_to: 0 }));
        for bad in [
            &[0xFF][..],
            &[0xC0, 0x80],             // overlong NUL
            &[0xE0, 0x80, 0x80],       // overlong
            &[0xF4, 0x90, 0x80, 0x80], // > U+10FFFF
            &[0xE6, 0x97],             // truncated
        ] {
            assert!(!is_valid(bad), "{bad:x?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn matches_os_str_encoded_bytes_on_windows() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        for &case in ROUNDTRIP_CASES {
            let os = OsString::from_wide(case);
            assert_eq!(
                os.as_encoded_bytes(),
                encode_utf16(case).as_slice(),
                "{case:x?}"
            );
        }
    }
}
