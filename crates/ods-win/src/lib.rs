//! Windows platform implementation: walk scanner, volume enumeration, single-instance guard,
//! and (later) named pipe, Recycle Bin, Cloud Files and hardlink support.

#![cfg(windows)]

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(1 + 1, 2);
    }
}
