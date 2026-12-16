//! Reading the `$MFT` of a volume through [`VolumeRead`].

use std::collections::BTreeSet;
use std::io;

use crate::boot::{BOOT_READ_SIZE, BootSector};
use crate::bytes::align_up;
use crate::entry::{FRN_RECORD_MASK, MftStats};
use crate::error::MftError;
use crate::parser::{MftParser, MftSink};
use crate::record::{self, ATTR_ATTRIBUTE_LIST, ATTR_DATA, AttrIter, Body, Header};
use crate::runlist::{self, DataRun};

/// Default size of one sequential read of the `$MFT` (4 MiB).
pub const DEFAULT_CHUNK_SIZE: usize = 4 * 1024 * 1024;

/// Largest `$ATTRIBUTE_LIST` of `$MFT` that is read (NTFS limits lists to 256 KiB).
const MAX_ATTR_LIST: u64 = 1024 * 1024;

/// Most extension records of `$MFT` itself that are accepted. Real volumes have a handful;
/// more means a corrupt or crafted attribute list.
pub const MAX_MFT_EXTENSIONS: usize = 4096;

/// Most passes over the not yet located `$MFT` extension records. Each pass locates the
/// records mapped by the extents found so far; real chains need one or two.
const MAX_EXTENSION_ROUNDS: usize = 16;

/// Random-access reads from a raw volume.
///
/// [`MftReader`] only issues reads whose offset and length are multiples of the sector size
/// (and, after the first few, of the cluster size), as raw volume handles require.
pub trait VolumeRead {
    /// Fills `buf` with the bytes at `offset`. Short reads are errors.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
}

impl<T: VolumeRead + ?Sized> VolumeRead for &mut T {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        (**self).read_at(offset, buf)
    }
}

/// An in-memory volume image (tests, fixtures).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemVolume(pub Vec<u8>);

impl VolumeRead for MemVolume {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let src = usize::try_from(offset)
            .ok()
            .and_then(|o| self.0.get(o..o.checked_add(buf.len())?))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "read past the end of the volume",
                )
            })?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

/// Reads the `$MFT` of an NTFS volume and streams its entries.
///
/// ```no_run
/// # use ods_mft::{MftReader, MemVolume, MftEntry};
/// # use std::ops::ControlFlow;
/// # fn f(volume: MemVolume) -> Result<(), ods_mft::MftError> {
/// let mut reader = MftReader::open(volume)?;
/// let stats = reader.scan(&mut |e: MftEntry| {
///     println!("{:?}", e.names);
///     ControlFlow::Continue(())
/// })?;
/// # Ok(()) }
/// ```
#[derive(Debug)]
pub struct MftReader<V> {
    volume: V,
    boot: BootSector,
    runs: Vec<DataRun>,
    record_count: u64,
    chunk_size: usize,
}

impl<V: VolumeRead> MftReader<V> {
    /// Reads the boot sector and `$MFT` record 0 (plus its extension records, if `$MFT` is
    /// so fragmented that it has an attribute list) and resolves the `$MFT` data runs.
    pub fn open(mut volume: V) -> Result<Self, MftError> {
        let mut boot_buf = vec![0u8; BOOT_READ_SIZE];
        volume.read_at(0, &mut boot_buf)?;
        let boot = BootSector::parse(&boot_buf)?;
        let rs = boot.record_size as usize;

        let mut rec0 = read_span(&mut volume, &boot, boot.mft_offset(), rs)?;
        let h0 = record::prepare(&mut rec0).map_err(|e| MftError::MftRecord(e.describe()))?;
        if !h0.in_use() || h0.base_ref != 0 {
            return Err(MftError::MftRecord("record 0 is not an in-use base record"));
        }
        let mut extents = Vec::new();
        let list = collect_extents(&rec0, &h0, &mut extents)?;
        if let Some(list) = list {
            let list_bytes = match list {
                ListValue::Resident(v) => v,
                ListValue::NonResident { runlist, size } => {
                    if size > MAX_ATTR_LIST {
                        return Err(MftError::MftLayout("$MFT attribute list too large"));
                    }
                    let mut runs = Vec::new();
                    runlist::decode(&runlist, 0, &mut runs)
                        .map_err(|_| MftError::MftLayout("bad $MFT attribute list runs"))?;
                    read_runs(&mut volume, &boot, &runs, 0, size as usize)?
                }
            };
            resolve_extensions(&mut volume, &boot, &list_bytes, h0.seq, &mut extents)?;
        }

        let runs = build_runs(&mut extents)?;
        let data_size = extents
            .iter()
            .find(|e| e.start_vcn == 0)
            .and_then(|e| e.data_size)
            .ok_or(MftError::MftLayout("$MFT has no data"))?;
        if data_size > boot.volume_size() {
            return Err(MftError::MftLayout("$MFT larger than the volume"));
        }
        let record_count = data_size / rs as u64;
        Ok(Self {
            volume,
            boot,
            runs,
            record_count,
            chunk_size: DEFAULT_CHUNK_SIZE,
        })
    }

    /// Sets the size of one sequential read (rounded up to a whole number of clusters).
    pub fn with_chunk_size(mut self, bytes: usize) -> Self {
        let cluster = self.boot.cluster_size as usize;
        self.chunk_size = bytes.max(1).div_ceil(cluster).saturating_mul(cluster);
        self
    }

    /// The parsed boot sector.
    pub fn boot(&self) -> &BootSector {
        &self.boot
    }

    /// Number of records in the `$MFT` (its data size / record size).
    pub fn record_count(&self) -> u64 {
        self.record_count
    }

    /// The `$MFT` data runs, in VCN order.
    pub fn mft_runs(&self) -> &[DataRun] {
        &self.runs
    }

    /// Gives the volume back.
    pub fn into_inner(self) -> V {
        self.volume
    }

    /// Reads every record in sequential, cluster-aligned chunks and streams the entries to
    /// `sink`. Per-record problems are counted in the returned statistics.
    pub fn scan<S: MftSink + ?Sized>(&mut self, sink: &mut S) -> Result<MftStats, MftError> {
        let rs = self.boot.record_size as usize;
        let rs64 = rs as u64;
        let cluster = u64::from(self.boot.cluster_size);
        let chunk = self.chunk_size.max(cluster as usize);
        let total = self.record_count * rs64;

        let mut parser = MftParser::new();
        parser.stats_mut().records_total = self.record_count;
        let mut buf = vec![0u8; chunk + rs];
        let mut fill = 0usize; // bytes of a partial record at buf[..fill]
        let mut skip = 0u64; // stream bytes to drop (tail of an unmapped record)
        let mut next = 0u64; // number of the next record to complete
        let mut pos = 0u64; // stream bytes consumed

        for run in &self.runs {
            if pos >= total {
                break;
            }
            let run_bytes = run
                .clusters
                .checked_mul(cluster)
                .ok_or(MftError::MftLayout("run too long"))?;
            let want = run_bytes.min(total - pos);
            let Some(lcn) = run.lcn else {
                // Sparse part of the $MFT: every record touching it is lost.
                let end = pos + want;
                let last = end.div_ceil(rs64);
                parser.stats_mut().skipped_unmapped += last.saturating_sub(next);
                next = next.max(last);
                fill = 0;
                skip = last * rs64 - end;
                pos = end;
                continue;
            };
            let mut off = lcn
                .checked_mul(cluster)
                .ok_or(MftError::MftLayout("run beyond the volume"))?;
            let mut left = want;
            while left > 0 {
                let piece = left.min(chunk as u64) as usize;
                // Whole clusters: the run continues at least that far on disk.
                let read_len = align_up(piece as u64, cluster).unwrap_or(piece as u64) as usize;
                self.volume.read_at(off, &mut buf[fill..fill + read_len])?;
                let mut start = 0usize;
                if skip > 0 {
                    let s = skip.min(piece as u64);
                    start = s as usize;
                    skip -= s;
                }
                let valid = fill + piece;
                while valid - start >= rs {
                    parser.feed(next, &mut buf[start..start + rs], sink)?;
                    next += 1;
                    start += rs;
                }
                buf.copy_within(start..valid, 0);
                fill = valid - start;
                off = off.saturating_add(read_len as u64);
                left -= piece as u64;
                pos += piece as u64;
                if sink.progress(next, self.record_count).is_break() {
                    return Err(MftError::Aborted);
                }
            }
        }
        if next < self.record_count {
            parser.stats_mut().skipped_unmapped += self.record_count - next;
        }
        parser.finish(sink)
    }
}

/// One extent (attribute record) of `$MFT`'s unnamed `$DATA`.
#[derive(Debug, Clone)]
struct Extent {
    start_vcn: u64,
    runlist: Vec<u8>,
    /// Data size (valid in the first extent only).
    data_size: Option<u64>,
}

/// `$MFT`'s attribute list value, resident or still to be read.
enum ListValue {
    Resident(Vec<u8>),
    NonResident { runlist: Vec<u8>, size: u64 },
}

/// Collects the unnamed `$DATA` extents of a fixed-up `$MFT` record and returns its
/// attribute list, if any.
fn collect_extents(
    rec: &[u8],
    h: &Header,
    out: &mut Vec<Extent>,
) -> Result<Option<ListValue>, MftError> {
    let mut list = None;
    for attr in AttrIter::new(rec, h) {
        let attr = attr.map_err(|()| MftError::MftRecord("malformed attribute"))?;
        match (attr.ty, attr.body) {
            (ATTR_DATA, Body::NonResident(nr)) if attr.name.is_empty() => out.push(Extent {
                start_vcn: nr.start_vcn,
                runlist: nr.runlist.to_vec(),
                data_size: (nr.start_vcn == 0).then_some(nr.size),
            }),
            (ATTR_DATA, Body::Resident(_)) if attr.name.is_empty() => {
                return Err(MftError::MftRecord("$MFT data is resident"));
            }
            (ATTR_ATTRIBUTE_LIST, Body::Resident(v)) => {
                list = Some(ListValue::Resident(v.to_vec()))
            }
            (ATTR_ATTRIBUTE_LIST, Body::NonResident(nr)) => {
                list = Some(ListValue::NonResident {
                    runlist: nr.runlist.to_vec(),
                    size: nr.size,
                });
            }
            _ => {}
        }
    }
    Ok(list)
}

/// Reads the extension records of `$MFT` named by its attribute list and collects their
/// `$DATA` extents. Records are located with the runs known so far, so a record described
/// only by a later extent is retried after the others.
fn resolve_extensions<V: VolumeRead>(
    volume: &mut V,
    boot: &BootSector,
    list: &[u8],
    seq0: u16,
    extents: &mut Vec<Extent>,
) -> Result<(), MftError> {
    let mut todo: BTreeSet<u64> = BTreeSet::new();
    for e in record::list_entries(list) {
        let e = e.map_err(|()| MftError::MftLayout("malformed $MFT attribute list"))?;
        let rec = e.segment & FRN_RECORD_MASK;
        if e.ty == ATTR_DATA && e.name_len == 0 && rec != 0 {
            todo.insert(rec);
            if todo.len() > MAX_MFT_EXTENSIONS {
                return Err(MftError::MftLayout("too many $MFT extension records"));
            }
        }
    }
    let rs = boot.record_size as usize;
    let mut rounds = 0usize;
    while !todo.is_empty() {
        rounds += 1;
        if rounds > MAX_EXTENSION_ROUNDS {
            return Err(MftError::MftLayout(
                "$MFT extension records chained too deeply",
            ));
        }
        let mut known = extents.clone();
        let runs = build_runs_lenient(&mut known);
        let mut located = Vec::new();
        for &rec_no in &todo {
            let Some(byte) = rec_no.checked_mul(rs as u64) else {
                return Err(MftError::MftLayout("$MFT extension record out of range"));
            };
            if !covered(&runs, byte, rs as u64, u64::from(boot.cluster_size)) {
                continue;
            }
            let mut rec = read_runs(volume, boot, &runs, byte, rs)?;
            let h = record::prepare(&mut rec).map_err(|e| MftError::MftRecord(e.describe()))?;
            if !h.in_use() || h.base_ref != (u64::from(seq0) << 48) {
                return Err(MftError::MftRecord(
                    "$MFT extension record does not belong to $MFT",
                ));
            }
            if collect_extents(&rec, &h, extents)?.is_some() {
                return Err(MftError::MftRecord(
                    "$MFT extension record has an attribute list",
                ));
            }
            located.push(rec_no);
        }
        if located.is_empty() {
            return Err(MftError::MftLayout("cannot locate $MFT extension records"));
        }
        for rec_no in located {
            todo.remove(&rec_no);
        }
    }
    Ok(())
}

/// Decodes and concatenates the extents in VCN order, requiring them to be contiguous.
fn build_runs(extents: &mut [Extent]) -> Result<Vec<DataRun>, MftError> {
    extents.sort_by_key(|e| e.start_vcn);
    let mut runs = Vec::new();
    let mut next_vcn = 0u64;
    for e in extents.iter() {
        if e.start_vcn != next_vcn {
            return Err(MftError::MftLayout("gap or overlap in $MFT data runs"));
        }
        let before = runs.len();
        runlist::decode(&e.runlist, e.start_vcn, &mut runs)
            .map_err(|_| MftError::MftLayout("malformed $MFT data runs"))?;
        next_vcn = runs[before..]
            .last()
            .map_or(Some(next_vcn), |r| r.vcn.checked_add(r.clusters))
            .ok_or(MftError::MftLayout("$MFT data runs overflow"))?;
    }
    Ok(runs)
}

/// Like [`build_runs`] but keeps whatever decodes (used while extents are still missing).
/// The result is sorted by VCN.
fn build_runs_lenient(extents: &mut [Extent]) -> Vec<DataRun> {
    extents.sort_by_key(|e| e.start_vcn);
    let mut runs = Vec::new();
    for e in extents.iter() {
        let mut part = Vec::new();
        if runlist::decode(&e.runlist, e.start_vcn, &mut part).is_ok() {
            runs.extend(part);
        }
    }
    runs.sort_by_key(|r| r.vcn);
    runs
}

/// `true` if every cluster of `[byte, byte + len)` of the stream is mapped to the volume.
/// `runs` must be sorted by VCN; overlapping runs may make the answer a false "no".
fn covered(runs: &[DataRun], byte: u64, len: u64, cluster: u64) -> bool {
    let first = byte / cluster;
    let Some(last) = byte
        .checked_add(len)
        .and_then(|end| end.div_ceil(cluster).checked_sub(1))
    else {
        return false;
    };
    let mut vcn = first;
    while vcn <= last {
        // The last run starting at or before `vcn`.
        let i = runs.partition_point(|r| r.vcn <= vcn);
        match i.checked_sub(1).map(|i| &runs[i]) {
            Some(r) if vcn - r.vcn < r.clusters && r.lcn.is_some() => {
                match r.vcn.checked_add(r.clusters) {
                    Some(next) => vcn = next,
                    None => return true,
                }
            }
            _ => return false,
        }
    }
    true
}

/// Reads `len` bytes at offset `byte` of a non-resident stream described by `runs`
/// (sparse or unmapped parts read as zeros), with sector-aligned volume reads.
fn read_runs<V: VolumeRead>(
    volume: &mut V,
    boot: &BootSector,
    runs: &[DataRun],
    byte: u64,
    len: usize,
) -> Result<Vec<u8>, MftError> {
    let cluster = u64::from(boot.cluster_size);
    let mut out = vec![0u8; len];
    let mut done = 0usize;
    while done < len {
        let pos = byte
            .checked_add(done as u64)
            .ok_or(MftError::MftLayout("stream offset overflows"))?;
        let vcn = pos / cluster;
        let in_cluster = pos % cluster;
        let Some(run) = runs
            .iter()
            .find(|r| r.vcn <= vcn && vcn - r.vcn < r.clusters)
        else {
            return Err(MftError::MftLayout("stream offset not mapped"));
        };
        // Bytes until the end of this run.
        let run_left = (run.vcn + run.clusters - vcn).saturating_mul(cluster) - in_cluster;
        let n = run_left.min((len - done) as u64) as usize;
        if let Some(lcn) = run.lcn {
            let vol_off = lcn
                .checked_add(vcn - run.vcn)
                .and_then(|c| c.checked_mul(cluster))
                .and_then(|o| o.checked_add(in_cluster))
                .ok_or(MftError::MftLayout("run beyond the volume"))?;
            let part = read_span(volume, boot, vol_off, n)?;
            out[done..done + n].copy_from_slice(&part);
        }
        done += n;
    }
    Ok(out)
}

/// Reads `len` bytes at `offset`, widening the read to whole sectors.
fn read_span<V: VolumeRead>(
    volume: &mut V,
    boot: &BootSector,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, MftError> {
    let sector = u64::from(boot.bytes_per_sector);
    let start = offset - offset % sector;
    let end = offset
        .checked_add(len as u64)
        .and_then(|e| align_up(e, sector))
        .ok_or(MftError::MftLayout("read beyond the volume"))?;
    let mut buf = vec![0u8; (end - start) as usize];
    volume.read_at(start, &mut buf)?;
    let s = (offset - start) as usize;
    Ok(buf[s..s + len].to_vec())
}
