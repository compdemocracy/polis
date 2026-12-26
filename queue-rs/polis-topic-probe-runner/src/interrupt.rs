//! The signals that end a run early: hang-up, interrupt and terminate
//! (`SIGHUP`, `SIGINT`, `SIGTERM`). Each is caught, so the program clears
//! what it made (the runner its container and its request directory, the
//! reader its scratch directory) before it exits, instead of ending where it
//! stands. A kill that cannot be caught (`SIGKILL`) still ends it at once.
//!
//! The handler only raises a flag; the program looks at it between its own
//! steps. The C library's `signal` is called directly: the standard library
//! has no way to catch a signal, and no crate is added for one.
//!
//! Shared with the probe's reader, which compiles this file into itself from
//! here (`polis-topic-probe-reader/src/shared.rs`).

use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, Ordering};

/// `SIGHUP`, `SIGINT` and `SIGTERM`: the same numbers on Linux and macOS.
pub const SIGNALS: [c_int; 3] = [1, 2, 15];

static RAISED: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    fn signal(signum: c_int, handler: extern "C" fn(c_int)) -> usize;
}

extern "C" fn raise(_: c_int) {
    // An atomic store: safe in a signal handler.
    RAISED.store(true, Ordering::SeqCst);
}

/// From here on, each of [`SIGNALS`] raises the flag instead of ending the
/// process.
pub fn catch() {
    for signum in SIGNALS {
        // SAFETY: `signal` is the C library's, which the standard library
        // links; the handler only stores to an atomic.
        unsafe {
            signal(signum, raise);
        }
    }
}

/// Whether one of [`SIGNALS`] has arrived since [`catch`].
pub fn raised() -> bool {
    RAISED.load(Ordering::SeqCst)
}
