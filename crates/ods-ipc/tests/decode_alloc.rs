//! Verifies that decoding untrusted frames allocates at most a small constant
//! factor of the frame length, using a counting global allocator.
//!
//! Everything runs in a single `#[test]` so no other test thread disturbs the
//! counters.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};

use ods_ipc::{
    MAX_NAMES_PER_RECORD, MAX_RECORDS_PER_BATCH, MAX_SERVER_FRAME_LEN, MessageReader, RecordBatch,
    ServerMsg, WireName, WireRecord, decode,
};

struct Counting;

static CURRENT: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn add(n: usize) {
    let now = CURRENT.fetch_add(n, Ordering::SeqCst) + n;
    PEAK.fetch_max(now, Ordering::SeqCst);
}

// SAFETY: forwards to the system allocator and only updates counters.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: same contract as the caller's.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            add(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: same contract as the caller's.
        unsafe { System.dealloc(ptr, layout) };
        CURRENT.fetch_sub(layout.size(), Ordering::SeqCst);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: same contract as the caller's.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            // Count the transient overlap of old and new blocks pessimistically.
            add(new_size);
            CURRENT.fetch_sub(layout.size(), Ordering::SeqCst);
        }
        p
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// Peak extra bytes allocated while running `f` (results are dropped inside).
fn peak_during<T>(f: impl FnOnce() -> T) -> usize {
    let base = CURRENT.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    let out = f();
    drop(out);
    PEAK.load(Ordering::SeqCst) - base
}

fn varint(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn record(names: usize) -> WireRecord {
    WireRecord {
        frn: 0,
        is_dir: false,
        attrs: 0,
        reparse_tag: 0,
        logical: 0,
        allocated: 0,
        created: 0,
        modified: 0,
        accessed: 0,
        link_count: 0,
        ads_count: 0,
        ads_logical: 0,
        ads_allocated: 0,
        names: vec![
            WireName {
                parent_frn: 0,
                name: vec![b'a'.into()],
            };
            names
        ],
    }
}

/// Worst-case amplification accepted for a valid frame.
const MAX_FACTOR: usize = 16;
/// Fixed slack (preallocation caps, error values).
const SLACK: usize = 64 * 1024;

#[test]
fn decode_memory_is_bounded_by_frame_size() {
    // 1. Valid frame that maximizes amplification: minimal 3-byte names,
    //    each decoding into a 32-byte WireName plus a 2-byte heap buffer.
    let records = (MAX_SERVER_FRAME_LEN - 64) / (3 * MAX_NAMES_PER_RECORD + 16);
    let payload = postcard::to_stdvec(&ServerMsg::RecordBatch(RecordBatch {
        records: vec![record(MAX_NAMES_PER_RECORD); records],
    }))
    .unwrap();
    assert!(payload.len() <= MAX_SERVER_FRAME_LEN);
    let peak = peak_during(|| decode::<ServerMsg>(&payload).unwrap());
    eprintln!(
        "names-heavy frame: {} bytes -> peak {} bytes ({:.1}x)",
        payload.len(),
        peak,
        peak as f64 / payload.len() as f64
    );
    assert!(peak <= payload.len() * MAX_FACTOR + SLACK);

    // 2. Valid frame of many name-less records (record-count cap).
    let payload = postcard::to_stdvec(&ServerMsg::RecordBatch(RecordBatch {
        records: vec![record(0); MAX_RECORDS_PER_BATCH],
    }))
    .unwrap();
    let peak = peak_during(|| decode::<ServerMsg>(&payload).unwrap());
    eprintln!(
        "record-heavy frame: {} bytes -> peak {} bytes ({:.1}x)",
        payload.len(),
        peak,
        peak as f64 / payload.len() as f64
    );
    assert!(peak <= payload.len() * MAX_FACTOR + SLACK);

    // 3. Hostile length prefixes without backing data: batch claims the
    //    maximum record count, the first record claims the maximum name count
    //    and the first name claims 255 units; then the frame ends.
    let mut payload = vec![2u8]; // RecordBatch variant
    varint(MAX_RECORDS_PER_BATCH as u64, &mut payload);
    payload.extend_from_slice(&[0; 13]); // fixed fields of one record, all zero
    varint(MAX_NAMES_PER_RECORD as u64, &mut payload);
    payload.push(0); // parent
    varint(255, &mut payload);
    let peak = peak_during(|| assert!(decode::<ServerMsg>(&payload).is_err()));
    eprintln!("hostile lengths: peak {peak} bytes");
    assert!(peak <= SLACK);

    // 4. Absurd sequence lengths are rejected without allocating.
    for len in [u64::from(u32::MAX), u64::MAX] {
        let mut payload = vec![2u8];
        varint(len, &mut payload);
        let peak = peak_during(|| assert!(decode::<ServerMsg>(&payload).is_err()));
        assert!(peak <= 4096, "len {len}: peak {peak}");
    }

    // 5. A frame header announcing the maximum length while the stream holds
    //    only a few bytes must not allocate the announced size.
    let mut stream = (MAX_SERVER_FRAME_LEN as u32).to_le_bytes().to_vec();
    stream.extend_from_slice(&[0; 10]);
    let peak = peak_during(|| {
        let mut r = MessageReader::<_, ServerMsg>::new(Cursor::new(stream.clone()));
        assert!(r.recv().is_err());
    });
    eprintln!("lying header: peak {peak} bytes");
    assert!(peak <= SLACK);
}
