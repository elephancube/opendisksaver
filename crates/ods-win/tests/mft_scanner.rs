//! `MftScanner` end to end over a real named pipe against an in-process helper server fed by a
//! synthetic NTFS image. No elevation, no UAC.
#![cfg(windows)]

use std::io;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ods_core::aggregate::aggregate;
use ods_core::model::{FsKind, NodeId, VolumeInfo};
use ods_core::scan::{CancelToken, ScanError, ScanProgress, ScanRoot, run_scan};
use ods_ipc::{ErrorKind, RemoteError, VolumeSpec};
use ods_mft::fixture::sample_volume;
use ods_mft::{MemVolume, VolumeRead};
use ods_win::mft_pipe::{ClientConfig, HelperArgs, MftSession, ServerConfig, ServerOutcome, serve};
use ods_win::mft_scanner::{MftFailure, MftScanner};

fn me() -> u32 {
    std::process::id()
}

fn volume() -> VolumeInfo {
    VolumeInfo {
        guid: r"\\?\Volume{00000000-0000-0000-0000-000000000002}\".into(),
        serial: 7,
        fs_kind: FsKind::Ntfs,
        fs_id_stable: true,
        label: "Fixture".into(),
        total: 1 << 30,
        free: 1 << 29,
    }
}

struct SlowVolume {
    inner: MemVolume,
    delay: Duration,
}

impl VolumeRead for SlowVolume {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        thread::sleep(self.delay);
        self.inner.read_at(offset, buf)
    }
}

/// Starts an in-process server and a scanner whose session connects to it.
fn scanner_with_server<V: VolumeRead + Send + 'static>(
    volume_image: V,
) -> (MftScanner, JoinHandle<ServerOutcome>) {
    let args = HelperArgs::generate(me()).unwrap();
    let mut config = ServerConfig::new(args.clone());
    config.connect_timeout = Duration::from_secs(10);
    config.linger_timeout = Duration::from_secs(5);
    let server = thread::spawn(move || serve(&config, move |_: &VolumeSpec| Ok(volume_image)));
    let client = ClientConfig {
        connect_timeout: Duration::from_secs(10),
        ..ClientConfig::default()
    };
    let scanner = MftScanner::with_session_factory(
        volume(),
        Box::new(move || MftSession::connect(&args.pipe_name, me(), &args.nonce, &client)),
    );
    (scanner, server)
}

#[test]
fn scans_a_fixture_volume_into_a_tree() {
    let files = 2_000;
    let (scanner, server) = scanner_with_server(sample_volume(files));
    let progress = ScanProgress::new();
    let tree = run_scan(
        &scanner,
        &ScanRoot::new(r"C:\"),
        &progress,
        &CancelToken::new(),
    )
    .expect("scan");
    assert!(matches!(
        server.join().unwrap(),
        ServerOutcome::Completed(_)
    ));
    assert_eq!(tree.outcome.orphaned, 0);
    assert_eq!(tree.outcome.skipped_total(), 0);

    // Fixture: $MFT plus `files` user records under the root; every tenth index is a folder.
    let user_dirs = (16..16 + files).filter(|i| i % 10 == 0).count() as u64;
    let user_files = files as u64 - user_dirs;
    let expected_logical: u64 = (16..16 + files)
        .filter(|i| i % 10 != 0)
        .map(|i| (i % 512) as u64)
        .sum();
    let snap = progress.snapshot();
    assert_eq!(snap.dirs, user_dirs);
    assert_eq!(snap.files, user_files + 1); // + $MFT

    let agg = aggregate(tree);
    let root = agg.root();
    assert_eq!(agg.table().display_name(root), "");
    let s = agg.stats(root).unwrap();
    assert_eq!(u64::from(s.dir_count), user_dirs);
    assert_eq!(u64::from(s.file_count), user_files + 1);
    // $MFT's own logical size is the MFT length; user files add their resident sizes.
    assert!(
        s.logical >= expected_logical,
        "{} < {expected_logical}",
        s.logical
    );
    // Optional MFT-only columns are present.
    let cols = agg.table().columns();
    assert!(cols.fs_id && cols.link_count && cols.streams);
    let some_file = (1..agg.table().len() as u32)
        .map(NodeId)
        .find(|&i| agg.table().display_name(i) == "f17")
        .expect("f17");
    assert_eq!(agg.table().logical(some_file), 17);
    assert_eq!(agg.table().link_count(some_file), Some(1));
    assert!(agg.table().fs_id(some_file).is_some());
}

#[test]
fn cancelling_stops_the_scan_quickly() {
    let (scanner, server) = scanner_with_server(SlowVolume {
        inner: sample_volume(20_000),
        delay: Duration::from_millis(150),
    });
    let cancel = CancelToken::new();
    let c = cancel.clone();
    let t = Instant::now();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        c.cancel();
    });
    let err = run_scan(
        &scanner,
        &ScanRoot::new(r"C:\"),
        &ScanProgress::new(),
        &cancel,
    )
    .expect_err("cancelled");
    assert!(matches!(err, ScanError::Cancelled), "{err}");
    assert!(t.elapsed() < Duration::from_secs(8), "{:?}", t.elapsed());
    let _ = server.join();
}

#[test]
fn helper_errors_are_typed_for_the_fallback() {
    let args = HelperArgs::generate(me()).unwrap();
    let mut config = ServerConfig::new(args.clone());
    config.connect_timeout = Duration::from_secs(10);
    config.linger_timeout = Duration::from_secs(5);
    let server = thread::spawn(move || {
        serve(&config, |_: &VolumeSpec| -> Result<MemVolume, _> {
            Err(RemoteError::new(ErrorKind::AccessDenied, "nope"))
        })
    });
    let client = ClientConfig {
        connect_timeout: Duration::from_secs(10),
        ..ClientConfig::default()
    };
    let scanner = MftScanner::with_session_factory(
        volume(),
        Box::new(move || MftSession::connect(&args.pipe_name, me(), &args.nonce, &client)),
    );
    let err = run_scan(
        &scanner,
        &ScanRoot::new(r"C:\"),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .expect_err("remote failure");
    let failure = MftFailure::from_scan_error(&err).expect("typed failure");
    assert_eq!(failure.reason_code(), "unsupportedVolume");
    let _ = server.join();
}

#[test]
fn non_ntfs_image_is_reported_as_unsupported() {
    let (scanner, server) = scanner_with_server(MemVolume(vec![0; 64 * 1024]));
    let err = run_scan(
        &scanner,
        &ScanRoot::new(r"D:\"),
        &ScanProgress::new(),
        &CancelToken::new(),
    )
    .expect_err("not ntfs");
    assert_eq!(
        MftFailure::from_scan_error(&err).unwrap().reason_code(),
        "unsupportedVolume"
    );
    let _ = server.join();
}
