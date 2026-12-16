//! Synthetic NTFS volume images for other crates' tests (feature `test-util`).
//!
//! Not part of the product: the feature is only enabled as a dev-dependency.

use crate::testutil::{NS_WIN32, RecordBuilder, build_volume};
use crate::volume::MemVolume;

const RECORD_SIZE: usize = 1024;
const SECTOR: u16 = 512;
const ROOT: u64 = 5 | 5 << 48;
/// LCN where the `$MFT` starts.
const MFT_LCN: u64 = 16;

/// Number of entries [`sample_volume`]`(files)` yields: `$MFT`, the root and every file.
pub const fn sample_entry_count(files: usize) -> usize {
    files + 2
}

/// A small NTFS image (512-byte sectors and clusters, 1 KiB records) whose contiguous
/// `$MFT` holds record 0 (`$MFT`), the root directory (record 5), empty reserved records and
/// `files` user records `f16`, `f17`, … directly under the root. Every tenth user record is
/// a directory; the others carry `index % 512` bytes of resident data.
pub fn sample_volume(files: usize) -> MemVolume {
    let n = files + 16;
    let clusters = (n * RECORD_SIZE / usize::from(SECTOR)) as u64;
    let runs = [(clusters, Some(MFT_LCN))];
    let rec0 = RecordBuilder::new(RECORD_SIZE)
        .si(0x06, [0; 3])
        .name(ROOT, "$MFT", NS_WIN32)
        .data_nonresident(
            "",
            0,
            &runs,
            clusters * u64::from(SECTOR),
            (n * RECORD_SIZE) as u64,
            None,
            0,
        )
        .build();
    let records: Vec<Vec<u8>> = (0..n)
        .map(|i| match i {
            0 => rec0.clone(),
            5 => RecordBuilder::new(RECORD_SIZE)
                .seq(5)
                .dir()
                .si(0x06, [0; 3])
                .name(ROOT, ".", NS_WIN32)
                .build(),
            1..16 => vec![0; RECORD_SIZE],
            _ if i % 10 == 0 => RecordBuilder::new(RECORD_SIZE)
                .dir()
                .si(0x10, [10, 20, 30])
                .name(ROOT, &format!("d{i}"), NS_WIN32)
                .build(),
            _ => RecordBuilder::new(RECORD_SIZE)
                .si(0x20, [10, 20, 30])
                .name(ROOT, &format!("f{i}"), NS_WIN32)
                .data_resident("", i % 512)
                .build(),
        })
        .collect();
    let total_clusters = MFT_LCN + clusters + 16;
    MemVolume(build_volume(
        SECTOR,
        1,
        RECORD_SIZE,
        total_clusters,
        &[(Some(MFT_LCN), clusters)],
        &records,
    ))
}

#[cfg(test)]
mod tests {
    use std::ops::ControlFlow;

    use super::*;
    use crate::{MftEntry, MftReader};

    #[test]
    fn sample_volume_scans() {
        let mut reader = MftReader::open(sample_volume(100)).unwrap();
        let mut n = 0usize;
        let stats = reader
            .scan(&mut |_: MftEntry| {
                n += 1;
                ControlFlow::Continue(())
            })
            .unwrap();
        assert_eq!(n, sample_entry_count(100));
        assert_eq!(stats.skipped(), 0);
    }
}
