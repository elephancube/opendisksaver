//! Windows platform implementation: walk scanner, MFT scanner, volume enumeration, single-instance guard,
//! the elevated MFT helper's named-pipe transport, and (later) Recycle Bin, Cloud Files and
//! hardlink support.

#![cfg(windows)]

pub mod canon;
pub mod cloud;
pub mod cloudfiles;
pub mod duplicates;
pub mod elevation;
pub mod hardlink;
pub mod mft_pipe;
pub mod mft_scanner;
pub mod path_vars;
pub mod pipe;
pub mod recycle;
pub mod revalidate;
pub mod rng;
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
