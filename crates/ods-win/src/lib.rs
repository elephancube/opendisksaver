//! Windows platform implementation: walk scanner, volume enumeration, single-instance guard,
//! and (later) named pipe, Recycle Bin, Cloud Files and hardlink support.

#![cfg(windows)]

pub mod elevation;
pub mod single_instance;
pub mod volume;
pub mod walk;

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(1 + 1, 2);
    }
}
