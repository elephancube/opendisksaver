//! Windows platform implementation: walk scanner, volume enumeration, single-instance guard,
//! and (later) named pipe, Recycle Bin, Cloud Files and hardlink support.

#![cfg(windows)]

pub mod single_instance;

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(1 + 1, 2);
    }
}
