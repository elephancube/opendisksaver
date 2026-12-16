//! OS-independent parser for raw NTFS `$MFT` bytes, testable with binary fixtures on any OS.

#![forbid(unsafe_code)]

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(1 + 1, 2);
    }
}
