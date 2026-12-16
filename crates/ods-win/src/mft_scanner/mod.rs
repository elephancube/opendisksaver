//! `MftScanner`: whole-volume scan through the elevated MFT helper (spec §4.1, §6.2, M2-05).
//!
//! The scanner runs in the (non-elevated) UI process. It starts the helper through an
//! [`MftSession`], drains the record stream on the calling thread (the helper's write timeout
//! is 60 s, so this must never stall) and maps every record onto the [`ScanSink`] protocol
//! ([`ingest`]). It reads no file contents and opens nothing but the helper's pipe.
//!
//! Scope: the scan root must be a volume root (`C:\` or `\\?\Volume{…}\`) of an NTFS volume;
//! callers use the walk scanner otherwise. `link_count` and `streams` are filled from the MFT;
//! `fs_id` is the 64-bit file reference number zero-extended to 128 bits, exactly what the walk
//! scanner reads on NTFS (`FILE_ID_128`), so ids are comparable between scan methods.
//!
//! # Failure and fallback
//!
//! Anything that prevents the fast scan (declined UAC prompt, missing helper, helper crash,
//! protocol or volume errors) is returned as `ScanError::Io` wrapping an [`MftFailure`];
//! [`MftFailure::from_scan_error`] recovers it so the app can fall back to the walk scanner.
//! User cancellation is `ScanError::Cancelled`, never a failure.

pub mod diag;
mod ingest;
mod synthetic;
#[cfg(test)]
mod tests;

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ods_core::model::{OptionalColumns, VolumeInfo};
use ods_core::scan::{
    CancelToken, ScanError, ScanOutcome, ScanProgress, ScanRoot, ScanSink, Scanner,
};
use ods_ipc::{ErrorKind, ScanOptions, ServerMsg, VolumeSpec};

use crate::mft_pipe::{
    ClientConfig, ClientError, HELPER_EXE_NAME, HelperLauncher, MftSession, default_helper_path,
};
use ingest::Ingest;
pub use synthetic::{RecordSource, RecordStreamScanner};

/// How long to wait for the helper to exit after the scan before giving up on it.
const HELPER_EXIT_WAIT: Duration = Duration::from_secs(10);
/// How often the cancellation watcher looks at the [`CancelToken`].
const CANCEL_POLL: Duration = Duration::from_millis(40);
/// After a polite `Cancel`, the session is aborted if the helper has not answered by then.
const CANCEL_GRACE: Duration = Duration::from_secs(5);

/// Why the fast scan could not be completed.
#[derive(Debug)]
#[non_exhaustive]
pub enum MftFailure {
    /// The user declined the UAC prompt.
    ElevationDeclined,
    /// The helper executable does not exist.
    HelperMissing(PathBuf),
    /// The helper is installed where the current user could modify it, so it is not run
    /// elevated (e.g. a per-user or portable install).
    HelperLocationUnsafe(PathBuf),
    /// The helper could not be started, died, timed out, or spoke an invalid protocol.
    HelperFailed(String),
    /// The scan root is not a volume root or the volume cannot be read by the helper
    /// (not NTFS, unsupported layout, corrupt MFT, no access, missing root record).
    Unsupported(String),
}

/// Stable reason codes, shared with the UI (`scan.fallback.<code>`).
impl MftFailure {
    /// Code of the reason: `uacDeclined`, `helperMissing`, `helperUnsafeLocation`,
    /// `helperFailed`, `unsupportedVolume`.
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::ElevationDeclined => "uacDeclined",
            Self::HelperMissing(_) => "helperMissing",
            Self::HelperLocationUnsafe(_) => "helperUnsafeLocation",
            Self::HelperFailed(_) => "helperFailed",
            Self::Unsupported(_) => "unsupportedVolume",
        }
    }

    /// The failure carried by a scan error, if the error came from [`MftScanner`].
    pub fn from_scan_error(e: &ScanError) -> Option<&Self> {
        match e {
            ScanError::Io(io) => io.get_ref()?.downcast_ref::<Self>(),
            _ => None,
        }
    }

    fn into_scan_error(self) -> ScanError {
        ScanError::Io(io::Error::other(self))
    }
}

impl fmt::Display for MftFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ElevationDeclined => f.write_str("administrator permission was declined"),
            Self::HelperMissing(p) => write!(f, "MFT helper not found at {}", p.display()),
            Self::HelperLocationUnsafe(p) => {
                write!(
                    f,
                    "MFT helper at {} is in a user-writable location",
                    p.display()
                )
            }
            Self::HelperFailed(m) => write!(f, "MFT helper failed: {m}"),
            Self::Unsupported(m) => write!(f, "fast scan is not possible here: {m}"),
        }
    }
}

impl std::error::Error for MftFailure {}

impl From<ClientError> for MftFailure {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::ElevationCancelled => Self::ElevationDeclined,
            ClientError::HelperNotFound(p) => Self::HelperMissing(p),
            ClientError::HelperLocationUnsafe { path, .. } => Self::HelperLocationUnsafe(path),
            other => Self::HelperFailed(other.to_string()),
        }
    }
}

/// Maps a helper-reported error. `Cancelled` is handled by the caller.
fn remote_failure(kind: ErrorKind, detail: &str) -> MftFailure {
    match kind {
        ErrorKind::AccessDenied
        | ErrorKind::VolumeNotFound
        | ErrorKind::NotNtfs
        | ErrorKind::UnsupportedVolume
        | ErrorKind::CorruptMft => MftFailure::Unsupported(format!("{kind:?}: {detail}")),
        _ => MftFailure::HelperFailed(format!("{kind:?}: {detail}")),
    }
}

/// Creates the helper session for one scan. Called on the scanning thread; with
/// [`HelperLauncher::Elevated`] it blocks while the UAC prompt is open.
pub type SessionFactory = Box<dyn Fn() -> Result<MftSession, ClientError> + Send + Sync>;

/// Scans a whole NTFS volume through the MFT helper.
pub struct MftScanner {
    volume: VolumeInfo,
    connect: SessionFactory,
}

impl fmt::Debug for MftScanner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MftScanner")
            .field("volume", &self.volume)
            .finish_non_exhaustive()
    }
}

impl MftScanner {
    /// A scanner that launches the elevated helper (`ods-mft-helper.exe` next to the running
    /// executable). `parent_window` is the `HWND` the UAC prompt is attached to.
    pub fn new(volume: VolumeInfo, parent_window: Option<isize>) -> Self {
        let helper = default_helper_path().unwrap_or_else(|_| PathBuf::from(HELPER_EXE_NAME));
        Self::with_launcher(
            volume,
            HelperLauncher::Elevated {
                helper,
                parent_window,
            },
            ClientConfig::default(),
        )
    }

    /// A scanner that starts the helper with `launcher`.
    pub fn with_launcher(
        volume: VolumeInfo,
        launcher: HelperLauncher,
        config: ClientConfig,
    ) -> Self {
        Self::with_session_factory(
            volume,
            Box::new(move || MftSession::launch(&launcher, &config)),
        )
    }

    /// A scanner that obtains its session from `connect` (tests connect to an in-process
    /// server this way).
    pub fn with_session_factory(volume: VolumeInfo, connect: SessionFactory) -> Self {
        Self { volume, connect }
    }

    /// The helper volume spec for the scan root, falling back to the volume GUID path.
    fn volume_spec(&self, root: &ScanRoot) -> Result<VolumeSpec, MftFailure> {
        root.path
            .to_str()
            .and_then(|p| VolumeSpec::parse(p).ok())
            .or_else(|| VolumeSpec::parse(&self.volume.guid).ok())
            .ok_or_else(|| {
                MftFailure::Unsupported(format!("{} is not a volume root", root.path.display()))
            })
    }
}

impl Scanner for MftScanner {
    fn volume(&self) -> &VolumeInfo {
        &self.volume
    }

    fn columns(&self) -> OptionalColumns {
        OptionalColumns {
            fs_id: self.volume.fs_id_stable,
            link_count: true,
            streams: true,
        }
    }

    fn scan(
        &self,
        root: &ScanRoot,
        sink: &dyn ScanSink,
        progress: &ScanProgress,
        cancel: &CancelToken,
    ) -> Result<ScanOutcome, ScanError> {
        cancel.check()?;
        let spec = self
            .volume_spec(root)
            .map_err(MftFailure::into_scan_error)?;
        let mut session = (self.connect)().map_err(|e| MftFailure::from(e).into_scan_error())?;
        // The UAC prompt may have been open for a long time.
        cancel.check()?;
        session
            .start_scan(spec, ScanOptions::default())
            .map_err(|e| MftFailure::from(e).into_scan_error())?;

        let canceller = session.canceller();
        let finished = AtomicBool::new(false);
        let result = std::thread::scope(|s| {
            // A blocked `next_message` cannot see the token, so a watcher forwards it.
            s.spawn(|| {
                let mut asked: Option<Instant> = None;
                while !finished.load(Ordering::Acquire) {
                    if cancel.is_cancelled() {
                        match asked {
                            None => {
                                canceller.cancel();
                                asked = Some(Instant::now());
                            }
                            Some(t) if t.elapsed() >= CANCEL_GRACE => {
                                canceller.abort();
                                return;
                            }
                            Some(_) => {}
                        }
                    }
                    std::thread::sleep(CANCEL_POLL);
                }
            });
            let r = drain(
                &mut session,
                sink,
                progress,
                cancel,
                self.volume.fs_id_stable,
            );
            finished.store(true, Ordering::Release);
            r
        });
        // The helper exits once the pipe closes; do not leave it running if it hesitates.
        let _ = session.close_and_wait(HELPER_EXIT_WAIT);
        result
    }
}

fn drain(
    session: &mut MftSession,
    sink: &dyn ScanSink,
    progress: &ScanProgress,
    cancel: &CancelToken,
    with_fs_id: bool,
) -> Result<ScanOutcome, ScanError> {
    let mut ingest = Ingest::new(sink, progress, with_fs_id);
    let mut records_total = 0u64;
    loop {
        let msg = match session.next_message() {
            Ok(Some(m)) => m,
            Ok(None) => {
                return Err(MftFailure::HelperFailed("stream ended early".into()).into_scan_error());
            }
            Err(_) if cancel.is_cancelled() => return Err(ScanError::Cancelled),
            Err(e) => return Err(MftFailure::from(e).into_scan_error()),
        };
        match msg {
            ServerMsg::ScanStarted(s) => records_total = s.records_total,
            ServerMsg::RecordBatch(b) => {
                cancel.check()?;
                for r in &b.records {
                    ingest.record(r)?;
                }
            }
            ServerMsg::Warning(w) => ingest.warning(w.kind, w.count, records_total),
            ServerMsg::Error(e) if e.kind == ErrorKind::Cancelled && cancel.is_cancelled() => {
                return Err(ScanError::Cancelled);
            }
            ServerMsg::Error(e) => return Err(remote_failure(e.kind, &e.detail).into_scan_error()),
            ServerMsg::Done(_) => break,
            // Progress is derived from the entries themselves; HelloAck cannot occur here
            // (the session tracker rejects it).
            ServerMsg::Progress(_) | ServerMsg::HelloAck(_) => {}
        }
    }
    cancel.check()?;
    if !ingest.root_seen() {
        return Err(
            MftFailure::Unsupported("the MFT has no root directory record".into())
                .into_scan_error(),
        );
    }
    ingest.finish()
}
