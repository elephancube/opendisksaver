//! Decoding of non-resident attribute mapping pairs ("data runs").

/// One run of a non-resident attribute: `clusters` clusters starting at virtual cluster
/// `vcn`, stored at logical cluster `lcn` (`None` for a sparse run).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataRun {
    /// First virtual cluster number of the run.
    pub vcn: u64,
    /// Length in clusters (never 0).
    pub clusters: u64,
    /// First logical cluster on the volume, or `None` for a sparse (unallocated) run.
    pub lcn: Option<u64>,
}

/// Malformed mapping pairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunlistError;

/// Decodes the mapping pairs in `bytes` (starting at `start_vcn`) and appends the runs to
/// `out`. A missing terminator at the end of `bytes` is accepted.
pub(crate) fn decode(
    bytes: &[u8],
    start_vcn: u64,
    out: &mut Vec<DataRun>,
) -> Result<(), RunlistError> {
    let mut i = 0usize;
    let mut vcn = start_vcn;
    let mut lcn: i64 = 0;
    while let Some(&header) = bytes.get(i) {
        if header == 0 {
            break;
        }
        let len_size = usize::from(header & 0x0F);
        let off_size = usize::from(header >> 4);
        if len_size == 0 || len_size > 8 || off_size > 8 {
            return Err(RunlistError);
        }
        let len_bytes = bytes.get(i + 1..i + 1 + len_size).ok_or(RunlistError)?;
        let clusters = le_unsigned(len_bytes);
        if clusters == 0 || clusters > i64::MAX as u64 {
            return Err(RunlistError);
        }
        let off_start = i + 1 + len_size;
        let run_lcn = if off_size == 0 {
            None
        } else {
            let off_bytes = bytes
                .get(off_start..off_start + off_size)
                .ok_or(RunlistError)?;
            lcn = lcn.checked_add(le_signed(off_bytes)).ok_or(RunlistError)?;
            if lcn < 0 {
                return Err(RunlistError);
            }
            Some(lcn as u64)
        };
        out.push(DataRun {
            vcn,
            clusters,
            lcn: run_lcn,
        });
        vcn = vcn.checked_add(clusters).ok_or(RunlistError)?;
        i = off_start + off_size;
    }
    Ok(())
}

/// Little-endian unsigned value of 1..=8 bytes.
fn le_unsigned(b: &[u8]) -> u64 {
    b.iter()
        .rev()
        .fold(0u64, |acc, &x| (acc << 8) | u64::from(x))
}

/// Little-endian sign-extended value of 1..=8 bytes.
fn le_signed(b: &[u8]) -> i64 {
    let v = le_unsigned(b);
    let bits = b.len() * 8;
    if bits >= 64 {
        v as i64
    } else {
        let shift = 64 - bits as u32;
        ((v << shift) as i64) >> shift
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::encode_runlist;

    fn dec(b: &[u8]) -> Result<Vec<DataRun>, RunlistError> {
        let mut v = Vec::new();
        decode(b, 0, &mut v).map(|()| v)
    }

    #[test]
    fn decodes_known_bytes() {
        // 0x18 clusters at LCN 0x5634, then 0x10 clusters at -0x10 relative, then sparse 4.
        let b = [0x21, 0x18, 0x34, 0x56, 0x11, 0x10, 0xF0, 0x01, 0x04, 0x00];
        let runs = dec(&b).unwrap();
        assert_eq!(
            runs,
            vec![
                DataRun {
                    vcn: 0,
                    clusters: 0x18,
                    lcn: Some(0x5634)
                },
                DataRun {
                    vcn: 0x18,
                    clusters: 0x10,
                    lcn: Some(0x5624)
                },
                DataRun {
                    vcn: 0x28,
                    clusters: 4,
                    lcn: None
                },
            ]
        );
    }

    #[test]
    fn round_trips_encoder() {
        let runs = [
            (100, Some(5000)),
            (3, None),
            (1 << 40, Some(10)),
            (7, Some(1 << 50)),
        ];
        let mut v = Vec::new();
        decode(&encode_runlist(&runs), 42, &mut v).unwrap();
        let back: Vec<_> = v.iter().map(|r| (r.clusters, r.lcn)).collect();
        assert_eq!(back, runs.to_vec());
        assert_eq!(v[0].vcn, 42);
        assert_eq!(v[1].vcn, 142);
    }

    #[test]
    fn rejects_malformed_runs() {
        assert!(dec(&[0x10, 0x05]).is_err(), "zero length size");
        assert!(dec(&[0x01, 0x00, 0x00]).is_err(), "zero length");
        assert!(dec(&[0x11, 0x05]).is_err(), "truncated offset");
        assert!(
            dec(&[0x09, 0, 0, 0, 0, 0, 0, 0, 0, 0]).is_err(),
            "length size 9"
        );
        assert!(dec(&[0x11, 0x05, 0xFF]).is_err(), "negative LCN");
        assert!(dec(&[0x08, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]).is_err());
        assert_eq!(dec(&[0x11, 0x05, 0x10]).unwrap().len(), 1, "no terminator");
        assert!(dec(&[]).unwrap().is_empty());
    }
}
