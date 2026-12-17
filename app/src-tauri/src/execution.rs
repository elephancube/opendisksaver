//! One gate for everything that changes files: action executions (`actions`) and undo
//! (`history`). At most one of them runs at a time, so an undo can never interleave with a
//! running recycle / delete (or two undos with each other).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Tauri-managed execution gate.
#[derive(Debug, Default, Clone)]
pub struct ExecutionGate {
    busy: Arc<AtomicBool>,
}

/// Holding this means "a file-changing run is in progress". Released on drop (also when the
/// holder unwinds from a panic).
#[derive(Debug)]
#[must_use = "the gate is released when the permit is dropped"]
pub struct ExecutionPermit {
    busy: Arc<AtomicBool>,
}

impl ExecutionGate {
    /// The permit, or `None` if another run holds it.
    pub fn try_acquire(&self) -> Option<ExecutionPermit> {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| ExecutionPermit {
                busy: self.busy.clone(),
            })
    }
}

impl Drop for ExecutionPermit {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_permit_at_a_time_released_on_drop_and_on_panic() {
        let g = ExecutionGate::default();
        let p = g.try_acquire().unwrap();
        assert!(g.try_acquire().is_none());
        assert!(g.clone().try_acquire().is_none(), "clones share the gate");
        drop(p);
        let g2 = g.clone();
        let r = std::thread::spawn(move || {
            let _p = g2.try_acquire().unwrap();
            panic!("holder panics");
        })
        .join();
        assert!(r.is_err());
        assert!(g.try_acquire().is_some(), "released by unwinding");
    }
}
