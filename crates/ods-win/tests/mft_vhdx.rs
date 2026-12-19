//! M2-02: the MFT parser and the fast-scan record mapping against a real NTFS volume that the
//! test builds itself, compared with the walk scanner on the same volume.
//!
//! The test creates a small expandable VHDX with `diskpart`, formats it NTFS, assigns a free
//! drive letter, fills it with the cases the parser must get right (hardlinks, a file with
//! hundreds of names so its `$FILE_NAME`s spill into extension records, sparse, NTFS-compressed
//! and WOF-compressed files, alternate data streams, resident files, a junction and symbolic
//! links, a deep tree with paths beyond `MAX_PATH`, a directory with thousands of entries),
//! reads the `$MFT` in-process through [`RawVolume`] and [`MftReader`], maps the records like
//! the fast scan does and compares the result with a walk of the same volume. The VHDX is
//! detached and deleted afterwards, also when an assertion fails.
//!
//! It needs an elevated process (raw volume access, `diskpart`) and touches disks, so it is
//! `#[ignore]`d **and** does nothing unless `ODS_VHDX_TESTS=1` (CI's Windows runners are
//! elevated and set it):
//!
//! ```text
//! set ODS_VHDX_TESTS=1
//! cargo test -p ods-win --test mft_vhdx -- --ignored --nocapture
//! ```
//!
//! `ODS_VHDX_DUMP_MFT=<file>` additionally writes the raw `$MFT` of the test volume (synthetic
//! data only) to `<file>`, e.g. to derive parser fixtures for `ods_mft::parse_mft_bytes`.
#![cfg(windows)]
#![allow(unsafe_code, clippy::print_stdout)]

mod common;

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ods_core::aggregate::{AggregatedTree, SizeMode};
use ods_core::model::NodeFlags;
use ods_core::volume::VolumeProvider;
use ods_ipc::{VolumeSpec, WireRecord};
use ods_mft::{MftEntry, MftReader, VolumeRead};
use ods_win::elevation::is_elevated;
use ods_win::mft_pipe::RawVolume;
use ods_win::mft_scanner::diag::{DropAnalysis, PathMask};
use ods_win::volume::WinVolumeProvider;
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FlushFileBuffers,
    GetLogicalDrives, OPEN_EXISTING,
};
use windows::core::HSTRING;

const ENV: &str = "ODS_VHDX_TESTS";
/// Size of the test volume.
const VHDX_MIB: u32 = 512;
/// Files in the large directory.
const MANY: usize = 5000;
/// Names of the heavily hardlinked file (more than fit into one 1 KiB record).
const LINKS: usize = 300;
/// Depth of the deep tree (`level_NN` components: well beyond `MAX_PATH`).
const DEPTH: usize = 40;

// ---------------------------------------------------------------------------------------------
// The VHDX
// ---------------------------------------------------------------------------------------------

fn diskpart(script: &str, dir: &Path) -> Result<String, String> {
    let file = dir.join(format!("diskpart-{}.txt", std::process::id()));
    std::fs::write(&file, script).map_err(|e| e.to_string())?;
    let out = Command::new("diskpart")
        .arg("/s")
        .arg(&file)
        .output()
        .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&file);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if out.status.success() {
        Ok(text)
    } else {
        Err(format!(
            "diskpart failed ({}):\n{script}\n{text}",
            out.status
        ))
    }
}

fn free_drive_letter() -> u8 {
    // SAFETY: no arguments; returns a bit mask of the used drive letters.
    let used = unsafe { GetLogicalDrives() };
    (b'G'..=b'Y')
        .rev()
        .find(|l| used & (1 << (l - b'A')) == 0)
        .expect("no free drive letter")
}

/// An attached, formatted VHDX. Detached and deleted on drop.
struct Vhdx {
    dir: PathBuf,
    file: PathBuf,
    letter: u8,
}

impl Vhdx {
    fn create() -> Self {
        let dir = std::env::temp_dir().join(format!("ods-vhdx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let file = dir.join("ods-test.vhdx");
        let letter = free_drive_letter();
        let v = Self { dir, file, letter };
        let f = v.file.display();
        let script = format!(
            "create vdisk file=\"{f}\" maximum={VHDX_MIB} type=expandable\n\
             select vdisk file=\"{f}\"\n\
             attach vdisk\n\
             convert mbr\n\
             create partition primary\n\
             format fs=ntfs quick label=ODSTEST\n\
             assign letter={}\n",
            char::from(letter)
        );
        if let Err(e) = diskpart(&script, &v.dir) {
            panic!("{e}");
        }
        // The new volume may take a moment to mount.
        for _ in 0..50 {
            if v.root().join(".").exists() {
                return v;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        panic!("volume {} did not appear", v.mount());
    }

    fn mount(&self) -> String {
        format!("{}:", char::from(self.letter))
    }

    fn root(&self) -> PathBuf {
        PathBuf::from(format!(r"{}\", self.mount()))
    }
}

impl Drop for Vhdx {
    fn drop(&mut self) {
        let script = format!(
            "select vdisk file=\"{}\"\ndetach vdisk\n",
            self.file.display()
        );
        if let Err(e) = diskpart(&script, &self.dir) {
            eprintln!("cleanup: {e}");
        }
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            eprintln!("cleanup: cannot remove {}: {e}", self.dir.display());
        }
    }
}

/// Writes all cached file system data of the volume to disk, so that raw reads of the
/// `$MFT` see every change (needs write access to the volume, i.e. elevation).
fn flush_volume(mount: &str) {
    let path = HSTRING::from(format!(r"\\.\{mount}"));
    // SAFETY: valid NUL-terminated path; no security attributes or template.
    let h = unsafe {
        CreateFileW(
            &path,
            GENERIC_READ.0 | GENERIC_WRITE.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .expect("open volume for flushing");
    // SAFETY: `h` is a valid volume handle opened above, closed exactly once.
    unsafe {
        FlushFileBuffers(h).expect("flush volume");
        let _ = CloseHandle(h);
    }
}

// ---------------------------------------------------------------------------------------------
// Fixture content
// ---------------------------------------------------------------------------------------------

fn cmd(program: &str, args: &[&str], cwd: &Path) -> bool {
    match Command::new(program).args(args).current_dir(cwd).output() {
        Ok(o) if o.status.success() => true,
        Ok(o) => {
            eprintln!(
                "{program} {args:?} failed ({}): {}{}",
                o.status,
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            );
            false
        }
        Err(e) => {
            eprintln!("{program} {args:?}: {e}");
            false
        }
    }
}

/// What could be created (WOF needs the WOF driver).
struct Fixture {
    wof: bool,
}

fn compressible(len: usize) -> Vec<u8> {
    b"OpenDiskSaver test data, highly compressible. "
        .iter()
        .copied()
        .cycle()
        .take(len)
        .collect()
}

fn populate(root: &Path) -> Fixture {
    let mk = |p: &str| std::fs::create_dir_all(root.join(p)).expect("mkdir");
    let put = |p: &str, data: &[u8]| std::fs::write(root.join(p), data).expect("write");

    // A directory with many entries ($INDEX_ALLOCATION), resident and non-resident files.
    mk("many");
    for i in 0..MANY {
        let len = match i % 3 {
            0 => 0,
            1 => 100,
            _ => 5000,
        };
        put(&format!("many/f{i:05}.bin"), &vec![b'x'; len]);
    }

    // Hardlinks across directories.
    mk("links");
    mk("other");
    put("links/a.bin", &vec![b'h'; 70_000]);
    std::fs::hard_link(root.join("links/a.bin"), root.join("links/b.bin")).expect("link");
    std::fs::hard_link(root.join("links/a.bin"), root.join("other/c.bin")).expect("link");

    // One file with so many names that its $FILE_NAMEs live in extension records.
    mk("manylinks");
    put("manylinks/n000.bin", &vec![b'm'; 9000]);
    for i in 1..LINKS {
        std::fs::hard_link(
            root.join("manylinks/n000.bin"),
            root.join(format!("manylinks/n{i:03}.bin")),
        )
        .expect("link");
    }

    // Sparse: 64 MiB logical, almost nothing allocated.
    mk("sparse");
    put("sparse/s.bin", b"");
    assert!(
        cmd(
            "fsutil",
            &["sparse", "setflag", "s.bin"],
            &root.join("sparse")
        ),
        "fsutil sparse setflag"
    );
    std::fs::OpenOptions::new()
        .write(true)
        .open(root.join("sparse/s.bin"))
        .expect("open sparse")
        .set_len(64 << 20)
        .expect("extend sparse");

    // NTFS (LZNT1) compression.
    mk("comp");
    put("comp/c.txt", &compressible(1 << 20));
    assert!(
        cmd("compact", &["/c", "/q", "c.txt"], &root.join("comp")),
        "compact /c"
    );

    // WOF (CompactOS-style) compression: data in the WofCompressedData stream.
    mk("wof");
    put("wof/w.bin", &compressible(1 << 20));
    let wof = cmd(
        "compact",
        &["/c", "/q", "/exe:xpress4k", "w.bin"],
        &root.join("wof"),
    );
    if !wof {
        eprintln!("NOTE: WOF compression unavailable; WOF checks skipped");
    }

    // Alternate data streams.
    mk("ads");
    put("ads/host.txt", b"main stream");
    put("ads/host.txt:extra", &vec![b'a'; 20_000]);
    put("ads/host.txt:tiny", b"tiny");

    // Resident (tiny) file.
    mk("tiny");
    put("tiny/t.txt", b"hello");

    // Links: junction, directory symlink, file symlink (never followed).
    mk("target/inner");
    put("target/inner/t.bin", &vec![b't'; 3000]);
    assert!(
        cmd("cmd", &["/c", "mklink", "/J", "junc", "target"], root),
        "mklink /J"
    );
    assert!(
        cmd("cmd", &["/c", "mklink", "/D", "symd", "target"], root),
        "mklink /D"
    );
    assert!(
        cmd(
            "cmd",
            &["/c", "mklink", "symf", r"target\inner\t.bin"],
            root
        ),
        "mklink"
    );

    // A deep tree with a path longer than MAX_PATH.
    let mut deep = root.join("deep");
    for i in 0..DEPTH {
        deep.push(format!("level_{i:02}"));
    }
    std::fs::create_dir_all(&deep).expect("deep tree");
    std::fs::write(deep.join("bottom.bin"), vec![b'd'; 4096]).expect("deep file");

    Fixture { wof }
}

// ---------------------------------------------------------------------------------------------
// Reading the MFT
// ---------------------------------------------------------------------------------------------

fn read_mft(mount: &str) -> Vec<WireRecord> {
    let spec = VolumeSpec::parse(mount).expect("spec");
    let volume = RawVolume::open(&spec).unwrap_or_else(|e| panic!("open volume: {e:?}"));
    let mut reader = MftReader::open(volume).expect("MFT reader");
    if let Some(path) = std::env::var_os("ODS_VHDX_DUMP_MFT") {
        dump_mft(&spec, &reader, Path::new(&path));
    }
    let mut entries: Vec<MftEntry> = Vec::new();
    let stats = reader
        .scan(&mut |e: MftEntry| {
            entries.push(e);
            ControlFlow::Continue(())
        })
        .expect("MFT scan");
    println!("MFT stats: {stats:?}");
    assert_eq!(stats.skipped(), 0, "records skipped: {stats:?}");
    assert_eq!(stats.incomplete_entries, 0, "incomplete entries: {stats:?}");
    assert_eq!(stats.names_dropped, 0, "names dropped: {stats:?}");
    entries
        .into_iter()
        .filter_map(common::entry_to_wire)
        .collect()
}

/// Writes the `$MFT` records (concatenated data runs) to `out`.
fn dump_mft(spec: &VolumeSpec, reader: &MftReader<RawVolume>, out: &Path) {
    let mut volume = RawVolume::open(spec).expect("second volume handle");
    let cluster = u64::from(reader.boot().cluster_size);
    let want = reader.record_count() * u64::from(reader.boot().record_size);
    let mut bytes: Vec<u8> = Vec::new();
    for run in reader.mft_runs() {
        let len = usize::try_from(run.clusters * cluster).expect("run size");
        let mut buf = vec![0u8; len];
        if let Some(lcn) = run.lcn {
            volume.read_at(lcn * cluster, &mut buf).expect("read run");
        }
        bytes.extend_from_slice(&buf);
    }
    bytes.truncate(usize::try_from(want).expect("MFT size"));
    std::fs::write(out, &bytes).expect("write MFT dump");
    println!("wrote {} bytes of $MFT to {}", bytes.len(), out.display());
}

// ---------------------------------------------------------------------------------------------
// Comparison
// ---------------------------------------------------------------------------------------------

/// `(logical, allocated)` of the file at `path`, link-extra rows resolved to their owner.
fn sizes(agg: &AggregatedTree, path: &[&str]) -> (u64, u64) {
    let id = common::lookup(agg, path).unwrap_or_else(|| panic!("{path:?} missing"));
    let id = agg.link_owner(id).unwrap_or(id);
    (
        agg.size(id, SizeMode::Logical),
        agg.size(id, SizeMode::Allocated),
    )
}

/// What a directory listing may report as the allocation of a resident file of `len` bytes: its
/// size rounded up to 8. The data lives inside the MFT record, so the MFT scan reports 0.
fn resident_rounded(len: u64) -> u64 {
    len.next_multiple_of(8)
}

fn flags(agg: &AggregatedTree, path: &[&str]) -> NodeFlags {
    let id = common::lookup(agg, path).unwrap_or_else(|| panic!("{path:?} missing"));
    agg.table().flags(id)
}

#[test]
#[ignore = "creates, formats and attaches a VHDX; needs administrator and ODS_VHDX_TESTS=1"]
fn vhdx_mft_matches_walk() {
    if std::env::var(ENV).as_deref() != Ok("1") {
        eprintln!("SKIP: set {ENV}=1 to run (creates and attaches a VHDX; administrator)");
        return;
    }
    assert!(is_elevated(), "{ENV}=1 needs an elevated process");

    let vhd = Vhdx::create();
    let mount = vhd.mount();
    let root = vhd.root();
    println!("test volume {mount} at {}", vhd.file.display());
    let fx = populate(&root);
    flush_volume(&mount);

    let vol = WinVolumeProvider
        .list()
        .expect("volumes")
        .into_iter()
        .find(|v| v.mount_path.eq_ignore_ascii_case(&format!(r"{mount}\")))
        .expect("test volume listed")
        .info;
    let root_str = root.to_string_lossy().into_owned();

    let records = read_mft(&mount);
    let analysis = DropAnalysis::analyze(&records, &PathMask::default());
    print!("{}", analysis.report(20));
    assert_eq!(analysis.total_dropped(), 0, "the MFT mapping dropped names");

    let records = Arc::new(records);
    let mft_tree = common::scan_records(vol.clone(), Arc::clone(&records), &root_str);
    assert_eq!(mft_tree.outcome.orphaned, 0);
    let mft = common::agg(mft_tree);
    let walk_tree = common::walk_tree(vol, &root_str);
    println!("walk outcome: {:?}", walk_tree.outcome);
    let walk = common::agg(walk_tree);

    // Per-folder differential (printed in full; asserted for the fixture folders below).
    let mask = PathMask::default();
    let mft_sum = common::folder_summary(&mft, &mask, None);
    let walk_sum = common::folder_summary(&walk, &mask, None);
    common::print_diff(
        &mft_sum,
        &walk_sum,
        common::DiffThreshold { files: 1, bytes: 1 },
    );

    for folder in [
        "many",
        "links",
        "other",
        "manylinks",
        "sparse",
        "comp",
        "wof",
        "ads",
        "tiny",
        "target",
        "deep",
        "junc",
        "symd",
    ] {
        let m = &mft_sum[folder].stats;
        let w = &walk_sum[folder].stats;
        assert_eq!(
            (m.files, m.dirs, m.logical),
            (w.files, w.dirs, w.logical),
            "{folder}: files / dirs / logical differ (MFT {m:?}, walk {w:?})"
        );
        if folder != "wof" {
            let resident = match folder {
                "many" => resident_rounded(100) * (0..MANY).filter(|i| i % 3 == 1).count() as u64,
                "ads" => resident_rounded(11),
                "tiny" => resident_rounded(5),
                _ => 0,
            };
            assert!(
                w.allocated == m.allocated || w.allocated == m.allocated + resident,
                "{folder}: allocated differs (MFT {m:?}, walk {w:?}, resident {resident})"
            );
        }
    }
    assert_eq!(mft_sum["many"].stats.files, MANY as u64);
    assert_eq!(mft_sum["deep"].stats.dirs, DEPTH as u64);

    // Individual cases.
    for p in [
        &["links", "a.bin"][..],
        &["other", "c.bin"],
        &["manylinks", "n123.bin"],
        &["sparse", "s.bin"],
        &["comp", "c.txt"],
        &["ads", "host.txt"],
        &["tiny", "t.txt"],
    ] {
        let (m, w) = (sizes(&mft, p), sizes(&walk, p));
        let resident = match p[0] {
            "ads" | "tiny" => resident_rounded(m.0),
            _ => 0,
        };
        assert_eq!(m.0, w.0, "{p:?}");
        assert!(
            w.1 == m.1 || w.1 == m.1 + resident,
            "{p:?}: {m:?}, walk {w:?}"
        );
    }
    let (logical, allocated) = sizes(&mft, &["sparse", "s.bin"]);
    assert_eq!(logical, 64 << 20);
    assert!(allocated < 1 << 20, "sparse allocated {allocated}");
    let (logical, allocated) = sizes(&mft, &["comp", "c.txt"]);
    assert_eq!(logical, 1 << 20);
    assert!(allocated < logical / 2, "compressed allocated {allocated}");
    assert_eq!(sizes(&mft, &["tiny", "t.txt"]), (5, 0), "resident file");
    if fx.wof {
        let (logical, allocated) = sizes(&mft, &["wof", "w.bin"]);
        let (_, walk_allocated) = sizes(&walk, &["wof", "w.bin"]);
        println!("WOF file: logical {logical}, MFT allocated {allocated}, walk {walk_allocated}");
        assert_eq!(logical, 1 << 20);
        assert!(
            allocated > 0 && allocated < logical / 2,
            "WOF allocated must count WofCompressedData: {allocated}"
        );
    }

    // MFT-only columns.
    let t = mft.table();
    let n = common::lookup(&mft, &["manylinks", "n000.bin"]).expect("n000");
    assert_eq!(
        t.link_count(n),
        Some(LINKS as u32),
        "names from extension records"
    );
    let a = common::lookup(&mft, &["links", "a.bin"]).expect("a.bin");
    assert_eq!(t.link_count(a), Some(3));
    let h = common::lookup(&mft, &["ads", "host.txt"]).expect("host.txt");
    let streams = t.streams(h).expect("streams column");
    assert_eq!(streams.count, 2);
    assert!(streams.bytes >= 20_000, "{streams:?}");
    assert_eq!(
        mft_sum["manylinks"].stats.files, 1,
        "hardlinks charged once"
    );

    // Links are shown and never followed, by both scanners.
    for (p, f) in [
        ("junc", NodeFlags::NOT_FOLLOWED),
        ("symd", NodeFlags::NOT_FOLLOWED),
        ("symf", NodeFlags::NOT_FOLLOWED),
    ] {
        assert!(flags(&mft, &[p]).contains(f), "MFT {p}");
        assert!(flags(&walk, &[p]).contains(f), "walk {p}");
    }
    drop(records);
}
