//! A dedicated single-threaded-apartment (STA) COM thread.
//!
//! `IFileOperation` requires an STA. Tauri's threads (and rayon's) have their own apartment
//! needs, so all shell work of the recycle executor runs on one long-lived thread of its own
//! that initializes COM once and executes jobs sent over a channel.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};

type Job = Box<dyn FnOnce() + Send + 'static>;

/// The worker. Dropping it lets queued jobs finish, then joins the thread.
pub(crate) struct StaThread {
    tx: Mutex<Option<Sender<Job>>>,
    handle: Option<JoinHandle<()>>,
}

/// Why a job could not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StaError {
    /// COM could not be initialized on the thread (the `HRESULT`), or the thread is gone.
    Unavailable(i32),
    /// The job panicked.
    Panicked,
}

impl StaThread {
    /// Starts the thread. COM initialization failures surface on the first [`StaThread::run`].
    pub(crate) fn spawn(name: &str) -> std::io::Result<Self> {
        let (tx, rx) = channel::<Job>();
        let (init_tx, init_rx) = channel::<i32>();
        let handle = std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                // SAFETY: initializes COM for this thread only; balanced by CoUninitialize below.
                let hr = unsafe {
                    CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                };
                let _ = init_tx.send(hr.0);
                if hr.is_err() {
                    return;
                }
                while let Ok(job) = rx.recv() {
                    job();
                }
                // SAFETY: matches the successful CoInitializeEx above; every COM object
                // created by the jobs has been released when they returned.
                unsafe { CoUninitialize() };
            })?;
        let hr = init_rx.recv().unwrap_or(-1);
        let tx = if hr >= 0 { Some(tx) } else { None };
        if tx.is_none() {
            tracing::error!(hr, "COM STA initialization failed");
        }
        Ok(Self {
            tx: Mutex::new(tx),
            handle: Some(handle),
        })
    }

    /// Runs `f` on the STA thread and waits for its result. Jobs run one at a time.
    pub(crate) fn run<R, F>(&self, f: F) -> Result<R, StaError>
    where
        R: Send + 'static,
        F: FnOnce() -> R + Send + 'static,
    {
        let (rtx, rrx) = channel::<std::thread::Result<R>>();
        let job: Job = Box::new(move || {
            let _ = rtx.send(catch_unwind(AssertUnwindSafe(f)));
        });
        {
            let guard = self.tx.lock().unwrap_or_else(|e| e.into_inner());
            let tx = guard.as_ref().ok_or(StaError::Unavailable(E_FAIL))?;
            tx.send(job).map_err(|_| StaError::Unavailable(E_FAIL))?;
        }
        match rrx.recv() {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(_)) => Err(StaError::Panicked),
            Err(_) => Err(StaError::Unavailable(E_FAIL)),
        }
    }
}

/// `E_FAIL`.
const E_FAIL: i32 = 0x8000_4005_u32 as i32;

impl Drop for StaThread {
    fn drop(&mut self) {
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{APTTYPE, APTTYPEQUALIFIER, CoGetApartmentType};

    #[test]
    fn runs_jobs_in_an_sta() {
        let t = StaThread::spawn("sta-test").unwrap();
        let apt = t
            .run(|| {
                let mut a = APTTYPE::default();
                let mut q = APTTYPEQUALIFIER::default();
                // SAFETY: valid out pointers.
                unsafe { CoGetApartmentType(&mut a, &mut q) }.map(|()| a.0)
            })
            .unwrap()
            .unwrap();
        // APTTYPE_STA, or APTTYPE_MAINSTA when it is the first STA of the process.
        assert!(apt == 0 || apt == 3, "apartment type {apt}");
        assert_eq!(t.run(|| 41 + 1), Ok(42));
        assert_eq!(t.run(|| -> u8 { panic!("boom") }), Err(StaError::Panicked));
        assert_eq!(t.run(|| 7), Ok(7), "the thread survives a panicking job");
    }
}
