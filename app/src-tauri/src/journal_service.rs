//! The process-wide action journal (spec 10.4), shared by the action pipeline and undo.
//!
//! One `Journal` per launch, behind a mutex: every writer (pipeline batches, restores) goes
//! through [`JournalService::with`]. The journal file itself is created on the first write.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ods_core::journal::{Journal, JournalError};

/// Default journal directory: `%LOCALAPPDATA%\OpenDiskSaver\journal` on Windows.
pub fn default_journal_dir() -> PathBuf {
    crate::logging::default_log_dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir)
        .join("journal")
}

/// Tauri-managed owner of this launch's journal.
pub struct JournalService {
    journal: Mutex<Result<Journal, String>>,
}

impl JournalService {
    /// Opens the journal in `dir`. A failure is kept and reported by every later call, so
    /// actions refuse to run without a journal instead of running unrecorded.
    pub fn open(dir: &Path) -> Self {
        let journal = Journal::open(dir).map_err(|e| {
            tracing::error!(error = %e, "journal unavailable; actions are disabled");
            e.to_string()
        });
        Self {
            journal: Mutex::new(journal),
        }
    }

    /// Runs `f` with exclusive access to the journal.
    pub fn with<T>(
        &self,
        f: impl FnOnce(&mut Journal) -> Result<T, JournalError>,
    ) -> Result<T, JournalServiceError> {
        let mut guard = self
            .journal
            .lock()
            .map_err(|_| JournalServiceError::Unavailable("journal lock poisoned".into()))?;
        match guard.as_mut() {
            Ok(j) => f(j).map_err(JournalServiceError::Journal),
            Err(e) => Err(JournalServiceError::Unavailable(e.clone())),
        }
    }
}

/// Errors from [`JournalService::with`].
#[derive(Debug, thiserror::Error)]
pub enum JournalServiceError {
    /// The journal could not be opened at startup (or its lock is poisoned).
    #[error("journal unavailable: {0}")]
    Unavailable(String),
    /// A journal operation failed.
    #[error(transparent)]
    Journal(JournalError),
}
