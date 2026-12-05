//! Optional phase sampling for integration tests. Inactive unless a test
//! installs a monitor on its worker thread. No logger, database work or mutex
//! runs on the sampling path; an unobserved worker only checks thread-local state.
use std::cell::RefCell;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(usize)]
pub enum Phase {
    /// Outside admission, input reads, computation and result completion.
    Idle,
    /// Admission (including its storage) or reading a step's inputs.
    Capture,
    /// Waiting for the compute thread, which holds no database connection.
    Step,
    /// Completing a result or recording a failed attempt.
    Write,
}

impl Phase {
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Capture => "capture",
            Self::Step => "step",
            Self::Write => "write",
        }
    }
}

#[derive(Clone, Default)]
pub struct Monitor(Arc<AtomicUsize>);

thread_local! {
    static CURRENT: RefCell<Option<Monitor>> = const { RefCell::new(None) };
}

impl Monitor {
    pub fn sample(&self) -> Phase {
        match self.0.load(Ordering::Relaxed) {
            1 => Phase::Capture,
            2 => Phase::Step,
            3 => Phase::Write,
            _ => Phase::Idle,
        }
    }

    /// Observe this thread's worker only; unrelated workers are not sampled.
    pub fn install(&self) -> Installed {
        Installed(CURRENT.with(|current| current.replace(Some(self.clone()))))
    }
}

pub struct Installed(Option<Monitor>);

impl Drop for Installed {
    fn drop(&mut self) {
        CURRENT.with(|current| {
            current.replace(self.0.take());
        });
    }
}

pub struct Scope(Option<(Monitor, usize)>);

/// Restore the previous phase on every exit, including errors and unwinding.
pub fn enter(phase: Phase) -> Scope {
    Scope(CURRENT.with(|current| {
        current.borrow().as_ref().map(|monitor| {
            let previous = monitor.0.swap(phase as usize, Ordering::Relaxed);
            (monitor.clone(), previous)
        })
    }))
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some((monitor, previous)) = &self.0 {
            monitor.0.store(*previous, Ordering::Relaxed);
        }
    }
}
