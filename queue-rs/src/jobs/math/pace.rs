//! How a math worker stays light on the database.
//!
//! The database that holds the votes is small (two virtual CPUs in
//! production), and a worker that reads as fast as it can keeps one of them
//! busy for as long as it has work. So after everything it does on the
//! database the loop waits a multiple of the time that took ([`Pace`]): with
//! the default multiple of 3, one worker's reads and writes take at most a
//! quarter of the time, so at most a quarter of one CPU on average, whatever
//! the work is (its first pass over every listed conversation included). The
//! worker's sessions run no parallel query (`store::SESSION_OPTIONS`), so one
//! second of a statement is at most one second of one CPU.
//!
//! When the database itself fails (a lost connection, a shutdown, too many
//! connections), the loop waits longer each time, up to [`MAX_TROUBLE_WAIT`],
//! and says so once ([`Trouble`]).
//!
//! A wait decides only when the next thing starts, never what is due: that is
//! read from Postgres each time, and nothing here outlives the process.
use std::time::Duration;

/// The longest one wait of a [`Pace`]. It bounds how long a single slow
/// statement can hold the loop; it takes 40 seconds of database time in one
/// piece, more than any statement timeout here allows, to reach it.
pub const MAX_WAIT: Duration = Duration::from_secs(120);

/// The longest wait between tries while the database fails.
pub const MAX_TROUBLE_WAIT: Duration = Duration::from_secs(300);

/// Waits, and says whether to go on: false once the process is to stop.
pub type Sleep = Box<dyn FnMut(Duration) -> bool + Send>;

/// The wait after each piece of database work: `multiple` times as long as
/// the work took.
pub struct Pace {
    multiple: u32,
    sleep: Sleep,
}

impl Pace {
    pub fn new(multiple: u32, sleep: Sleep) -> Self {
        Self { multiple, sleep }
    }

    /// No wait at all, for a caller that runs one pass by itself.
    pub fn none() -> Self {
        Self::new(0, Box::new(|_| true))
    }

    /// How long the loop waits after database work that took `spent`.
    pub fn wait_for(&self, spent: Duration) -> Duration {
        spent.saturating_mul(self.multiple).min(MAX_WAIT)
    }

    /// Waits after database work that took `spent`. False: stop.
    pub fn after(&mut self, spent: Duration) -> bool {
        let wait = self.wait_for(spent);
        self.wait(wait)
    }

    /// Waits `wait`. False: stop.
    pub fn wait(&mut self, wait: Duration) -> bool {
        wait.is_zero() || (self.sleep)(wait)
    }
}

/// The database's failures in a row: the growing wait, and what was said.
pub struct Trouble {
    first: Duration,
    in_a_row: u32,
    said: Vec<String>,
}

impl Trouble {
    /// `first`: the wait after the first failure (the poll interval).
    pub fn new(first: Duration) -> Self {
        Self {
            first,
            in_a_row: 0,
            said: vec![],
        }
    }

    /// One more failed turn: how long to wait, and the lines to log, each
    /// error once and not again while it lasts.
    pub fn more(&mut self, errors: Vec<String>) -> (Duration, Vec<String>) {
        let wait = self
            .first
            .saturating_mul(1 << self.in_a_row.min(16))
            .min(MAX_TROUBLE_WAIT.max(self.first));
        self.in_a_row += 1;
        let mut lines = vec![];
        for e in errors {
            if !self.said.contains(&e) {
                lines.push(format!(
                    "{e}; trying again, waiting longer each time up to {} s",
                    MAX_TROUBLE_WAIT.as_secs()
                ));
                self.said.push(e);
            }
        }
        (wait, lines)
    }

    /// A turn without a failure: the line to log if there had been any.
    pub fn over(&mut self) -> Option<String> {
        let n = std::mem::take(&mut self.in_a_row);
        self.said.clear();
        (n > 0).then(|| format!("the database answers again after {n} failed turn(s)"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn the_wait_is_a_multiple_of_the_time_spent_and_is_capped() {
        let waited: Arc<Mutex<Vec<Duration>>> = Arc::default();
        let seen = waited.clone();
        let mut pace = Pace::new(
            3,
            Box::new(move |d| {
                if let Ok(mut w) = seen.lock() {
                    w.push(d);
                }
                true
            }),
        );
        for ms in [0, 1, 250, 1_000] {
            assert!(pace.after(Duration::from_millis(ms)));
            // At most a quarter of the time is spent on the database.
            let wait = pace.wait_for(Duration::from_millis(ms));
            assert_eq!(wait, Duration::from_millis(3 * ms));
        }
        assert!(pace.after(Duration::from_secs(3_600)));
        let waited = waited.lock().map(|w| w.clone()).unwrap_or_default();
        assert_eq!(
            waited,
            [
                Duration::from_millis(3),
                Duration::from_millis(750),
                Duration::from_secs(3),
                MAX_WAIT
            ]
        );
        assert!(Pace::none().after(Duration::from_secs(9)));
        assert!(!Pace::new(1, Box::new(|_| false)).after(Duration::from_secs(1)));
    }

    #[test]
    fn a_failing_database_is_asked_less_and_less_often_and_said_once() {
        let mut t = Trouble::new(Duration::from_secs(30));
        let mut waits = vec![];
        let mut lines = vec![];
        for _ in 0..6 {
            let (wait, said) = t.more(vec!["admission pass failed: SQLSTATE 57P01".into()]);
            waits.push(wait.as_secs());
            lines.extend(said);
        }
        assert_eq!(waits, [30, 60, 120, 240, 300, 300]);
        assert_eq!(lines.len(), 1, "{lines:?}");
        // Another error is another line.
        assert_eq!(t.more(vec!["SQLSTATE 53300".into()]).1.len(), 1);
        assert!(t.over().is_some_and(|l| l.contains("7 failed turn(s)")));
        assert!(t.over().is_none());
        assert_eq!(t.more(vec!["x".into()]).0, Duration::from_secs(30));
    }
}
