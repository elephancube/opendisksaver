//! NTFS boot sector (the first sector of the volume).

use crate::bytes::{u8_at, u16_at, u64_at};
use crate::error::MftError;

/// Bytes [`crate::MftReader`] reads at offset 0 to get the boot sector. A multiple of every
/// supported sector size, so the read stays sector-aligned on 512e and 4Kn disks.
pub const BOOT_READ_SIZE: usize = 4096;

/// Largest supported cluster size (Windows 10 1709+ allows up to 2 MiB).
const MAX_CLUSTER: u64 = 2 * 1024 * 1024;

/// Geometry read from the NTFS boot sector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootSector {
    /// Bytes per sector (512 or 4096 in practice).
    pub bytes_per_sector: u32,
    /// Sectors per cluster (decoded; large clusters use the `2^-n` encoding on disk).
    pub sectors_per_cluster: u32,
    /// Bytes per cluster.
    pub cluster_size: u32,
    /// Sectors in the volume (as recorded; usually one less than the partition).
    pub total_sectors: u64,
    /// First cluster of `$MFT`.
    pub mft_lcn: u64,
    /// First cluster of `$MFTMirr`.
    pub mft_mirror_lcn: u64,
    /// Bytes per FILE record (1024 or 4096 in practice).
    pub record_size: u32,
    /// Bytes per index record (0 if the field is invalid; not needed by the parser).
    pub index_record_size: u32,
    /// Volume serial number.
    pub serial_number: u64,
}

impl BootSector {
    /// Parses and validates the boot sector at the start of `b` (at least 512 bytes).
    pub fn parse(b: &[u8]) -> Result<Self, MftError> {
        let bad = MftError::BootSector;
        if b.len() < 512 {
            return Err(bad("shorter than 512 bytes"));
        }
        if b.get(3..11) != Some(b"NTFS    ".as_slice()) {
            return Err(MftError::NotNtfs);
        }
        if b.get(510..512) != Some([0x55u8, 0xAA].as_slice()) {
            return Err(bad("missing 0x55AA signature"));
        }
        let bytes_per_sector = u32::from(u16_at(b, 0x0B).ok_or(bad("truncated"))?);
        if !bytes_per_sector.is_power_of_two() || !(256..=4096).contains(&bytes_per_sector) {
            return Err(bad("invalid bytes per sector"));
        }
        let spc_raw = u8_at(b, 0x0D).ok_or(bad("truncated"))?;
        let sectors_per_cluster = match spc_raw {
            0 => return Err(bad("zero sectors per cluster")),
            1..=0x80 if spc_raw.is_power_of_two() => u32::from(spc_raw),
            0x81..=0xFF => {
                // Negative encoding: 2^(256 - value) sectors.
                let shift = 256 - u32::from(spc_raw);
                if shift > 20 {
                    return Err(bad("invalid sectors per cluster"));
                }
                1u32 << shift
            }
            _ => return Err(bad("invalid sectors per cluster")),
        };
        let cluster = u64::from(bytes_per_sector) * u64::from(sectors_per_cluster);
        if cluster > MAX_CLUSTER {
            return Err(bad("cluster too large"));
        }
        let cluster_size = cluster as u32;
        let total_sectors = u64_at(b, 0x28).ok_or(bad("truncated"))?;
        let mft_lcn = u64_at(b, 0x30).ok_or(bad("truncated"))?;
        let mft_mirror_lcn = u64_at(b, 0x38).ok_or(bad("truncated"))?;
        let record_size = decode_record_size(u8_at(b, 0x40).ok_or(bad("truncated"))?, cluster)
            .filter(|s| (512..=65536).contains(s))
            .ok_or(bad("invalid file record size"))?;
        let index_record_size = decode_record_size(u8_at(b, 0x44).unwrap_or(0), cluster)
            .filter(|s| (512..=65536).contains(s))
            .unwrap_or(0);
        let serial_number = u64_at(b, 0x48).ok_or(bad("truncated"))?;

        let volume = total_sectors
            .checked_mul(u64::from(bytes_per_sector))
            .ok_or(bad("volume size overflows"))?;
        if volume == 0 {
            return Err(bad("empty volume"));
        }
        let mft_end = mft_lcn
            .checked_mul(cluster)
            .and_then(|o| o.checked_add(u64::from(record_size)))
            .ok_or(bad("$MFT position overflows"))?;
        if mft_lcn == 0 || mft_end > volume {
            return Err(bad("$MFT outside the volume"));
        }
        Ok(Self {
            bytes_per_sector,
            sectors_per_cluster,
            cluster_size,
            total_sectors,
            mft_lcn,
            mft_mirror_lcn,
            record_size,
            index_record_size,
            serial_number,
        })
    }

    /// Volume size in bytes as recorded in the boot sector.
    pub fn volume_size(&self) -> u64 {
        self.total_sectors
            .saturating_mul(u64::from(self.bytes_per_sector))
    }

    /// Byte offset of `$MFT` record 0.
    pub fn mft_offset(&self) -> u64 {
        self.mft_lcn.saturating_mul(u64::from(self.cluster_size))
    }
}

/// Decodes a "clusters per record" byte: positive = clusters, negative = `2^-n` bytes.
fn decode_record_size(raw: u8, cluster: u64) -> Option<u32> {
    let v = raw as i8;
    let size = if v > 0 {
        cluster.checked_mul(v as u64)?
    } else if v < 0 {
        let shift = u32::from(v.unsigned_abs());
        if shift > 31 {
            return None;
        }
        1u64 << shift
    } else {
        return None;
    };
    if !size.is_power_of_two() {
        return None;
    }
    u32::try_from(size).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::boot_sector;

    #[test]
    fn parses_typical_boot_sector() {
        let b = boot_sector(512, 8, 10_000_000, 786_432, 0xF6);
        let bs = BootSector::parse(&b).unwrap();
        assert_eq!(bs.bytes_per_sector, 512);
        assert_eq!(bs.sectors_per_cluster, 8);
        assert_eq!(bs.cluster_size, 4096);
        assert_eq!(bs.record_size, 1024);
        assert_eq!(bs.mft_lcn, 786_432);
        assert_eq!(bs.mft_offset(), 786_432 * 4096);
        assert_eq!(bs.volume_size(), 5_120_000_000);
        assert_eq!(bs.index_record_size, 4096);
    }

    #[test]
    fn decodes_positive_and_negative_encodings() {
        // 4Kn: 4096-byte sectors, 1 sector per cluster, 1 cluster per record.
        let b = boot_sector(4096, 1, 100_000, 10, 0x01);
        let bs = BootSector::parse(&b).unwrap();
        assert_eq!((bs.cluster_size, bs.record_size), (4096, 4096));
        // 2 MiB clusters: 512 * 2^12 (0xF4 = -12).
        let b = boot_sector(512, 0xF4, 1 << 32, 4, 0xF6);
        let bs = BootSector::parse(&b).unwrap();
        assert_eq!(bs.cluster_size, 2 * 1024 * 1024);
        assert_eq!(bs.sectors_per_cluster, 4096);
    }

    #[test]
    fn rejects_invalid_boot_sectors() {
        let good = boot_sector(512, 8, 1_000_000, 100, 0xF6);
        let mut b = good.clone();
        b[3] = b'X';
        assert!(matches!(BootSector::parse(&b), Err(MftError::NotNtfs)));
        let mut b = good.clone();
        b[510] = 0;
        assert!(matches!(
            BootSector::parse(&b),
            Err(MftError::BootSector(_))
        ));
        let mut b = good.clone();
        b[0x0B..0x0D].copy_from_slice(&500u16.to_le_bytes());
        assert!(BootSector::parse(&b).is_err());
        let mut b = good.clone();
        b[0x0D] = 3;
        assert!(BootSector::parse(&b).is_err());
        let mut b = good.clone();
        b[0x0D] = 0;
        assert!(BootSector::parse(&b).is_err());
        let mut b = good.clone();
        b[0x40] = 0;
        assert!(BootSector::parse(&b).is_err());
        let mut b = good.clone();
        b[0x40] = 0xF7; // 512 bytes: allowed
        assert_eq!(BootSector::parse(&b).unwrap().record_size, 512);
        b[0x40] = 0xF8; // 256 bytes: too small
        assert!(BootSector::parse(&b).is_err());
        let mut b = good.clone();
        b[0x30..0x38].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(BootSector::parse(&b).is_err());
        let mut b = good.clone();
        b[0x28..0x30].copy_from_slice(&50u64.to_le_bytes());
        assert!(BootSector::parse(&b).is_err(), "MFT beyond the volume end");
        assert!(BootSector::parse(&good[..511]).is_err());
    }
}
