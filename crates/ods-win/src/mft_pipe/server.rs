//! Helper (server) side: pipe setup, peer checks and the scan loop.
//!
//! # Bounded lifetime
//!
//! The helper runs elevated, so it must not outlive the UI that started it:
//!
//! - connecting, the handshake (total deadline) and every write have timeouts;
//! - a control thread reads the pipe during the scan; when the UI disconnects (or breaks the
//!   protocol) mid-scan it aborts the pipe and, with [`ServerConfig::hard_exit`] (the helper
//!   binary), ends the process at once, even if the scan thread is blocked in a volume read;
//! - a watchdog caps the total runtime and the time without any progress
//!   ([`ServerConfig::max_runtime`], [`ServerConfig::max_stall`]).
//!
//! Without `hard_exit` (tests running the server in-process) the same events only stop the
//! scan: volume reads go through a guard that fails once the scan is cancelled.

use std::fmt;
use std::io;
use std::ops::ControlFlow;
use std::os::windows::io::OwnedHandle;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use ods_ipc::{
    BatchWriter, ClientMsg, Control, ErrorKind, MAX_NAME_UNITS, MAX_NAMES_PER_RECORD,
    MessageReader, MessageWriter, Progress, ProtocolError, RemoteError, ScanStarted, ScanStats,
    ServerMsg, StartRequest, StartScan, Warning, WarningKind, WireName, WireRecord,
    server_await_start, server_handshake, server_next_control,
};
use ods_mft::{MftEntry, MftError, MftReader, MftSink, MftStats, VolumeRead};
use windows::Win32::Foundation::ERROR_INVALID_PARAMETER;
use windows::Win32::System::Threading::{PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE};

use super::args::HelperArgs;
use super::{HELPER_VERSION, UI_EXE_NAME, process};
use crate::pipe::{Pipe, PipeReader, PipeWriter};

/// Timeouts and checks of the helper. All have conservative defaults; tests shorten them.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Arguments from the command line.
    pub args: HelperArgs,
    /// How long to wait for the UI to connect (default 30 s).
    pub connect_timeout: Duration,
    /// Per-read timeout until `StartScan` arrived (default 10 s).
    pub handshake_timeout: Duration,
    /// Total time from the connection to `StartScan` (default 20 s), so a client cannot keep
    /// the helper waiting by trickling bytes.
    pub handshake_deadline: Duration,
    /// Per-write timeout; a UI that stops reading for this long is dropped (default 60 s).
    pub write_timeout: Duration,
    /// After the final message, how long to wait for the UI to close its end before the
    /// helper closes (default 10 s). Closing first could discard unread data.
    pub linger_timeout: Duration,
    /// Hard cap on the whole session (default 30 min).
    pub max_runtime: Duration,
    /// Longest time without progress (a volume read completing, a progress step, a phase
    /// change) before the session is given up (default 2 min).
    pub max_stall: Duration,
    /// End the process with [`std::process::exit`] when the UI disconnects mid-scan or the
    /// watchdog fires, instead of only stopping the scan. The helper binary sets this (it
    /// holds nothing that needs cleanup); in-process tests must not. Default `false`.
    pub hard_exit: bool,
    /// If set, the connecting UI process must run this executable (compared as canonical,
    /// case-insensitive paths). [`Self::for_helper`] sets it to `opendisksaver.exe` in the
    /// helper's own directory. Default `None`. The client's user SID is always checked
    /// against [`HelperArgs::user_sid`].
    pub client_image: Option<PathBuf>,
}

impl ServerConfig {
    /// Default timeouts for `args`, without hard exit or image check (tests).
    pub fn new(args: HelperArgs) -> Self {
        Self {
            args,
            connect_timeout: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(10),
            handshake_deadline: Duration::from_secs(20),
            write_timeout: Duration::from_secs(60),
            linger_timeout: Duration::from_secs(10),
            max_runtime: Duration::from_secs(30 * 60),
            max_stall: Duration::from_secs(120),
            hard_exit: false,
            client_image: None,
        }
    }

    /// The configuration of the helper binary: defaults plus [`Self::hard_exit`] and, in
    /// release builds, the requirement that the client runs `opendisksaver.exe` from the
    /// helper's directory (if the helper's own path cannot be determined, no client is
    /// accepted).
    ///
    /// Debug builds skip the image check so that the manual elevated test can drive a
    /// debug helper from a test binary; debug builds are never distributed (and the UI only
    /// launches a helper elevated from a user-writable place in debug builds, see
    /// `ClientConfig::verify_helper_location`). The user SID check always applies.
    pub fn for_helper(args: HelperArgs) -> Self {
        let image = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join(UI_EXE_NAME)))
            // An empty path never matches, so the check fails closed.
            .unwrap_or_default();
        Self {
            hard_exit: true,
            client_image: cfg!(not(debug_assertions)).then_some(image),
            ..Self::new(args)
        }
    }
}

/// How a helper run ended.
#[derive(Debug)]
#[non_exhaustive]
pub enum ServerOutcome {
    /// The scan finished and `Done` was sent.
    Completed(ScanStats),
    /// The UI cancelled; `Error(Cancelled)` was sent.
    Cancelled,
    /// The scan failed; this error was sent to the UI.
    Failed(RemoteError),
    /// The UI closed the pipe before the scan finished.
    ClientDisconnected,
    /// The expected UI process exited before connecting (or its PID now belongs to another
    /// process).
    ClientGone,
    /// No client connected within the timeout.
    ConnectTimeout,
    /// A process other than the expected UI connected; it was disconnected.
    WrongClient {
        /// PID of the process that connected.
        pid: u32,
    },
    /// The UI process named on the command line runs as another user or another
    /// executable than required; no pipe was created.
    UntrustedClient {
        /// What did not match.
        reason: String,
    },
    /// The handshake or the wait for `StartScan` failed (bad nonce, version, timeout, …).
    Handshake(ProtocolError),
    /// Sending to the UI failed mid-scan (write timeout or pipe error).
    Transport(ProtocolError),
    /// The pipe could not be created (e.g. the name already exists) or accepted.
    Pipe(io::Error),
    /// The watchdog ended the session (runtime cap or no progress).
    WatchdogExpired,
}

/// Exit code when the UI disconnects before the scan finished.
pub const EXIT_CLIENT_DISCONNECTED: u8 = 3;

/// Exit code when the watchdog ends the session.
pub const EXIT_WATCHDOG: u8 = 9;

impl ServerOutcome {
    /// Process exit code of the helper for this outcome.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Completed(_) | Self::Cancelled => 0,
            Self::Failed(_) => 1,
            Self::ClientDisconnected => EXIT_CLIENT_DISCONNECTED,
            Self::ClientGone | Self::ConnectTimeout => 4,
            Self::WrongClient { .. } | Self::UntrustedClient { .. } => 5,
            Self::Handshake(_) => 6,
            Self::Transport(_) => 7,
            Self::Pipe(_) => 8,
            Self::WatchdogExpired => EXIT_WATCHDOG,
        }
    }
}

impl fmt::Display for ServerOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Completed(s) => write!(f, "completed ({} records)", s.records_sent),
            Self::Cancelled => f.write_str("cancelled"),
            Self::Failed(e) => write!(f, "failed: {:?}: {}", e.kind, e.detail),
            Self::ClientDisconnected => f.write_str("client disconnected"),
            Self::ClientGone => f.write_str("client process exited before connecting"),
            Self::ConnectTimeout => f.write_str("no client connected in time"),
            Self::WrongClient { pid } => write!(f, "unexpected client process {pid}"),
            Self::UntrustedClient { reason } => write!(f, "untrusted client: {reason}"),
            Self::Handshake(e) => write!(f, "handshake failed: {e}"),
            Self::Transport(e) => write!(f, "transport failed: {e}"),
            Self::Pipe(e) => write!(f, "pipe failed: {e}"),
            Self::WatchdogExpired => f.write_str("watchdog expired"),
        }
    }
}

/// Exit code for rejected command-line arguments.
pub const EXIT_BAD_ARGS: u8 = 2;

/// Opens the UI process named on the command line and checks that it is the process that
/// generated the arguments (creation time), runs as `args.user_sid`, and (optionally) runs
/// `image`. The returned handle (`SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION`) keeps
/// the PID from being reused while the helper runs.
fn open_client(
    args: &HelperArgs,
    image: Option<&std::path::Path>,
) -> Result<OwnedHandle, ServerOutcome> {
    let untrusted = |reason: String| ServerOutcome::UntrustedClient { reason };
    let h = match process::open_process(
        args.client_pid,
        PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
    ) {
        Ok(h) => h,
        Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => {
            return Err(ServerOutcome::ClientGone);
        }
        Err(e) => return Err(untrusted(format!("cannot open the client process: {e}"))),
    };
    match process::creation_time(&h) {
        Ok(t) if t == args.client_created => {}
        // The UI exited and its PID was reused.
        Ok(_) => return Err(ServerOutcome::ClientGone),
        Err(e) => return Err(untrusted(format!("cannot query the client process: {e}"))),
    }
    match process::user_sid(&h) {
        Ok(sid) if sid == args.user_sid => {}
        Ok(sid) => return Err(untrusted(format!("client runs as {sid}"))),
        Err(e) => return Err(untrusted(format!("cannot query the client user: {e}"))),
    }
    if let Some(expected) = image {
        match process::image_path(&h) {
            Ok(actual) if process::same_file(&actual, expected) => {}
            Ok(actual) => {
                return Err(untrusted(format!(
                    "client runs {}, expected {}",
                    actual.display(),
                    expected.display()
                )));
            }
            Err(e) => return Err(untrusted(format!("cannot query the client image: {e}"))),
        }
    }
    Ok(h)
}

/// State shared by the scan, the control thread and the watchdog.
#[derive(Debug)]
struct Shared {
    cancel: AtomicBool,
    disconnected: AtomicBool,
    watchdog: AtomicBool,
    /// [`RUNNING`] until the scan returned ([`FINISHED`]) or the process is exiting
    /// ([`EXITING`]); decides whether a disconnect ends the process.
    phase: AtomicU8,
    started: Instant,
    /// Milliseconds since `started` of the last progress.
    last_progress_ms: AtomicU64,
}

const RUNNING: u8 = 0;
const FINISHED: u8 = 1;
const EXITING: u8 = 2;

impl Shared {
    fn new() -> Self {
        Self {
            cancel: AtomicBool::new(false),
            disconnected: AtomicBool::new(false),
            watchdog: AtomicBool::new(false),
            phase: AtomicU8::new(RUNNING),
            started: Instant::now(),
            last_progress_ms: AtomicU64::new(0),
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn disconnected(&self) -> bool {
        self.disconnected.load(Ordering::SeqCst)
    }

    fn progressed(&self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_progress_ms.store(ms, Ordering::Relaxed);
    }

    fn stalled_for(&self) -> Duration {
        let last = Duration::from_millis(self.last_progress_ms.load(Ordering::Relaxed));
        self.started.elapsed().saturating_sub(last)
    }

    /// Marks the scan finished: from now on a disconnect is the normal end (the UI closes
    /// its end after the terminal message), not a reason to exit early.
    fn finish(&self) {
        let _ = self
            .phase
            .compare_exchange(RUNNING, FINISHED, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// Ends the process with `code` if `hard_exit` is set and the scan has not finished.
    fn exit_if_running(&self, hard_exit: bool, code: u8) {
        if hard_exit
            && self
                .phase
                .compare_exchange(RUNNING, EXITING, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            std::process::exit(i32::from(code));
        }
    }
}

/// Starts the watchdog thread. It ends when the returned sender is dropped.
fn start_watchdog(config: &ServerConfig, shared: &Arc<Shared>, pipe: &Pipe) -> mpsc::Sender<()> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let shared = Arc::clone(shared);
    let pipe = pipe.clone();
    let (max_runtime, max_stall, hard_exit) =
        (config.max_runtime, config.max_stall, config.hard_exit);
    let tick = (max_stall / 4).clamp(Duration::from_millis(10), Duration::from_secs(1));
    thread::spawn(move || {
        while let Err(mpsc::RecvTimeoutError::Timeout) = stop_rx.recv_timeout(tick) {
            if shared.started.elapsed() < max_runtime && shared.stalled_for() < max_stall {
                continue;
            }
            shared.watchdog.store(true, Ordering::SeqCst);
            shared.exit_if_running(hard_exit, EXIT_WATCHDOG);
            shared.cancel.store(true, Ordering::SeqCst);
            pipe.abort();
            break;
        }
    });
    stop_tx
}

/// Runs one helper session: verify the UI process, create the pipe, wait for and verify the
/// connecting client, handshake, scan the requested volume (opened with `open_volume`) and
/// stream the results.
///
/// The helper binary passes [`super::RawVolume::open`]; tests pass in-memory volumes.
pub fn serve<V, F>(config: &ServerConfig, open_volume: F) -> ServerOutcome
where
    V: VolumeRead,
    F: FnOnce(&ods_ipc::VolumeSpec) -> Result<V, RemoteError>,
{
    let args = &config.args;
    // Kept open until the end: the PID cannot be reused while we hold this handle.
    let client = match open_client(args, config.client_image.as_deref()) {
        Ok(h) => h,
        Err(outcome) => return outcome,
    };
    let pipe = match Pipe::create_server(&args.pipe_name, &args.user_sid) {
        Ok(p) => p,
        Err(e) => return ServerOutcome::Pipe(e),
    };
    let shared = Arc::new(Shared::new());
    let stop_watchdog = start_watchdog(config, &shared, &pipe);
    let outcome = serve_connected(config, &pipe, &client, &shared, open_volume);
    drop(stop_watchdog);
    pipe.abort();
    if shared.watchdog.load(Ordering::SeqCst) {
        ServerOutcome::WatchdogExpired
    } else {
        outcome
    }
}

fn serve_connected<V, F>(
    config: &ServerConfig,
    pipe: &Pipe,
    client: &OwnedHandle,
    shared: &Arc<Shared>,
    open_volume: F,
) -> ServerOutcome
where
    V: VolumeRead,
    F: FnOnce(&ods_ipc::VolumeSpec) -> Result<V, RemoteError>,
{
    let args = &config.args;
    match pipe.accept(config.connect_timeout, Some(client)) {
        Ok(true) => {}
        Ok(false) => return ServerOutcome::ClientGone,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => return ServerOutcome::ConnectTimeout,
        Err(e) => return ServerOutcome::Pipe(e),
    }
    shared.progressed();
    // `client` still pins the PID, so a match means the verified UI process connected.
    match pipe.client_process_id() {
        Ok(pid) if pid == args.client_pid => {}
        Ok(pid) => {
            pipe.disconnect();
            return ServerOutcome::WrongClient { pid };
        }
        Err(e) => {
            pipe.disconnect();
            return ServerOutcome::Pipe(e);
        }
    }

    let mut reader: MessageReader<_, ClientMsg> = MessageReader::new(DeadlineReader {
        inner: pipe.reader(None),
        per_read: config.handshake_timeout,
        deadline: Instant::now() + config.handshake_deadline,
    });
    let mut writer: MessageWriter<_, ServerMsg> =
        MessageWriter::new(pipe.writer(Some(config.write_timeout)));
    if let Err(e) = server_handshake(&mut reader, &mut writer, Some(&args.nonce), HELPER_VERSION) {
        pipe.disconnect();
        return ServerOutcome::Handshake(e);
    }
    shared.progressed();
    let request = match server_await_start(&mut reader) {
        Ok(StartRequest::Start(s)) => s,
        Ok(StartRequest::Cancelled) => {
            let _ = writer.send(&ServerMsg::Error(RemoteError::new(
                ErrorKind::Cancelled,
                "cancelled before start",
            )));
            linger_and_close(pipe, reader.into_inner().inner, config.linger_timeout);
            return ServerOutcome::Cancelled;
        }
        Ok(StartRequest::Disconnected) => return ServerOutcome::ClientDisconnected,
        Err(e) => {
            pipe.disconnect();
            return ServerOutcome::Handshake(e);
        }
    };
    shared.progressed();

    // Control thread: watches for Cancel / disconnect while the scan writes.
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let control = {
        let mut reader = reader.into_inner().inner;
        reader.set_timeout(None);
        let mut reader: MessageReader<_, ClientMsg> = MessageReader::new(reader);
        let shared = Arc::clone(shared);
        let pipe = pipe.clone();
        let hard_exit = config.hard_exit;
        thread::spawn(move || {
            loop {
                match server_next_control(&mut reader) {
                    Ok(Control::Cancel) => shared.cancel.store(true, Ordering::SeqCst),
                    // Disconnect, protocol violation, abort: stop everything.
                    Ok(Control::Disconnected) | Err(_) => {
                        shared.disconnected.store(true, Ordering::SeqCst);
                        shared.cancel.store(true, Ordering::SeqCst);
                        pipe.abort();
                        // The UI is gone: do not wait for a volume read to return.
                        shared.exit_if_running(hard_exit, EXIT_CLIENT_DISCONNECTED);
                        break;
                    }
                }
            }
            let _ = done_tx.send(());
        })
    };

    let outcome = run_scan(&request, &mut writer, shared, open_volume);
    // Usually already done right before the terminal message. If the control thread
    // already started exiting the process, this thread just finishes.
    shared.finish();

    // Give the UI time to read the final message and close its end; then make sure the
    // control thread ends and close the pipe.
    let _ = done_rx.recv_timeout(config.linger_timeout);
    pipe.abort();
    let _ = control.join();
    outcome
}

/// A pipe reader whose reads time out after `per_read` and all together by `deadline`.
struct DeadlineReader {
    inner: PipeReader,
    per_read: Duration,
    deadline: Instant,
}

impl io::Read for DeadlineReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "handshake deadline exceeded",
            ));
        }
        self.inner.set_timeout(Some(left.min(self.per_read)));
        self.inner.read(buf)
    }
}

/// Volume reads that fail once the scan is cancelled and count as progress.
struct GuardedVolume<'a, V> {
    inner: V,
    shared: &'a Shared,
}

impl<V: VolumeRead> VolumeRead for GuardedVolume<'_, V> {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        if self.shared.cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "scan stopped"));
        }
        let r = self.inner.read_at(offset, buf);
        self.shared.progressed();
        r
    }
}

/// Waits (bounded) for the UI to close its end, then aborts the pipe.
fn linger_and_close(pipe: &Pipe, mut reader: PipeReader, linger: Duration) {
    reader.set_timeout(Some(linger));
    let mut reader: MessageReader<_, ClientMsg> = MessageReader::new(reader);
    let deadline = Instant::now() + linger;
    while Instant::now() < deadline {
        match reader.recv() {
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => break,
        }
    }
    pipe.abort();
}

fn run_scan<V, F>(
    request: &StartScan,
    writer: &mut MessageWriter<PipeWriter, ServerMsg>,
    flags: &Shared,
    open_volume: F,
) -> ServerOutcome
where
    V: VolumeRead,
    F: FnOnce(&ods_ipc::VolumeSpec) -> Result<V, RemoteError>,
{
    let started_at = Instant::now();
    // Sends a terminal error unless the UI is gone.
    let fail = |writer: &mut MessageWriter<PipeWriter, ServerMsg>, err: RemoteError| {
        if flags.disconnected() {
            return ServerOutcome::ClientDisconnected;
        }
        // A failure after a cancel request (e.g. a guarded read refusing) is the cancel.
        let err = if flags.cancelled() {
            RemoteError::new(ErrorKind::Cancelled, "cancelled")
        } else {
            err
        };
        let cancelled = err.kind == ErrorKind::Cancelled;
        flags.finish();
        match writer.send(&ServerMsg::Error(err.clone())) {
            Ok(()) if cancelled => ServerOutcome::Cancelled,
            Ok(()) => ServerOutcome::Failed(err),
            Err(_) if flags.disconnected() => ServerOutcome::ClientDisconnected,
            Err(e) => ServerOutcome::Transport(e),
        }
    };

    if flags.cancelled() {
        return fail(writer, RemoteError::new(ErrorKind::Cancelled, "cancelled"));
    }
    let volume = match open_volume(&request.volume) {
        Ok(v) => GuardedVolume {
            inner: v,
            shared: flags,
        },
        Err(e) => return fail(writer, e),
    };
    flags.progressed();
    let mut reader = match MftReader::open(volume) {
        Ok(r) => r,
        Err(e) => return fail(writer, map_mft_error(&e)),
    };
    let boot = *reader.boot();
    let total = reader.record_count();
    if let Err(e) = writer.send(&ServerMsg::ScanStarted(ScanStarted {
        volume_serial: boot.serial_number,
        bytes_per_cluster: boot.cluster_size,
        bytes_per_record: boot.record_size,
        records_total: total,
    })) {
        return transport_or_disconnect(e, flags);
    }

    let mut sink = PipeSink {
        writer,
        batch: BatchWriter::new(),
        flags,
        interval: u64::from(request.options.effective_progress_interval()),
        last_progress: 0,
        total,
        invalid_names: 0,
        skipped_records: 0,
        failure: None,
    };
    let result = reader.scan(&mut sink);
    let PipeSink {
        writer,
        mut batch,
        invalid_names,
        skipped_records,
        failure,
        ..
    } = sink;
    if let Some(e) = failure {
        return transport_or_disconnect(e, flags);
    }
    let stats = match result {
        Ok(stats) => stats,
        Err(MftError::Aborted) => {
            return fail(writer, RemoteError::new(ErrorKind::Cancelled, "cancelled"));
        }
        Err(e) => return fail(writer, map_mft_error(&e)),
    };
    let sent = (|| -> Result<ScanStats, ProtocolError> {
        batch.flush(writer)?;
        let warnings = warning_counts(&stats, invalid_names, skipped_records);
        for &(kind, count) in &warnings {
            if count > 0 {
                writer.send(&ServerMsg::Warning(Warning { kind, count }))?;
            }
        }
        writer.send(&ServerMsg::Progress(Progress {
            records_read: total,
            records_total: total,
        }))?;
        let done = ScanStats {
            records_read: stats.records_read,
            records_sent: batch.records_sent(),
            records_skipped: warnings.iter().map(|w| w.1).sum(),
            elapsed_ms: u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX),
        };
        flags.finish();
        writer.send(&ServerMsg::Done(done))?;
        Ok(done)
    })();
    match sent {
        Ok(done) => ServerOutcome::Completed(done),
        Err(e) => transport_or_disconnect(e, flags),
    }
}

fn transport_or_disconnect(e: ProtocolError, flags: &Shared) -> ServerOutcome {
    if flags.disconnected() {
        ServerOutcome::ClientDisconnected
    } else {
        ServerOutcome::Transport(e)
    }
}

/// Per-kind skip counts reported as warnings at the end of the scan. Their sum is
/// [`ScanStats::records_skipped`]. (Entries that were sent although some extension records
/// were missing are not skips and are not reported.)
fn warning_counts(s: &MftStats, invalid_names: u64, skipped: u64) -> [(WarningKind, u64); 5] {
    [
        (WarningKind::BadFixup, s.skipped_bad_fixup),
        (
            WarningKind::CorruptRecord,
            s.skipped_bad_magic + s.skipped_bad_header + s.skipped_corrupt_attribute,
        ),
        (WarningKind::OrphanExtension, s.skipped_orphan_extension),
        (
            WarningKind::InvalidName,
            invalid_names + skipped + s.names_dropped,
        ),
        (
            WarningKind::Other,
            s.skipped_no_name + s.skipped_unmapped + s.skipped_out_of_order,
        ),
    ]
}

/// Maps a fatal parser error to the protocol's error kind.
pub fn map_mft_error(e: &MftError) -> RemoteError {
    let kind = match e {
        MftError::Io(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            ErrorKind::AccessDenied
        }
        MftError::Io(_) => ErrorKind::Io,
        MftError::NotNtfs => ErrorKind::NotNtfs,
        MftError::BootSector(_) => ErrorKind::UnsupportedVolume,
        MftError::MftRecord(_) | MftError::MftLayout(_) | MftError::InvalidData(_) => {
            ErrorKind::CorruptMft
        }
        MftError::Aborted => ErrorKind::Cancelled,
        _ => ErrorKind::Internal,
    };
    RemoteError::new(kind, &e.to_string())
}

/// Turns parser entries into record batches and progress messages.
struct PipeSink<'a> {
    writer: &'a mut MessageWriter<PipeWriter, ServerMsg>,
    batch: BatchWriter,
    flags: &'a Shared,
    interval: u64,
    last_progress: u64,
    total: u64,
    /// Names dropped because they were empty or too long, or beyond the per-record cap.
    invalid_names: u64,
    /// Records dropped because no valid name remained or the batch writer rejected them.
    skipped_records: u64,
    /// First transport error; stops the scan.
    failure: Option<ProtocolError>,
}

impl PipeSink<'_> {
    fn stop(&self) -> bool {
        self.flags.cancelled()
    }

    fn fail(&mut self, e: ProtocolError) -> ControlFlow<()> {
        self.failure.get_or_insert(e);
        ControlFlow::Break(())
    }
}

impl MftSink for PipeSink<'_> {
    fn entry(&mut self, e: MftEntry) -> ControlFlow<()> {
        if self.stop() {
            return ControlFlow::Break(());
        }
        let mut names = Vec::with_capacity(e.names.len().min(MAX_NAMES_PER_RECORD));
        for n in e.names {
            if n.name.is_empty()
                || n.name.len() > MAX_NAME_UNITS
                || names.len() >= MAX_NAMES_PER_RECORD
            {
                self.invalid_names += 1;
                continue;
            }
            names.push(WireName {
                parent_frn: n.parent_frn,
                name: n.name,
            });
        }
        if names.is_empty() {
            self.skipped_records += 1;
            return ControlFlow::Continue(());
        }
        let record = WireRecord {
            frn: e.frn,
            is_dir: e.is_dir,
            attrs: e.attrs,
            reparse_tag: e.reparse_tag,
            logical: e.logical,
            allocated: e.allocated,
            created: e.created,
            modified: e.modified,
            accessed: e.accessed,
            // The true link count is kept even if names were dropped.
            link_count: e.link_count,
            ads_count: e.ads_count,
            ads_logical: e.ads_logical,
            ads_allocated: e.ads_allocated,
            names,
        };
        match self.batch.push(&record, self.writer) {
            Ok(()) => ControlFlow::Continue(()),
            Err(e @ ProtocolError::Io(_)) => self.fail(e),
            // Cap violations: the record was not added; count it and go on.
            Err(_) => {
                self.skipped_records += 1;
                ControlFlow::Continue(())
            }
        }
    }

    fn progress(&mut self, done: u64, _total: u64) -> ControlFlow<()> {
        if self.stop() {
            return ControlFlow::Break(());
        }
        self.flags.progressed();
        let done = done.min(self.total);
        if done.saturating_sub(self.last_progress) >= self.interval {
            self.last_progress = done;
            if let Err(e) = self.writer.send(&ServerMsg::Progress(Progress {
                records_read: done,
                records_total: self.total,
            })) {
                return self.fail(e);
            }
        }
        ControlFlow::Continue(())
    }
}
