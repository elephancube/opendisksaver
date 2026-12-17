//! A scripted [`ContentReader`] for tests: in-memory contents keyed by display path, with a
//! log of every open and read.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use super::{ContentFile, ContentReader, ExpectedFile, FileIdentity, ReadError};
use crate::scan::CancelToken;

/// A file known to [`MockReader`].
#[derive(Debug, Clone, Default)]
pub struct MockFile {
    /// Content.
    pub content: Arc<[u8]>,
    /// Identity reported by the opened handle.
    pub identity: Option<FileIdentity>,
    /// Opening reports a cloud placeholder (nothing is read).
    pub cloud: bool,
    /// Opening fails.
    pub fail: bool,
    /// The check after reading reports a change.
    pub changes_while_read: bool,
}

impl MockFile {
    /// A plain file with `content`.
    pub fn new(content: impl Into<Vec<u8>>) -> Self {
        Self {
            content: content.into().into(),
            ..Self::default()
        }
    }

    /// Sets the identity.
    pub fn identity(mut self, volume_serial: u64, fs_id: u128) -> Self {
        self.identity = Some(FileIdentity {
            volume_serial,
            fs_id: crate::model::FsId(fs_id),
        });
        self
    }
}

/// A recorded call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockCall {
    /// `open(path)`.
    Open(PathBuf),
    /// `read_at(offset, len)` on `path`.
    Read {
        /// Path.
        path: PathBuf,
        /// Offset.
        offset: u64,
        /// Buffer length.
        len: usize,
    },
}

#[derive(Default)]
struct Inner {
    files: HashMap<PathBuf, MockFile>,
    calls: Vec<MockCall>,
    cancel_after_opens: Option<(usize, CancelToken)>,
    opens: usize,
    /// Seen from the second open of a path on.
    reopen: HashMap<PathBuf, MockFile>,
}

/// The mock reader. Unknown paths fail with [`ReadError::NotFound`]; a size different from
/// [`ExpectedFile::size`] fails with [`ReadError::Changed`].
#[derive(Clone, Default)]
pub struct MockReader(Arc<Mutex<Inner>>);

impl MockReader {
    /// An empty reader.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a file at display path `path` (as [`query::path_of`](crate::query::path_of)
    /// builds it).
    pub fn insert(&self, path: impl Into<PathBuf>, file: MockFile) {
        self.lock().files.insert(path.into(), file);
    }

    /// From the second open of `path` on, `file` is seen instead (a file replaced between
    /// the stages).
    pub fn replace_on_reopen(&self, path: impl Into<PathBuf>, file: MockFile) {
        self.lock().reopen.insert(path.into(), file);
    }

    /// Cancels `token` when the `n`-th open happens (that open still succeeds).
    pub fn cancel_after_opens(&self, n: usize, token: CancelToken) {
        self.lock().cancel_after_opens = Some((n, token));
    }

    /// All calls so far.
    pub fn calls(&self) -> Vec<MockCall> {
        self.lock().calls.clone()
    }

    /// `true` if `path` was opened.
    pub fn opened(&self, path: impl AsRef<Path>) -> bool {
        let p = path.as_ref();
        self.lock()
            .calls
            .iter()
            .any(|c| matches!(c, MockCall::Open(o) if o == p))
    }

    /// Bytes read from `path`.
    pub fn bytes_read(&self, path: impl AsRef<Path>) -> u64 {
        let p = path.as_ref();
        self.lock()
            .calls
            .iter()
            .filter_map(|c| match c {
                MockCall::Read { path, len, .. } if path == p => Some(*len as u64),
                _ => None,
            })
            .sum()
    }
}

struct MockHandle {
    path: PathBuf,
    file: MockFile,
    log: MockReader,
}

impl ContentReader for MockReader {
    fn open(&self, path: &Path, expect: &ExpectedFile) -> Result<Box<dyn ContentFile>, ReadError> {
        let mut g = self.lock();
        let reopened = g
            .calls
            .iter()
            .any(|c| matches!(c, MockCall::Open(o) if o == path));
        g.calls.push(MockCall::Open(path.to_path_buf()));
        g.opens += 1;
        if let Some((n, token)) = &g.cancel_after_opens
            && g.opens >= *n
        {
            token.cancel();
        }
        let file = match g.reopen.get(path) {
            Some(f) if reopened => f.clone(),
            _ => g.files.get(path).cloned().ok_or(ReadError::NotFound)?,
        };
        drop(g);
        if file.cloud {
            return Err(ReadError::CloudFile);
        }
        if file.fail {
            return Err(ReadError::AccessDenied);
        }
        if file.content.len() as u64 != expect.size {
            return Err(ReadError::Changed);
        }
        if let (Some(want), Some(have)) = (expect.fs_id, file.identity)
            && want != have.fs_id
        {
            return Err(ReadError::Changed);
        }
        Ok(Box::new(MockHandle {
            path: path.to_path_buf(),
            file,
            log: self.clone(),
        }))
    }
}

impl ContentFile for MockHandle {
    fn identity(&self) -> Option<FileIdentity> {
        self.file.identity
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, ReadError> {
        self.log.lock().calls.push(MockCall::Read {
            path: self.path.clone(),
            offset,
            len: buf.len(),
        });
        let c = &self.file.content;
        let start = usize::try_from(offset).unwrap_or(usize::MAX).min(c.len());
        let n = buf.len().min(c.len() - start);
        buf[..n].copy_from_slice(&c[start..start + n]);
        Ok(n)
    }

    fn verify_unchanged(&mut self) -> Result<(), ReadError> {
        if self.file.changes_while_read {
            Err(ReadError::Changed)
        } else {
            Ok(())
        }
    }
}
