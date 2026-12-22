//! Start before the fixture so the timing includes setup and teardown, even on failure.
//! Stable libtest does not support --report-time.
use std::io::{self, Write};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub struct Timing {
    start: Instant,
    start_ms: u128,
}

pub fn start() -> Timing {
    Timing {
        start: Instant::now(),
        start_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    }
}

impl Drop for Timing {
    fn drop(&mut self) {
        // Format before writing so parallel libtest output on stdout cannot
        // split a number across two writes in the combined log.
        let line = format!(
            "\ndb-test {}::{}::{} start_unix_ms={} elapsed_ms={}\n",
            env!("CARGO_PKG_NAME"),
            env!("CARGO_CRATE_NAME"),
            std::thread::current().name().unwrap_or("unnamed"),
            self.start_ms,
            self.start.elapsed().as_millis()
        );
        let _ = io::stderr().write_all(line.as_bytes());
    }
}
