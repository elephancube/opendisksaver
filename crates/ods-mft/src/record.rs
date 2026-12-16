//! FILE records: header, attribute iteration and per-record accumulation of the attributes
//! the scanner needs.

use crate::bytes::{span, u8_at, u16_at, u32_at, u64_at};
use crate::entry::{FRN_RECORD_MASK, MftName};
use crate::fixup;
use crate::parser::MAX_NAMES_PER_ENTRY;

pub(crate) const ATTR_STANDARD_INFORMATION: u32 = 0x10;
pub(crate) const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
pub(crate) const ATTR_FILE_NAME: u32 = 0x30;
pub(crate) const ATTR_DATA: u32 = 0x80;
pub(crate) const ATTR_REPARSE_POINT: u32 = 0xC0;
const ATTR_END: u32 = 0xFFFF_FFFF;

/// Record flag: the record is in use.
pub(crate) const FLAG_IN_USE: u16 = 0x0001;
/// Record flag: the record has a file-name index (a directory).
pub(crate) const FLAG_DIRECTORY: u16 = 0x0002;

/// Attribute flags: compression method mask.
const ATTR_FLAG_COMPRESSED: u16 = 0x00FF;
/// Attribute flag: sparse.
const ATTR_FLAG_SPARSE: u16 = 0x8000;

/// `$FILE_NAME` namespace of DOS-only 8.3 names.
const NAMESPACE_DOS: u8 = 2;

/// Name of the WOF stream that holds the compressed data of WOF-compressed files.
const WOF_STREAM: &str = "WofCompressedData";

/// Why a record produced nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordError {
    /// All-zero magic: never initialized.
    Empty,
    /// Neither `FILE` nor empty (`BAAD`, garbage).
    BadMagic,
    /// Update-sequence mismatch.
    BadFixup,
    /// Inconsistent header fields.
    BadHeader,
    /// Malformed attribute.
    CorruptAttribute,
}

impl RecordError {
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Self::Empty => "record is empty",
            Self::BadMagic => "bad record magic",
            Self::BadFixup => "update sequence mismatch",
            Self::BadHeader => "inconsistent record header",
            Self::CorruptAttribute => "malformed attribute",
        }
    }
}

/// Header fields of a FILE record.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Header {
    pub seq: u16,
    pub flags: u16,
    /// Base record reference; 0 for base records.
    pub base_ref: u64,
    pub first_attr: usize,
    /// Bytes in use (attributes end before this).
    pub used: usize,
}

impl Header {
    pub(crate) fn in_use(&self) -> bool {
        self.flags & FLAG_IN_USE != 0
    }

    pub(crate) fn is_dir(&self) -> bool {
        self.flags & FLAG_DIRECTORY != 0
    }
}

/// Checks the magic, applies the fixups in place and parses the header.
pub(crate) fn prepare(rec: &mut [u8]) -> Result<Header, RecordError> {
    match rec.get(0..4) {
        Some(b"FILE") => {}
        Some([0, 0, 0, 0]) => return Err(RecordError::Empty),
        _ => return Err(RecordError::BadMagic),
    }
    let usa_end = fixup::apply(rec).map_err(|()| RecordError::BadFixup)?;
    let bad = RecordError::BadHeader;
    let seq = u16_at(rec, 0x10).ok_or(bad)?;
    let first_attr = usize::from(u16_at(rec, 0x14).ok_or(bad)?);
    let flags = u16_at(rec, 0x16).ok_or(bad)?;
    let used = u32_at(rec, 0x18).ok_or(bad)? as usize;
    let allocated = u32_at(rec, 0x1C).ok_or(bad)? as usize;
    let base_ref = u64_at(rec, 0x20).ok_or(bad)?;
    if allocated != rec.len() || used > rec.len() {
        return Err(bad);
    }
    if first_attr < usa_end || first_attr.checked_add(4).is_none_or(|e| e > used) {
        return Err(bad);
    }
    Ok(Header {
        seq,
        flags,
        base_ref,
        first_attr,
        used,
    })
}

/// A parsed attribute header with its value or mapping information.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Attr<'a> {
    pub ty: u32,
    pub flags: u16,
    /// Attribute name as UTF-16LE bytes (empty for unnamed attributes).
    pub name: &'a [u8],
    pub body: Body<'a>,
}

/// Value of a resident attribute or mapping of a non-resident one.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Body<'a> {
    Resident(&'a [u8]),
    NonResident(NonResident<'a>),
}

/// Header fields of a non-resident attribute (extent).
#[derive(Debug, Clone, Copy)]
pub(crate) struct NonResident<'a> {
    pub start_vcn: u64,
    pub runlist: &'a [u8],
    /// The sizes below are valid only in the first extent (`start_vcn == 0`).
    pub allocated: u64,
    pub size: u64,
    /// Present (compressed/sparse attributes): clusters actually allocated, in bytes.
    pub total_allocated: Option<u64>,
}

impl Attr<'_> {
    /// `true` if the (UTF-16LE) name equals the ASCII string `s`.
    pub(crate) fn name_is(&self, s: &str) -> bool {
        self.name.len() == s.len() * 2
            && self
                .name
                .chunks_exact(2)
                .zip(s.bytes())
                .all(|(c, b)| c[0] == b && c[1] == 0)
    }
}

/// Iterator over the attributes of a fixed-up record. Yields `Err(())` once and stops on
/// malformed data.
pub(crate) struct AttrIter<'a> {
    rec: &'a [u8],
    off: usize,
    done: bool,
}

impl<'a> AttrIter<'a> {
    /// Iterates `rec[..header.used]` from `header.first_attr`.
    pub(crate) fn new(rec: &'a [u8], header: &Header) -> Self {
        Self {
            rec: rec.get(..header.used).unwrap_or(&[]),
            off: header.first_attr,
            done: false,
        }
    }
}

impl<'a> Iterator for AttrIter<'a> {
    type Item = Result<Attr<'a>, ()>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let res = self.step();
        if !matches!(res, Some(Ok(_))) {
            self.done = true;
        }
        res
    }
}

impl<'a> AttrIter<'a> {
    fn step(&mut self) -> Option<Result<Attr<'a>, ()>> {
        let Some(ty) = u32_at(self.rec, self.off) else {
            return Some(Err(()));
        };
        if ty == ATTR_END {
            return None;
        }
        let len = u32_at(self.rec, self.off + 4).map_or(0, |l| l as usize);
        let Some(r) = span(self.off, len, self.rec.len()).filter(|_| len >= 0x18) else {
            return Some(Err(()));
        };
        self.off = r.end;
        Some(parse_attr(&self.rec[r]))
    }
}

/// Parses one attribute (`a` is exactly the attribute's bytes).
fn parse_attr(a: &[u8]) -> Result<Attr<'_>, ()> {
    let ty = u32_at(a, 0).ok_or(())?;
    let non_resident = u8_at(a, 8).ok_or(())?;
    let name_len = usize::from(u8_at(a, 9).ok_or(())?);
    let name_off = usize::from(u16_at(a, 0x0A).ok_or(())?);
    let flags = u16_at(a, 0x0C).ok_or(())?;
    let name = if name_len == 0 {
        &[][..]
    } else {
        a.get(span(name_off, name_len * 2, a.len()).ok_or(())?)
            .ok_or(())?
    };
    let body = match non_resident {
        0 => {
            let vlen = u32_at(a, 0x10).ok_or(())? as usize;
            let voff = usize::from(u16_at(a, 0x14).ok_or(())?);
            if voff < 0x18 {
                return Err(());
            }
            Body::Resident(a.get(span(voff, vlen, a.len()).ok_or(())?).ok_or(())?)
        }
        1 => {
            if a.len() < 0x40 {
                return Err(());
            }
            let runlist_off = usize::from(u16_at(a, 0x20).ok_or(())?);
            if runlist_off < 0x40 || runlist_off > a.len() {
                return Err(());
            }
            let total_allocated = if runlist_off >= 0x48 {
                Some(u64_at(a, 0x40).ok_or(())?)
            } else {
                None
            };
            Body::NonResident(NonResident {
                start_vcn: u64_at(a, 0x10).ok_or(())?,
                runlist: a.get(runlist_off..).ok_or(())?,
                allocated: u64_at(a, 0x28).ok_or(())?,
                size: u64_at(a, 0x30).ok_or(())?,
                total_allocated,
            })
        }
        _ => return Err(()),
    };
    Ok(Attr {
        ty,
        flags,
        name,
        body,
    })
}

/// Logical and on-disk size of one stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Size {
    pub logical: u64,
    pub allocated: u64,
}

/// Size of a `$DATA` attribute, or `None` for an extent other than the first (its sizes
/// are not valid; the stream is counted once, from the first extent).
fn stream_size(attr: &Attr<'_>) -> Option<Size> {
    match attr.body {
        Body::Resident(v) => Some(Size {
            logical: v.len() as u64,
            allocated: 0,
        }),
        Body::NonResident(nr) if nr.start_vcn == 0 => {
            let packed = attr.flags & (ATTR_FLAG_COMPRESSED | ATTR_FLAG_SPARSE) != 0;
            let allocated = match nr.total_allocated {
                Some(t) if packed => t,
                _ => nr.allocated,
            };
            Some(Size {
                logical: nr.size,
                allocated,
            })
        }
        Body::NonResident(_) => None,
    }
}

/// `$STANDARD_INFORMATION` fields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct StdInfo {
    pub attrs: u32,
    pub created: u64,
    pub modified: u64,
    pub accessed: u64,
}

/// What the attributes of one or more records (base + extensions) say about a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Accum {
    pub si: Option<StdInfo>,
    /// Times of the first `$FILE_NAME` (fallback if `$STANDARD_INFORMATION` is missing).
    pub fn_times: Option<[u64; 3]>,
    /// Reparse tag from `$FILE_NAME` (the "EA size / reparse tag" field), 0 if none.
    pub fn_reparse: u32,
    /// At most [`MAX_NAMES_PER_ENTRY`] names; the rest are counted in `names_dropped`.
    pub names: Vec<MftName>,
    /// Names dropped because `names` was full.
    pub names_dropped: u64,
    pub data: Option<Size>,
    pub wof: Option<Size>,
    pub ads_count: u32,
    pub ads_logical: u64,
    pub ads_allocated: u64,
    /// Tag from a resident `$REPARSE_POINT`.
    pub reparse_tag: Option<u32>,
    /// A `$REPARSE_POINT` attribute exists (resident or not).
    pub has_reparse_attr: bool,
}

impl Accum {
    /// Merges the attributes of another record of the same file into `self`.
    pub(crate) fn merge(&mut self, other: Accum) {
        self.si = self.si.or(other.si);
        self.fn_times = self.fn_times.or(other.fn_times);
        if self.fn_reparse == 0 {
            self.fn_reparse = other.fn_reparse;
        }
        let room = MAX_NAMES_PER_ENTRY.saturating_sub(self.names.len());
        let extra = other.names.len().saturating_sub(room);
        self.names_dropped = self
            .names_dropped
            .saturating_add(other.names_dropped)
            .saturating_add(extra as u64);
        self.names.extend(other.names.into_iter().take(room));
        self.data = self.data.or(other.data);
        self.wof = self.wof.or(other.wof);
        self.add_ads(other.ads_count, other.ads_logical, other.ads_allocated);
        self.reparse_tag = self.reparse_tag.or(other.reparse_tag);
        self.has_reparse_attr |= other.has_reparse_attr;
    }

    fn add_ads(&mut self, count: u32, logical: u64, allocated: u64) {
        self.ads_count = self.ads_count.saturating_add(count);
        self.ads_logical = self.ads_logical.saturating_add(logical);
        self.ads_allocated = self.ads_allocated.saturating_add(allocated);
    }

    /// Adds one attribute. Fails on malformed values of the attributes it interprets.
    fn add(&mut self, attr: &Attr<'_>) -> Result<(), ()> {
        match attr.ty {
            ATTR_STANDARD_INFORMATION => {
                let Body::Resident(v) = attr.body else {
                    return Err(());
                };
                if self.si.is_none() {
                    self.si = Some(StdInfo {
                        created: u64_at(v, 0x00).ok_or(())?,
                        modified: u64_at(v, 0x08).ok_or(())?,
                        accessed: u64_at(v, 0x18).ok_or(())?,
                        attrs: u32_at(v, 0x20).ok_or(())?,
                    });
                }
            }
            ATTR_FILE_NAME => {
                let Body::Resident(v) = attr.body else {
                    return Err(());
                };
                let parent_frn = u64_at(v, 0x00).ok_or(())?;
                let name_len = usize::from(u8_at(v, 0x40).ok_or(())?);
                let namespace = u8_at(v, 0x41).ok_or(())?;
                let raw = v
                    .get(span(0x42, name_len * 2, v.len()).ok_or(())?)
                    .ok_or(())?;
                if self.fn_times.is_none() {
                    self.fn_times = Some([
                        u64_at(v, 0x08).ok_or(())?,
                        u64_at(v, 0x10).ok_or(())?,
                        u64_at(v, 0x20).ok_or(())?,
                    ]);
                }
                if self.fn_reparse == 0 {
                    self.fn_reparse = u32_at(v, 0x3C).ok_or(())?;
                }
                if namespace != NAMESPACE_DOS && self.names.len() >= MAX_NAMES_PER_ENTRY {
                    self.names_dropped = self.names_dropped.saturating_add(1);
                } else if namespace != NAMESPACE_DOS {
                    let name = raw
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    self.names.push(MftName { parent_frn, name });
                }
            }
            ATTR_DATA => {
                if let Some(size) = stream_size(attr) {
                    if attr.name.is_empty() {
                        self.data.get_or_insert(size);
                    } else if attr.name_is(WOF_STREAM) && self.wof.is_none() {
                        self.wof = Some(size);
                    } else {
                        self.add_ads(1, size.logical, size.allocated);
                    }
                }
            }
            ATTR_REPARSE_POINT => {
                self.has_reparse_attr = true;
                if let Body::Resident(v) = attr.body {
                    self.reparse_tag = Some(u32_at(v, 0).ok_or(())?);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// What a base record's `$ATTRIBUTE_LIST` says about its extension records.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum AttrList {
    /// No attribute list: the record is complete on its own.
    #[default]
    Absent,
    /// Resident list: the distinct extension records `(record number, sequence)`.
    Resident(Vec<(u64, u16)>),
    /// Non-resident or unparsable list: the extension records are not known up front.
    Unknown,
}

/// Size of an `$ATTRIBUTE_LIST` entry without its name.
const LIST_ENTRY_MIN: usize = 0x1A;

/// Extension records listed in a resident attribute list value, excluding `own_record`.
/// `None` if the list is malformed.
pub(crate) fn list_segments(v: &[u8], own_record: u64) -> Option<Vec<(u64, u16)>> {
    let mut seen = std::collections::HashSet::new();
    let mut out: Vec<(u64, u16)> = Vec::new();
    for e in list_entries(v) {
        let e = e.ok()?;
        let rec = e.segment & FRN_RECORD_MASK;
        let seq = (e.segment >> 48) as u16;
        if rec != own_record && seen.insert((rec, seq)) {
            out.push((rec, seq));
        }
    }
    Some(out)
}

/// One `$ATTRIBUTE_LIST` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ListEntry {
    pub ty: u32,
    pub name_len: u8,
    pub start_vcn: u64,
    /// File reference of the record holding the attribute.
    pub segment: u64,
}

/// Iterates the entries of an attribute list value; yields `Err(())` once on malformed data.
pub(crate) fn list_entries(v: &[u8]) -> impl Iterator<Item = Result<ListEntry, ()>> + '_ {
    let mut off = 0usize;
    let mut failed = false;
    std::iter::from_fn(move || {
        if failed || off >= v.len() {
            return None;
        }
        let parse = || -> Option<(ListEntry, usize)> {
            let len = usize::from(u16_at(v, off + 4)?);
            if len < LIST_ENTRY_MIN || span(off, len, v.len()).is_none() {
                return None;
            }
            let e = ListEntry {
                ty: u32_at(v, off)?,
                name_len: u8_at(v, off + 6)?,
                start_vcn: u64_at(v, off + 8)?,
                segment: u64_at(v, off + 0x10)?,
            };
            Some((e, len))
        };
        match parse() {
            Some((e, len)) => {
                off += len;
                Some(Ok(e))
            }
            None => {
                failed = true;
                Some(Err(()))
            }
        }
    })
}

/// Everything the parser keeps from one record.
#[derive(Debug, Default)]
pub(crate) struct RecordInfo {
    pub header: Header,
    pub accum: Accum,
    pub list: AttrList,
}

/// Parses a record (fixups applied in place) into `out`. Attributes are interpreted only
/// for in-use records.
pub(crate) fn parse(
    rec: &mut [u8],
    record_number: u64,
    out: &mut RecordInfo,
) -> Result<(), RecordError> {
    out.header = prepare(rec)?;
    out.accum = Accum::default();
    out.list = AttrList::Absent;
    if !out.header.in_use() {
        return Ok(());
    }
    for attr in AttrIter::new(rec, &out.header) {
        let attr = attr.map_err(|()| RecordError::CorruptAttribute)?;
        if attr.ty == ATTR_ATTRIBUTE_LIST {
            out.list = match attr.body {
                Body::Resident(v) => {
                    list_segments(v, record_number).map_or(AttrList::Unknown, AttrList::Resident)
                }
                Body::NonResident(_) => AttrList::Unknown,
            };
        } else {
            out.accum
                .add(&attr)
                .map_err(|()| RecordError::CorruptAttribute)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{NS_DOS, NS_POSIX, NS_WIN32, NS_WIN32_DOS, RecordBuilder, list_entry};

    fn parse_built(b: &RecordBuilder, n: u64) -> Result<RecordInfo, RecordError> {
        let mut rec = b.build();
        let mut info = RecordInfo::default();
        parse(&mut rec, n, &mut info).map(|()| info)
    }

    #[test]
    fn parses_basic_file() {
        let b = RecordBuilder::new(1024)
            .si(0x20, [1, 2, 3])
            .name(5 | 5 << 48, "hello.txt", NS_WIN32)
            .name(5 | 5 << 48, "HELLO~1.TXT", NS_DOS)
            .data_resident("", 300);
        let info = parse_built(&b, 40).unwrap();
        assert!(info.header.in_use() && !info.header.is_dir());
        let a = &info.accum;
        assert_eq!(
            a.si,
            Some(StdInfo {
                attrs: 0x20,
                created: 1,
                modified: 2,
                accessed: 3
            })
        );
        assert_eq!(a.names.len(), 1, "DOS name excluded");
        assert_eq!(String::from_utf16_lossy(&a.names[0].name), "hello.txt");
        assert_eq!(
            a.data,
            Some(Size {
                logical: 300,
                allocated: 0
            })
        );
        assert_eq!(info.list, AttrList::Absent);
    }

    #[test]
    fn keeps_posix_win32_and_combined_names() {
        let b = RecordBuilder::new(1024)
            .si(0, [0; 3])
            .name(5, "a", NS_POSIX)
            .name(6, "b", NS_WIN32)
            .name(7, "c", NS_WIN32_DOS)
            .name(8, "D", NS_DOS);
        let names: Vec<_> = parse_built(&b, 40)
            .unwrap()
            .accum
            .names
            .iter()
            .map(|n| n.parent_frn)
            .collect();
        assert_eq!(names, [5, 6, 7]);
    }

    #[test]
    fn stream_sizes() {
        let b = RecordBuilder::new(4096)
            .si(0, [0; 3])
            .name(5, "f", NS_WIN32)
            .data_nonresident("", 0, &[(10, Some(100))], 40960, 40000, None, 0)
            .data_nonresident(
                "comp",
                0,
                &[(16, Some(200))],
                65536,
                65536,
                Some(8192),
                0x0001,
            )
            .data_nonresident("sparse", 0, &[(16, None)], 65536, 65536, Some(4096), 0x8000)
            .data_nonresident("ext", 3, &[(1, Some(300))], 0, 0, None, 0)
            .data_resident("zone", 26);
        let a = parse_built(&b, 40).unwrap().accum;
        assert_eq!(
            a.data,
            Some(Size {
                logical: 40000,
                allocated: 40960
            })
        );
        assert_eq!(a.ads_count, 3, "non-first extent not counted");
        assert_eq!(a.ads_logical, 65536 * 2 + 26);
        assert_eq!(a.ads_allocated, 8192 + 4096);
    }

    #[test]
    fn total_allocated_ignored_without_flags() {
        let b = RecordBuilder::new(1024)
            .si(0, [0; 3])
            .name(5, "f", NS_WIN32)
            .data_nonresident("", 0, &[(2, Some(9))], 8192, 5000, Some(1), 0);
        assert_eq!(
            parse_built(&b, 40).unwrap().accum.data,
            Some(Size {
                logical: 5000,
                allocated: 8192
            })
        );
    }

    #[test]
    fn reparse_and_wof() {
        let b = RecordBuilder::new(1024)
            .si(0x400, [0; 3])
            .name_full(5, "w", NS_WIN32, 0x8000_0017)
            .reparse(0x8000_0017)
            .data_nonresident("", 0, &[(4, None)], 16384, 10000, Some(0), 0x8000)
            .data_nonresident(
                "WofCompressedData",
                0,
                &[(1, Some(50))],
                4096,
                3000,
                None,
                0,
            );
        let a = parse_built(&b, 40).unwrap().accum;
        assert_eq!(a.reparse_tag, Some(0x8000_0017));
        assert_eq!(a.fn_reparse, 0x8000_0017);
        assert_eq!(
            a.wof,
            Some(Size {
                logical: 3000,
                allocated: 4096
            })
        );
        assert_eq!(a.ads_count, 0);
        assert_eq!(
            a.data,
            Some(Size {
                logical: 10000,
                allocated: 0
            })
        );
    }

    #[test]
    fn attribute_lists() {
        let entries = [
            list_entry(0x10, "", 0, 40 | 1 << 48),
            list_entry(0x30, "", 0, 41 | 2 << 48),
            list_entry(0x80, "", 0, 41 | 2 << 48),
            list_entry(0x80, "", 100, 42 | 3 << 48),
        ];
        let b = RecordBuilder::new(1024).si(0, [0; 3]).attr_list(&entries);
        assert_eq!(
            parse_built(&b, 40).unwrap().list,
            AttrList::Resident(vec![(41, 2), (42, 3)])
        );
        let b = RecordBuilder::new(1024)
            .si(0, [0; 3])
            .attr_list_nonresident(&[(1, Some(7))], 512);
        assert_eq!(parse_built(&b, 40).unwrap().list, AttrList::Unknown);
        // Malformed entry length.
        let mut bad = entries.concat();
        bad[4] = 3;
        let b = RecordBuilder::new(1024).si(0, [0; 3]).attr_list_raw(&bad);
        assert_eq!(parse_built(&b, 40).unwrap().list, AttrList::Unknown);
    }

    #[test]
    fn header_and_attribute_errors() {
        let good = RecordBuilder::new(1024)
            .si(0, [0; 3])
            .name(5, "x", NS_WIN32);
        let mut rec = vec![0u8; 1024];
        let mut info = RecordInfo::default();
        assert_eq!(parse(&mut rec, 1, &mut info), Err(RecordError::Empty));
        rec[0..4].copy_from_slice(b"BAAD");
        assert_eq!(parse(&mut rec, 1, &mut info), Err(RecordError::BadMagic));

        let mut rec = good.build();
        rec[510] ^= 0xFF;
        assert_eq!(parse(&mut rec, 1, &mut info), Err(RecordError::BadFixup));

        let mut raw = good.build_raw();
        raw[0x18..0x1C].copy_from_slice(&2000u32.to_le_bytes()); // used > size
        assert_eq!(
            parse(&mut good.protect(raw), 1, &mut info),
            Err(RecordError::BadHeader)
        );

        let mut raw = good.build_raw();
        let first = usize::from(u16::from_le_bytes([raw[0x14], raw[0x15]]));
        raw[first + 4..first + 8].copy_from_slice(&0x10_0000u32.to_le_bytes()); // attr length
        assert_eq!(
            parse(&mut good.protect(raw), 1, &mut info),
            Err(RecordError::CorruptAttribute)
        );

        // Not-in-use records parse without looking at attributes.
        let mut raw = good.clone().not_in_use().build_raw();
        raw[first + 4..first + 8].copy_from_slice(&0x10_0000u32.to_le_bytes());
        assert_eq!(parse(&mut good.protect(raw), 1, &mut info), Ok(()));
        assert!(!info.header.in_use());
    }

    #[test]
    fn truncated_values_are_corrupt() {
        let mut info = RecordInfo::default();
        let b =
            RecordBuilder::new(1024).attr_resident(ATTR_STANDARD_INFORMATION, "", 0, &[0u8; 0x10]);
        assert_eq!(
            parse(&mut b.build(), 1, &mut info),
            Err(RecordError::CorruptAttribute)
        );
        let mut v = vec![0u8; 0x42];
        v[0x40] = 10; // name length beyond the value
        let b = RecordBuilder::new(1024).attr_resident(ATTR_FILE_NAME, "", 0, &v);
        assert_eq!(
            parse(&mut b.build(), 1, &mut info),
            Err(RecordError::CorruptAttribute)
        );
    }
}
