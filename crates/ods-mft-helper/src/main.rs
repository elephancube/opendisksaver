//! Elevated helper (`ods-mft-helper.exe`) that reads the raw `$MFT` and streams records to the UI.

fn main() {
    println!("ods-mft-helper {}", env!("CARGO_PKG_VERSION"));
}

#[cfg(test)]
mod tests {
    #[test]
    fn smoke() {
        assert_eq!(1 + 1, 2);
    }
}
