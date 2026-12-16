//! Test-only synthesizers for boot sectors, FILE records, runlists and volume images.

use crate::fixup::STRIDE;
use crate::record::{
    ATTR_ATTRIBUTE_LIST, ATTR_DATA, ATTR_FILE_NAME, ATTR_REPARSE_POINT, ATTR_STANDARD_INFORMATION,
    FLAG_DIRECTORY, FLAG_IN_USE,
};

pub(crate) const NS_POSIX: u8 = 0;
pub(crate) const NS_WIN32: u8 = 1;
pub(crate) const NS_DOS: u8 = 2;
pub(crate) const NS_WIN32_DOS: u8 = 3;

fn align8(v: usize) -> usize {
    v.div_ceil(8) * 8
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// A boot sector with the given raw geometry bytes (`spc_raw` / `cpr_raw` as stored on disk).
pub(crate) fn boot_sector(
    bps: u16,
    spc_raw: u8,
    total_sectors: u64,
    mft_lcn: u64,
    cpr_raw: u8,
) -> Vec<u8> {
    let mut b = vec![0u8; 4096];
    b[0..3].copy_from_slice(&[0xEB, 0x52, 0x90]);
    b[3..11].copy_from_slice(b"NTFS    ");
    b[0x0B..0x0D].copy_from_slice(&bps.to_le_bytes());
    b[0x0D] = spc_raw;
    b[0x15] = 0xF8;
    b[0x28..0x30].copy_from_slice(&total_sectors.to_le_bytes());
    b[0x30..0x38].copy_from_slice(&mft_lcn.to_le_bytes());
    b[0x38..0x40].copy_from_slice(&2u64.to_le_bytes());
    b[0x40] = cpr_raw;
    b[0x44] = 1;
    b[0x48..0x50].copy_from_slice(&0x1234_5678_9ABC_DEF0u64.to_le_bytes());
    b[510] = 0x55;
    b[511] = 0xAA;
    b
}

/// Encodes runs `(clusters, absolute lcn or None for sparse)` as mapping pairs.
pub(crate) fn encode_runlist(runs: &[(u64, Option<u64>)]) -> Vec<u8> {
    fn min_signed(v: i64) -> usize {
        (1..=8)
            .find(|&n| {
                let bits = n * 8;
                bits == 64 || (v >= -(1i64 << (bits - 1)) && v < (1i64 << (bits - 1)))
            })
            .unwrap_or(8)
    }
    let mut out = Vec::new();
    let mut prev = 0i64;
    for &(len, lcn) in runs {
        let len_size = min_signed(len as i64);
        let (off_size, delta) = match lcn {
            Some(l) => {
                let d = l as i64 - prev;
                prev = l as i64;
                (min_signed(d), d)
            }
            None => (0, 0),
        };
        out.push(((off_size as u8) << 4) | len_size as u8);
        out.extend_from_slice(&len.to_le_bytes()[..len_size]);
        out.extend_from_slice(&delta.to_le_bytes()[..off_size]);
    }
    out.push(0);
    out
}

/// One `$ATTRIBUTE_LIST` entry.
pub(crate) fn list_entry(ty: u32, name: &str, start_vcn: u64, segment: u64) -> Vec<u8> {
    let n = utf16(name);
    let len = align8(0x1A + n.len());
    let mut e = vec![0u8; len];
    e[0..4].copy_from_slice(&ty.to_le_bytes());
    e[4..6].copy_from_slice(&(len as u16).to_le_bytes());
    e[6] = (n.len() / 2) as u8;
    e[7] = 0x1A;
    e[8..0x10].copy_from_slice(&start_vcn.to_le_bytes());
    e[0x10..0x18].copy_from_slice(&segment.to_le_bytes());
    e[0x1A..0x1A + n.len()].copy_from_slice(&n);
    e
}

/// Applies the multi-sector protection to an unprotected record image (array at 0x30,
/// regardless of the header field, so mutated headers can still be protected).
pub(crate) fn protect(rec: &mut [u8], usn: u16) {
    let usa = 0x30;
    let count = rec.len() / STRIDE + 1;
    rec[usa..usa + 2].copy_from_slice(&usn.to_le_bytes());
    for i in 1..count {
        let tail = i * STRIDE - 2;
        let orig = [rec[tail], rec[tail + 1]];
        rec[usa + 2 * i..usa + 2 * i + 2].copy_from_slice(&orig);
        rec[tail..tail + 2].copy_from_slice(&usn.to_le_bytes());
    }
}

/// Builder of FILE records.
#[derive(Debug, Clone)]
pub(crate) struct RecordBuilder {
    size: usize,
    seq: u16,
    flags: u16,
    base_ref: u64,
    link_count: u16,
    attrs: Vec<Vec<u8>>,
}

impl RecordBuilder {
    /// An in-use base record of `size` bytes with sequence number 1.
    pub(crate) fn new(size: usize) -> Self {
        Self {
            size,
            seq: 1,
            flags: FLAG_IN_USE,
            base_ref: 0,
            link_count: 1,
            attrs: Vec::new(),
        }
    }

    pub(crate) fn seq(mut self, seq: u16) -> Self {
        self.seq = seq;
        self
    }

    pub(crate) fn dir(mut self) -> Self {
        self.flags |= FLAG_DIRECTORY;
        self
    }

    pub(crate) fn not_in_use(mut self) -> Self {
        self.flags &= !FLAG_IN_USE;
        self
    }

    /// Makes this an extension record of `base_ref` (record | seq << 48).
    pub(crate) fn extension_of(mut self, base_ref: u64) -> Self {
        self.base_ref = base_ref;
        self
    }

    pub(crate) fn attr_resident(mut self, ty: u32, name: &str, flags: u16, value: &[u8]) -> Self {
        let n = utf16(name);
        let voff = align8(0x18 + n.len());
        let len = align8(voff + value.len());
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 0;
        a[9] = (n.len() / 2) as u8;
        a[0x0A..0x0C].copy_from_slice(&0x18u16.to_le_bytes());
        a[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
        a[0x0E..0x10].copy_from_slice(&(self.attrs.len() as u16).to_le_bytes());
        a[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
        a[0x14..0x16].copy_from_slice(&(voff as u16).to_le_bytes());
        a[0x18..0x18 + n.len()].copy_from_slice(&n);
        a[voff..voff + value.len()].copy_from_slice(value);
        self.attrs.push(a);
        self
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn attr_nonresident(
        mut self,
        ty: u32,
        name: &str,
        flags: u16,
        start_vcn: u64,
        runs: &[(u64, Option<u64>)],
        allocated: u64,
        size: u64,
        total: Option<u64>,
    ) -> Self {
        let n = utf16(name);
        let hdr = if total.is_some() { 0x48 } else { 0x40 };
        let rl = encode_runlist(runs);
        let rl_off = align8(hdr + n.len());
        let len = align8(rl_off + rl.len());
        let clusters: u64 = runs.iter().map(|r| r.0).sum();
        let mut a = vec![0u8; len];
        a[0..4].copy_from_slice(&ty.to_le_bytes());
        a[4..8].copy_from_slice(&(len as u32).to_le_bytes());
        a[8] = 1;
        a[9] = (n.len() / 2) as u8;
        a[0x0A..0x0C].copy_from_slice(&(hdr as u16).to_le_bytes());
        a[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
        a[0x0E..0x10].copy_from_slice(&(self.attrs.len() as u16).to_le_bytes());
        a[0x10..0x18].copy_from_slice(&start_vcn.to_le_bytes());
        a[0x18..0x20].copy_from_slice(&(start_vcn + clusters).saturating_sub(1).to_le_bytes());
        a[0x20..0x22].copy_from_slice(&(rl_off as u16).to_le_bytes());
        a[0x28..0x30].copy_from_slice(&allocated.to_le_bytes());
        a[0x30..0x38].copy_from_slice(&size.to_le_bytes());
        a[0x38..0x40].copy_from_slice(&size.to_le_bytes());
        if let Some(t) = total {
            a[0x22] = 4;
            a[0x40..0x48].copy_from_slice(&t.to_le_bytes());
        }
        a[hdr..hdr + n.len()].copy_from_slice(&n);
        a[rl_off..rl_off + rl.len()].copy_from_slice(&rl);
        self.attrs.push(a);
        self
    }

    pub(crate) fn si(self, attrs: u32, [c, m, a]: [u64; 3]) -> Self {
        let mut v = vec![0u8; 0x48];
        v[0..8].copy_from_slice(&c.to_le_bytes());
        v[8..16].copy_from_slice(&m.to_le_bytes());
        v[16..24].copy_from_slice(&m.to_le_bytes());
        v[24..32].copy_from_slice(&a.to_le_bytes());
        v[32..36].copy_from_slice(&attrs.to_le_bytes());
        self.attr_resident(ATTR_STANDARD_INFORMATION, "", 0, &v)
    }

    pub(crate) fn name(self, parent: u64, name: &str, ns: u8) -> Self {
        self.name_full(parent, name, ns, 0)
    }

    /// `$FILE_NAME` with the "EA size / reparse tag" field set.
    pub(crate) fn name_full(self, parent: u64, name: &str, ns: u8, reparse: u32) -> Self {
        let n = utf16(name);
        let mut v = vec![0u8; 0x42 + n.len()];
        v[0..8].copy_from_slice(&parent.to_le_bytes());
        for (i, t) in [0x08usize, 0x10, 0x18, 0x20].into_iter().enumerate() {
            v[t..t + 8].copy_from_slice(&(100 + i as u64).to_le_bytes());
        }
        v[0x3C..0x40].copy_from_slice(&reparse.to_le_bytes());
        v[0x40] = (n.len() / 2) as u8;
        v[0x41] = ns;
        v[0x42..].copy_from_slice(&n);
        self.attr_resident(ATTR_FILE_NAME, "", 0, &v)
    }

    pub(crate) fn data_resident(self, name: &str, len: usize) -> Self {
        self.attr_resident(ATTR_DATA, name, 0, &vec![0xAB; len])
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn data_nonresident(
        self,
        name: &str,
        start_vcn: u64,
        runs: &[(u64, Option<u64>)],
        allocated: u64,
        size: u64,
        total: Option<u64>,
        flags: u16,
    ) -> Self {
        self.attr_nonresident(
            ATTR_DATA, name, flags, start_vcn, runs, allocated, size, total,
        )
    }

    pub(crate) fn reparse(self, tag: u32) -> Self {
        let mut v = vec![0u8; 8];
        v[0..4].copy_from_slice(&tag.to_le_bytes());
        self.attr_resident(ATTR_REPARSE_POINT, "", 0, &v)
    }

    pub(crate) fn reparse_nonresident(self) -> Self {
        self.attr_nonresident(
            ATTR_REPARSE_POINT,
            "",
            0,
            0,
            &[(1, Some(3))],
            4096,
            600,
            None,
        )
    }

    pub(crate) fn attr_list(self, entries: &[Vec<u8>]) -> Self {
        self.attr_list_raw(&entries.concat())
    }

    pub(crate) fn attr_list_raw(self, v: &[u8]) -> Self {
        self.attr_resident(ATTR_ATTRIBUTE_LIST, "", 0, v)
    }

    pub(crate) fn attr_list_nonresident(self, runs: &[(u64, Option<u64>)], size: u64) -> Self {
        let alloc = runs.iter().map(|r| r.0).sum::<u64>() * 512;
        self.attr_nonresident(ATTR_ATTRIBUTE_LIST, "", 0, 0, runs, alloc, size, None)
    }

    /// The record image before multi-sector protection.
    pub(crate) fn build_raw(&self) -> Vec<u8> {
        let size = self.size;
        let mut r = vec![0u8; size];
        let usa_count = size / STRIDE + 1;
        let first = align8(0x30 + 2 * usa_count);
        r[0..4].copy_from_slice(b"FILE");
        r[4..6].copy_from_slice(&0x30u16.to_le_bytes());
        r[6..8].copy_from_slice(&(usa_count as u16).to_le_bytes());
        r[0x10..0x12].copy_from_slice(&self.seq.to_le_bytes());
        r[0x12..0x14].copy_from_slice(&self.link_count.to_le_bytes());
        r[0x14..0x16].copy_from_slice(&(first as u16).to_le_bytes());
        r[0x16..0x18].copy_from_slice(&self.flags.to_le_bytes());
        r[0x1C..0x20].copy_from_slice(&(size as u32).to_le_bytes());
        r[0x20..0x28].copy_from_slice(&self.base_ref.to_le_bytes());
        r[0x28..0x2A].copy_from_slice(&(self.attrs.len() as u16).to_le_bytes());
        let mut off = first;
        for a in &self.attrs {
            r[off..off + a.len()].copy_from_slice(a);
            off += a.len();
        }
        r[off..off + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        let used = off + 8;
        assert!(used <= size, "attributes do not fit in the record");
        r[0x18..0x1C].copy_from_slice(&(used as u32).to_le_bytes());
        r
    }

    /// Applies the protection to an image from [`Self::build_raw`].
    pub(crate) fn protect(&self, mut raw: Vec<u8>) -> Vec<u8> {
        protect(&mut raw, 0x0102u16.wrapping_add(self.seq));
        raw
    }

    /// The finished, protected record.
    pub(crate) fn build(&self) -> Vec<u8> {
        self.protect(self.build_raw())
    }
}

/// A synthetic NTFS volume: boot sector + `$MFT` spread over `frags` (`(lcn, clusters)`,
/// `None` = sparse: those stream bytes are dropped).
///
/// `records[0]` must describe the same fragments in its `$DATA`.
pub(crate) fn build_volume(
    bps: u16,
    spc: u8,
    record_size: usize,
    total_clusters: u64,
    frags: &[(Option<u64>, u64)],
    records: &[Vec<u8>],
) -> Vec<u8> {
    let cluster = usize::from(bps) * usize::from(spc);
    let cpr = if record_size >= cluster {
        (record_size / cluster) as u8
    } else {
        (-(record_size.trailing_zeros() as i8)) as u8
    };
    let total_sectors = total_clusters * u64::from(spc);
    let mut vol = vec![0u8; total_clusters as usize * cluster];
    let boot = boot_sector(
        bps,
        spc,
        total_sectors,
        frags[0].0.expect("first fragment allocated"),
        cpr,
    );
    vol[..512].copy_from_slice(&boot[..512]);
    let stream: Vec<u8> = records.concat();
    let mut pos = 0usize;
    for &(lcn, n) in frags {
        let bytes = n as usize * cluster;
        let take = bytes.min(stream.len().saturating_sub(pos));
        if let Some(lcn) = lcn {
            let dst = lcn as usize * cluster;
            vol[dst..dst + take].copy_from_slice(&stream[pos..pos + take]);
        }
        pos += take;
    }
    assert_eq!(pos, stream.len(), "fragments too small for the records");
    vol
}
