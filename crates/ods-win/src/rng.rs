//! Random bytes from the OS (`BCryptGenRandom` with the system-preferred RNG).

use std::io;

use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};

/// Fills `buf` with cryptographically secure random bytes.
pub fn fill_random(buf: &mut [u8]) -> io::Result<()> {
    for chunk in buf.chunks_mut(u32::MAX as usize) {
        // SAFETY: `chunk` is a valid writable buffer whose length fits in a u32; no algorithm
        // handle is needed with BCRYPT_USE_SYSTEM_PREFERRED_RNG.
        let status = unsafe { BCryptGenRandom(None, chunk, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        if status.is_err() {
            return Err(io::Error::other(format!(
                "BCryptGenRandom failed: 0x{:08x}",
                status.0
            )));
        }
    }
    Ok(())
}

/// Lower-case hex encoding.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(char::from(DIGITS[usize::from(b >> 4)]));
        s.push(char::from(DIGITS[usize::from(b & 0xf)]));
    }
    s
}

/// Decodes lower-case hex of exactly `N` bytes; anything else (upper case, wrong length,
/// other characters) is rejected.
pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    fn digit(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            _ => None,
        }
    }
    let b = s.as_bytes();
    if b.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = digit(b[2 * i])? << 4 | digit(b[2 * i + 1])?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_bytes_differ() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        fill_random(&mut a).unwrap();
        fill_random(&mut b).unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn hex_roundtrip_and_strictness() {
        let v = [0x00, 0x9f, 0xa0, 0xff];
        assert_eq!(hex(&v), "009fa0ff");
        assert_eq!(unhex::<4>("009fa0ff"), Some(v));
        assert_eq!(unhex::<4>("009FA0FF"), None);
        assert_eq!(unhex::<4>("009fa0f"), None);
        assert_eq!(unhex::<4>("009fa0fg"), None);
        assert_eq!(unhex::<4>("+09fa0ff"), None);
    }
}
