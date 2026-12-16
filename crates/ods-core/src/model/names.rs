//! String arena for file names, stored as WTF-8 bytes (§5.2, plan §3.1).

use std::borrow::Cow;

use super::ModelError;
use crate::wtf8;

/// Reference to a name stored in a [`NameArena`]: byte offset and length.
///
/// Names are at most 255 UTF-16 units on NTFS (≤ 765 WTF-8 bytes), so `u16` is ample.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct NameRef {
    offset: u32,
    len: u16,
}

impl NameRef {
    /// The empty name (used for volume roots).
    pub const EMPTY: Self = Self { offset: 0, len: 0 };

    /// Length of the name in WTF-8 bytes.
    pub const fn len(self) -> usize {
        self.len as usize
    }

    /// `true` for the empty name.
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// Append-only byte arena holding WTF-8 encoded names. Capacity is 4 GiB of name bytes.
#[derive(Debug, Clone, Default)]
pub struct NameArena {
    bytes: Vec<u8>,
}

impl NameArena {
    /// Creates an empty arena.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty arena with room for `bytes` name bytes.
    pub fn with_capacity(bytes: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(bytes),
        }
    }

    /// Stores a WTF-8 name and returns its reference.
    ///
    /// The bytes must be well-formed WTF-8 (checked in debug builds); use
    /// [`Self::push_utf16`] for raw UTF-16 names.
    pub fn push_wtf8(&mut self, name: &[u8]) -> Result<NameRef, ModelError> {
        debug_assert!(wtf8::is_valid(name), "name is not WTF-8: {name:x?}");
        let r = Self::make_ref(self.bytes.len(), name.len())?;
        self.bytes.extend_from_slice(name);
        Ok(r)
    }

    fn make_ref(start: usize, len: usize) -> Result<NameRef, ModelError> {
        let len16 = u16::try_from(len).map_err(|_| ModelError::NameTooLong(len))?;
        // The end offset must also be addressable so that every byte has a u32 offset.
        u32::try_from(start + len).map_err(|_| ModelError::ArenaFull)?;
        let offset = u32::try_from(start).map_err(|_| ModelError::ArenaFull)?;
        Ok(NameRef { offset, len: len16 })
    }

    /// Stores a UTF-8 name.
    pub fn push_str(&mut self, name: &str) -> Result<NameRef, ModelError> {
        self.push_wtf8(name.as_bytes())
    }

    /// Encodes a UTF-16 name (possibly with unpaired surrogates) and stores it losslessly.
    pub fn push_utf16(&mut self, name: &[u16]) -> Result<NameRef, ModelError> {
        let start = self.bytes.len();
        wtf8::encode_utf16_into(name, &mut self.bytes);
        let r = Self::make_ref(start, self.bytes.len() - start);
        if r.is_err() {
            self.bytes.truncate(start);
        }
        r
    }

    /// WTF-8 bytes of a name.
    ///
    /// # Panics
    /// If `r` was not produced by this arena.
    pub fn get(&self, r: NameRef) -> &[u8] {
        let start = r.offset as usize;
        &self.bytes[start..start + r.len()]
    }

    /// Exact UTF-16 form of a name (for passing to Windows APIs).
    pub fn to_utf16(&self, r: NameRef) -> Vec<u16> {
        // Arena contents are well-formed WTF-8 by construction.
        wtf8::to_utf16(self.get(r)).unwrap_or_default()
    }

    /// Displayable form of a name; unpaired surrogates become U+FFFD.
    pub fn display(&self, r: NameRef) -> Cow<'_, str> {
        wtf8::to_string_lossy(self.get(r))
    }

    /// Total name bytes stored.
    pub fn len_bytes(&self) -> usize {
        self.bytes.len()
    }

    /// Heap bytes reserved by the arena.
    pub fn heap_bytes(&self) -> usize {
        self.bytes.capacity()
    }

    /// Releases spare capacity.
    pub fn shrink_to_fit(&mut self) {
        self.bytes.shrink_to_fit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_roundtrip() {
        let mut a = NameArena::new();
        let names: [&[u16]; 4] = [
            &[],
            &[0x61, 0x2E, 0x74, 0x78, 0x74],
            &[0x65E5, 0xD83D, 0xDE00],
            &[0xD800, 0x61, 0xDFFF],
        ];
        let refs: Vec<_> = names.iter().map(|n| a.push_utf16(n).unwrap()).collect();
        for (n, r) in names.iter().zip(&refs) {
            assert_eq!(a.to_utf16(*r), *n);
        }
        assert!(refs[0].is_empty());
        assert_eq!(a.display(refs[1]), "a.txt");
        assert_eq!(a.display(refs[3]), "\u{FFFD}a\u{FFFD}");
        let s = a.push_str("日本語.doc").unwrap();
        assert_eq!(a.get(s), "日本語.doc".as_bytes());
        assert_eq!(
            a.len_bytes(),
            refs.iter().map(|r| r.len()).sum::<usize>() + s.len()
        );
    }

    #[test]
    fn name_too_long_is_rejected_without_side_effects() {
        let mut a = NameArena::new();
        let long = vec![0x61u16; usize::from(u16::MAX) + 1];
        assert_eq!(
            a.push_utf16(&long),
            Err(ModelError::NameTooLong(long.len()))
        );
        assert_eq!(a.len_bytes(), 0);
        let long8 = vec![b'a'; usize::from(u16::MAX) + 1];
        assert!(matches!(
            a.push_wtf8(&long8),
            Err(ModelError::NameTooLong(_))
        ));
        // Longest real NTFS name: 255 BMP units of 3 WTF-8 bytes each.
        assert!(a.push_utf16(&[0x65E5; 255]).is_ok());
    }
}
