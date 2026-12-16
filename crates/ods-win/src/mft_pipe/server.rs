//! Helper (server) side: pipe setup, peer checks and the scan loop.

use std::fmt;
use std::io;
use std::ops::ControlFlow;
use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

use super::HELPER_VERSION;
use super::args::HelperArgs;
use crate::pipe::{Pipe, PipeWriter};

/// Timeouts of the helper. All have conservative defaults; tests shorten them.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Arguments from the command line.
    pub args: HelperArgs,
    /// How long to wait for the UI to connect (default 30 s).
    pub connect_timeout: Duration,
    /// Per-read timeout until `StartScan` arrived (default 10 s).
    pub handshake_timeout: Duration,
    /// Per-write timeout; a UI that stops reading for this long is dropped (default 60 s).
    pub write_timeout: Duration,
    /// After the final message, how long to wait for the UI to close its end before the
    /// helper closes (default 10 s). Closing first could discard unread data.
    pub linger_timeout: Duration,
}

impl ServerConfig {
    /// Default timeouts for `args`.
    pub fn new(args: HelperArgs) -> Self {
        Self {
            args,
            connect_timeout: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(60),
            linger_timeout: Duration::from_secs(10),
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
    /// The expected UI process exited before connecting.
    ClientGone,
    /// No client connected within the timeout.
    ConnectTimeout,
    /// A process other than the expected UI connected; it was disconnected.
    WrongClient {
        /// PID of the process that connected.
        pid: u32,
    },
    /// The handshake or the wait for `StartScan` failed (bad nonce, version, timeout, …).
    Handshake(ProtocolError),
    /// Sending to the UI failed mid-scan (write timeout or pipe error).
    Transport(ProtocolError),
    /// The pipe could not be created (e.g. the name already exists) or accepted.
    Pipe(io::Error),
}

impl ServerOutcome {
    /// Process exit code of the helper for this outcome.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Completed(_) | Self::Cancelled => 0,
            Self::Failed(_) => 1,
            Self::ClientDisconnected => 3,
            Self::ClientGone | Self::ConnectTimeout => 4,
            Self::WrongClient { .. } => 5,
            Self::Handshake(_) => 6,
            Self::Transport(_) => 7,
            Self::Pipe(_) => 8,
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
            Self::Handshake(e) => write!(f, "handshake failed: {e}"),
            Self::Transport(e) => write!(f, "transport failed: {e}"),
            Self::Pipe(e) => write!(f, "pipe failed: {e}"),
        }
    }
}

/// Exit code for rejected command-line arguments.
pub const EXIT_BAD_ARGS: u8 = 2;

/// Opens a handle to `pid` that only allows waiting for its exit.
///
/// `Ok(None)` if the process exists but cannot be opened (e.g. the helper runs under another
/// administrator account than the UI); the connect timeout still bounds the wait then.
fn open_watch(pid: u32) -> Result<Option<OwnedHandle>, ()> {
    // SAFETY: plain OpenProcess call; on success the handle is new and owned here.
    match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
        // SAFETY: a new handle owned by nobody else.
        Ok(h) => Ok(Some(unsafe {
            OwnedHandle::from_raw_handle(h.0 as RawHandle)
        })),
        Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => Err(()),
        Err(_) => Ok(None),
    }
}

/// Runs one helper session: create the pipe, wait for and verify the UI, handshake, scan
/// the requested volume (opened with `open_volume`) and stream the results.
///
/// The helper binary passes [`super::RawVolume::open`]; tests pass in-memory volumes.
pub fn serve<V, F>(config: &ServerConfig, open_volume: F) -> ServerOutcome
where
    V: VolumeRead,
    F: FnOnce(&ods_ipc::VolumeSpec) -> Result<V, RemoteError>,
{
    let args = &config.args;
    let watch = match open_watch(args.client_pid) {
        Ok(w) => w,
        Err(()) => return ServerOutcome::ClientGone,
    };
    let pipe = match Pipe::create_server(&args.pipe_name, &args.user_sid) {
        Ok(p) => p,
        Err(e) => return ServerOutcome::Pipe(e),
    };
    match pipe.accept(config.connect_timeout, watch.as_ref()) {
        Ok(true) => {}
        Ok(false) => return ServerOutcome::ClientGone,
        Err(e) if e.kind() == io::ErrorKind::TimedOut => return ServerOutcome::ConnectTimeout,
        Err(e) => return ServerOutcome::Pipe(e),
    }
    drop(watch);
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

    let mut reader: MessageReader<_, ClientMsg> =
        MessageReader::new(pipe.reader(Some(config.handshake_timeout)));
    let mut writer: MessageWriter<_, ServerMsg> =
        MessageWriter::new(pipe.writer(Some(config.write_timeout)));
    if let Err(e) = server_handshake(&mut reader, &mut writer, Some(&args.nonce), HELPER_VERSION) {
        pipe.disconnect();
        return ServerOutcome::Handshake(e);
    }
    let request = match server_await_start(&mut reader) {
        Ok(StartRequest::Start(s)) => s,
        Ok(StartRequest::Cancelled) => {
            let _ = writer.send(&ServerMsg::Error(RemoteError::new(
                ErrorKind::Cancelled,
                "cancelled before start",
            )));
            linger_and_close(&pipe, reader, config.linger_timeout);
            return ServerOutcome::Cancelled;
        }
        Ok(StartRequest::Disconnected) => return ServerOutcome::ClientDisconnected,
        Err(e) => {
            pipe.disconnect();
            return ServerOutcome::Handshake(e);
        }
    };

    // Control thread: watches for Cancel / disconnect while the scan writes.
    let flags = Arc::new(Flags::default());
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let control = {
        let mut reader = reader.into_inner();
        reader.set_timeout(None);
        let mut reader: MessageReader<_, ClientMsg> = MessageReader::new(reader);
        let flags = Arc::clone(&flags);
        let pipe = pipe.clone();
        thread::spawn(move || {
            loop {
                match server_next_control(&mut reader) {
                    Ok(Control::Cancel) => flags.cancel.store(true, Ordering::SeqCst),
                    // Disconnect, protocol violation, abort: stop everything.
                    Ok(Control::Disconnected) | Err(_) => {
                        flags.disconnected.store(true, Ordering::SeqCst);
                        flags.cancel.store(true, Ordering::SeqCst);
                        pipe.abort();
                        break;
                    }
                }
            }
            let _ = done_tx.send(());
        })
    };

    let outcome = run_scan(&request, &mut writer, &flags, open_volume);

    // Give the UI time to read the final message and close its end; then make sure the
    // control thread ends and close the pipe.
    let _ = done_rx.recv_timeout(config.linger_timeout);
    pipe.abort();
    let _ = control.join();
    outcome
}

/// Waits (bounded) for the UI to close its end, then aborts the pipe.
fn linger_and_close(
    pipe: &Pipe,
    reader: MessageReader<crate::pipe::PipeReader, ClientMsg>,
    linger: Duration,
) {
    let mut reader = reader.into_inner();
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

#[derive(Debug, Default)]
struct Flags {
    cancel: AtomicBool,
    disconnected: AtomicBool,
}

fn run_scan<V, F>(
    request: &StartScan,
    writer: &mut MessageWriter<PipeWriter, ServerMsg>,
    flags: &Flags,
    open_volume: F,
) -> ServerOutcome
where
    V: VolumeRead,
    F: FnOnce(&ods_ipc::VolumeSpec) -> Result<V, RemoteError>,
{
    let started_at = Instant::now();
    // Sends a terminal error unless the UI is gone.
    let fail = |writer: &mut MessageWriter<PipeWriter, ServerMsg>, err: RemoteError| {
        if flags.disconnected.load(Ordering::SeqCst) {
            return ServerOutcome::ClientDisconnected;
        }
        let cancelled = err.kind == ErrorKind::Cancelled;
        match writer.send(&ServerMsg::Error(err.clone())) {
            Ok(()) if cancelled => ServerOutcome::Cancelled,
            Ok(()) => ServerOutcome::Failed(err),
            Err(_) if flags.disconnected.load(Ordering::SeqCst) => {
                ServerOutcome::ClientDisconnected
            }
            Err(e) => ServerOutcome::Transport(e),
        }
    };

    let volume = match open_volume(&request.volume) {
        Ok(v) => v,
        Err(e) => return fail(writer, e),
    };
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
        writer.send(&ServerMsg::Done(done))?;
        Ok(done)
    })();
    match sent {
        Ok(done) => ServerOutcome::Completed(done),
        Err(e) => transport_or_disconnect(e, flags),
    }
}

fn transport_or_disconnect(e: ProtocolError, flags: &Flags) -> ServerOutcome {
    if flags.disconnected.load(Ordering::SeqCst) {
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
        (WarningKind::InvalidName, invalid_names + skipped),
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
    flags: &'a Flags,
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
        self.flags.cancel.load(Ordering::Relaxed)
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
