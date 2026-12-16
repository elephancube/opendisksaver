//! End-to-end tests of the MFT helper transport over real named pipes, without elevation.
//!
//! The server logic runs either in-process on a thread or in a child process (this test
//! binary re-launched via [`HelperLauncher::Direct`]), fed by synthetic NTFS images.
//!
//! The elevated flow against C: is `#[ignore]`d because it shows a UAC prompt:
//!
//! ```text
//! cargo build -p ods-mft-helper
//! cargo test -p ods-win --test mft_pipe elevated_scan_of_c -- --ignored --nocapture
//! ```
//!
//! Use a debug helper: a release helper only serves `opendisksaver.exe` from its own
//! directory, not this test binary.
#![cfg(windows)]

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ods_ipc::{ErrorKind, ProtocolError, ScanOptions, ServerMsg, VolumeSpec};
use ods_mft::fixture::{sample_entry_count, sample_volume};
use ods_mft::{MemVolume, VolumeRead};
use ods_win::mft_pipe::{
    ClientConfig, ClientError, EXIT_CLIENT_DISCONNECTED, HelperArgs, HelperLauncher, MftSession,
    ServerConfig, ServerOutcome, harden_process, serve,
};

/// Delays every read, so a scan takes long enough to be cancelled or interrupted.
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

/// Answers the first `fast` reads at once (boot sector, `$MFT` record 0), then blocks for
/// `delay` per read, like a hung disk.
struct HangingVolume {
    inner: MemVolume,
    fast: usize,
    delay: Duration,
}

impl VolumeRead for HangingVolume {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if self.fast == 0 {
            thread::sleep(self.delay);
        } else {
            self.fast -= 1;
        }
        self.inner.read_at(offset, buf)
    }
}

fn quick_server(args: HelperArgs) -> ServerConfig {
    let mut c = ServerConfig::new(args);
    c.connect_timeout = Duration::from_secs(10);
    c.handshake_timeout = Duration::from_secs(10);
    c.linger_timeout = Duration::from_secs(5);
    c
}

fn spawn_server<V: VolumeRead + Send + 'static>(
    config: ServerConfig,
    volume: V,
) -> JoinHandle<ServerOutcome> {
    thread::spawn(move || serve(&config, move |_spec: &VolumeSpec| Ok(volume)))
}

fn me() -> u32 {
    std::process::id()
}

fn client_config() -> ClientConfig {
    ClientConfig {
        connect_timeout: Duration::from_secs(10),
        ..ClientConfig::default()
    }
}

/// Reads until the terminal message; returns (records, terminal message).
fn drain(session: &mut MftSession) -> (u64, ServerMsg) {
    let mut records = 0u64;
    let mut last = None;
    while let Some(msg) = session.next_message().expect("valid stream") {
        if let ServerMsg::RecordBatch(b) = &msg {
            records += b.records.len() as u64;
        }
        last = Some(msg);
    }
    (records, last.expect("terminal message"))
}

/// A harmless long-running process whose PID stands in for "some other process".
fn other_process() -> Child {
    Command::new("ping")
        .args(["-n", "60", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn ping")
}

#[test]
fn full_scan_end_to_end() {
    let files = 5_000;
    let args = HelperArgs::generate(me()).unwrap();
    let server = spawn_server(quick_server(args.clone()), sample_volume(files));
    let mut session =
        MftSession::connect(&args.pipe_name, me(), &args.nonce, &client_config()).expect("connect");
    assert!(session.helper_version().starts_with("ods-win "));
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    let (records, last) = drain(&mut session);
    assert_eq!(records, sample_entry_count(files) as u64);
    let ServerMsg::Done(stats) = last else {
        panic!("expected Done, got {last:?}");
    };
    assert_eq!(stats.records_sent, records);
    assert_eq!(stats.records_skipped, 0);
    assert_eq!(session.tracker().records_received(), records);
    assert_eq!(session.tracker().started().unwrap().bytes_per_record, 1024);
    drop(session);
    match server.join().unwrap() {
        ServerOutcome::Completed(s) => assert_eq!(s.records_sent, records),
        other => panic!("unexpected outcome {other}"),
    }
}

#[test]
fn wrong_nonce_is_rejected() {
    let args = HelperArgs::generate(me()).unwrap();
    let server = spawn_server(quick_server(args.clone()), sample_volume(10));
    let mut bad = args.nonce;
    bad[0] ^= 1;
    let err = MftSession::connect(&args.pipe_name, me(), &bad, &client_config()).unwrap_err();
    assert!(matches!(err, ClientError::Protocol(_)), "{err}");
    match server.join().unwrap() {
        ServerOutcome::Handshake(ProtocolError::NonceMismatch) => {}
        other => panic!("unexpected outcome {other}"),
    }
}

#[test]
fn unexpected_client_pid_is_disconnected() {
    let mut other = other_process();
    let args = HelperArgs::generate(other.id()).unwrap();
    let server = spawn_server(quick_server(args.clone()), sample_volume(10));
    let err = MftSession::connect(&args.pipe_name, me(), &args.nonce, &client_config());
    assert!(err.is_err(), "client must not get a session");
    match server.join().unwrap() {
        ServerOutcome::WrongClient { pid } => assert_eq!(pid, me()),
        other => panic!("unexpected outcome {other}"),
    }
    let _ = other.kill();
    let _ = other.wait();
}

#[test]
fn unexpected_server_pid_is_rejected() {
    let args = HelperArgs::generate(me()).unwrap();
    let server = spawn_server(quick_server(args.clone()), sample_volume(10));
    let err =
        MftSession::connect(&args.pipe_name, me() + 1, &args.nonce, &client_config()).unwrap_err();
    assert!(
        matches!(err, ClientError::ServerPidMismatch { actual, .. } if actual == me()),
        "{err}"
    );
    // The server sees the client vanish during the handshake.
    assert!(matches!(
        server.join().unwrap(),
        ServerOutcome::Handshake(_)
    ));
}

#[test]
fn pipe_name_cannot_be_squatted() {
    let args = HelperArgs::generate(me()).unwrap();
    let _squatter = ods_win::pipe::Pipe::create_server(&args.pipe_name, &args.user_sid).unwrap();
    let outcome = serve(&quick_server(args), |_: &VolumeSpec| Ok(sample_volume(1)));
    assert!(matches!(outcome, ServerOutcome::Pipe(_)), "{outcome}");
}

#[test]
fn cancel_mid_scan() {
    let args = HelperArgs::generate(me()).unwrap();
    let volume = SlowVolume {
        inner: sample_volume(20_000),
        delay: Duration::from_millis(150),
    };
    let server = spawn_server(quick_server(args.clone()), volume);
    let mut session =
        MftSession::connect(&args.pipe_name, me(), &args.nonce, &client_config()).unwrap();
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    let first = session.next_message().unwrap().unwrap();
    assert!(matches!(first, ServerMsg::ScanStarted(_)), "{first:?}");
    // Cancel from another thread while this one is blocked reading the stream.
    let canceller = session.canceller();
    let t = Instant::now();
    let cancel_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(100));
        canceller.cancel();
    });
    let (records, last) = drain(&mut session);
    cancel_thread.join().unwrap();
    assert!(t.elapsed() < Duration::from_secs(5));
    match last {
        ServerMsg::Error(e) => assert_eq!(e.kind, ErrorKind::Cancelled),
        other => panic!("expected Error(Cancelled), got {other:?}"),
    }
    assert!(records < sample_entry_count(20_000) as u64);
    drop(session);
    assert!(matches!(server.join().unwrap(), ServerOutcome::Cancelled));
}

#[test]
fn server_stops_when_client_disconnects_mid_scan() {
    let args = HelperArgs::generate(me()).unwrap();
    let volume = SlowVolume {
        inner: sample_volume(20_000),
        delay: Duration::from_millis(300),
    };
    let server = spawn_server(quick_server(args.clone()), volume);
    let mut session =
        MftSession::connect(&args.pipe_name, me(), &args.nonce, &client_config()).unwrap();
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    assert!(matches!(
        session.next_message().unwrap(),
        Some(ServerMsg::ScanStarted(_))
    ));
    let t = Instant::now();
    drop(session);
    let outcome = server.join().unwrap();
    assert!(
        matches!(outcome, ServerOutcome::ClientDisconnected),
        "{outcome}"
    );
    assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
}

#[test]
fn server_gives_up_without_client() {
    let args = HelperArgs::generate(me()).unwrap();
    let mut config = quick_server(args);
    config.connect_timeout = Duration::from_millis(200);
    let outcome = serve(&config, |_: &VolumeSpec| Ok(sample_volume(1)));
    assert!(
        matches!(outcome, ServerOutcome::ConnectTimeout),
        "{outcome}"
    );
}

#[test]
fn server_exits_when_client_process_dies_before_connecting() {
    let mut other = other_process();
    let args = HelperArgs::generate(other.id()).unwrap();
    let server = spawn_server(quick_server(args), sample_volume(1));
    thread::sleep(Duration::from_millis(200));
    let t = Instant::now();
    other.kill().unwrap();
    let _ = other.wait();
    let outcome = server.join().unwrap();
    assert!(matches!(outcome, ServerOutcome::ClientGone), "{outcome}");
    assert!(t.elapsed() < Duration::from_secs(3));
}

#[test]
fn volume_open_error_is_reported() {
    let args = HelperArgs::generate(me()).unwrap();
    let config = quick_server(args.clone());
    let server = thread::spawn(move || {
        serve(&config, |_: &VolumeSpec| -> Result<MemVolume, _> {
            Err(ods_ipc::RemoteError::new(ErrorKind::AccessDenied, "nope"))
        })
    });
    let mut session =
        MftSession::connect(&args.pipe_name, me(), &args.nonce, &client_config()).unwrap();
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    let (_, last) = drain(&mut session);
    assert!(matches!(last, ServerMsg::Error(ref e) if e.kind == ErrorKind::AccessDenied));
    drop(session);
    assert!(matches!(server.join().unwrap(), ServerOutcome::Failed(_)));
}

#[test]
fn not_ntfs_is_reported() {
    let args = HelperArgs::generate(me()).unwrap();
    let server = spawn_server(quick_server(args.clone()), MemVolume(vec![0; 64 * 1024]));
    let mut session =
        MftSession::connect(&args.pipe_name, me(), &args.nonce, &client_config()).unwrap();
    session
        .start_scan(VolumeSpec::DriveLetter(b'D'), ScanOptions::default())
        .unwrap();
    let (_, last) = drain(&mut session);
    assert!(
        matches!(last, ServerMsg::Error(ref e) if e.kind == ErrorKind::NotNtfs),
        "{last:?}"
    );
    drop(session);
    let _ = server.join();
}

#[test]
fn client_running_another_image_is_refused() {
    let args = HelperArgs::generate(me()).unwrap();
    let mut config = quick_server(args.clone());
    let windir = std::env::var_os("SystemRoot").unwrap_or("C:\\Windows".into());
    config.client_image = Some(PathBuf::from(windir).join("System32").join("cmd.exe"));
    let outcome = serve(&config, |_: &VolumeSpec| Ok(sample_volume(1)));
    assert!(
        matches!(outcome, ServerOutcome::UntrustedClient { ref reason } if reason.contains("cmd.exe")),
        "{outcome}"
    );
    assert_eq!(outcome.exit_code(), 5);
    // No pipe was created.
    let err = MftSession::connect(
        &args.pipe_name,
        me(),
        &args.nonce,
        &ClientConfig {
            connect_timeout: Duration::from_millis(100),
            ..ClientConfig::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, ClientError::ConnectTimeout), "{err}");
}

#[test]
fn client_running_the_expected_image_is_served() {
    let args = HelperArgs::generate(me()).unwrap();
    let mut config = quick_server(args.clone());
    // Another spelling of the same file: compared canonically and case-insensitively.
    let exe = std::env::current_exe().unwrap();
    config.client_image = Some(PathBuf::from(exe.to_string_lossy().to_uppercase()));
    let server = spawn_server(config, sample_volume(10));
    let mut session =
        MftSession::connect(&args.pipe_name, me(), &args.nonce, &client_config()).unwrap();
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    let (_, last) = drain(&mut session);
    assert!(matches!(last, ServerMsg::Done(_)), "{last:?}");
    drop(session);
    assert!(matches!(
        server.join().unwrap(),
        ServerOutcome::Completed(_)
    ));
}

#[test]
fn client_of_another_user_is_refused() {
    let mut args = HelperArgs::generate(me()).unwrap();
    args.user_sid = "S-1-5-18".into();
    let outcome = serve(&quick_server(args), |_: &VolumeSpec| Ok(sample_volume(1)));
    assert!(
        matches!(outcome, ServerOutcome::UntrustedClient { ref reason } if reason.contains("runs as")),
        "{outcome}"
    );
}

#[test]
fn reused_client_pid_is_detected() {
    let mut args = HelperArgs::generate(me()).unwrap();
    args.client_created += 1;
    let outcome = serve(&quick_server(args), |_: &VolumeSpec| Ok(sample_volume(1)));
    assert!(matches!(outcome, ServerOutcome::ClientGone), "{outcome}");
}

#[test]
fn handshake_has_a_total_deadline() {
    let args = HelperArgs::generate(me()).unwrap();
    let mut config = quick_server(args.clone());
    config.handshake_deadline = Duration::from_millis(300);
    let server = thread::spawn(move || serve(&config, |_: &VolumeSpec| Ok(sample_volume(1))));
    // Connect but never say Hello.
    let t = Instant::now();
    let pipe =
        ods_win::pipe::Pipe::connect_client(&args.pipe_name, Duration::from_secs(10), || None)
            .unwrap();
    let outcome = server.join().unwrap();
    assert!(
        matches!(outcome, ServerOutcome::Handshake(ProtocolError::Io(ref e)) if e.kind() == io::ErrorKind::TimedOut),
        "{outcome}"
    );
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    drop(pipe);
}

#[test]
fn watchdog_stops_a_stalled_scan() {
    let args = HelperArgs::generate(me()).unwrap();
    let mut config = quick_server(args.clone());
    config.max_stall = Duration::from_millis(300);
    let volume = HangingVolume {
        inner: sample_volume(1_000),
        fast: 2,
        delay: Duration::from_secs(2),
    };
    let server = spawn_server(config, volume);
    let mut session =
        MftSession::connect(&args.pipe_name, me(), &args.nonce, &client_config()).unwrap();
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    let t = Instant::now();
    // The stream ends without a terminal message: an error for the client.
    let mut result = Ok(None);
    for _ in 0..10 {
        result = session.next_message();
        if !matches!(result, Ok(Some(_))) {
            break;
        }
    }
    assert!(result.is_err(), "{result:?}");
    let outcome = server.join().unwrap();
    assert!(
        matches!(outcome, ServerOutcome::WatchdogExpired),
        "{outcome}"
    );
    assert_eq!(outcome.exit_code(), 9);
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

#[test]
fn watchdog_caps_the_total_runtime() {
    let args = HelperArgs::generate(me()).unwrap();
    let mut config = quick_server(args.clone());
    config.max_runtime = Duration::from_millis(500);
    let volume = SlowVolume {
        inner: sample_volume(20_000),
        delay: Duration::from_millis(50),
    };
    let server = spawn_server(config, volume);
    let mut session =
        MftSession::connect(&args.pipe_name, me(), &args.nonce, &client_config()).unwrap();
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    while let Ok(Some(_)) = session.next_message() {}
    assert!(matches!(
        server.join().unwrap(),
        ServerOutcome::WatchdogExpired
    ));
}

// ---------------------------------------------------------------------------------------
// Child-process helper: this test binary re-launched as the server.
// ---------------------------------------------------------------------------------------

/// Arguments that make this test binary run only [`helper_child_entry`], followed by the
/// helper arguments (which libtest treats as non-matching filters).
fn child_prefix(mode: &str) -> Vec<String> {
    [
        "helper_child_entry",
        "--exact",
        "--test-threads=1",
        "--",
        mode,
    ]
    .map(String::from)
    .to_vec()
}

/// Exit code of the child helper if [`harden_process`] failed.
const EXIT_HARDEN_FAILED: i32 = 42;

/// Acts as the helper when launched with helper arguments; a no-op in a normal test run.
///
/// The argument right before `--pipe` selects the mode: `normal` serves a small fixture;
/// `hard` does the same with [`ServerConfig::hard_exit`]; `hang` uses `hard_exit` and a
/// volume whose scan reads hang for a minute.
#[test]
fn helper_child_entry() {
    let argv: Vec<OsString> = std::env::args_os().collect();
    let Some(pos) = argv.iter().position(|a| a == "--pipe") else {
        return;
    };
    if harden_process().is_err() {
        std::process::exit(EXIT_HARDEN_FAILED);
    }
    let args = HelperArgs::parse(&argv[pos..]).expect("valid helper args");
    let mode = argv[pos - 1].to_str().unwrap_or_default();
    let mut config = ServerConfig::new(args);
    config.hard_exit = mode != "normal";
    let outcome = if mode == "hang" {
        let volume = HangingVolume {
            inner: sample_volume(1_000),
            fast: 2,
            delay: Duration::from_secs(60),
        };
        serve(&config, move |_: &VolumeSpec| Ok(volume))
    } else {
        serve(&config, |_: &VolumeSpec| Ok(sample_volume(1_000)))
    };
    std::process::exit(i32::from(outcome.exit_code()));
}

#[test]
fn child_process_helper_end_to_end() {
    let launcher = HelperLauncher::Direct {
        program: std::env::current_exe().unwrap(),
        prefix_args: child_prefix("normal"),
    };
    let mut session = MftSession::launch(&launcher, &client_config()).expect("launch");
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    let (records, last) = drain(&mut session);
    assert!(matches!(last, ServerMsg::Done(_)), "{last:?}");
    assert_eq!(records, sample_entry_count(1_000) as u64);
    // Closing the pipe makes the helper exit (code 0 = completed).
    assert_eq!(session.close_and_wait(Duration::from_secs(10)), Some(0));
}

#[test]
fn child_process_helper_exits_on_disconnect() {
    let launcher = HelperLauncher::Direct {
        program: std::env::current_exe().unwrap(),
        prefix_args: child_prefix("normal"),
    };
    let session = MftSession::launch(&launcher, &client_config()).expect("launch");
    // Disconnect right after the handshake, before StartScan: exit code 3.
    assert_eq!(session.close_and_wait(Duration::from_secs(10)), Some(3));
}

#[test]
fn hard_exit_helper_still_exits_cleanly_after_a_full_scan() {
    let launcher = HelperLauncher::Direct {
        program: std::env::current_exe().unwrap(),
        prefix_args: child_prefix("hard"),
    };
    for _ in 0..3 {
        let mut session = MftSession::launch(&launcher, &client_config()).expect("launch");
        session
            .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
            .unwrap();
        let (_, last) = drain(&mut session);
        assert!(matches!(last, ServerMsg::Done(_)), "{last:?}");
        // Closing right after `Done` is the normal end, not a mid-scan disconnect.
        assert_eq!(session.close_and_wait(Duration::from_secs(10)), Some(0));
    }
}

#[test]
fn child_process_helper_exits_at_once_when_client_leaves_mid_read() {
    let launcher = HelperLauncher::Direct {
        program: std::env::current_exe().unwrap(),
        prefix_args: child_prefix("hang"),
    };
    let mut session = MftSession::launch(&launcher, &client_config()).expect("launch");
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    assert!(matches!(
        session.next_message().unwrap(),
        Some(ServerMsg::ScanStarted(_))
    ));
    // The helper is now blocked in a volume read for a minute; leaving must end it anyway.
    let t = Instant::now();
    let code = session.close_and_wait(Duration::from_secs(20));
    assert_eq!(code, Some(u32::from(EXIT_CLIENT_DISCONNECTED)));
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
}

#[test]
fn launch_reports_early_helper_exit() {
    // A "helper" that exits at once without creating the pipe.
    let launcher = HelperLauncher::Direct {
        program: PathBuf::from(std::env::var_os("ComSpec").unwrap_or("cmd.exe".into())),
        prefix_args: vec!["/c".into(), "exit".into(), "7".into(), "rem".into()],
    };
    let err = MftSession::launch(&launcher, &client_config()).unwrap_err();
    assert!(
        matches!(err, ClientError::HelperExited { code: Some(7) }),
        "{err}"
    );
}

#[test]
fn elevated_launch_requires_existing_helper() {
    let launcher = HelperLauncher::Elevated {
        helper: PathBuf::from(r"C:\definitely\missing\ods-mft-helper.exe"),
        parent_window: None,
    };
    let err = MftSession::launch(&launcher, &client_config()).unwrap_err();
    assert!(matches!(err, ClientError::HelperNotFound(_)), "{err}");
}

#[test]
fn elevated_launch_refuses_a_user_writable_helper() {
    if ods_win::elevation::is_elevated() {
        // The check is skipped for elevated callers, and launching would really run it.
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let helper = dir.path().join("ods-mft-helper.exe");
    std::fs::write(&helper, b"MZ").unwrap();
    let launcher = HelperLauncher::Elevated {
        helper,
        parent_window: None,
    };
    let config = ClientConfig {
        verify_helper_location: true,
        ..client_config()
    };
    // Refused before ShellExecuteExW: no UAC prompt.
    let err = MftSession::launch(&launcher, &config).unwrap_err();
    assert!(
        matches!(err, ClientError::HelperLocationUnsafe { .. }),
        "{err}"
    );
}

// ---------------------------------------------------------------------------------------
// Manual: real elevated helper against C: (UAC prompt).
// ---------------------------------------------------------------------------------------

/// `ods-mft-helper.exe` of the same build: `target/<profile>/`, one level above `deps/`.
fn built_helper() -> PathBuf {
    if let Some(p) = std::env::var_os("ODS_MFT_HELPER") {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().unwrap();
    exe.parent()
        .and_then(|d| d.parent())
        .unwrap()
        .join("ods-mft-helper.exe")
}

#[test]
#[ignore = "shows a UAC prompt and reads the raw C: volume; run manually (see file docs)"]
fn elevated_scan_of_c() {
    let helper = built_helper();
    println!("helper: {}", helper.display());
    let launcher = HelperLauncher::Elevated {
        helper,
        parent_window: None,
    };
    let started = Instant::now();
    let mut session = MftSession::launch(&launcher, &ClientConfig::default()).expect("launch");
    println!(
        "connected to {} after {:?}",
        session.helper_version(),
        started.elapsed()
    );
    session
        .start_scan(VolumeSpec::DriveLetter(b'C'), ScanOptions::default())
        .unwrap();
    let scan_start = Instant::now();
    let mut records = 0u64;
    let mut names = 0u64;
    let mut warnings = Vec::new();
    let last = loop {
        let msg = session
            .next_message()
            .expect("valid stream")
            .expect("terminal");
        match &msg {
            ServerMsg::RecordBatch(b) => {
                records += b.records.len() as u64;
                names += b.records.iter().map(|r| r.names.len() as u64).sum::<u64>();
            }
            ServerMsg::Warning(w) => warnings.push(*w),
            ServerMsg::Done(_) | ServerMsg::Error(_) => break msg,
            _ => {}
        }
    };
    println!("started: {:?}", session.tracker().started());
    println!("terminal: {last:?}");
    println!(
        "records {records}, names {names}, warnings {warnings:?}, scan {:?}",
        scan_start.elapsed()
    );
    assert!(matches!(last, ServerMsg::Done(_)));
    assert!(records > 1000);
    let code = session.close_and_wait(Duration::from_secs(15));
    println!("helper exit code: {code:?}");
    assert_eq!(code, Some(0));
}
