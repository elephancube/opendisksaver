//! Overlapped named-pipe transport with timeouts and cancellation (spec §4.1).
//!
//! Every pipe handle here is opened with `FILE_FLAG_OVERLAPPED`, so one thread can block in a
//! read while another writes on the same handle (synchronous handles serialize all I/O on the
//! file object). Each operation waits on its own completion event *and* a shared, manual-reset
//! abort event, with an optional timeout; on abort or timeout the operation is cancelled with
//! `CancelIoEx` and its completion awaited before the buffer is released, so no I/O ever
//! outlives the memory it uses.
//!
//! - [`Pipe::create_server`] creates the helper's end: `FILE_FLAG_FIRST_PIPE_INSTANCE`,
//!   one instance, byte mode, `PIPE_REJECT_REMOTE_CLIENTS`, and a security descriptor whose
//!   DACL grants exactly [`CLIENT_ACCESS`] to one user SID, only `READ_CONTROL` to the owner
//!   and nothing to anyone else, with a medium no-read-up/no-write-up label.
//! - [`Pipe::connect_client`] opens the UI's end with exactly [`CLIENT_ACCESS`] and an
//!   identification-level security quality of service.
//! - [`Pipe::reader`] / [`Pipe::writer`] adapt the pipe to [`std::io::Read`] /
//!   [`std::io::Write`] for `ods-ipc`. A broken pipe reads as end of stream.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_BUSY,
    ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
    LocalFree, WAIT_EVENT, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_SHARE_NONE, FILE_WRITE_DATA, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile,
    SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT, SYNCHRONIZE, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
    PIPE_WAIT, WaitNamedPipeW,
};
use windows::Win32::System::Threading::{
    CreateEventW, ResetEvent, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};
use windows::core::{HSTRING, PCWSTR};

/// Access rights granted to the client SID and requested by [`Pipe::connect_client`]:
/// `FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE` (`0x100083`).
///
/// Deliberately excludes `FILE_APPEND_DATA` (= `FILE_CREATE_PIPE_INSTANCE` on pipes),
/// `FILE_WRITE_ATTRIBUTES`, extended attributes and all standard rights such as `WRITE_DAC`.
pub const CLIENT_ACCESS: u32 =
    FILE_READ_DATA.0 | FILE_WRITE_DATA.0 | FILE_READ_ATTRIBUTES.0 | SYNCHRONIZE.0;

/// Suggested size of the helper → UI pipe buffer.
const SERVER_OUT_BUFFER: u32 = 1024 * 1024;
/// Suggested size of the UI → helper pipe buffer (client messages are tiny).
const SERVER_IN_BUFFER: u32 = 4096;
/// Pause between attempts while the server pipe does not exist yet.
const CONNECT_RETRY: Duration = Duration::from_millis(25);

/// Converts a Win32 error into an [`io::Error`] carrying the raw OS code.
fn os(e: windows::core::Error) -> io::Error {
    io::Error::from(e)
}

fn is(e: &windows::core::Error, code: windows::Win32::Foundation::WIN32_ERROR) -> bool {
    e.code() == code.to_hresult()
}

fn aborted() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "pipe aborted")
}

fn timed_out(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, format!("pipe {what} timed out"))
}

/// Milliseconds for a Win32 wait; `None` waits forever. Rounds up so that a tiny positive
/// timeout does not turn into a poll.
fn wait_ms(timeout: Option<Duration>) -> u32 {
    match timeout {
        None => u32::MAX, // INFINITE
        Some(d) => {
            let ms = d.as_nanos().div_ceil(1_000_000);
            u32::try_from(ms).unwrap_or(u32::MAX - 1).min(u32::MAX - 1)
        }
    }
}

/// Takes ownership of a raw handle returned by a successful Win32 call.
///
/// # Safety
/// `h` must be a valid, open handle that nothing else owns or closes.
unsafe fn own(h: HANDLE) -> OwnedHandle {
    // SAFETY: guaranteed by the caller.
    unsafe { OwnedHandle::from_raw_handle(h.0 as RawHandle) }
}

fn raw(h: &impl AsRawHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// A Win32 event object.
#[derive(Debug)]
pub(crate) struct Event(OwnedHandle);

impl Event {
    /// Creates an unnamed, non-inheritable, initially non-signaled event.
    pub(crate) fn new(manual_reset: bool) -> io::Result<Self> {
        // SAFETY: no security attributes and no name; on success the handle is new and owned
        // by nobody else.
        let h = unsafe { CreateEventW(None, manual_reset, false, PCWSTR::null()) }.map_err(os)?;
        // SAFETY: `h` was just created and is owned here.
        Ok(Self(unsafe { own(h) }))
    }

    pub(crate) fn raw(&self) -> HANDLE {
        raw(&self.0)
    }

    pub(crate) fn set(&self) {
        // SAFETY: the handle is a valid event handle owned by `self`.
        let _ = unsafe { SetEvent(self.raw()) };
    }

    fn reset(&self) {
        // SAFETY: the handle is a valid event handle owned by `self`.
        let _ = unsafe { ResetEvent(self.raw()) };
    }

    fn is_set(&self) -> bool {
        // SAFETY: zero-timeout wait on a valid event handle owned by `self`.
        (unsafe { WaitForSingleObject(self.raw(), 0) }) == WAIT_OBJECT_0
    }
}

/// Result of waiting for an overlapped operation.
enum Waited {
    Completed,
    Aborted,
    Extra,
    TimedOut,
}

#[derive(Debug)]
struct Inner {
    handle: OwnedHandle,
    /// Manual-reset event that fails every pending and future operation once set.
    abort: Event,
    /// Completion event of the (single) read in flight; the mutex serializes readers.
    read_ev: Mutex<Event>,
    /// Completion event of the (single) write in flight; the mutex serializes writers.
    write_ev: Mutex<Event>,
}

/// One end of a named pipe, shareable between threads (cloning shares the handle).
///
/// At most one read and one write are in flight at any time (each direction is serialized
/// by a mutex); reads and writes may run concurrently on different threads.
#[derive(Debug, Clone)]
pub struct Pipe(Arc<Inner>);

/// Weak reference to a [`Pipe`]; see [`Pipe::downgrade`].
#[derive(Debug, Clone)]
pub struct WeakPipe(std::sync::Weak<Inner>);

impl WeakPipe {
    /// The pipe, if any strong reference still exists.
    pub fn upgrade(&self) -> Option<Pipe> {
        self.0.upgrade().map(Pipe)
    }
}

fn lock(m: &Mutex<Event>) -> MutexGuard<'_, Event> {
    // The guarded value is a plain event handle; poisoning carries no broken invariant.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Owned security descriptor allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
struct LocalSd(PSECURITY_DESCRIPTOR);

impl Drop for LocalSd {
    fn drop(&mut self) {
        // SAFETY: the descriptor was allocated with `LocalAlloc` by the conversion function
        // and is freed exactly once, after its last use.
        let _ = unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

/// Checks that `sid` is a canonical string SID (`S-1-…`, digits and dashes only) so it can
/// be embedded in SDDL without changing the meaning of the descriptor.
pub(crate) fn is_canonical_sid_syntax(sid: &str) -> bool {
    let Some(rest) = sid.strip_prefix("S-1-") else {
        return false;
    };
    sid.len() <= 184
        && !rest.is_empty()
        && rest
            .split('-')
            .all(|p| !p.is_empty() && p.len() <= 10 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// The SDDL of the server pipe's security descriptor for `client_sid`:
///
/// - a protected DACL with a single allow ACE of [`CLIENT_ACCESS`] for that SID;
/// - an `OWNER RIGHTS` ACE granting only `READ_CONTROL`, which replaces the implicit
///   `READ_CONTROL | WRITE_DAC` of the owner (the elevated creator), so not even the owner
///   can rewrite the DACL through a handle;
/// - an explicit medium mandatory label with no-write-up **and** no-read-up, so an elevated
///   creator does not leave the object at an integrity level the non-elevated UI cannot
///   open, while low-integrity processes (sandboxes) of the same user cannot open it at all.
pub(crate) fn server_sddl(client_sid: &str) -> io::Result<String> {
    if !is_canonical_sid_syntax(client_sid) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a canonical string SID",
        ));
    }
    Ok(format!(
        "D:P(A;;0x{CLIENT_ACCESS:x};;;{client_sid})(A;;RC;;;OW)S:(ML;;NWNR;;;ME)"
    ))
}

impl Pipe {
    fn from_handle(handle: OwnedHandle) -> io::Result<Self> {
        Ok(Self(Arc::new(Inner {
            handle,
            abort: Event::new(true)?,
            read_ev: Mutex::new(Event::new(true)?),
            write_ev: Mutex::new(Event::new(true)?),
        })))
    }

    fn handle(&self) -> HANDLE {
        raw(&self.0.handle)
    }

    /// Creates the server end `name` (`\\.\pipe\…`) that only `client_sid` may open.
    ///
    /// Fails if any pipe of that name already exists (`FILE_FLAG_FIRST_PIPE_INSTANCE`),
    /// which defeats squatting on a predicted name. Remote clients are rejected and only
    /// one instance can ever exist.
    pub fn create_server(name: &str, client_sid: &str) -> io::Result<Self> {
        let sddl = HSTRING::from(server_sddl(client_sid)?);
        let mut psd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is a valid NUL-terminated wide string; `psd` is a valid out pointer.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut psd,
                None,
            )
        }
        .map_err(os)?;
        let sd = LocalSd(psd);
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0.0,
            bInheritHandle: false.into(),
        };
        let wide = HSTRING::from(name);
        // SAFETY: `wide` and `sa` (with the descriptor it points to) outlive the call.
        let h = unsafe {
            CreateNamedPipeW(
                &wide,
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                SERVER_OUT_BUFFER,
                SERVER_IN_BUFFER,
                0,
                Some(&sa),
            )
        };
        drop(sd);
        if h == INVALID_HANDLE_VALUE || h.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `h` is a new pipe handle owned by nobody else.
        Self::from_handle(unsafe { own(h) })
    }

    /// Waits until a client connects to this server end.
    ///
    /// Returns `Ok(true)` when a client is connected, `Ok(false)` if `watch` (e.g. a handle
    /// to the expected client process) became signaled first, and an error of kind
    /// [`io::ErrorKind::TimedOut`] after `timeout`.
    pub fn accept(&self, timeout: Duration, watch: Option<&OwnedHandle>) -> io::Result<bool> {
        let ev = lock(&self.0.read_ev);
        ev.reset();
        let mut ov = OVERLAPPED {
            hEvent: ev.raw(),
            ..Default::default()
        };
        // SAFETY: `ov` and its event stay alive and pinned on this stack frame until the
        // operation has completed or been cancelled and awaited below.
        match unsafe { ConnectNamedPipe(self.handle(), Some(&mut ov)) } {
            Ok(()) => return Ok(true),
            Err(e) if is(&e, ERROR_PIPE_CONNECTED) => return Ok(true),
            Err(e) if is(&e, ERROR_IO_PENDING) => {}
            Err(e) => return Err(os(e)),
        }
        match self.wait(&ev, &mut ov, Some(timeout), watch.map(raw)) {
            Waited::Completed => {
                let mut n = 0u32;
                // SAFETY: the operation has completed; `ov` is the structure it used.
                unsafe { GetOverlappedResult(self.handle(), &ov, &mut n, false) }.map_err(os)?;
                Ok(true)
            }
            Waited::Extra => Ok(false),
            Waited::Aborted => Err(aborted()),
            Waited::TimedOut => Err(timed_out("connect")),
        }
    }

    /// Opens the client end of `name`, retrying while the server has not created it yet or
    /// another client holds the only instance, for up to `timeout`.
    ///
    /// `give_up` is polled between attempts (e.g. "has the helper process exited?"); when it
    /// returns `Some(err)` that error is returned immediately.
    pub fn connect_client(
        name: &str,
        timeout: Duration,
        mut give_up: impl FnMut() -> Option<io::Error>,
    ) -> io::Result<Self> {
        let wide = HSTRING::from(name);
        let deadline = Instant::now() + timeout;
        loop {
            // SAFETY: `wide` is a valid NUL-terminated wide string; no security attributes or
            // template. The SQOS flags limit the server to identifying (not impersonating) us.
            let res = unsafe {
                CreateFileW(
                    &wide,
                    CLIENT_ACCESS,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                    None,
                )
            };
            let err = match res {
                // SAFETY: a new handle owned by nobody else.
                Ok(h) => return Self::from_handle(unsafe { own(h) }),
                Err(e) => e,
            };
            if !(is(&err, ERROR_FILE_NOT_FOUND) || is(&err, ERROR_PIPE_BUSY)) {
                return Err(os(err));
            }
            if let Some(e) = give_up() {
                return Err(e);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(timed_out("connect"));
            }
            let pause = (deadline - now).min(CONNECT_RETRY);
            if is(&err, ERROR_PIPE_BUSY) {
                // SAFETY: `wide` is a valid NUL-terminated wide string. The result is ignored:
                // the loop retries either way.
                let _ = unsafe { WaitNamedPipeW(&wide, wait_ms(Some(pause))) };
            } else {
                thread::sleep(pause);
            }
        }
    }

    /// Process id of the connected client (server end only).
    pub fn client_process_id(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: valid pipe handle and out pointer.
        unsafe { GetNamedPipeClientProcessId(self.handle(), &mut pid) }.map_err(os)?;
        Ok(pid)
    }

    /// Process id of the server that created the pipe (client end).
    pub fn server_process_id(&self) -> io::Result<u32> {
        let mut pid = 0u32;
        // SAFETY: valid pipe handle and out pointer.
        unsafe { GetNamedPipeServerProcessId(self.handle(), &mut pid) }.map_err(os)?;
        Ok(pid)
    }

    /// Forcibly disconnects the client (server end). Unread data is discarded.
    pub fn disconnect(&self) {
        // SAFETY: valid pipe handle; failure (e.g. not connected) is harmless.
        let _ = unsafe { DisconnectNamedPipe(self.handle()) };
    }

    /// Makes every pending and future operation on this pipe (all clones) fail with
    /// [`io::ErrorKind::ConnectionAborted`]. Cannot be undone.
    pub fn abort(&self) {
        self.0.abort.set();
    }

    /// A reference that does not keep the handle open.
    pub fn downgrade(&self) -> WeakPipe {
        WeakPipe(Arc::downgrade(&self.0))
    }

    /// Whether [`Self::abort`] was called.
    pub fn is_aborted(&self) -> bool {
        self.0.abort.is_set()
    }

    /// A [`io::Read`] adapter; each read fails with [`io::ErrorKind::TimedOut`] after
    /// `timeout` (`None` = no timeout). A closed peer reads as end of stream.
    pub fn reader(&self, timeout: Option<Duration>) -> PipeReader {
        PipeReader {
            pipe: self.clone(),
            timeout,
        }
    }

    /// A [`io::Write`] adapter; each write fails with [`io::ErrorKind::TimedOut`] after
    /// `timeout` (`None` = no timeout).
    pub fn writer(&self, timeout: Option<Duration>) -> PipeWriter {
        PipeWriter {
            pipe: self.clone(),
            timeout,
        }
    }

    /// Waits for `ov` to complete, for the abort event, or for `extra`. On anything but
    /// completion the operation is cancelled and its completion awaited, so `ov` and the
    /// buffer may be released afterwards.
    fn wait(
        &self,
        ev: &Event,
        ov: &mut OVERLAPPED,
        timeout: Option<Duration>,
        extra: Option<HANDLE>,
    ) -> Waited {
        let mut handles = vec![ev.raw(), self.0.abort.raw()];
        handles.extend(extra);
        // SAFETY: all handles are valid for the duration of the wait (owned by `self`, the
        // caller's event, or the caller's `extra` handle).
        let r: WAIT_EVENT = unsafe { WaitForMultipleObjects(&handles, false, wait_ms(timeout)) };
        let outcome = if r == WAIT_OBJECT_0 {
            return Waited::Completed;
        } else if r.0 == WAIT_OBJECT_0.0 + 1 {
            Waited::Aborted
        } else if r.0 == WAIT_OBJECT_0.0 + 2 {
            Waited::Extra
        } else if r == WAIT_TIMEOUT {
            Waited::TimedOut
        } else {
            // WAIT_FAILED: treat like an abort; still cancel and drain below.
            Waited::Aborted
        };
        let h = self.handle();
        // SAFETY: `ov` identifies the operation started on `h`; cancelling an operation that
        // has meanwhile completed is harmless.
        let _ = unsafe { CancelIoEx(h, Some(ov)) };
        let mut n = 0u32;
        // SAFETY: blocks until the (cancelled) operation has finished using `ov` and its
        // buffer; its result is irrelevant because the operation is reported as failed.
        let _ = unsafe { GetOverlappedResult(h, ov, &mut n, true) };
        outcome
    }

    fn read(&self, buf: &mut [u8], timeout: Option<Duration>) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.is_aborted() {
            return Err(aborted());
        }
        let len = buf.len().min(u32::MAX as usize);
        let ev = lock(&self.0.read_ev);
        ev.reset();
        let mut ov = OVERLAPPED {
            hEvent: ev.raw(),
            ..Default::default()
        };
        // SAFETY: `buf[..len]` and `ov` stay borrowed by this frame until the operation has
        // completed or been cancelled and awaited in `self.wait`.
        let started =
            unsafe { ReadFile(self.handle(), Some(&mut buf[..len]), None, Some(&mut ov)) };
        match started {
            Ok(()) => {}
            Err(e) if is(&e, ERROR_IO_PENDING) => {}
            Err(e) if is_eof(&e) => return Ok(0),
            Err(e) => return Err(os(e)),
        }
        match self.wait(&ev, &mut ov, timeout, None) {
            Waited::Completed => {}
            Waited::Aborted | Waited::Extra => return Err(aborted()),
            Waited::TimedOut => return Err(timed_out("read")),
        }
        let mut n = 0u32;
        // SAFETY: the operation has completed; `ov` is the structure it used.
        match unsafe { GetOverlappedResult(self.handle(), &ov, &mut n, false) } {
            Ok(()) => Ok(n as usize),
            Err(e) if is_eof(&e) => Ok(0),
            Err(e) => Err(os(e)),
        }
    }

    fn write(&self, buf: &[u8], timeout: Option<Duration>) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.is_aborted() {
            return Err(aborted());
        }
        let len = buf.len().min(u32::MAX as usize);
        let ev = lock(&self.0.write_ev);
        ev.reset();
        let mut ov = OVERLAPPED {
            hEvent: ev.raw(),
            ..Default::default()
        };
        // SAFETY: `buf[..len]` and `ov` stay borrowed by this frame until the operation has
        // completed or been cancelled and awaited in `self.wait`.
        let started = unsafe { WriteFile(self.handle(), Some(&buf[..len]), None, Some(&mut ov)) };
        match started {
            Ok(()) => {}
            Err(e) if is(&e, ERROR_IO_PENDING) => {}
            Err(e) => return Err(os(e)),
        }
        match self.wait(&ev, &mut ov, timeout, None) {
            Waited::Completed => {}
            Waited::Aborted | Waited::Extra => return Err(aborted()),
            Waited::TimedOut => return Err(timed_out("write")),
        }
        let mut n = 0u32;
        // SAFETY: the operation has completed; `ov` is the structure it used.
        unsafe { GetOverlappedResult(self.handle(), &ov, &mut n, false) }.map_err(os)?;
        if n == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        Ok(n as usize)
    }

    /// The raw pipe handle (for security queries in tests).
    #[cfg(test)]
    pub(crate) fn raw_handle(&self) -> HANDLE {
        self.handle()
    }
}

/// Errors that mean "the peer closed the pipe".
fn is_eof(e: &windows::core::Error) -> bool {
    is(e, ERROR_BROKEN_PIPE) || is(e, ERROR_PIPE_NOT_CONNECTED) || is(e, ERROR_NO_DATA)
}

/// [`io::Read`] over a [`Pipe`]; see [`Pipe::reader`].
#[derive(Debug, Clone)]
pub struct PipeReader {
    pipe: Pipe,
    timeout: Option<Duration>,
}

impl PipeReader {
    /// Changes the per-read timeout.
    pub fn set_timeout(&mut self, timeout: Option<Duration>) {
        self.timeout = timeout;
    }
}

impl io::Read for PipeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.pipe.read(buf, self.timeout)
    }
}

/// [`io::Write`] over a [`Pipe`]; see [`Pipe::writer`]. Writes are unbuffered.
#[derive(Debug, Clone)]
pub struct PipeWriter {
    pipe: Pipe,
    timeout: Option<Duration>,
}

impl io::Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pipe.write(buf, self.timeout)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, GetSecurityInfo, SE_KERNEL_OBJECT,
    };
    use windows::Win32::Security::{
        DACL_SECURITY_INFORMATION, LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    };
    use windows::core::PWSTR;

    use super::*;
    use crate::single_instance::current_user_sid;

    fn unique_name(tag: &str) -> String {
        let mut b = [0u8; 8];
        crate::rng::fill_random(&mut b).unwrap();
        format!(r"\\.\pipe\OpenDiskSaver.test.{tag}.{}", crate::rng::hex(&b))
    }

    fn sddl_of(pipe: &Pipe, info: windows::Win32::Security::OBJECT_SECURITY_INFORMATION) -> String {
        let mut psd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid handle; `psd` receives a LocalAlloc'ed descriptor.
        let r = unsafe {
            GetSecurityInfo(
                pipe.raw_handle(),
                SE_KERNEL_OBJECT,
                info,
                None,
                None,
                None,
                None,
                Some(&mut psd),
            )
        };
        assert_eq!(r, ERROR_SUCCESS);
        let sd = LocalSd(psd);
        let mut s = PWSTR::null();
        // SAFETY: `sd.0` is a valid descriptor; `s` receives a LocalAlloc'ed string.
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd.0,
                SDDL_REVISION_1,
                info,
                &mut s,
                None,
            )
        }
        .unwrap();
        // SAFETY: `s` is a valid NUL-terminated string from the call above.
        let out = unsafe { s.to_string() }.unwrap();
        // SAFETY: allocated by the conversion function; freed once.
        let _ = unsafe { LocalFree(Some(HLOCAL(s.0.cast()))) };
        out
    }

    #[test]
    fn sddl_rejects_injection() {
        assert!(server_sddl("S-1-5-21-1-2-3-1001").is_ok());
        for bad in [
            "",
            "S-1-",
            "S-1-5)(A;;GA;;;WD",
            "S-1-5-21--1",
            "WD",
            "S-1-5-21-1 ",
            "s-1-5-21",
        ] {
            assert!(server_sddl(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn server_dacl_grants_only_the_client_sid() {
        let sid = current_user_sid().unwrap();
        let name = unique_name("dacl");
        let pipe = Pipe::create_server(&name, &sid).unwrap();
        let mut dacl = sddl_of(&pipe, DACL_SECURITY_INFORMATION);
        // The built-in administrator (the user on CI runners) is printed as its alias.
        if sid.ends_with("-500") {
            dacl = dacl.replace(";;;LA)", &format!(";;;{sid})"));
        }
        assert_eq!(dacl, format!("D:P(A;;0x100083;;;{sid})(A;;RC;;;OW)"));
        let label = sddl_of(&pipe, LABEL_SECURITY_INFORMATION);
        // The system may add the auto-inherited flag (`S:AI(...)`); one medium label ACE.
        assert!(label.starts_with("S:"), "{label}");
        assert!(label.ends_with("(ML;;NWNR;;;ME)"), "{label}");
        assert_eq!(label.matches('(').count(), 1, "{label}");
        let owner = sddl_of(&pipe, OWNER_SECURITY_INFORMATION);
        assert!(owner.starts_with("O:"), "{owner}");
    }

    #[test]
    fn first_instance_flag_blocks_a_second_server() {
        let sid = current_user_sid().unwrap();
        let name = unique_name("first");
        let first = Pipe::create_server(&name, &sid).unwrap();
        let second = Pipe::create_server(&name, &sid);
        assert!(second.is_err(), "second instance must fail");
        drop(first);
        // Once the first is gone, the name is free again.
        Pipe::create_server(&name, &sid).unwrap();
    }

    #[test]
    fn roundtrip_pids_timeouts_abort_and_eof() {
        let sid = current_user_sid().unwrap();
        let name = unique_name("rt");
        let server = Pipe::create_server(&name, &sid).unwrap();
        let s2 = server.clone();
        let t = thread::spawn(move || {
            assert!(s2.accept(Duration::from_secs(10), None).unwrap());
            let mut buf = [0u8; 5];
            s2.reader(Some(Duration::from_secs(10)))
                .read_exact(&mut buf)
                .unwrap();
            s2.writer(None).write_all(&buf).unwrap();
            s2.client_process_id().unwrap()
        });
        let client = Pipe::connect_client(&name, Duration::from_secs(10), || None).unwrap();
        assert_eq!(client.server_process_id().unwrap(), std::process::id());
        client.writer(None).write_all(b"hello").unwrap();
        let mut back = [0u8; 5];
        client.reader(None).read_exact(&mut back).unwrap();
        assert_eq!(&back, b"hello");
        assert_eq!(t.join().unwrap(), std::process::id());

        // Read timeout: nothing more is sent.
        let started = Instant::now();
        let err = client
            .reader(Some(Duration::from_millis(100)))
            .read(&mut back)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));

        // Abort from another thread unblocks a read without timeout.
        let c2 = client.clone();
        let t = thread::spawn(move || {
            let mut b = [0u8; 1];
            c2.reader(None).read(&mut b).unwrap_err().kind()
        });
        thread::sleep(Duration::from_millis(100));
        client.abort();
        assert_eq!(t.join().unwrap(), io::ErrorKind::ConnectionAborted);

        // The server sees end of stream once the client handle is closed.
        drop(client);
        let mut b = [0u8; 1];
        assert_eq!(
            server
                .reader(Some(Duration::from_secs(5)))
                .read(&mut b)
                .unwrap(),
            0
        );
    }

    #[test]
    fn accept_times_out_without_client() {
        let sid = current_user_sid().unwrap();
        let server = Pipe::create_server(&unique_name("acc"), &sid).unwrap();
        let err = server.accept(Duration::from_millis(100), None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn connect_client_times_out_when_no_server() {
        let started = Instant::now();
        let err = Pipe::connect_client(&unique_name("none"), Duration::from_millis(150), || None)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(150));
    }
}
