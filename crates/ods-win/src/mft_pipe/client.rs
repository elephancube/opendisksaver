//! UI (client) side: launch the helper, verify it, and read its scan stream.

use std::ffi::c_void;
use std::fmt;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use ods_ipc::{
    ClientLimits, ClientMsg, MessageReader, MessageWriter, Nonce, ProtocolError, ScanFlow,
    ScanOptions, ScanTracker, ServerMsg, StartScan, VolumeSpec, client_handshake,
    client_start_scan,
};
use windows::Win32::Foundation::{ERROR_CANCELLED, HANDLE, HWND, WAIT_OBJECT_0};
use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetExitCodeProcess, GetProcessId, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, w};

use super::HELPER_EXE_NAME;
use super::args::HelperArgs;
use crate::pipe::{Pipe, PipeReader, PipeWriter, WeakPipe};

/// Timeouts and limits of the UI side.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// How long to wait for the helper's pipe after the process started (default 30 s;
    /// the UAC prompt is already answered by then).
    pub connect_timeout: Duration,
    /// Per-read timeout during the handshake (default 10 s).
    pub handshake_timeout: Duration,
    /// Per-read timeout while scanning: the helper sends batches and progress continuously,
    /// so silence this long means it hangs (default 60 s).
    pub read_timeout: Duration,
    /// Per-write timeout for `Hello` / `StartScan` / `Cancel` (default 10 s).
    pub write_timeout: Duration,
    /// Caps enforced on the helper's stream.
    pub limits: ClientLimits,
    /// Refuse to launch an [`HelperLauncher::Elevated`] helper that the current user could
    /// modify, replace or plant DLLs next to ([`ClientError::HelperLocationUnsafe`]; see
    /// [`verify_helper_location`]).
    ///
    /// Defaults to `true` in release builds and `false` in debug builds, because debug
    /// builds run the helper from `target\`, which is user-writable. Skipped when the
    /// current process is itself elevated (no privilege boundary is crossed then).
    pub verify_helper_location: bool,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(10),
            read_timeout: Duration::from_secs(60),
            write_timeout: Duration::from_secs(10),
            limits: ClientLimits::default(),
            verify_helper_location: cfg!(not(debug_assertions)),
        }
    }
}

/// How to start the helper.
#[derive(Debug, Clone)]
pub enum HelperLauncher {
    /// `ShellExecuteExW` with the `runas` verb (UAC prompt). The product path.
    Elevated {
        /// Absolute path of `ods-mft-helper.exe` (see [`default_helper_path`]).
        helper: PathBuf,
        /// Owner window of the UAC prompt (raw `HWND`), if any.
        parent_window: Option<isize>,
    },
    /// `CreateProcess` without elevation, for tests: runs `program prefix_args… <helper
    /// args>` with null stdio.
    Direct {
        /// Executable to run.
        program: PathBuf,
        /// Arguments placed before the helper arguments.
        prefix_args: Vec<String>,
    },
}

/// `ods-mft-helper.exe` next to the current executable.
pub fn default_helper_path() -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "executable has no directory"))?;
    Ok(dir.join(HELPER_EXE_NAME))
}

/// Errors of the UI side.
#[derive(Debug)]
#[non_exhaustive]
pub enum ClientError {
    /// The helper executable does not exist.
    HelperNotFound(PathBuf),
    /// The helper executable or one of its directories can be modified by the current
    /// (non-elevated) user, so running it elevated would let any of the user's processes
    /// gain administrator rights. Not launched. Fix: install per machine (`Program Files`).
    HelperLocationUnsafe {
        /// The helper path that was refused.
        path: PathBuf,
        /// What is wrong (which path is writable, or why the check failed).
        detail: String,
    },
    /// The user declined the UAC prompt.
    ElevationCancelled,
    /// Starting the helper failed.
    Launch(io::Error),
    /// The helper exited before its pipe was available.
    HelperExited {
        /// Its exit code, if known.
        code: Option<u32>,
    },
    /// The pipe did not appear in time.
    ConnectTimeout,
    /// The process serving the pipe is not the helper that was launched.
    ServerPidMismatch {
        /// PID of the launched helper.
        expected: u32,
        /// PID of the pipe's server.
        actual: u32,
    },
    /// Opening or querying the pipe failed.
    Pipe(io::Error),
    /// The helper broke the protocol, timed out, or the connection failed.
    Protocol(ProtocolError),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HelperNotFound(p) => write!(f, "MFT helper not found at {}", p.display()),
            Self::HelperLocationUnsafe { path, detail } => write!(
                f,
                "refusing to run the MFT helper at {} elevated: {detail}",
                path.display()
            ),
            Self::ElevationCancelled => f.write_str("elevation was cancelled by the user"),
            Self::Launch(e) => write!(f, "cannot start the MFT helper: {e}"),
            Self::HelperExited { code } => write!(f, "the MFT helper exited early ({code:?})"),
            Self::ConnectTimeout => f.write_str("timed out waiting for the MFT helper"),
            Self::ServerPidMismatch { expected, actual } => write!(
                f,
                "pipe is served by process {actual}, expected the helper {expected}"
            ),
            Self::Pipe(e) => write!(f, "MFT helper pipe error: {e}"),
            Self::Protocol(e) => write!(f, "MFT helper protocol error: {e}"),
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Launch(e) | Self::Pipe(e) => Some(e),
            Self::Protocol(e) => Some(e),
            _ => None,
        }
    }
}

impl From<ProtocolError> for ClientError {
    fn from(e: ProtocolError) -> Self {
        Self::Protocol(e)
    }
}

/// The launched helper process.
#[derive(Debug)]
enum HelperProcess {
    Shell(OwnedHandle),
    Child(Child),
}

impl HelperProcess {
    fn handle(&self) -> HANDLE {
        let raw = match self {
            Self::Shell(h) => h.as_raw_handle(),
            Self::Child(c) => c.as_raw_handle(),
        };
        HANDLE(raw)
    }

    fn pid(&self) -> u32 {
        match self {
            // SAFETY: valid process handle owned by `self`.
            Self::Shell(_) => unsafe { GetProcessId(self.handle()) },
            Self::Child(c) => c.id(),
        }
    }

    /// Waits up to `timeout` for the process to exit and returns its exit code.
    fn wait(&self, timeout: Duration) -> Option<u32> {
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: valid process handle owned by `self`.
        if unsafe { WaitForSingleObject(self.handle(), ms) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: valid process handle and out pointer.
        unsafe { GetExitCodeProcess(self.handle(), &mut code) }.ok()?;
        Some(code)
    }
}

/// Balances a successful `CoInitializeEx` on drop.
struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        // SAFETY: plain COM initialization of the calling thread; S_OK / S_FALSE must be
        // balanced by CoUninitialize, RPC_E_CHANGED_MODE (already MTA) must not.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        Self(hr.is_ok())
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx on this same thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Checks that `helper` cannot be modified by the current user and returns the canonical
/// path to launch (see [`ClientConfig::verify_helper_location`]).
///
/// The helper file must not be writable, deletable or re-permissionable by the current
/// (non-elevated) token; its directory must not allow adding, deleting or renaming entries;
/// and no ancestor directory may be renamed or re-permissioned. Paths that do not resolve
/// to a local drive are refused.
pub fn verify_helper_location(helper: &Path) -> Result<PathBuf, ClientError> {
    use super::location::{Unsafe, verify_helper_location as verify};
    verify(helper).map_err(|e| match e {
        Unsafe::NotFound => ClientError::HelperNotFound(helper.to_owned()),
        Unsafe::Writable { path, rights } => ClientError::HelperLocationUnsafe {
            path: helper.to_owned(),
            detail: format!(
                "{} is modifiable by the current user (rights 0x{rights:x})",
                path.display()
            ),
        },
        Unsafe::Other(detail) => ClientError::HelperLocationUnsafe {
            path: helper.to_owned(),
            detail,
        },
    })
}

/// The System32 directory (working directory of the elevated helper).
fn system_directory() -> io::Result<PathBuf> {
    let mut buf = [0u16; 260];
    // SAFETY: `buf` is a valid writable buffer; its length is passed implicitly.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(io::Error::last_os_error());
    }
    Ok(PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])))
}

fn launch_elevated(
    helper: &Path,
    params: &str,
    parent_window: Option<isize>,
) -> Result<HelperProcess, ClientError> {
    let _com = ComGuard::init();
    let file = HSTRING::from(helper.as_os_str());
    let params = HSTRING::from(params);
    // Start in System32 rather than the UI's (possibly user-writable) current directory.
    let dir = HSTRING::from(system_directory().map_err(ClientError::Launch)?.as_os_str());
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd: HWND(parent_window.unwrap_or(0) as *mut c_void),
        lpVerb: w!("runas"),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpParameters: windows::core::PCWSTR(params.as_ptr()),
        lpDirectory: windows::core::PCWSTR(dir.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: `info` is fully initialized; the strings it points to outlive the call.
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => {}
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => {
            return Err(ClientError::ElevationCancelled);
        }
        Err(e) => return Err(ClientError::Launch(io::Error::from(e))),
    }
    if info.hProcess.is_invalid() {
        return Err(ClientError::Launch(io::Error::other(
            "ShellExecuteExW returned no process handle",
        )));
    }
    // SAFETY: SEE_MASK_NOCLOSEPROCESS hands us a new process handle that we must close.
    let h = unsafe { OwnedHandle::from_raw_handle(info.hProcess.0 as RawHandle) };
    Ok(HelperProcess::Shell(h))
}

fn launch_direct(
    program: &Path,
    prefix: &[String],
    args: &HelperArgs,
) -> Result<HelperProcess, ClientError> {
    Command::new(program)
        .args(prefix)
        .args(args.to_args())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(HelperProcess::Child)
        .map_err(ClientError::Launch)
}

type Writer = Arc<Mutex<MessageWriter<PipeWriter, ClientMsg>>>;

/// A connected, verified helper session.
///
/// Typical use: [`Self::launch`], [`Self::start_scan`], then [`Self::next_message`] until it
/// returns `Ok(None)`; [`Self::canceller`] can stop the scan from another thread. Dropping
/// the session closes the pipe, which makes the helper exit.
#[derive(Debug)]
pub struct MftSession {
    pipe: Pipe,
    reader: MessageReader<PipeReader, ServerMsg>,
    writer: Writer,
    tracker: ScanTracker,
    helper_version: String,
    process: Option<HelperProcess>,
    read_timeout: Duration,
    finished: bool,
}

impl MftSession {
    /// Starts the helper, waits for its pipe, verifies that the pipe is served by the
    /// launched process and performs the handshake.
    pub fn launch(launcher: &HelperLauncher, config: &ClientConfig) -> Result<Self, ClientError> {
        let args = HelperArgs::generate(std::process::id()).map_err(ClientError::Launch)?;
        let process = match launcher {
            HelperLauncher::Elevated {
                helper,
                parent_window,
            } => {
                if !helper.is_file() {
                    return Err(ClientError::HelperNotFound(helper.clone()));
                }
                let helper = if config.verify_helper_location && !crate::elevation::is_elevated() {
                    verify_helper_location(helper)?
                } else {
                    helper.clone()
                };
                let params = args
                    .to_command_line()
                    .map_err(|e| ClientError::Launch(io::Error::other(e)))?;
                launch_elevated(&helper, &params, *parent_window)?
            }
            HelperLauncher::Direct {
                program,
                prefix_args,
            } => launch_direct(program, prefix_args, &args)?,
        };
        let pid = process.pid();
        Self::connect_inner(&args.pipe_name, pid, &args.nonce, Some(process), config)
    }

    /// Connects to an already running server (tests run the server in-process): opens
    /// `pipe_name`, requires its server PID to be `expected_server_pid`, and performs the
    /// handshake with `nonce`.
    pub fn connect(
        pipe_name: &str,
        expected_server_pid: u32,
        nonce: &Nonce,
        config: &ClientConfig,
    ) -> Result<Self, ClientError> {
        Self::connect_inner(pipe_name, expected_server_pid, nonce, None, config)
    }

    fn connect_inner(
        pipe_name: &str,
        expected_server_pid: u32,
        nonce: &Nonce,
        process: Option<HelperProcess>,
        config: &ClientConfig,
    ) -> Result<Self, ClientError> {
        let exited = std::cell::Cell::new(None);
        let pipe = Pipe::connect_client(pipe_name, config.connect_timeout, || {
            let code = process.as_ref()?.wait(Duration::ZERO)?;
            exited.set(Some(code));
            Some(io::Error::other("helper exited"))
        });
        let pipe = match pipe {
            Ok(p) => p,
            Err(_) if exited.get().is_some() => {
                return Err(ClientError::HelperExited { code: exited.get() });
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                return Err(ClientError::ConnectTimeout);
            }
            Err(e) => return Err(ClientError::Pipe(e)),
        };
        let actual = pipe.server_process_id().map_err(ClientError::Pipe)?;
        if actual != expected_server_pid {
            pipe.abort();
            return Err(ClientError::ServerPidMismatch {
                expected: expected_server_pid,
                actual,
            });
        }
        let mut reader = MessageReader::new(pipe.reader(Some(config.handshake_timeout)));
        let mut writer = MessageWriter::new(pipe.writer(Some(config.write_timeout)));
        let ack = match client_handshake(&mut reader, &mut writer, nonce) {
            Ok(ack) => ack,
            Err(e) => {
                pipe.abort();
                return Err(e.into());
            }
        };
        Ok(Self {
            pipe,
            reader,
            writer: Arc::new(Mutex::new(writer)),
            tracker: ScanTracker::new(config.limits),
            helper_version: ack.helper_version,
            process,
            read_timeout: config.read_timeout,
            finished: false,
        })
    }

    /// Version string the helper reported in the handshake (display/logs only).
    pub fn helper_version(&self) -> &str {
        &self.helper_version
    }

    /// Asks the helper to scan `volume`. Call once.
    pub fn start_scan(
        &mut self,
        volume: VolumeSpec,
        options: ScanOptions,
    ) -> Result<(), ClientError> {
        {
            let mut w = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
            client_start_scan(&mut w, StartScan { volume, options })?;
        }
        // Switch from the handshake timeout to the streaming timeout.
        let reader =
            std::mem::replace(&mut self.reader, MessageReader::new(self.pipe.reader(None)));
        let mut inner = reader.into_inner();
        inner.set_timeout(Some(self.read_timeout));
        self.reader = MessageReader::new(inner);
        Ok(())
    }

    /// The next message from the helper, already validated by a [`ScanTracker`];
    /// `Ok(None)` after the terminal `Done` / `Error` message.
    ///
    /// Any error is fatal: the partial scan must be discarded. Blocks for at most the read
    /// timeout, or until [`ScanCanceller::abort`] is called.
    pub fn next_message(&mut self) -> Result<Option<ServerMsg>, ClientError> {
        if self.finished {
            return Ok(None);
        }
        let result = (|| match self.reader.recv()? {
            None => {
                self.tracker.on_eof()?;
                Ok(None)
            }
            Some(msg) => {
                if self.tracker.on_message(&msg)? == ScanFlow::Finished {
                    self.finished = true;
                }
                Ok(Some(msg))
            }
        })();
        if result.is_err() {
            self.finished = true;
            self.pipe.abort();
        }
        result.map_err(ClientError::Protocol)
    }

    /// The protocol tracker (volume facts, counters).
    pub fn tracker(&self) -> &ScanTracker {
        &self.tracker
    }

    /// A thread-safe handle to cancel or abort this session.
    pub fn canceller(&self) -> ScanCanceller {
        ScanCanceller {
            pipe: self.pipe.downgrade(),
            writer: Arc::downgrade(&self.writer),
        }
    }

    /// Closes the pipe and waits up to `timeout` for the helper to exit; returns its exit
    /// code (`None` if not launched by this session or still running).
    pub fn close_and_wait(mut self, timeout: Duration) -> Option<u32> {
        let process = self.process.take();
        // Closes every strong reference to the pipe handle, so the helper sees the
        // disconnect (cancellers only hold weak references).
        drop(self);
        process?.wait(timeout)
    }
}

impl Drop for MftSession {
    fn drop(&mut self) {
        self.pipe.abort();
    }
}

/// Cancels a session from any thread.
///
/// Holds only weak references, so it never keeps the pipe open after the session is gone
/// (then both methods do nothing).
#[derive(Debug, Clone)]
pub struct ScanCanceller {
    pipe: WeakPipe,
    writer: Weak<Mutex<MessageWriter<PipeWriter, ClientMsg>>>,
}

impl ScanCanceller {
    /// Politely asks the helper to stop; it answers with `Error(Cancelled)` (or `Done` if it
    /// had already finished), which [`MftSession::next_message`] then returns. If the
    /// request cannot be sent (within the write timeout), the session is aborted instead.
    pub fn cancel(&self) {
        let Some(writer) = self.writer.upgrade() else {
            return;
        };
        let sent = writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .send(&ClientMsg::Cancel);
        drop(writer);
        if sent.is_err() {
            self.abort();
        }
    }

    /// Immediately fails every pending and future read and write of the session; the
    /// helper sees the pipe close once the session is dropped.
    pub fn abort(&self) {
        if let Some(pipe) = self.pipe.upgrade() {
            pipe.abort();
        }
    }
}
