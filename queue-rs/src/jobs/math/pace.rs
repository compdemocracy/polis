//! How a math worker stays light on the database.
//!
//! The database that holds the votes is small (two virtual CPUs in
//! production), and a worker that reads as fast as it can keeps one of them
//! busy for as long as it has work. So after everything it does on the
//! database the loop waits a multiple of the time that took ([`Pace`]): with
//! the default multiple of 3, one worker's reads and writes take at most a
//! quarter of the time, so at most a quarter of one CPU on average, whatever
//! the work is (its first pass over every listed conversation included) and
//! whether it succeeded or not. The worker's sessions run no parallel query
//! (`store::SESSION_OPTIONS`), so one second of a statement is at most one
//! second of one CPU.
//!
//! When the database itself fails (a statement that ran out of its time, a
//! lost connection, a shutdown, too many connections), the pass ends there and
//! the loop waits longer each time, up to [`MAX_TROUBLE_WAIT`], and says so
//! once ([`Trouble`]).
//!
//! One pass begins nothing more once it has used [`PASS_LIMIT`] of database
//! time, however long the list is. A conversation whose reads or admission
//! failed is set aside for a while, longer each time up to [`MAX_ASIDE`], so
//! that it never holds up the others ([`Pace::set_aside`]).
//!
//! All of this decides only when a thing is looked at, never what is due: that
//! is read from Postgres each time, and nothing here outlives the process.
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// The longest one wait of a [`Pace`]. With the default multiple of 3 it takes
/// 20 minutes of database time in one piece to reach it: many statements, each
/// near its own timeout, and none over it (the first one over it ends the
/// piece).
pub const MAX_WAIT: Duration = Duration::from_secs(3_600);

/// The database time after which one admission pass begins nothing more. A
/// pass takes at most this and the piece it was in: one conversation's reads,
/// or one admission. What is left is due again at the next pass.
pub const PASS_LIMIT: Duration = Duration::from_secs(30);

/// How long a conversation that failed is set aside the first time.
pub const FIRST_ASIDE: Duration = Duration::from_secs(60);

/// The longest a conversation that keeps failing is set aside.
pub const MAX_ASIDE: Duration = Duration::from_secs(900);

/// The longest wait between tries while the database fails.
pub const MAX_TROUBLE_WAIT: Duration = Duration::from_secs(300);

/// Waits, and says whether to go on: false once the process is to stop.
pub type Sleep = Box<dyn FnMut(Duration) -> bool + Send>;

/// The wait after each piece of database work: `multiple` times as long as
/// the work took. And what bounds one pass: its database time, and the
/// conversations set aside.
pub struct Pace {
    multiple: u32,
    sleep: Sleep,
    /// The database time of this pass so far, and where it ends.
    in_pass: Duration,
    pass_limit: Duration,
    first_aside: Duration,
    aside: BTreeMap<String, Aside>,
}

/// One conversation (of one kind) set aside.
struct Aside {
    until: Instant,
    in_a_row: u32,
    why: String,
}

impl Pace {
    pub fn new(multiple: u32, sleep: Sleep) -> Self {
        Self {
            multiple,
            sleep,
            in_pass: Duration::ZERO,
            pass_limit: PASS_LIMIT,
            first_aside: FIRST_ASIDE,
            aside: BTreeMap::new(),
        }
    }

    /// Other bounds than [`PASS_LIMIT`] and [`FIRST_ASIDE`], for the tests.
    pub fn with_bounds(mut self, pass_limit: Duration, first_aside: Duration) -> Self {
        self.pass_limit = pass_limit;
        self.first_aside = first_aside;
        self
    }

    /// No wait at all, for a caller that runs one pass by itself.
    pub fn none() -> Self {
        Self::new(0, Box::new(|_| true))
    }

    /// How long the loop waits after database work that took `spent`.
    pub fn wait_for(&self, spent: Duration) -> Duration {
        spent.saturating_mul(self.multiple).min(MAX_WAIT)
    }

    /// A new pass: its database time is counted from zero.
    pub fn begin_pass(&mut self) {
        self.in_pass = Duration::ZERO;
    }

    /// Whether this pass has used its database time ([`PASS_LIMIT`]).
    pub fn pass_is_over(&self) -> bool {
        self.in_pass >= self.pass_limit
    }

    /// Sets a conversation aside because its reads or its admission failed:
    /// the passes leave it alone for a while, twice as long after each failure
    /// in a row. `about` names it (its kind too), as the log does.
    pub fn set_aside(&mut self, about: String, why: String) {
        let in_a_row = self.aside.get(&about).map_or(0, |a| a.in_a_row);
        let wait = self
            .first_aside
            .saturating_mul(1 << in_a_row.min(16))
            .min(MAX_ASIDE);
        self.aside.insert(
            about,
            Aside {
                until: Instant::now() + wait,
                in_a_row: in_a_row + 1,
                why,
            },
        );
    }

    /// Whether the passes leave it alone now.
    pub fn is_aside(&self, about: &str) -> bool {
        self.aside
            .get(about)
            .is_some_and(|a| Instant::now() < a.until)
    }

    /// It did not fail this time: its failures are no longer counted.
    pub fn is_well(&mut self, about: &str) {
        self.aside.remove(about);
    }

    /// Everything that failed and has not been well since, as (about, why):
    /// for the log, which says each once while it lasts.
    pub fn failing(&self) -> Vec<(String, String)> {
        self.aside
            .iter()
            .map(|(about, a)| (about.clone(), a.why.clone()))
            .collect()
    }

    /// Waits after database work that took `spent`. False: stop.
    pub fn after(&mut self, spent: Duration) -> bool {
        self.in_pass = self.in_pass.saturating_add(spent);
        let wait = self.wait_for(spent);
        self.wait(wait)
    }

    /// Waits `wait`. False: stop.
    pub fn wait(&mut self, wait: Duration) -> bool {
        let _phase = super::phase::enter(super::phase::Phase::Idle);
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

    /// One more failure: how long to wait, and the lines to log, each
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

    /// A whole turn without one: the line to log if there had been any.
    pub fn over(&mut self) -> Option<String> {
        let n = std::mem::take(&mut self.in_a_row);
        self.said.clear();
        (n > 0).then(|| format!("the database answers again after {n} failure(s) in a row"))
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
    fn one_pass_has_a_limit_whatever_is_left_to_do() {
        let mut pace = Pace::none();
        for _ in 0..29 {
            pace.after(Duration::from_secs(1));
            assert!(!pace.pass_is_over());
        }
        pace.after(Duration::from_secs(1));
        assert!(pace.pass_is_over());
        pace.begin_pass();
        assert!(!pace.pass_is_over());
    }

    #[test]
    fn what_keeps_failing_is_set_aside_for_longer_each_time() {
        let mut pace = Pace::none();
        let left = |pace: &Pace| {
            pace.aside
                .get("a")
                .map(|a| a.until.duration_since(Instant::now()).as_secs_f64().round() as u64)
        };
        for expected in [60, 120, 240, 480, 900, 900] {
            pace.set_aside("a".into(), "why".into());
            assert_eq!(left(&pace), Some(expected));
            assert!(pace.is_aside("a") && !pace.is_aside("b"));
        }
        assert_eq!(pace.failing(), [("a".to_owned(), "why".to_owned())]);
        pace.is_well("a");
        assert!(!pace.is_aside("a") && pace.failing().is_empty());
        pace.set_aside("a".into(), "why".into());
        assert_eq!(left(&pace), Some(60));
        // Its time over, it is looked at again, and is still counted as
        // failing until it is well.
        let mut pace = Pace::none().with_bounds(PASS_LIMIT, Duration::from_millis(5));
        pace.set_aside("a".into(), "why".into());
        std::thread::sleep(Duration::from_millis(10));
        assert!(!pace.is_aside("a"));
        assert_eq!(pace.failing().len(), 1);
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
        assert!(t.over().is_some_and(|l| l.contains("7 failure(s)")));
        assert!(t.over().is_none());
        assert_eq!(t.more(vec!["x".into()]).0, Duration::from_secs(30));
    }
}
