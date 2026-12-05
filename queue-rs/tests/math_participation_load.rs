//! The participation path while the math worker runs at its cap, on a large
//! public conversation: the export in compdemocracy/openData, folder
//! bg2050-volunteers (about one million vote rows; licence CC BY 4.0,
//! attribution The Computational Democracy Project), loaded as a made-up
//! conversation (zid 1) into a throwaway PostgreSQL 17 holding the
//! repository's whole release chain. The export is pinned to openData commit
//! `OPEN_DATA_COMMIT`; the test checks the full sha256 of votes.csv and
//! comments.csv before it reads them.
//!
//! The export declares agree = +1 (`SOURCE_AGREE_EXPORT`); every value is
//! decoded by the contracts' own decoder under that declared convention and
//! stored as `StorageConvention::CURRENT.encode(choice)`. No sign is spelled
//! here. After loading, the comment with the most agrees in the export's
//! comments.csv (which must have more agrees than disagrees) must read back
//! with the same agree and disagree counts from storage, decoded through the
//! same module; a flip fails the test there.
//!
//! What is measured, against what bound, and why:
//!
//! - Two phases, each with a control window (the worker idle) and a loaded
//!   window of the same length (the worker running back to back with one
//!   slot, which is its cap: the mode runs one job at a time; Python's updates
//!   arrive every second, so a step is always due):
//!   - paced: `VOTERS` vote connections (the Rust vote append pool's size)
//!     and `READERS` next-comment connections (the Rust next-comment pool's
//!     size), each sending one request per `PERIOD`;
//!   - surge: `SURGE_VOTERS` vote and `SURGE_READERS` next-comment
//!     connections, two web boxes' worth of Node's production participation
//!     pools (12 read-write and 12 read per box, server/src/db/pg-query.ts),
//!     each sending its next request as soon as the last is answered (closed
//!     loop, no pacing).
//! - The statements are the Rust routes' own text (post_votes.rs: the
//!   provisional latest row, the row lock, the history insert, in one READ
//!   COMMITTED transaction under its own lock, statement and idle bounds;
//!   next_comment.rs and next_priorities.rs, on read-only connections with
//!   the next-comment pool's 50 ms statement timeout, each request counted as
//!   a miss past the route's 75 ms deadline). The fast test
//!   `participation_statements_are_the_rust_routes_own` holds them to the
//!   route sources. In production the live writer is Node: its vote is one
//!   `INSERT INTO votes ... RETURNING *` under the table's rule
//!   (server/src/routes/votes.ts), its next comment its own comment reads, and
//!   Rust only shadows those routes. The Rust statements stand in for Node's
//!   on the question asked here, whether the worker can make participation
//!   wait on a lock: they write and read the same tables and take the same
//!   row and table locks against the worker's ACCESS SHARE on votes and
//!   math_main. Not exercised: comment submission (the worker reads no comment
//!   table); identity resolution and admission (participants); the
//!   next-comment priorities cache (every read takes the uncached path,
//!   heavier than production).
//! - Asserted, for each phase and each kind: the loaded 95th percentile within
//!   the same phase's control's plus 20 ms (`CONTROL_SLACK`), the stricter
//!   rule of the vote path's first-contact load test (polis-api,
//!   post_votes_first_contact_load_tests.rs); zero pacing overruns in every
//!   paced window, so that both windows sent requests at the same rate and a
//!   starved connection cannot hide its slow period by sending fewer of them
//!   (the surge has no period, so no overruns; its throughput is printed).
//!   Start lateness is measured after sleeping against the absolute schedule;
//!   a harness stall also fails this test, without proving a worker delay.
//!   Pre-sleep counts and contiguous overrun episodes are diagnostic only;
//!   request latency remains separate from time spent waiting to send;
//!   zero votes refused (any statement error); next-comment misses within the
//!   control's plus 5 % of the samples; every committed vote found in
//!   `votes` afterwards. Why a bound this close: a lock wait past the vote
//!   path's 100 ms lock timeout is a refusal, which the zero-refusal rule
//!   catches; a shorter wait shows only as latency, and only a bound near the
//!   control catches it (twice the control plus 25 ms, the looser rule, would
//!   pass a fivefold rise). The 20 ms is slack for CPU contention.
//! - Storage: Postgres on tmpfs (queue-rs/compose.yml) removes I/O
//!   contention, the likeliest way the worker's reads of the vote history
//!   could reach participation in production. The series runs Postgres on
//!   disk (a Docker volume, step 2 below); a tmpfs run is a weaker witness.
//! - The box's load average is printed at the start and end of each window.
//! - Beside it, the numbers the switch-on needs: the first fetch of the
//!   votes read (where its sort runs) against its 2 s statement timeout,
//!   with the plan's sort method; the capture of a Python-shaped document at
//!   this conversation's sizes against the 4 MiB limit, field by field; each
//!   step's wall time and its peak heap (a counting allocator in this test
//!   binary); the process's peak resident size.
//!
//! `series` is the loaded test's body. polis-math-routing's
//! tests/participation_load.rs includes this file and runs the same series with
//! the comment scores program running through each loaded window beside the
//! math worker (`Beside`); this package cannot, because that crate depends on
//! it.
//!
//! `participation_is_answered_while_the_worker_starts_on_a_small_database` is
//! the same question in production's shape: the database's container has two
//! CPUs, the document column is `json`, 51 conversations are listed, the
//! largest (and its document of about 9 MB) among them, and the worker's own
//! loop (`math::drive`, with its default pace and interval) starts on all of
//! them at once inside the measured window, which lasts until every update's
//! three jobs are stored. Beside the latency it holds the share of the
//! database's CPU the worker took: the container's CPU time per second of the
//! loaded window less that of the control, at most `MAX_SHARE`. The other
//! documents are made up; the votes are the same export's.
//!
//! The loaded tests are ignored by default (the fast test runs in
//! ci/local/queue-rs.sh). Run it by hand, on a quiet box:
//!
//! 1. The export, pinned, into one folder:
//!    `curl -sSfL -O https://raw.githubusercontent.com/compdemocracy/openData/3be5785c3f5975d31f4578ee8bbf4426d45b7bf2/bg2050-volunteers/votes.csv`
//!    and the same for comments.csv.
//! 2. PostgreSQL 17 on disk: `docker run -d --name math-load-pg -p
//!    127.0.0.1:5499:5432 -e POSTGRES_HOST_AUTH_METHOD=trust -e
//!    POSTGRES_DB=queue_acceptance -v math-load-pg:/var/lib/postgresql/data
//!    postgres:17-alpine`; afterwards `docker rm -f math-load-pg && docker
//!    volume rm math-load-pg`.
//! 3. From queue-rs: `ulimit -n 10240; POLIS_JOBS_TEST_DATABASE_URL=postgresql://postgres@127.0.0.1:5499/queue_acceptance
//!    POLIS_MATH_LOAD_EXPORT=<the folder> POLIS_MATH_LOAD_SECONDS=120 cargo test --locked --release
//!    --features jobs-integration --test math_participation_load -- --ignored --nocapture --test-threads 1`.
//!
//! For the small database, add `--cpus 2` to the `docker run` (the test reads
//! the container's own limit and refuses any other) and name that test.
//!
//! POLIS_MATH_LOAD_SECONDS is each of the four windows (default 60); a run
//! adds about 40 s of loading, the cold update and warm-ups, and needs about
//! 6 GiB of memory (the loader's).
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use polis_pca_kmeans::kmeans::{BaseCluster, GroupCluster};
use polis_pca_kmeans::state::{read_kmeans, read_pca, read_repness};
use polis_pca_kmeans::votes::{SOURCE_AGREE_EXPORT, StorageConvention};
use polis_pca_kmeans::{Pid, Tid, VoteChoice};
use polis_queue_adapter::{
    jobs::{
        config::{self, Load},
        math::{
            self, Built, MathKind, Outcome, Pass, Program, Steps, Stop, admission,
            due::{self, MathSettings},
            phase::{self, Monitor, Phase},
        },
    },
    math::{
        capture::{self, CAPTURE_SQL, CaptureError, CaptureLimits, DEFAULT_PROJECTION_LIMIT},
        votes::{PAGE_ROWS, ReadLimits, VOTES_SQL, read_votes_up_to},
    },
};
use postgres::{Client, IsolationLevel, NoTls, types::Type};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::Write as _,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// The heap, counted: each step's peak is measured from just before its pass.

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(n: usize) {
    let now = LIVE.fetch_add(n, Ordering::Relaxed) + n;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every call is passed to the system allocator unchanged; only the
// byte counts are recorded.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            grew(layout.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe { System.dealloc(p, layout) };
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, layout, new_size) };
        if !q.is_null() {
            if new_size >= layout.size() {
                grew(new_size - layout.size());
            } else {
                LIVE.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        q
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

/// The process's peak resident size, in MiB.
fn max_rss_mib() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage writes the struct it is given, which is zeroed.
    let usage = unsafe {
        libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr());
        usage.assume_init()
    };
    let raw = usage.ru_maxrss as f64;
    // macOS reports bytes, Linux kibibytes.
    if cfg!(target_os = "macos") {
        raw / (1024.0 * 1024.0)
    } else {
        raw / 1024.0
    }
}

// ---------------------------------------------------------------------------
// The participation statements, copied from the routes (whitespace aside).

/// post_votes.rs, append: the transaction's bounds.
const VOTE_BOUNDS: &str = "SET LOCAL lock_timeout='100ms';
         SET LOCAL statement_timeout FROM CURRENT;
         SET LOCAL idle_in_transaction_session_timeout='1s'";
/// post_votes.rs, append_in_transaction: the provisional latest row.
const VOTE_PROVISIONAL: &str =
    "insert into votes_latest_unique(zid,pid,tid,vote,weight_x_32767,modified)
         values($1,$2,$3,$4,0,now_as_millis())
         on conflict (zid,pid,tid) do nothing";
/// The latest row, locked.
const VOTE_LATEST: &str = "select vote,modified from votes_latest_unique
         where zid=$1 and pid=$2 and tid=$3 for update";
/// The history row (the table's rule updates the latest row).
const VOTE_INSERT: &str = "insert into votes(pid,zid,tid,vote,weight_x_32767,high_priority)
             values($1,$2,$3,$4,0,$5) returning created";
/// polis-api db.rs: the conversation by its code.
const NEXT_ZID: &str = "select zid from zinvites where zinvite = ($1)";
/// next_comment.rs, read_until.
const NEXT_STRICT: &str = "select strict_moderation from conversations where zid=$1";
const NEXT_TIDS: &str = "select tid from comments where zid=$1 AND active=true AND velocity>0 AND (($2::boolean AND mod=1) OR (NOT $2::boolean AND mod != {REJECTED_COMMENT_MOD})) AND NOT(tid=ANY($3::integer[])) AND ($4::integer IS NULL OR (tid=$4 AND tid NOT IN (select tid from votes_latest_unique where zid=$1 AND pid=$5))) AND ($6::integer IS NULL OR tid NOT IN (select tid from votes_latest_unique where zid=$1 AND pid=$6)) order by created";
const NEXT_COUNTS: &str = "WITH v AS (select * from votes_latest_unique where zid=$1 AND pid=$2), c AS (select * from get_visible_comments($1)), remaining AS (select count(*) AS n from c LEFT JOIN v ON c.tid=v.tid WHERE v.vote IS NULL), total AS (select count(*) AS n from c) SELECT remaining.n::integer,total.n::integer FROM remaining,total";
const NEXT_ROW: &str = "select * from comments where zid=$1 and tid=$2";
/// next_priorities.rs: the weights, read whole (no cached tick), as a
/// request that misses the cache reads them.
const NEXT_PRIORITIES: &str = "select math_tick, case when math_tick = $3 then null else case pg_typeof(data) when 'pg_catalog.jsonb'::regtype then jsonb_typeof(data::jsonb) when 'pg_catalog.json'::regtype then json_typeof(data::json) end end, case when math_tick = $3 then null else (data->'comment-priorities')::text end from math_main where zid=$1 and math_env=$2 and math_tick>=0";
/// next_comment.rs's REJECTED_COMMENT_MOD (a moderation state, not a vote),
/// read from the route's own source so that there is one statement of it.
fn rejected_comment_mod() -> String {
    const SOURCE: &str = include_str!("../polis-api/src/next_comment.rs");
    const AT: &str = "const REJECTED_COMMENT_MOD: i32 = ";
    let start = SOURCE
        .find(AT)
        .expect("next_comment.rs names REJECTED_COMMENT_MOD")
        + AT.len();
    let value = &SOURCE[start..start + SOURCE[start..].find(';').unwrap()];
    value.parse::<i32>().unwrap().to_string()
}

/// The vote append pool's size (post_votes.rs, writer_limits) and its
/// statement timeout.
const VOTERS: usize = 4;
const VOTE_STATEMENT_TIMEOUT_MS: u32 = 1000;
/// The next-comment pool's size, statement timeout and the route's deadline
/// (next_comment.rs, pool_limits and DEADLINE).
const READERS: usize = 2;
const NEXT_STATEMENT_TIMEOUT_MS: u32 = 50;
const NEXT_DEADLINE: Duration = Duration::from_millis(75);
/// Each paced participation connection sends one request per period.
const PERIOD: Duration = Duration::from_millis(50);
/// Node's participation pools per web box in production (12 read-write and
/// 12 read, server/src/db/pg-query.ts), and the web boxes a surge fills.
const NODE_POOL_PER_BOX: usize = 12;
const SURGE_BOXES: usize = 2;
const SURGE_VOTERS: usize = NODE_POOL_PER_BOX * SURGE_BOXES;
const SURGE_READERS: usize = NODE_POOL_PER_BOX * SURGE_BOXES;
/// The bound: the stricter rule of the vote path's first-contact load test.
const CONTROL_SLACK: Duration = Duration::from_millis(20);
const MISS_SHARE_PERCENT: usize = 5;

/// How one phase loads the participation path.
#[derive(Clone, Copy, Debug)]
struct Shape {
    name: &'static str,
    voters: usize,
    readers: usize,
    /// One request per `PERIOD` per connection, or closed loop.
    paced: bool,
    /// The math tick whose weights the next-comment requests hold already, or
    /// -2: every request reads them.
    known_tick: i64,
}
const PACED: Shape = Shape {
    name: "paced",
    voters: VOTERS,
    readers: READERS,
    paced: true,
    known_tick: -2,
};
const SURGE: Shape = Shape {
    name: "surge",
    voters: SURGE_VOTERS,
    readers: SURGE_READERS,
    paced: false,
    known_tick: -2,
};

/// The public export, pinned: the openData commit and each file's sha256.
const OPEN_DATA_COMMIT: &str = "3be5785c3f5975d31f4578ee8bbf4426d45b7bf2";
const EXPORT_FILES: [(&str, &str); 2] = [
    (
        "votes.csv",
        "9d05e2c154550dcb716d2bdf2033fb9dad6679adcd31952d0919b97e0ac2a24e",
    ),
    (
        "comments.csv",
        "6830f6f3062f10eb02ad76d24e8f3fe42056c4dc46871515e334fc3a6eb52ade",
    ),
];

// ---------------------------------------------------------------------------
// The database.

const ENV: &str = "load";
const LABEL: &str = "prod";
/// A second label, for the capture-size document only: the due query reads
/// LABEL, so this row never starts a chain.
const SIZE_LABEL: &str = "capture-size";
/// A third label, for a second program: the Python-sized document, whose
/// updates only that program follows, so that what the math worker and the
/// next-comment reads are given is the same with it and without it.
const BESIDE_LABEL: &str = "beside";
const ZID: i32 = 1;
const CODE: &str = "loadconv";
const LOGIN: &str = "polis_math_load_test";
const TEMPLATE: &str = "math_load_release";
/// Export votes get distinct created values from here, one millisecond
/// apart in the export's time order.
const EPOCH_MS: i64 = 1_700_000_000_000;

/// Where a second program runs: the throwaway database, as its superuser and
/// as the workers' login, and the queue env, math label and conversation it is
/// given.
#[allow(dead_code)] // read only by the crate that has a second program
pub struct Site {
    pub superuser: String,
    pub login: String,
    pub env: &'static str,
    pub label: &'static str,
    pub zid: i32,
}

/// A second program, run through each loaded window beside the math worker: it
/// is given the site and the phase's name, returns when the flag goes false,
/// and says what went wrong.
pub type Beside = dyn Fn(&Site, &str, &AtomicBool) -> Vec<String> + Sync;

/// Ends the second program's window, also when the window panics.
struct Through<'a>(&'a AtomicBool);
impl Drop for Through<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

pub fn report(line: impl AsRef<str>) {
    println!("math participation load: {}", line.as_ref());
}

/// The box's load average (1, 5 and 15 minutes).
fn load_average() -> String {
    let mut l = [0f64; 3];
    // SAFETY: getloadavg writes at most the three elements it is given.
    let n = unsafe { libc::getloadavg(l.as_mut_ptr(), 3) };
    if n < 3 {
        return "unavailable".into();
    }
    format!("{:.2} {:.2} {:.2}", l[0], l[1], l[2])
}

/// The export in `dir` is the pinned one: each file's full sha256.
fn check_export(dir: &str) {
    for (name, want) in EXPORT_FILES {
        let path = PathBuf::from(dir).join(name);
        let bytes = std::fs::read(&path).unwrap_or_else(|e| {
            panic!("{}: {e} (see the header for the download)", path.display())
        });
        let mut got = String::new();
        for b in Sha256::digest(&bytes) {
            write!(got, "{b:02x}").unwrap();
        }
        assert_eq!(
            got,
            want,
            "{} is not the pinned export: download https://raw.githubusercontent.com/compdemocracy/openData/{OPEN_DATA_COMMIT}/bg2050-volunteers/{name}",
            path.display()
        );
    }
    report(format!(
        "export: openData commit {OPEN_DATA_COMMIT}; votes.csv and comments.csv sha256 match"
    ));
}

fn admin_url() -> String {
    std::env::var("POLIS_JOBS_TEST_DATABASE_URL")
        .expect("POLIS_JOBS_TEST_DATABASE_URL is required with --features jobs-integration")
}

fn url_for(db: &str, user: &str) -> String {
    let base = admin_url();
    let rest = base.split_once('@').map(|x| x.1).unwrap();
    let host = rest.split('/').next().unwrap();
    format!("postgresql://{user}@{host}/{db}")
}

/// The repository's migrations, from whichever package is being tested.
fn migrations() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .map(|dir| dir.join("server/postgres/migrations"))
        .find(|dir| dir.is_dir())
        .expect("the repository's server/postgres/migrations")
}

struct Db {
    name: String,
    su: Client,
}

impl Db {
    fn new() -> Self {
        let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
        admin
            .batch_execute(&format!("DROP DATABASE IF EXISTS {TEMPLATE} WITH (FORCE)"))
            .unwrap();
        admin
            .batch_execute(&format!("CREATE DATABASE {TEMPLATE}"))
            .unwrap();
        let dsn = url_for(TEMPLATE, "postgres");
        let release = polis_migrate::load(&migrations()).unwrap();
        let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
        polis_migrate::apply(&mut runner, &release).unwrap();
        drop(runner);
        let mut t = Client::connect(&dsn, NoTls).unwrap();
        t.batch_execute(
            "INSERT INTO users DEFAULT VALUES;
             INSERT INTO conversations(zid,owner,topic) SELECT 1,max(uid),'load fixture' FROM users;",
        )
        .unwrap();
        drop(t);
        admin
            .batch_execute(&format!(
                "DO $$ BEGIN
                   IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{LOGIN}') THEN
                     CREATE ROLE {LOGIN} LOGIN; END IF;
                 END $$;
                 GRANT polis_queue_executor, polis_math_worker TO {LOGIN};"
            ))
            .unwrap();
        let name = format!("l_{}", Uuid::new_v4().simple());
        admin
            .batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {TEMPLATE}"))
            .unwrap();
        let su = Client::connect(&url_for(&name, "postgres"), NoTls).unwrap();
        Db { name, su }
    }

    fn url(&self, user: &str) -> String {
        url_for(&self.name, user)
    }

    fn login(&self) -> Client {
        Client::connect(&self.url(LOGIN), NoTls).unwrap()
    }

    fn worker(&self) -> math::Worker {
        let cfg = self.config(Some("1"));
        math::start(&cfg, Steps::built()).unwrap_or_else(|e| panic!("{e:?}"))
    }

    /// The worker's configuration, its wait between polls the one given or
    /// the program's own.
    fn config(&self, poll: Option<&str>) -> config::Config {
        let m: HashMap<String, String> = [
            ("POLIS_JOBS_ENABLED", "1".to_owned()),
            ("QUEUE_DATABASE_URL", self.url(LOGIN)),
            ("QUEUE_ENV", ENV.to_owned()),
            ("POLIS_JOBS_TRANSPORT", "loopback".to_owned()),
            ("POLIS_JOBS_WORKER_CLASS", "math_compute".to_owned()),
            ("POLIS_JOBS_MATH_WORKER", "1".to_owned()),
            (
                "POLIS_JOBS_MATH_KINDS",
                "math_pca,math_kmeans,math_repness".to_owned(),
            ),
            ("POLIS_JOBS_LEASE_SECONDS", "120".to_owned()),
            ("POLIS_JOBS_HEARTBEAT_SECONDS", "5".to_owned()),
        ]
        .into_iter()
        .chain(poll.map(|p| ("POLIS_JOBS_POLL_SECONDS", p.to_owned())))
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        match config::load(|k| m.get(k).cloned()).unwrap() {
            Load::Ready(c) => *c,
            Load::Disabled => panic!("disabled"),
        }
    }

    /// Python's update with the given tick and document, under a label.
    fn python_document(&mut self, label: &str, tick: i64, t: i64, data: &Value) {
        self.su
            .execute(
                "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
                 VALUES($1,$2,$3,$4,$5,1,$6)
                 ON CONFLICT (zid,math_env) DO UPDATE SET data=EXCLUDED.data,
                   last_vote_timestamp=EXCLUDED.last_vote_timestamp, math_tick=EXCLUDED.math_tick,
                   modified=EXCLUDED.modified",
                &[&ZID, &label, data, &t, &tick, &(100 + tick)],
            )
            .unwrap();
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        if let Ok(mut admin) = Client::connect(&admin_url(), NoTls) {
            let _ = admin.batch_execute(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// The export.

/// A CSV file's records (RFC 4180: quoted fields may hold commas, quotes and
/// line breaks).
fn csv_records(text: &str) -> Vec<Vec<String>> {
    let mut records = vec![];
    let (mut record, mut field) = (vec![], String::new());
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (true, c) => field.push(c),
            (false, '"') => quoted = true,
            (false, ',') => record.push(std::mem::take(&mut field)),
            (false, '\r') => {}
            (false, '\n') => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
            }
            (false, c) => field.push(c),
        }
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

fn column(header: &[String], name: &str) -> usize {
    header
        .iter()
        .position(|h| h == name)
        .unwrap_or_else(|| panic!("the export has no column {name}"))
}

struct ExportVote {
    pid: Pid,
    tid: Tid,
    choice: VoteChoice,
    created: i64,
}

struct ExportComment {
    tid: i32,
    author: i32,
    agrees: i64,
    disagrees: i64,
    moderated: i32,
}

struct Export {
    votes: Vec<ExportVote>,
    comments: Vec<ExportComment>,
}

/// The export, declared agree = +1, decoded by the contracts' decoder.
fn read_export(dir: &str) -> Export {
    let export = StorageConvention {
        agree: SOURCE_AGREE_EXPORT.parse().unwrap(),
    };
    let dir = PathBuf::from(dir);
    let text = std::fs::read_to_string(dir.join("votes.csv")).unwrap();
    let mut records = csv_records(&text).into_iter();
    let header = records.next().unwrap();
    let (time, pid, tid, vote) = (
        column(&header, "timestamp"),
        column(&header, "voter-id"),
        column(&header, "comment-id"),
        column(&header, "vote"),
    );
    let mut rows: Vec<(i64, ExportVote)> = records
        .filter(|r| r.len() > vote)
        .map(|r| {
            let raw: i32 = r[vote].parse().unwrap();
            let choice = export.decode(Some(raw)).unwrap_or_else(|| {
                panic!("an export vote the declared convention cannot read: {raw}")
            });
            (
                r[time].parse().unwrap(),
                ExportVote {
                    pid: Pid(r[pid].parse().unwrap()),
                    tid: Tid(r[tid].parse().unwrap()),
                    choice,
                    created: 0,
                },
            )
        })
        .collect();
    drop(text);
    rows.sort_by_key(|(t, _)| *t);
    let votes = rows
        .into_iter()
        .enumerate()
        .map(|(i, (_, v))| ExportVote {
            created: EPOCH_MS + i as i64,
            ..v
        })
        .collect();
    let text = std::fs::read_to_string(dir.join("comments.csv")).unwrap();
    let mut records = csv_records(&text).into_iter();
    let header = records.next().unwrap();
    let (tid, author, agrees, disagrees, moderated) = (
        column(&header, "comment-id"),
        column(&header, "author-id"),
        column(&header, "agrees"),
        column(&header, "disagrees"),
        column(&header, "moderated"),
    );
    let comments = records
        .filter(|r| r.len() > moderated)
        .map(|r| ExportComment {
            tid: r[tid].parse().unwrap(),
            author: r[author].parse().unwrap(),
            agrees: r[agrees].parse().unwrap(),
            disagrees: r[disagrees].parse().unwrap(),
            moderated: r[moderated].parse().unwrap(),
        })
        .collect();
    Export { votes, comments }
}

/// What the load wrote, for the participation threads and the report.
struct Loaded {
    pids: Vec<i32>,
    tids: Vec<i32>,
    moderated_out: Vec<i32>,
    t: i64,
}

/// Votes of one conversation, each through the convention, in batches that
/// never repeat a participant and comment; returns the statements it took.
fn store_votes(su: &mut Client, zid: i32, votes: &[ExportVote]) -> usize {
    let insert = "INSERT INTO votes(zid,pid,tid,vote,created)
                  SELECT $1, p, t, v, c FROM unnest($2::int[], $3::int[], $4::smallint[], $5::bigint[]) AS x(p,t,v,c)";
    let mut tx = su.transaction().unwrap();
    let mut batch: (Vec<i32>, Vec<i32>, Vec<i16>, Vec<i64>) = Default::default();
    let mut seen: HashSet<(i32, i32)> = HashSet::new();
    let mut statements = 1;
    for v in votes {
        if batch.0.len() == 10_000 || !seen.insert((v.pid.0, v.tid.0)) {
            tx.execute(insert, &[&zid, &batch.0, &batch.1, &batch.2, &batch.3])
                .unwrap();
            statements += 1;
            batch = Default::default();
            seen.clear();
            seen.insert((v.pid.0, v.tid.0));
        }
        batch.0.push(v.pid.0);
        batch.1.push(v.tid.0);
        batch
            .2
            .push(StorageConvention::CURRENT.encode(v.choice) as i16);
        batch.3.push(v.created);
    }
    tx.execute(insert, &[&zid, &batch.0, &batch.1, &batch.2, &batch.3])
        .unwrap();
    tx.commit().unwrap();
    statements
}

/// Users, participants and comments (their triggers off, as the vote path's
/// own load tests stage them), then every vote through the convention, in
/// batches that never repeat a participant and comment (the table's rule
/// refuses that within one statement).
fn load(db: &mut Db, export: &Export) -> Loaded {
    let started = Instant::now();
    let mut pids: BTreeSet<i32> = export.votes.iter().map(|v| v.pid.0).collect();
    pids.extend(export.comments.iter().map(|c| c.author));
    let mut tids: BTreeMap<i32, (i32, i32)> = export
        .comments
        .iter()
        .map(|c| (c.tid, (c.author, c.moderated)))
        .collect();
    for v in &export.votes {
        tids.entry(v.tid.0).or_insert((0, 0));
    }
    pids.insert(0);
    let max_pid = *pids.last().unwrap();
    db.su
        .batch_execute(&format!(
            "ALTER TABLE participants DISABLE TRIGGER USER;
             ALTER TABLE comments DISABLE TRIGGER USER;
             INSERT INTO users(uid) SELECT 1000+g FROM generate_series(0,{max_pid}) g;
             INSERT INTO participants(zid,pid,uid) SELECT {ZID}, g, 1000+g FROM generate_series(0,{max_pid}) g;
             INSERT INTO zinvites(zid,zinvite) VALUES ({ZID},'{CODE}');"
        ))
        .unwrap();
    let mut ids = vec![];
    let mut authors = vec![];
    let mut mods = vec![];
    for (tid, (author, moderated)) in &tids {
        ids.push(*tid);
        authors.push(*author);
        mods.push(*moderated);
    }
    db.su
        .execute(
            "INSERT INTO comments(zid,tid,pid,uid,txt,velocity,active,mod,created)
             SELECT $1, t, a, 1000+a, 'comment '||t, 1, true, m, $2::bigint + t
             FROM unnest($3::int[], $4::int[], $5::int[]) AS x(t,a,m)",
            &[&ZID, &EPOCH_MS, &ids, &authors, &mods],
        )
        .unwrap();
    db.su
        .batch_execute(
            "ALTER TABLE participants ENABLE TRIGGER USER;
             ALTER TABLE comments ENABLE TRIGGER USER;",
        )
        .unwrap();
    let statements = store_votes(&mut db.su, ZID, &export.votes);
    db.su.batch_execute("VACUUM ANALYZE").unwrap();
    let rows: i64 = db
        .su
        .query_one("SELECT count(*) FROM votes WHERE zid=1", &[])
        .unwrap()
        .get(0);
    let latest: i64 = db
        .su
        .query_one("SELECT count(*) FROM votes_latest_unique WHERE zid=1", &[])
        .unwrap()
        .get(0);
    assert_eq!(rows as usize, export.votes.len());
    let voters = export
        .votes
        .iter()
        .map(|v| v.pid.0)
        .collect::<HashSet<_>>()
        .len();
    report(format!(
        "loaded: vote_rows={rows}; latest_rows={latest}; participants={}; voters={voters}; comments={}; export_comment_rows={}; insert_statements={statements}; load_ms={}",
        pids.len(),
        tids.len(),
        export.comments.len(),
        started.elapsed().as_millis()
    ));
    Loaded {
        pids: pids.into_iter().collect(),
        moderated_out: tids
            .iter()
            .filter(|(_, (_, m))| *m < 0)
            .map(|(t, _)| *t)
            .collect(),
        tids: ids,
        t: export.votes.iter().map(|v| v.created).max().unwrap(),
    }
}

/// Vote sign red tape, rule 3: the comment with the most agrees in the
/// export reads back with the export's agree and disagree counts. The
/// export's comments.csv counts every vote row, changed votes included (a
/// recount of its votes.csv gives the same numbers over all rows, and fewer
/// over each voter's latest), so the check reads the history, `votes`.
fn self_check(db: &mut Db, export: &Export) {
    let known = export
        .comments
        .iter()
        .max_by_key(|c| (c.agrees, -c.tid))
        .unwrap();
    let (mut agree, mut disagree) = (0i64, 0i64);
    for row in db
        .su
        .query(
            "SELECT vote, count(*) FROM votes WHERE zid=$1 AND tid=$2 GROUP BY vote",
            &[&ZID, &known.tid],
        )
        .unwrap()
    {
        let raw: Option<i16> = row.get(0);
        let n: i64 = row.get(1);
        match StorageConvention::CURRENT.decode(raw.map(i32::from)) {
            Some(VoteChoice::Agree) => agree += n,
            Some(VoteChoice::Disagree) => disagree += n,
            _ => {}
        }
    }
    report(format!(
        "vote sign self-check: comment {}: export agrees={} disagrees={}; storage agrees={agree} disagrees={disagree}",
        known.tid, known.agrees, known.disagrees
    ));
    assert!(
        known.agrees > known.disagrees,
        "the self-check's comment must have more agrees than disagrees, or a flip would read back the same"
    );
    assert_eq!(
        (agree, disagree),
        (known.agrees, known.disagrees),
        "the comment the export says most agreed with does not read back as agreed: suspect a flip"
    );
}

/// Python's document with no PCA and no clusters (the chain starts cold),
/// holding the moderated-out set; small, so admission's capture is cheap.
fn cold_document(tick: i64, moderated_out: &[i32]) -> Value {
    json!({
        "zid": ZID, "math_tick": tick, "n": 0,
        "tids": [], "in-conv": [], "mod-out": moderated_out, "meta-tids": [],
        "pca": {"center": [], "comps": []},
        "base-clusters": {}, "group-clusters": [],
    })
}

// ---------------------------------------------------------------------------
// The measurements.

/// The votes read's first fetch (where the sort runs), as the step reads it,
/// under its 2 s statement timeout; then every page; then the plan.
fn first_fetch(db: &Db, t: i64) {
    let limits = ReadLimits::default();
    let ms = limits.statement_timeout.as_millis();
    for trial in 1..=3 {
        let mut c = db.login();
        let mut tx = c
            .build_transaction()
            .read_only(true)
            .isolation_level(IsolationLevel::RepeatableRead)
            .start()
            .unwrap();
        tx.batch_execute(&format!(
            "SET LOCAL statement_timeout = {ms}; SET LOCAL lock_timeout = 1000; SET LOCAL idle_in_transaction_session_timeout = {ms}"
        ))
        .unwrap();
        let statement = tx.prepare(VOTES_SQL).unwrap();
        let portal = tx.bind(&statement, &[&ZID, &t]).unwrap();
        let started = Instant::now();
        let first = tx.query_portal(&portal, PAGE_ROWS);
        let first_ms = started.elapsed().as_secs_f64() * 1000.0;
        match first {
            Err(e) => report(format!(
                "votes read first fetch {trial}: REFUSED after {first_ms:.0} ms (statement timeout {ms} ms): {e}"
            )),
            Ok(page) => {
                let mut rows = page.len();
                let mut last = page.len();
                while last == PAGE_ROWS as usize {
                    let page = tx.query_portal(&portal, PAGE_ROWS).unwrap();
                    last = page.len();
                    rows += last;
                }
                report(format!(
                    "votes read first fetch {trial}: first_page_ms={first_ms:.1}; statement_timeout_ms={ms}; all_pages_ms={:.1}; rows={rows}",
                    started.elapsed().as_secs_f64() * 1000.0
                ));
            }
        }
        let _ = tx.rollback();
    }
    let mut c = Client::connect(&db.url("postgres"), NoTls).unwrap();
    let work_mem: String = c.query_one("SHOW work_mem", &[]).unwrap().get(0);
    let plan = c
        .query(
            &format!(
                "EXPLAIN (ANALYZE, BUFFERS) {}",
                VOTES_SQL
                    .replace("$1::integer", &ZID.to_string())
                    .replace("$2::bigint", &t.to_string())
            ),
            &[],
        )
        .unwrap();
    for row in plan {
        let line: String = row.get(0);
        report(format!(
            "votes read plan (work_mem {work_mem}): {}",
            line.trim()
        ));
    }
    let started = Instant::now();
    let read = read_votes_up_to(&mut db.login(), ZID, t, &limits);
    report(format!(
        "votes read whole (the steps' reader): {}; ms={}",
        match &read {
            Ok(r) => format!("rows={}", r.identity.rows),
            Err(e) => format!("REFUSED: {e}"),
        },
        started.elapsed().as_millis()
    ));
}

/// The Python engine's document at this conversation's sizes, built from the
/// chain's own first results in the shapes the engine's to_dict writes
/// (delphi/polismath/conversation/conversation.py): the fields the capture
/// reads at their real cardinalities (votes-base per comment per base
/// cluster, user-vote-counts per participant, comment-priorities per
/// comment, the PCA's centre and components), and two large fields it does
/// not read (group-votes, group-aware-consensus), so the detoasts cost about
/// what they would. Floats carry 17 significant digits, as Python writes
/// them; repness and consensus entries carry the engine's keys with
/// stand-in values (they are small).
fn python_sized_document(
    db: &mut Db,
    loaded: &Loaded,
    results: &BTreeMap<MathKind, Vec<u8>>,
) -> Value {
    let pca = read_pca(&results[&MathKind::Pca]).unwrap();
    let km = read_kmeans(&results[&MathKind::Kmeans]).unwrap();
    let rep = read_repness(&results[&MathKind::Repness]).unwrap();
    let float = |i: usize| 0.123_456_789_012_345_67 + i as f64 * 1.000_000_000_000_1e-5;
    let mut latest: HashMap<i32, Vec<(i32, VoteChoice)>> = HashMap::new();
    let mut counts: BTreeMap<i32, i64> = BTreeMap::new();
    for row in db
        .su
        .query(
            "SELECT pid, tid, vote FROM votes_latest_unique WHERE zid=$1",
            &[&ZID],
        )
        .unwrap()
    {
        let (pid, tid, raw): (i32, i32, Option<i16>) = (row.get(0), row.get(1), row.get(2));
        *counts.entry(pid).or_default() += 1;
        if let Some(choice) = StorageConvention::CURRENT.decode(raw.map(i32::from)) {
            latest.entry(pid).or_default().push((tid, choice));
        }
    }
    let mut base: Vec<&BaseCluster> = km.state.base_clusters.iter().collect();
    base.sort_by_key(|c| c.id);
    let index: HashMap<i32, usize> = loaded
        .tids
        .iter()
        .enumerate()
        .map(|(i, t)| (*t, i))
        .collect();
    let tally = |members: &mut dyn Iterator<Item = i32>| {
        let mut a = vec![[0i64; 3]; loaded.tids.len()];
        for pid in members {
            for (tid, choice) in latest.get(&pid).into_iter().flatten() {
                let cell = &mut a[index[tid]];
                cell[2] += 1;
                match choice {
                    VoteChoice::Agree => cell[0] += 1,
                    VoteChoice::Disagree => cell[1] += 1,
                    VoteChoice::Pass => {}
                }
            }
        }
        a
    };
    let per_base: Vec<Vec<[i64; 3]>> = base
        .iter()
        .map(|c| tally(&mut c.members.iter().map(|p| p.0)))
        .collect();
    let mut votes_base = Map::new();
    for (j, tid) in loaded.tids.iter().enumerate() {
        let pick = |k: usize| json!(per_base.iter().map(|b| b[j][k]).collect::<Vec<_>>());
        votes_base.insert(
            tid.to_string(),
            json!({"A": pick(0), "D": pick(1), "S": pick(2)}),
        );
    }
    let members_of = |g: &GroupCluster| -> Vec<i32> {
        base.iter()
            .filter(|b| g.members.contains(&b.id))
            .flat_map(|b| b.members.iter().map(|p| p.0))
            .collect()
    };
    let mut group_votes = Map::new();
    for g in &km.group_clusters {
        let members = members_of(g);
        let t = tally(&mut members.iter().copied());
        let votes: Map<String, Value> = loaded
            .tids
            .iter()
            .enumerate()
            .map(|(j, tid)| {
                (
                    tid.to_string(),
                    json!({"A": t[j][0], "D": t[j][1], "S": t[j][2]}),
                )
            })
            .collect();
        group_votes.insert(
            g.id.to_string(),
            json!({"n-members": members.len(), "votes": votes}),
        );
    }
    let entry = |i: usize| {
        json!({"tid": loaded.tids[i % loaded.tids.len()], "n-success": 40 + i, "n-trials": 60 + i,
               "p-success": float(i), "p-test": float(i + 1), "repness": float(i + 2),
               "repness-test": float(i + 3), "repful-for": "agree"})
    };
    let repness: Map<String, Value> = rep
        .group_repness
        .iter()
        .enumerate()
        .map(|(g, (_, entries))| {
            (
                g.to_string(),
                json!((0..entries.len()).map(entry).collect::<Vec<_>>()),
            )
        })
        .collect();
    let consensus = json!({
        "agree": (0..rep.consensus.agree.len()).map(entry).collect::<Vec<_>>(),
        "disagree": (0..rep.consensus.disagree.len()).map(entry).collect::<Vec<_>>(),
    });
    let per_comment = |f: &dyn Fn(usize) -> Value| -> Map<String, Value> {
        loaded
            .tids
            .iter()
            .enumerate()
            .map(|(i, t)| (t.to_string(), f(i)))
            .collect()
    };
    json!({
        "zid": ZID, "math_tick": 2, "n": loaded.pids.len(), "n-cmts": loaded.tids.len(),
        "tids": pca.order.cols.iter().map(|t| t.0).collect::<Vec<_>>(),
        "in-conv": km.state.in_conv.iter().map(|p| p.0).collect::<Vec<_>>(),
        "mod-out": loaded.moderated_out,
        "meta-tids": [],
        "pca": {"center": pca.pca.center, "comps": pca.pca.comps},
        "base-clusters": {
            "id": base.iter().map(|c| c.id).collect::<Vec<_>>(),
            "members": base.iter().map(|c| c.members.iter().map(|p| p.0).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "x": base.iter().map(|c| c.center[0]).collect::<Vec<_>>(),
            "y": base.iter().map(|c| c.center[1]).collect::<Vec<_>>(),
            "count": base.iter().map(|c| c.members.len()).collect::<Vec<_>>(),
        },
        "group-clusters": km.group_clusters.iter()
            .map(|g| json!({"id": g.id, "members": g.members, "center": g.center}))
            .collect::<Vec<_>>(),
        "user-vote-counts": counts.iter().map(|(p, n)| (p.to_string(), json!(n))).collect::<Map<_, _>>(),
        "votes-base": votes_base,
        "repness": repness,
        "consensus": consensus,
        "comment-priorities": per_comment(&|i| json!(float(i) * 3.0)),
        "group-votes": group_votes,
        "group-aware-consensus": per_comment(&|i| json!(float(i) / 7.0)),
    })
}

/// The capture of the Python-sized document against its limit: the
/// statement's size and time, each field's size, and what the capture reader
/// does with it.
fn capture_size(db: &mut Db, data: &Value, t: i64) {
    db.python_document(SIZE_LABEL, 2, t, data);
    let row = db
        .su
        .query_one(
            "SELECT pg_column_size(data)::bigint, octet_length(data::text)::bigint
             FROM math_main WHERE zid=$1 AND math_env=$2",
            &[&ZID, &SIZE_LABEL],
        )
        .unwrap();
    let (stored, text): (i64, i64) = (row.get(0), row.get(1));
    report(format!(
        "python-sized document: stored_bytes={stored}; text_bytes={text}"
    ));
    for field in capture::FIELDS {
        let bytes: Option<i64> = db
            .su
            .query_one(
                "SELECT octet_length((data -> $3)::json::text)::bigint FROM math_main WHERE zid=$1 AND math_env=$2",
                &[&ZID, &SIZE_LABEL, &field],
            )
            .unwrap()
            .get(0);
        report(format!(
            "capture field {field}: bytes={}",
            bytes.unwrap_or(0)
        ));
    }
    for trial in 1..=3 {
        let mut c = db.login();
        let mut tx = c.build_transaction().read_only(true).start().unwrap();
        tx.batch_execute("SET LOCAL statement_timeout = 2000")
            .unwrap();
        let started = Instant::now();
        let row = tx
            .query_one(CAPTURE_SQL, &[&ZID, &SIZE_LABEL, &DEFAULT_PROJECTION_LIMIT])
            .unwrap();
        let bytes: i64 = row.get("doc_bytes");
        report(format!(
            "capture statement {trial}: projection_bytes={bytes}; limit_bytes={DEFAULT_PROJECTION_LIMIT}; over_limit={}; statement_ms={:.1}; statement_timeout_ms=2000",
            bytes > i64::from(DEFAULT_PROJECTION_LIMIT),
            started.elapsed().as_secs_f64() * 1000.0
        ));
        tx.commit().unwrap();
    }
    let read = capture::read_capture(&mut db.login(), ZID, SIZE_LABEL, &CaptureLimits::default());
    report(format!(
        "capture reader on the python-sized document: {}",
        match read {
            Ok(c) => format!("accepted, canonical_bytes={}", c.canonical_bytes().len()),
            Err(CaptureError::TooLarge { bytes, limit, .. }) => {
                format!("REFUSED as too large: {bytes} bytes, limit {limit}")
            }
            Err(e) => format!("REFUSED: {e}"),
        }
    ));
    db.su
        .execute(
            "DELETE FROM math_main WHERE zid=$1 AND math_env=$2",
            &[&ZID, &SIZE_LABEL],
        )
        .unwrap();
}

// ---------------------------------------------------------------------------
// The worker, measured pass by pass.

#[derive(Debug)]
struct StepRun {
    kind: String,
    tick: i64,
    ms: f64,
    heap_peak_mib: f64,
    heap_before_mib: f64,
    outcome: Outcome,
}

/// One admission pass and one worker pass, measured. None when nothing ran.
fn measured_pass(db: &mut Db, w: &mut math::Worker, s: &MathSettings) -> Option<StepRun> {
    let admitted = w.admit(s).unwrap();
    for (kind, zid, e) in &admitted.failed {
        report(format!(
            "admission of {} for {zid} failed: {e}",
            kind.name()
        ));
    }
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let started = Instant::now();
    let pass = w.pass().unwrap();
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    let peak = PEAK.load(Ordering::Relaxed);
    let Pass::Ran { job_id, outcome } = pass else {
        return None;
    };
    let row = db
        .su
        .query_opt(
            "SELECT c.kind, split_part(split_part(a.source_id,';',1),':',2)::bigint FROM math_job_admissions a JOIN math_job_chains c
             ON c.env=a.env AND c.root_job_id=a.root_job_id WHERE a.env=$1 AND a.job_id=$2",
            &[&ENV, &job_id],
        )
        .unwrap();
    let (kind, tick) = row
        .map(|r| (r.get::<_, String>(0), r.get::<_, i64>(1)))
        .unwrap_or_else(|| ("unknown".into(), -1));
    Some(StepRun {
        kind,
        tick,
        ms,
        heap_peak_mib: mib(peak.saturating_sub(before)),
        heap_before_mib: mib(before),
        outcome,
    })
}

fn report_step(phase: &str, r: &StepRun) {
    report(format!(
        "step {phase}: kind={}; tick={}; ms={:.0}; heap_peak_over_start_mib={:.1}; heap_at_start_mib={:.1}; outcome={:?}",
        r.kind, r.tick, r.ms, r.heap_peak_mib, r.heap_before_mib, r.outcome
    ));
}

// ---------------------------------------------------------------------------
// The participation load.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Vote,
    Next,
}

/// The clock and sleeper are injected so late wakes and request delays can be
/// tested independently, without relying on the test runner's scheduling.
trait ParticipationClock {
    fn now(&self) -> Instant;
    fn sleep(&mut self, duration: Duration);
}

struct WallClock;
impl ParticipationClock for WallClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&mut self, duration: Duration) {
        thread::sleep(duration);
    }
}

#[derive(Clone, Copy, Debug)]
struct PacingStart {
    due: Instant,
    before_sleep: Instant,
    started: Instant,
    episode: usize,
}

impl PacingStart {
    fn lag(self) -> Duration {
        self.started.saturating_duration_since(self.due)
    }
    fn overrun(self) -> bool {
        self.lag() > PERIOD
    }
    fn legacy_overrun(self) -> bool {
        self.before_sleep.saturating_duration_since(self.due) > PERIOD
    }
    fn harness_late_wake(self) -> bool {
        // No request is in flight during this interval. This locates the
        // delay in the harness's sleep/wake interval, not its underlying cause.
        self.before_sleep < self.due && self.overrun()
    }
}

#[derive(Default)]
struct PacingSummary {
    overruns: usize,
    legacy_overruns: usize,
    max_lag: Duration,
    episodes: usize,
    in_overrun: bool,
}

struct ParticipationPacer {
    due: Instant,
    summary: PacingSummary,
}

impl ParticipationPacer {
    fn new(due: Instant) -> Self {
        Self {
            due,
            summary: PacingSummary::default(),
        }
    }

    fn start(&mut self, clock: &mut impl ParticipationClock) -> PacingStart {
        let before_sleep = clock.now();
        if self.due > before_sleep {
            clock.sleep(self.due - before_sleep);
        }
        let mut start = PacingStart {
            due: self.due,
            before_sleep,
            started: clock.now(),
            episode: 0,
        };
        // Always measure after the optional sleep. Never reset the schedule or
        // skip overdue requests: recovery still offers every scheduled request.
        self.due += PERIOD;
        self.summary.max_lag = self.summary.max_lag.max(start.lag());
        self.summary.legacy_overruns += usize::from(start.legacy_overrun());
        if start.overrun() {
            self.summary.overruns += 1;
            if !self.summary.in_overrun {
                self.summary.episodes += 1;
            }
            start.episode = self.summary.episodes;
        }
        self.summary.in_overrun = start.overrun();
        start
    }
}

#[cfg(test)]
mod pacing_tests {
    use super::*;

    struct SimulatedClock {
        now: Instant,
        oversleep: Duration,
        sleeps: Vec<Duration>,
    }

    impl SimulatedClock {
        fn new(now: Instant) -> Self {
            Self {
                now,
                oversleep: Duration::ZERO,
                sleeps: vec![],
            }
        }
        fn advance(&mut self, duration: Duration) {
            self.now += duration;
        }
    }

    impl ParticipationClock for SimulatedClock {
        fn now(&self) -> Instant {
            self.now
        }
        fn sleep(&mut self, duration: Duration) {
            self.sleeps.push(duration);
            self.advance(duration + self.oversleep);
        }
    }

    fn window(overruns: usize, elapsed: Duration) -> Window {
        Window {
            samples: [Kind::Vote, Kind::Next]
                .map(|kind| Sample {
                    kind,
                    elapsed,
                    miss: None,
                })
                .to_vec(),
            committed: vec![],
            overruns,
            elapsed: Duration::from_secs(1),
        }
    }

    #[test]
    fn on_time_and_exact_period_late_keep_the_existing_boundary() {
        for lag in [Duration::ZERO, PERIOD, PERIOD + Duration::from_nanos(1)] {
            let origin = Instant::now();
            let mut clock = SimulatedClock::new(origin);
            clock.oversleep = lag;
            let mut pacer = ParticipationPacer::new(origin + PERIOD);
            let start = pacer.start(&mut clock);
            assert_eq!(start.lag(), lag);
            assert_eq!(start.overrun(), lag > PERIOD);
            assert_eq!(pacer.summary.overruns, usize::from(lag > PERIOD));
            assert_eq!(pacer.summary.max_lag, lag);
            assert_eq!(pacer.due, origin + PERIOD * 2);
            assert_eq!(clock.sleeps, vec![PERIOD]);
        }
    }

    #[test]
    fn late_wake_is_a_harness_delay_and_still_fails_the_test() {
        let origin = Instant::now();
        let mut clock = SimulatedClock::new(origin);
        clock.oversleep = Duration::from_millis(80);
        let mut pacer = ParticipationPacer::new(origin + PERIOD);
        let first = pacer.start(&mut clock);
        assert_eq!(first.started - origin, Duration::from_millis(130));
        assert_eq!(first.lag(), Duration::from_millis(80));
        assert!(first.harness_late_wake());
        assert!(!first.legacy_overrun());
        assert_eq!(first.episode, 1);
        let request_duration = Duration::from_millis(5);
        clock.advance(request_duration);
        let second = pacer.start(&mut clock);
        assert_eq!(second.lag(), Duration::from_millis(35));
        assert!(!second.overrun());
        assert_eq!(pacer.summary.overruns, 1);
        assert_eq!(pacer.summary.legacy_overruns, 0);
        assert_eq!(pacer.summary.episodes, 1);
        assert_eq!(clock.sleeps, vec![PERIOD]);
        let event = Event {
            event: EventKind::Overrun,
            at: first.started - origin,
            connection: 0,
            kind: Kind::Vote,
            phase: Phase::Idle,
            latency: request_duration,
            lag: first.lag(),
            pacing: Some(PacingEvent {
                start: first,
                previous: None,
                origin,
            }),
        };
        let detail = pacing_detail("simulated", &event).unwrap();
        assert!(detail.contains("harness_late_wake=true"));
        assert!(detail.contains("legacy_overrun=false"));
        assert!(detail.contains("request_start_s=0.130000; request_complete_s=0.135000"));
        assert!(detail.contains("previous_request_ms=None"));
        let failures = compare(
            PACED,
            &window(0, request_duration),
            &window(pacer.summary.overruns, request_duration),
        );
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("loaded: 1 request starts overran"));
        assert!(failures[0].contains("harness or request delay"));
        // The same invalid pacing in a control window must also fail.
        assert_eq!(
            compare(
                PACED,
                &window(1, request_duration),
                &window(0, request_duration)
            )
            .len(),
            1
        );
    }

    #[test]
    fn slow_request_fails_and_recovers_without_skipping_due_requests() {
        let origin = Instant::now();
        let mut clock = SimulatedClock::new(origin);
        let mut pacer = ParticipationPacer::new(origin + PERIOD);
        assert!(!pacer.start(&mut clock).overrun());
        let request_duration = Duration::from_millis(180);
        clock.advance(request_duration);
        for (lag_ms, episode) in [(130, 1), (85, 1), (40, 0)] {
            let start = pacer.start(&mut clock);
            assert_eq!(start.lag(), Duration::from_millis(lag_ms));
            assert_eq!(start.episode, episode);
            assert_eq!(start.legacy_overrun(), start.overrun());
            assert!(!start.harness_late_wake());
            clock.advance(Duration::from_millis(5));
        }
        assert_eq!(pacer.due, origin + PERIOD * 5);
        assert_eq!(pacer.summary.overruns, 2);
        assert_eq!(pacer.summary.legacy_overruns, 2);
        assert_eq!(pacer.summary.episodes, 1);
        assert_eq!(pacer.summary.max_lag, Duration::from_millis(130));
        assert!(!pacer.start(&mut clock).overrun());
        assert_eq!(clock.sleeps, vec![PERIOD, Duration::from_millis(5)]);
        let failures = compare(
            PACED,
            &window(0, Duration::from_millis(5)),
            &window(pacer.summary.overruns, request_duration),
        );
        assert_eq!(failures.len(), 3); // pacing, vote p95, next-comment p95
        assert!(failures.iter().any(|f| f.contains("Vote: p95")));
        assert!(failures.iter().any(|f| f.contains("Next: p95")));
        // A new stall after recovery is a new diagnostic episode, still fatal.
        clock.advance(Duration::from_millis(180));
        assert_eq!(pacer.start(&mut clock).episode, 2);
        assert_eq!(pacer.summary.episodes, 2);
    }

    #[test]
    fn delay_before_pacing_preserves_every_legacy_failure() {
        let origin = Instant::now();
        let mut clock = SimulatedClock::new(origin);
        let mut pacer = ParticipationPacer::new(origin + PERIOD);
        clock.advance(Duration::from_millis(130));
        let start = pacer.start(&mut clock);
        assert!(start.legacy_overrun());
        assert!(start.overrun());
        // A pre-existing lag alone cannot attribute the delay to sleep or SQL.
        assert!(!start.harness_late_wake());
        assert!(clock.sleeps.is_empty());
        assert_eq!(pacer.summary.overruns, 1);
        assert_eq!(pacer.summary.legacy_overruns, 1);
    }

    #[test]
    fn request_delay_below_a_period_still_fails_the_latency_bound() {
        let origin = Instant::now();
        let mut clock = SimulatedClock::new(origin);
        let mut pacer = ParticipationPacer::new(origin + PERIOD);
        let start = pacer.start(&mut clock);
        clock.advance(Duration::from_millis(30));
        let elapsed = clock.now() - start.started;
        assert!(!pacer.start(&mut clock).overrun());
        assert_eq!(pacer.summary.overruns, 0);
        let failures = compare(
            PACED,
            &window(0, Duration::from_millis(5)),
            &window(0, elapsed),
        );
        assert_eq!(failures.len(), 2);
        assert!(failures.iter().all(|f| f.contains("p95")));
    }
}

#[derive(Clone, Copy, Debug)]
struct RequestTiming {
    started: Instant,
    completed: Instant,
}

#[derive(Clone, Debug)]
struct PacingEvent {
    start: PacingStart,
    previous: Option<RequestTiming>,
    origin: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum EventKind {
    Overrun,
    DeadlineMiss,
}

#[derive(Clone, Debug)]
struct Event {
    event: EventKind,
    /// Since this participation window started, before connections opened.
    at: Duration,
    connection: usize,
    kind: Kind,
    phase: Phase,
    /// The following request for an overrun; the missed request otherwise.
    latency: Duration,
    lag: Duration,
    pacing: Option<PacingEvent>,
}

type EventCounts = BTreeMap<(EventKind, Phase), usize>;
type EventBuckets = BTreeMap<u64, EventCounts>;

fn event_counts(events: &[Event]) -> (EventCounts, EventBuckets) {
    let (mut phases, mut buckets) = (BTreeMap::new(), BTreeMap::new());
    for event in events {
        let key = (event.event, event.phase);
        *phases.entry(key).or_default() += 1;
        let bucket: &mut EventCounts = buckets.entry(event.at.as_secs() / 60).or_default();
        *bucket.entry(key).or_default() += 1;
    }
    (phases, buckets)
}

fn pacing_detail(window: &str, e: &Event) -> Option<String> {
    let pacing = e.pacing.as_ref()?;
    let start = pacing.start;
    let relative = |at: Instant| (at - pacing.origin).as_secs_f64();
    Some(format!(
        "{window} pacing detail: event={:?}; connection={}; episode={}; due_s={:.6}; before_sleep_s={:.6}; request_start_s={:.6}; request_complete_s={:.6}; legacy_overrun={}; harness_late_wake={}; previous_request_start_s={:?}; previous_request_complete_s={:?}; previous_request_ms={:?}",
        e.event,
        e.connection,
        start.episode,
        relative(start.due),
        relative(start.before_sleep),
        relative(start.started),
        relative(start.started + e.latency),
        start.legacy_overrun(),
        start.harness_late_wake(),
        pacing.previous.map(|p| relative(p.started)),
        pacing.previous.map(|p| relative(p.completed)),
        pacing.previous.map(|p| ms(p.completed - p.started)),
    ))
}

fn report_events(window: &str, events: &mut [Event]) {
    events.sort_by_key(|event| (event.at, event.connection));
    for e in events.iter() {
        report(format!(
            "{window} event={:?}; at_s={:.6}; connection={}; kind={:?}; latency_ms={:.3}; worker_phase={}; schedule_lag_ms={:.3}",
            e.event,
            e.at.as_secs_f64(),
            e.connection,
            e.kind,
            ms(e.latency),
            e.phase.name(),
            ms(e.lag)
        ));
        if let Some(detail) = pacing_detail(window, e) {
            report(detail);
        }
    }
    // Episodes are consecutive overrun starts on one connection, not an
    // allowance or an attribution. Catch-up can count many starts per episode.
    let mut episodes: BTreeMap<(usize, usize), Vec<&Event>> = BTreeMap::new();
    for e in events.iter().filter(|e| e.event == EventKind::Overrun) {
        if let Some(pacing) = &e.pacing {
            episodes
                .entry((e.connection, pacing.start.episode))
                .or_default()
                .push(e);
        }
    }
    for ((connection, episode), events) in episodes {
        report(format!(
            "{window} pacing episode: connection={connection}; episode={episode}; first_overrun_s={:.6}; last_overrun_s={:.6}; overruns={}; max_lag_ms={:.3}",
            events.first().unwrap().at.as_secs_f64(),
            events.last().unwrap().at.as_secs_f64(),
            events.len(),
            ms(events.iter().map(|e| e.lag).max().unwrap()),
        ));
    }
    let counts = |phases: &EventCounts| {
        [Phase::Idle, Phase::Capture, Phase::Step, Phase::Write]
            .map(|phase| {
                format!(
                    "{}={}/{}",
                    phase.name(),
                    phases
                        .get(&(EventKind::Overrun, phase))
                        .copied()
                        .unwrap_or(0),
                    phases
                        .get(&(EventKind::DeadlineMiss, phase))
                        .copied()
                        .unwrap_or(0)
                )
            })
            .join(" ")
    };
    let (phases, buckets) = event_counts(events);
    report(format!(
        "{window} events (overruns/deadline_misses): {}; empty 60 s buckets omitted",
        counts(&phases)
    ));
    for (bucket, phases) in buckets {
        report(format!(
            "{window} events [{}..{}) s: {}",
            bucket * 60,
            (bucket + 1) * 60,
            counts(&phases)
        ));
    }
}

#[test]
fn diagnostic_events_keep_their_phase_and_bucket_boundaries() {
    let monitor = Monitor::default();
    let _observing = monitor.install();
    let mut events = vec![];
    for (at, event, worker_phase, kind) in [
        (59_999, EventKind::Overrun, Phase::Capture, Kind::Vote),
        (60_000, EventKind::DeadlineMiss, Phase::Step, Kind::Next),
        (60_001, EventKind::Overrun, Phase::Write, Kind::Next),
        (120_000, EventKind::DeadlineMiss, Phase::Idle, Kind::Next),
    ] {
        let _phase = phase::enter(worker_phase);
        events.push(Event {
            event,
            at: Duration::from_millis(at),
            connection: 2,
            kind,
            phase: monitor.sample(),
            latency: Duration::from_millis(80),
            lag: if event == EventKind::Overrun {
                Duration::from_millis(55)
            } else {
                Duration::ZERO
            },
            pacing: None,
        });
    }
    assert_eq!(monitor.sample(), Phase::Idle);
    let (phases, buckets) = event_counts(&events);
    assert_eq!(phases.values().sum::<usize>(), 4);
    assert_eq!(buckets.len(), 3);
    assert_eq!(
        buckets[&0],
        BTreeMap::from([((EventKind::Overrun, Phase::Capture), 1)])
    );
    assert_eq!(
        buckets[&1],
        BTreeMap::from([
            ((EventKind::DeadlineMiss, Phase::Step), 1),
            ((EventKind::Overrun, Phase::Write), 1),
        ])
    );
    assert_eq!(
        buckets[&2],
        BTreeMap::from([((EventKind::DeadlineMiss, Phase::Idle), 1)])
    );
    assert_eq!(event_counts(&[]), (BTreeMap::new(), BTreeMap::new()));
    events.reverse();
    report_events("diagnostic test", &mut events);
    assert!(events.windows(2).all(|pair| pair[0].at <= pair[1].at));
}

#[test]
fn diagnostic_phase_returns_to_idle_during_pacing_and_after_errors() {
    let monitor = Monitor::default();
    let _observing = monitor.install();
    let sampled = monitor.clone();
    let mut pace = math::pace::Pace::new(
        1,
        Box::new(move |_| {
            assert_eq!(sampled.sample(), Phase::Idle);
            true
        }),
    );
    let mut failed = || -> Result<(), ()> {
        let _capture = phase::enter(Phase::Capture);
        assert_eq!(monitor.sample(), Phase::Capture);
        assert!(pace.after(Duration::from_millis(1)));
        assert_eq!(monitor.sample(), Phase::Capture);
        let _write = phase::enter(Phase::Write);
        assert_eq!(monitor.sample(), Phase::Write);
        Err(())
    };
    assert_eq!(failed(), Err(()));
    assert_eq!(monitor.sample(), Phase::Idle);
    let _step = phase::enter(Phase::Step);
    thread::spawn(|| {
        let _capture = phase::enter(Phase::Capture);
    })
    .join()
    .unwrap();
    assert_eq!(
        monitor.sample(),
        Phase::Step,
        "other threads cannot change this worker's phase"
    );
}

#[derive(Clone, Debug)]
struct Sample {
    kind: Kind,
    elapsed: Duration,
    /// None when answered; the reason otherwise.
    miss: Option<String>,
}

/// A vote the load committed: (pid, tid, created, stored value).
type Committed = (i32, i32, i64, i16);

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }
    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[(self.next() % from.len() as u64) as usize]
    }
}

/// One vote, as the vote path's append writes it.
fn vote(
    c: &mut Client,
    pid: i32,
    tid: i32,
    choice: VoteChoice,
) -> Result<Option<Committed>, postgres::Error> {
    let storage = StorageConvention::CURRENT.encode(choice) as i16;
    let mut tx = c
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    tx.batch_execute(VOTE_BOUNDS)?;
    let inserted = tx.execute(VOTE_PROVISIONAL, &[&ZID, &pid, &tid, &storage])?;
    let latest = tx.query_one(VOTE_LATEST, &[&ZID, &pid, &tid])?;
    let replayed = inserted == 0 && latest.try_get::<_, Option<i16>>(0)? == Some(storage);
    let committed = if replayed {
        None
    } else {
        let created: i64 = tx
            .query_one(VOTE_INSERT, &[&pid, &ZID, &tid, &storage, &false])?
            .try_get(0)?;
        Some((pid, tid, created, storage))
    };
    tx.commit()?;
    Ok(committed)
}

/// One next comment for an existing participant, as the route reads it.
/// `tids_sql` is `NEXT_TIDS` with the route's moderation constant in place.
/// `known` is the math tick whose weights the request already holds (the
/// route's cache), or -2 for none.
fn next(
    c: &mut Client,
    tids_sql: &str,
    pid: i32,
    known: i64,
    rng: &mut Rng,
) -> Result<(), postgres::Error> {
    let zid: i32 = c.query_one(NEXT_ZID, &[&CODE])?.get(0);
    let strict = c
        .query_one(NEXT_STRICT, &[&zid])?
        .try_get::<_, Option<bool>>(0)?
        .unwrap_or(false);
    let without: Vec<i32> = vec![];
    let tids = c.query(
        tids_sql,
        &[&zid, &strict, &without, &None::<i32>, &pid, &Some(pid)],
    )?;
    c.query_typed(
        NEXT_PRIORITIES,
        &[
            (&zid, Type::INT4),
            (&LABEL, Type::TEXT),
            (&known, Type::INT8),
        ],
    )?;
    c.query_one(NEXT_COUNTS, &[&zid, &Some(pid)])?;
    if !tids.is_empty() {
        let tid: i32 = tids[(rng.next() % tids.len() as u64) as usize].try_get(0)?;
        c.query_opt(NEXT_ROW, &[&zid, &tid])?;
    }
    Ok(())
}

type Thread = thread::JoinHandle<(Vec<Sample>, Vec<Committed>, PacingSummary, Vec<Event>)>;

struct Participation {
    stop: Arc<AtomicBool>,
    threads: Vec<Thread>,
    name: String,
}

fn start_participation(
    db: &Db,
    loaded: &Loaded,
    shape: Shape,
    seed: u64,
    window: &str,
    phase: Monitor,
) -> Participation {
    let origin = Instant::now();
    let name = format!("{} {window}", shape.name);
    report(format!(
        "{name} event clock: unix_s={:.6}; at_s=0; overrun time sampled after optional sleep at request start; phase sampled immediately afterwards; harness_late_wake locates a delay with no request in flight, not its cause; deadline time/phase sampled at completion; capture includes admission and input reads; idle includes queue bookkeeping and waits",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64()
    ));
    let stop = Arc::new(AtomicBool::new(false));
    let pids = Arc::new(loaded.pids.clone());
    let tids = Arc::new(loaded.tids.clone());
    let connections = shape.voters + shape.readers;
    let mut threads = vec![];
    for i in 0..connections {
        let phase = phase.clone();
        let (stop, pids, tids, url) =
            (stop.clone(), pids.clone(), tids.clone(), db.url("postgres"));
        let kind = if i < shape.voters {
            Kind::Vote
        } else {
            Kind::Next
        };
        threads.push(thread::spawn(move || {
            let mut c = Client::connect(&url, NoTls).unwrap();
            c.batch_execute(&match kind {
                Kind::Vote => format!("SET statement_timeout = {VOTE_STATEMENT_TIMEOUT_MS}"),
                Kind::Next => format!(
                    "SET statement_timeout = {NEXT_STATEMENT_TIMEOUT_MS}; SET default_transaction_read_only = on"
                ),
            })
            .unwrap();
            let tids_sql = NEXT_TIDS.replace("{REJECTED_COMMENT_MOD}", &rejected_comment_mod());
            let mut rng = Rng(seed ^ ((i as u64 + 1) << 32));
            let (mut samples, mut committed) = (vec![], vec![]);
            // Sparse, thread-local diagnostics: no shared lock or output while
            // requests are measured. Capacity covers ordinary rare events.
            let mut events = Vec::with_capacity(64);
            let mut pacer = ParticipationPacer::new(
                Instant::now() + PERIOD.mul_f64((i as f64) / (connections as f64)),
            );
            let mut previous = None;
            while !stop.load(Ordering::Relaxed) {
                let pid = rng.pick(&pids);
                let pacing = shape.paced.then(|| pacer.start(&mut WallClock));
                // The request clock begins at the same instant as the pacing
                // observation, so bookkeeping after it cannot hide a delay.
                let started = pacing.map_or_else(Instant::now, |p| p.started);
                let overrun = pacing.filter(|p| p.overrun()).map(|p| (p, phase.sample()));
                let miss = match kind {
                    Kind::Vote => {
                        let choice = [VoteChoice::Agree, VoteChoice::Disagree, VoteChoice::Pass]
                            [(rng.next() % 3) as usize];
                        match vote(&mut c, pid, rng.pick(&tids), choice) {
                            Ok(done) => {
                                committed.extend(done);
                                None
                            }
                            Err(e) => Some(format!("refused: {e}")),
                        }
                    }
                    Kind::Next => match next(&mut c, &tids_sql, pid, shape.known_tick, &mut rng) {
                        Ok(()) if started.elapsed() > NEXT_DEADLINE => Some("deadline".into()),
                        Ok(()) => None,
                        Err(e) => Some(format!("error: {e}")),
                    },
                };
                let completed = Instant::now();
                let elapsed = completed - started;
                if miss.as_deref() == Some("deadline") {
                    events.push(Event {
                        event: EventKind::DeadlineMiss,
                        at: started + elapsed - origin,
                        connection: i,
                        kind,
                        phase: phase.sample(),
                        latency: elapsed,
                        lag: Duration::ZERO,
                        pacing: pacing.map(|start| PacingEvent { start, previous, origin }),
                    });
                }
                if let Some((start, phase)) = overrun {
                    events.push(Event {
                        event: EventKind::Overrun,
                        at: start.started - origin,
                        connection: i,
                        kind,
                        phase,
                        latency: elapsed,
                        lag: start.lag(),
                        pacing: Some(PacingEvent { start, previous, origin }),
                    });
                }
                previous = Some(RequestTiming { started, completed });
                samples.push(Sample {
                    kind,
                    elapsed,
                    miss,
                });
            }
            (samples, committed, pacer.summary, events)
        }));
    }
    Participation {
        stop,
        threads,
        name,
    }
}

impl Participation {
    fn finish(self) -> (Vec<Sample>, Vec<Committed>, usize) {
        self.stop.store(true, Ordering::Relaxed);
        let (mut samples, mut committed, mut overruns) = (vec![], vec![], 0);
        let mut events = vec![];
        let mut summaries = vec![];
        for t in self.threads {
            let (s, c, pacing, e) = t.join().unwrap();
            samples.extend(s);
            committed.extend(c);
            overruns += pacing.overruns;
            events.extend(e);
            summaries.push(pacing);
        }
        // Output only after every connection has stopped measuring requests.
        for (connection, pacing) in summaries.into_iter().enumerate() {
            report(format!(
                "{} pacing summary: connection={connection}; overruns={}; legacy_overruns={}; max_lag_ms={:.3}; episodes={}",
                self.name,
                pacing.overruns,
                pacing.legacy_overruns,
                ms(pacing.max_lag),
                pacing.episodes,
            ));
        }
        report_events(&self.name, &mut events);
        (samples, committed, overruns)
    }
}

/// One measured window of participation.
struct Window {
    samples: Vec<Sample>,
    committed: Vec<Committed>,
    overruns: usize,
    elapsed: Duration,
}

/// A warm-up, not measured: new connections, cold plans and caches.
fn warm_up(db: &Db, loaded: &Loaded, shape: Shape) {
    let load = start_participation(db, loaded, shape, 0x3a3a, "warm-up", Monitor::default());
    thread::sleep(Duration::from_secs(5));
    let (warm, _, _) = load.finish();
    report(format!(
        "{} warm-up: samples={} (not measured)",
        shape.name,
        warm.len()
    ));
}

/// The control: participation alone.
fn control_window(db: &Db, loaded: &Loaded, shape: Shape, seed: u64, window: Duration) -> Window {
    report(format!(
        "{} control: start; load_average={}",
        shape.name,
        load_average()
    ));
    let load = start_participation(db, loaded, shape, seed, "control", Monitor::default());
    let started = Instant::now();
    thread::sleep(window);
    let elapsed = started.elapsed();
    report(format!(
        "{} control: end; load_average={}",
        shape.name,
        load_average()
    ));
    let (samples, committed, overruns) = load.finish();
    Window {
        samples,
        committed,
        overruns,
        elapsed,
    }
}

/// A loaded window and what the worker did in it.
struct Busy {
    window: Window,
    steps: Vec<StepRun>,
}

/// Loaded: participation while Python's updates arrive every second and the
/// worker runs back to back.
fn loaded_window(
    db: &mut Db,
    w: &mut math::Worker,
    settings: &MathSettings,
    loaded: &Loaded,
    shape: Shape,
    seed: u64,
    window: Duration,
) -> Busy {
    report(format!(
        "{} loaded: start; load_average={}",
        shape.name,
        load_average()
    ));
    let ticking = Arc::new(AtomicBool::new(true));
    let ticker = {
        let (ticking, url) = (ticking.clone(), db.url("postgres"));
        thread::spawn(move || {
            let mut c = Client::connect(&url, NoTls).unwrap();
            let mut ticks: usize = 0;
            while ticking.load(Ordering::Relaxed) {
                c.execute(
                    "UPDATE math_main SET math_tick=math_tick+1,
                       last_vote_timestamp=GREATEST(last_vote_timestamp,
                         (SELECT coalesce(max(created),0) FROM votes WHERE zid=$1)),
                       modified=modified+1
                     WHERE zid=$1 AND math_env=$2",
                    &[&ZID, &LABEL],
                )
                .unwrap();
                ticks += 1;
                thread::sleep(Duration::from_secs(1));
            }
            ticks
        })
    };
    let phase = Monitor::default();
    let _observing = phase.install();
    let load = start_participation(db, loaded, shape, seed, "loaded", phase);
    let started = Instant::now();
    let mut steps = vec![];
    let mut idle_passes = 0;
    while started.elapsed() < window {
        match measured_pass(db, w, settings) {
            Some(run) => {
                report_step(shape.name, &run);
                steps.push(run);
            }
            None => {
                idle_passes += 1;
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
    let elapsed = started.elapsed();
    report(format!(
        "{} loaded: end; load_average={}",
        shape.name,
        load_average()
    ));
    let (samples, committed, overruns) = load.finish();
    ticking.store(false, Ordering::Relaxed);
    let ticks = ticker.join().unwrap();
    report(format!(
        "{} worker: loaded_window_s={:.1}; python_updates={ticks}; steps_run={}; idle_passes={idle_passes}",
        shape.name,
        elapsed.as_secs_f64(),
        steps.len()
    ));
    Busy {
        window: Window {
            samples,
            committed,
            overruns,
            elapsed,
        },
        steps,
    }
}

fn percentile(mut elapsed: Vec<Duration>, percent: usize) -> Duration {
    elapsed.sort_unstable();
    elapsed[(elapsed.len() * percent).div_ceil(100) - 1]
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// One phase's bound, per kind, and its pacing; the failures are returned.
fn compare(shape: Shape, control: &Window, loaded: &Window) -> Vec<String> {
    let mut failures = vec![];
    report(format!(
        "{} pacing: paced={}; connections votes={} next={}; overruns control={} loaded={}",
        shape.name, shape.paced, shape.voters, shape.readers, control.overruns, loaded.overruns
    ));
    if shape.paced {
        for (which, window) in [("control", control), ("loaded", loaded)] {
            if window.overruns > 0 {
                failures.push(format!(
                    "{} {which}: {} request starts overran their {PERIOD:?} period (harness or request delay; see pacing diagnostics)",
                    shape.name, window.overruns
                ));
            }
        }
    }
    for kind in [Kind::Vote, Kind::Next] {
        let of = |s: &[Sample]| {
            s.iter()
                .filter(|x| x.kind == kind)
                .cloned()
                .collect::<Vec<_>>()
        };
        let (idle, busy) = (of(&control.samples), of(&loaded.samples));
        let answered = |s: &[Sample]| {
            s.iter()
                .filter(|x| x.miss.is_none())
                .map(|x| x.elapsed)
                .collect::<Vec<_>>()
        };
        let misses = |s: &[Sample]| s.iter().filter(|x| x.miss.is_some()).count();
        let (ia, ba) = (answered(&idle), answered(&busy));
        assert!(
            !ia.is_empty() && !ba.is_empty(),
            "{} {kind:?}: no answered samples",
            shape.name
        );
        let (ip95, bp95) = (percentile(ia.clone(), 95), percentile(ba.clone(), 95));
        let bound = ip95 + CONTROL_SLACK;
        let allowed = match kind {
            Kind::Vote => 0,
            Kind::Next => misses(&idle) + (busy.len() * MISS_SHARE_PERCENT).div_ceil(100),
        };
        report(format!(
            "{} latency {kind:?}: control_window_s={:.1}; loaded_window_s={:.1}; control_samples={}; loaded_samples={}; control_per_s={:.0}; loaded_per_s={:.0}; control_p50_ms={:.1}; loaded_p50_ms={:.1}; control_p95_ms={:.1}; loaded_p95_ms={:.1}; control_max_ms={:.1}; loaded_max_ms={:.1}; bound_ms={:.1}; control_misses={}; loaded_misses={}; allowed_misses={allowed}",
            shape.name,
            control.elapsed.as_secs_f64(),
            loaded.elapsed.as_secs_f64(),
            idle.len(),
            busy.len(),
            idle.len() as f64 / control.elapsed.as_secs_f64(),
            busy.len() as f64 / loaded.elapsed.as_secs_f64(),
            ms(percentile(ia.clone(), 50)),
            ms(percentile(ba.clone(), 50)),
            ms(ip95),
            ms(bp95),
            ms(*ia.iter().max().unwrap()),
            ms(*ba.iter().max().unwrap()),
            ms(bound),
            misses(&idle),
            misses(&busy),
        ));
        let mut reasons: BTreeMap<String, usize> = BTreeMap::new();
        for s in idle.iter().chain(&busy) {
            if let Some(m) = &s.miss {
                *reasons.entry(m.chars().take(80).collect()).or_default() += 1;
            }
        }
        for (reason, n) in reasons {
            report(format!("{} miss {kind:?}: {n} x {reason}", shape.name));
        }
        if bp95 > bound {
            failures.push(format!(
                "{} {kind:?}: p95 {:.1} ms past the control's plus {CONTROL_SLACK:?}, {:.1} ms (control {:.1} ms)",
                shape.name,
                ms(bp95),
                ms(bound),
                ms(ip95)
            ));
        }
        if misses(&busy) > allowed {
            failures.push(format!(
                "{} {kind:?}: {} misses, at most {allowed}",
                shape.name,
                misses(&busy)
            ));
        }
    }
    failures
}

/// Every vote the load committed is in the history, with its value.
fn assert_none_lost(db: &mut Db, committed: &[Committed]) {
    let mut p = vec![];
    let mut t = vec![];
    let mut c = vec![];
    let mut v = vec![];
    for x in committed {
        p.push(x.0);
        t.push(x.1);
        c.push(x.2);
        v.push(x.3);
    }
    let found: i64 = db
        .su
        .query_one(
            "SELECT count(*) FROM unnest($2::int[], $3::int[], $4::bigint[], $5::smallint[]) AS x(p,t,c,v)
             WHERE EXISTS (SELECT 1 FROM votes WHERE zid=$1 AND pid=x.p AND tid=x.t AND created=x.c AND vote=x.v)",
            &[&ZID, &p, &t, &c, &v],
        )
        .unwrap()
        .get(0);
    report(format!(
        "votes committed by the load: {}; found in votes: {found}",
        committed.len()
    ));
    assert_eq!(
        found as usize,
        committed.len(),
        "a committed vote is missing"
    );
}

// ---------------------------------------------------------------------------

/// The statements the load sends are the Rust routes' own: each, with
/// whitespace collapsed, appears in the route's source.
#[test]
fn participation_statements_are_the_rust_routes_own() {
    let normal = |s: &str| {
        let mut out = String::new();
        let mut rest = s;
        // A string literal's line continuation drops the line break and the
        // next line's leading whitespace.
        while let Some(i) = rest.find("\\\n") {
            out.push_str(&rest[..i]);
            rest = rest[i + 2..].trim_start();
        }
        out.push_str(rest);
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let post_votes = normal(include_str!("../polis-api/src/post_votes.rs"));
    let next_comment = normal(include_str!("../polis-api/src/next_comment.rs"));
    let priorities = normal(include_str!("../polis-api/src/next_priorities.rs"));
    let db = normal(include_str!("../polis-api/src/db.rs"));
    for (statement, source) in [
        (VOTE_BOUNDS, &post_votes),
        (VOTE_PROVISIONAL, &post_votes),
        (VOTE_LATEST, &post_votes),
        (VOTE_INSERT, &post_votes),
        (NEXT_ZID, &db),
        (NEXT_STRICT, &next_comment),
        (NEXT_TIDS, &next_comment),
        (NEXT_COUNTS, &next_comment),
        (NEXT_ROW, &next_comment),
        (NEXT_PRIORITIES, &priorities),
    ] {
        assert!(
            source.contains(&normal(statement)),
            "not the route's statement: {statement}"
        );
    }
    assert!(rejected_comment_mod().parse::<i32>().is_ok());
    assert!(post_votes.contains(".isolation_level(postgres::IsolationLevel::ReadCommitted)"));
}

#[test]
#[ignore = "the loaded series: needs POLIS_MATH_LOAD_EXPORT (the pinned public export), PostgreSQL on disk and a quiet box; run by hand with --ignored (see the header)"]
fn participation_is_answered_as_when_idle_while_the_math_worker_runs_at_its_cap() {
    series(None);
}

/// The whole series: the data, the cold update, the measurements and the two
/// phases, with a second program in the loaded windows if there is one.
pub fn series(beside: Option<&Beside>) {
    let export_dir = std::env::var("POLIS_MATH_LOAD_EXPORT").expect(
        "POLIS_MATH_LOAD_EXPORT: the folder holding the public export's votes.csv and comments.csv",
    );
    let window = Duration::from_secs(
        std::env::var("POLIS_MATH_LOAD_SECONDS")
            .ok()
            .map(|s| s.parse().unwrap())
            .unwrap_or(60),
    );
    report(format!(
        "box: available_parallelism={}; window_s={}",
        thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0),
        window.as_secs()
    ));
    check_export(&export_dir);
    let mut db = Db::new();
    let export = read_export(&export_dir);
    let loaded = load(&mut db, &export);
    self_check(&mut db, &export);
    drop(export);

    // Python's first update: the chain starts cold.
    db.python_document(LABEL, 1, loaded.t, &cold_document(1, &loaded.moderated_out));
    first_fetch(&db, loaded.t);

    let settings = MathSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: [ZID].into_iter().collect(),
        max_capture_bytes: DEFAULT_PROJECTION_LIMIT,
    };
    let mut w = db.worker();
    let mut cold = vec![];
    while let Some(run) = measured_pass(&mut db, &mut w, &settings) {
        report_step("cold", &run);
        cold.push(run);
    }
    let mut results = BTreeMap::new();
    for kind in [MathKind::Pca, MathKind::Kmeans, MathKind::Repness] {
        if let Some(row) = db
            .su
            .query_opt(
                "SELECT r.output FROM math_job_results r JOIN math_job_chains c
                 ON c.env=r.env AND c.root_job_id=r.root_job_id
                 WHERE r.env=$1 AND r.zid=$2 AND c.kind=$3 AND r.order_key=1",
                &[&ENV, &ZID, &kind.name()],
            )
            .unwrap()
        {
            results.insert(kind, row.get::<_, Vec<u8>>(0));
        }
    }
    let cold_ok = cold.iter().all(|r| r.outcome == Outcome::Succeeded) && results.len() == 3;
    if cold_ok {
        let data = python_sized_document(&mut db, &loaded, &results);
        capture_size(&mut db, &data, loaded.t);
        if beside.is_some() {
            db.python_document(BESIDE_LABEL, 1, loaded.t, &data);
        }
    } else {
        report("the cold update did not finish all three steps: no python-sized capture measured");
    }
    drop(results);

    // Each phase: a warm-up, its control, then its loaded window.
    let mut committed = vec![];
    let mut latency = vec![];
    let mut worker = vec![];
    let mut busy = vec![];
    let site = Site {
        superuser: db.url("postgres"),
        login: db.url(LOGIN),
        env: ENV,
        label: BESIDE_LABEL,
        zid: ZID,
    };
    for (shape, seeds) in [(PACED, (0x5eed, 0xb05e)), (SURGE, (0x5e1f, 0xb10c))] {
        warm_up(&db, &loaded, shape);
        let control = control_window(&db, &loaded, shape, seeds.0, window);
        let running = AtomicBool::new(true);
        let (phase, other) = thread::scope(|scope| {
            let through = Through(&running);
            let (site, running) = (&site, &running);
            let second = beside.map(|run| scope.spawn(move || run(site, shape.name, running)));
            let phase = loaded_window(&mut db, &mut w, &settings, &loaded, shape, seeds.1, window);
            drop(through);
            (phase, second.map(|s| s.join().unwrap()).unwrap_or_default())
        });
        worker.extend(other);
        latency.extend(compare(shape, &control, &phase.window));
        committed.extend(control.committed);
        committed.extend(phase.window.committed);
        if let Some(run) = phase.steps.iter().find(|r| r.outcome != Outcome::Succeeded) {
            worker.push(format!(
                "{}: a step failed while loaded: {run:?}",
                shape.name
            ));
        }
        for kind in ["math_pca", "math_kmeans", "math_repness"] {
            if !phase.steps.iter().any(|r| r.kind == kind) {
                worker.push(format!(
                    "{}: {kind} never ran in the loaded window: the worker was not at its cap",
                    shape.name
                ));
            }
        }
        busy.extend(phase.steps);
    }
    for kind in ["math_pca", "math_kmeans", "math_repness"] {
        let runs: Vec<&StepRun> = cold
            .iter()
            .chain(&busy)
            .filter(|r| r.kind == kind)
            .collect();
        if runs.is_empty() {
            continue;
        }
        let max = |f: &dyn Fn(&StepRun) -> f64| runs.iter().map(|r| f(r)).fold(0.0, f64::max);
        report(format!(
            "step summary {kind}: runs={}; max_ms={:.0}; max_heap_peak_over_start_mib={:.1}",
            runs.len(),
            max(&|r| r.ms),
            max(&|r| r.heap_peak_mib)
        ));
    }
    report(format!("process: max_rss_mib={:.0}", max_rss_mib()));

    assert_none_lost(&mut db, &committed);
    assert!(
        cold_ok,
        "the cold update did not finish all three steps: {cold:?}"
    );
    assert!(worker.is_empty(), "{worker:?}");
    assert!(
        latency.is_empty(),
        "participation load test failed: {latency:?}"
    );
}

// ---------------------------------------------------------------------------
// The worker's start, on a database the size of production's.

/// How many conversations are listed, the largest among them.
const LISTED: i32 = 51;
/// The comments of the made-up conversations' documents, largest first; the
/// rest have `SMALL_COMMENTS`. The first is the export's own conversation.
const LARGE_COMMENTS: [usize; 5] = [7_730, 7_700, 9_000, 5_500, 4_500];
const SMALL_COMMENTS: usize = 400;
/// The most of one CPU the worker may take on average: a quarter, and what the
/// wall clock cannot see (the server's own work on the writes it causes).
const MAX_SHARE: f64 = 0.30;
/// The same for a worker with nothing due.
const MAX_IDLE_SHARE: f64 = 0.01;

/// The database container's CPU time so far, in seconds.
fn cpu_seconds(su: &mut Client) -> f64 {
    let text: String = su
        .query_one("SELECT pg_read_file('/sys/fs/cgroup/cpu.stat')", &[])
        .unwrap()
        .get(0);
    let usec = text
        .lines()
        .find_map(|l| l.strip_prefix("usage_usec "))
        .expect("the container's usage_usec");
    usec.trim().parse::<f64>().unwrap() / 1e6
}

/// Python's document of a conversation with no PCA yet (a chain from it starts
/// cold), with the other fields a document of `comments` comments has, so that
/// it is as long as Python's: per comment a hundred base clusters' counts,
/// four groups' votes, a priority.
fn full_length_document(zid: i32, comments: usize, moderated_out: &[i32]) -> String {
    let mut d = cold_document(1, moderated_out);
    let counts = |t: usize, m: usize| (1..=100).map(|b| (t * b) % m).collect::<Vec<_>>();
    let per_comment = |f: &dyn Fn(usize) -> Value| -> Map<String, Value> {
        (0..comments).map(|t| (t.to_string(), f(t))).collect()
    };
    d["zid"] = json!(zid);
    d["votes-base"] = json!(per_comment(
        &|t| json!({"A": counts(t, 37), "D": counts(t, 11), "S": counts(t, 97)})
    ));
    d["comment-priorities"] = json!(per_comment(&|t| json!(0.123_456_789_012_345 + t as f64)));
    d["group-votes"] = (0..4)
        .map(|g| {
            let votes = per_comment(&|t| json!({"A": t % 91, "D": t % 73, "S": t % 211}));
            (g.to_string(), json!({"n-members": 500, "votes": votes}))
        })
        .collect::<Map<String, Value>>()
        .into();
    d.to_string()
}

/// How many of the listed conversations' jobs have stored a result, by kind.
fn stored_results(su: &mut Client) -> BTreeMap<String, i64> {
    su.query(
        "SELECT c.kind, count(*) FROM math_job_results r JOIN math_job_chains c
           ON c.env=r.env AND c.root_job_id=r.root_job_id WHERE r.env=$1 GROUP BY c.kind",
        &[&ENV],
    )
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect()
}

// Cumulative WAL belongs to this disposable database container; no other
// workload is allowed in it. Relation bytes include indexes and free space.
fn queue_metadata(su: &mut Client) -> (i64, i64, i64) {
    let row = su.query_one(
        "SELECT (SELECT count(*) FROM polis_queue_attempts),
         (SELECT sum(pg_total_relation_size(t::regclass))::bigint FROM unnest(ARRAY['polis_queue_jobs','polis_queue_attempts']) t),
         (SELECT wal_bytes::bigint FROM pg_stat_wal)", &[]
    ).unwrap();
    (row.get(0), row.get(1), row.get(2))
}

#[test]
#[ignore = "production's shape: needs POLIS_MATH_LOAD_EXPORT (the pinned public export), PostgreSQL on disk in a container of two CPUs and a quiet box; run by hand with --ignored (see the header)"]
fn participation_is_answered_while_the_worker_starts_on_a_small_database() {
    small_database(false);
}

#[test]
#[ignore = "needs the pinned export, disk-backed two-CPU PostgreSQL and a quiet box; includes recurring parking at the default delay"]
fn participation_is_answered_with_an_unlisted_math_backlog() {
    small_database(true);
}

fn small_database(backlog: bool) {
    let export_dir = std::env::var("POLIS_MATH_LOAD_EXPORT").expect("POLIS_MATH_LOAD_EXPORT");
    let window = Duration::from_secs(
        std::env::var("POLIS_MATH_LOAD_SECONDS")
            .ok()
            .map(|s| s.parse().unwrap())
            .unwrap_or(60),
    );
    check_export(&export_dir);
    let mut db = Db::new();
    let limit: String = db
        .su
        .query_one("SELECT pg_read_file('/sys/fs/cgroup/cpu.max')", &[])
        .unwrap()
        .get(0);
    // Two, as production's; a harder case can be asked for by name.
    let cpus: f64 = std::env::var("POLIS_MATH_LOAD_CPUS")
        .map(|s| s.parse().unwrap())
        .unwrap_or(2.0);
    let has = match limit.split_whitespace().collect::<Vec<_>>()[..] {
        [quota, period] => quota
            .parse()
            .ok()
            .map(|q: f64| q / period.parse::<f64>().unwrap()),
        _ => None,
    };
    assert_eq!(
        has,
        Some(cpus),
        "the database's container must have {cpus} CPUs (docker run --cpus {cpus})"
    );
    db.su
        .batch_execute("ALTER TABLE math_main ALTER COLUMN data TYPE json USING data::json")
        .unwrap();
    let export = read_export(&export_dir);
    let loaded = load(&mut db, &export);
    self_check(&mut db, &export);
    db.su
        .batch_execute(&format!(
            "INSERT INTO conversations(zid,owner,topic)
             SELECT g, (SELECT min(uid) FROM users), 'load fixture' FROM generate_series(2,{LISTED}) g"
        ))
        .unwrap();
    let mut bytes = vec![];
    for zid in ZID..=LISTED {
        let n = (zid - ZID) as usize;
        // The other conversations are the export's first votes: 60,000, then
        // half as many, a third, and so on, at least 2,000.
        let t = if zid == ZID {
            loaded.t
        } else {
            let votes = &export.votes[..(60_000 / n).max(2_000)];
            store_votes(&mut db.su, zid, votes);
            votes.last().unwrap().created
        };
        let comments = LARGE_COMMENTS.get(n).copied().unwrap_or(SMALL_COMMENTS);
        let moderated: &[i32] = if zid == ZID {
            &loaded.moderated_out
        } else {
            &[]
        };
        let data = full_length_document(zid, comments, moderated);
        bytes.push(data.len());
        db.su
            .execute(
                "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
                 VALUES($1,$2,$3::text::json,$4,1,1,$5)",
                &[&zid, &LABEL, &data, &t, &(100 + i64::from(zid))],
            )
            .unwrap();
    }
    drop(export);
    for upkeep in ["VACUUM ANALYZE", "CHECKPOINT"] {
        db.su.batch_execute(upkeep).unwrap();
    }
    report(format!(
        "small database: cpus={cpus}; column=json; listed={LISTED}; document_bytes_largest={:?}; smallest={}",
        &bytes[..LARGE_COMMENTS.len()],
        bytes.iter().min().unwrap()
    ));
    let listed = if backlog { 3 } else { LISTED };
    let settings = MathSettings {
        env: ENV.into(),
        math_env: LABEL.into(),
        conversations: (ZID..=listed).collect(),
        max_capture_bytes: DEFAULT_PROJECTION_LIMIT,
    };

    if backlog {
        // Old PCA jobs were admitted under a wider list, before this start.
        // Retain 46 real captures, chains and queued jobs outside the new list.
        let old = MathSettings {
            conversations: (4..=49).collect(),
            ..settings.clone()
        };
        let seeded = admission::pass(&mut db.login(), &old).unwrap();
        assert!(
            seeded.failed.is_empty() && seeded.refused().is_empty(),
            "{seeded:?}"
        );
        let queued: i64 = db.su.query_one(
            "SELECT count(*) FROM math_job_admissions a JOIN polis_queue_jobs q USING(env,job_id)
             WHERE a.env=$1 AND a.zid BETWEEN 4 AND 49 AND q.state='queued'", &[&ENV]
        ).unwrap().get(0);
        assert_eq!(queued, 46);
        assert!(stored_results(&mut db.su).is_empty());
        report(
            "narrowed list: listed=3; old_unlisted_queued_jobs=46; default polling and fifteen-minute parking",
        );
    }

    // What each read costs here, alone.
    first_fetch(&db, loaded.t);
    for zid in 1..=LARGE_COMMENTS.len() as i32 {
        let (started, cpu) = (Instant::now(), cpu_seconds(&mut db.su));
        let read = capture::read_capture(&mut db.login(), zid, LABEL, &CaptureLimits::default());
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        let cpu = cpu_seconds(&mut db.su) - cpu;
        report(format!(
            "capture of a {} byte json document: ms={ms:.1}; database_cpu_ms={:.1}; {}",
            bytes[zid as usize - 1],
            cpu * 1000.0,
            if read.is_ok() { "read" } else { "REFUSED" }
        ));
        assert!(read.is_ok(), "{read:?}");
    }

    // Participation alone with the backlog present, then with the worker running.
    let shape = Shape {
        name: "small database",
        known_tick: 1,
        ..PACED
    };
    warm_up(&db, &loaded, shape);
    let before = cpu_seconds(&mut db.su);
    let control = control_window(&db, &loaded, shape, 0x5eed, window);
    let control_cpu = (cpu_seconds(&mut db.su) - before) / control.elapsed.as_secs_f64();

    let metadata_before = queue_metadata(&mut db.su);
    let cfg = db.config(None);
    let ending = Arc::new(AtomicBool::new(false));
    let phase = Monitor::default();
    let worker = {
        let phase = phase.clone();
        let (cfg, settings, ending) = (cfg.clone(), settings.clone(), ending.clone());
        thread::spawn(move || {
            let _observing = phase.install();
            let mut program = Built::with(Steps::built, Some(settings));
            let mut w = math::start(&cfg, program.steps()).unwrap_or_else(|e| panic!("{e:?}"));
            let stop: Stop = Arc::new(move || ending.load(Ordering::Relaxed));
            math::drive(&cfg, &mut w, &mut program, &stop)
        })
    };
    report(format!(
        "{} loaded: start; load_average={}; pace={}; poll_s={}",
        shape.name,
        load_average(),
        cfg.math_pace,
        cfg.poll.as_secs()
    ));
    let load = start_participation(&db, &loaded, shape, 0xb05e, "loaded", phase);
    let started = Instant::now();
    let first = cpu_seconds(&mut db.su);
    let (mut last, mut at, mut steepest, mut admitted_s) = (first, Instant::now(), 0.0f64, None);
    let all = 3 * i64::from(listed);
    let minimum = if backlog {
        Duration::from_secs(1_800)
    } else {
        Duration::ZERO
    };
    let deadline = if backlog {
        Duration::from_secs(3_600)
    } else {
        Duration::from_secs(1_800)
    };
    let mut stored = BTreeMap::new();
    while (stored.values().sum::<i64>() < all || started.elapsed() < minimum)
        && started.elapsed() < deadline
    {
        if backlog {
            let unlisted: i64 = db
                .su
                .query_one(
                    "SELECT count(*) FROM math_job_results WHERE env=$1 AND zid > $2",
                    &[&ENV, &listed],
                )
                .unwrap()
                .get(0);
            assert_eq!(unlisted, 0, "an old unlisted job computed");
        }
        thread::sleep(Duration::from_secs(10));
        let now = cpu_seconds(&mut db.su);
        let share = (now - last) / at.elapsed().as_secs_f64() - control_cpu;
        (last, at) = (now, Instant::now());
        steepest = steepest.max(share);
        stored = stored_results(&mut db.su);
        let pca: i64 = db
            .su
            .query_one(
                "SELECT count(*) FROM math_job_chains WHERE env=$1 AND kind='math_pca'",
                &[&ENV],
            )
            .unwrap()
            .get(0);
        if pca >= i64::from(listed + if backlog { 46 } else { 0 }) && admitted_s.is_none() {
            admitted_s = Some(started.elapsed().as_secs());
        }
        report(format!(
            "{} at {} s: worker_share={share:.3}; pca_chains={pca}; results={stored:?}",
            shape.name,
            started.elapsed().as_secs()
        ));
    }
    let metadata_after = queue_metadata(&mut db.su);
    report(format!(
        "queue metadata: before={metadata_before:?}; after={metadata_after:?}; tuple=(attempt_rows, queue_relation_bytes, database_wal_bytes)"
    ));
    if backlog {
        let row = db.su.query_one(
            "SELECT count(*), min(q.parked_attempt_count), max(q.parked_attempt_count), sum(q.parked_attempt_count),
                    count(*) FILTER (WHERE q.attempt_count <> q.parked_attempt_count OR c.state <> 'active')
             FROM math_job_admissions a JOIN polis_queue_jobs q USING(env,job_id)
             JOIN math_job_chains c ON c.env=a.env AND c.root_job_id=a.root_job_id
             WHERE a.env=$1 AND a.zid BETWEEN 4 AND 49", &[&ENV]
        ).unwrap();
        assert_eq!(row.get::<_, i64>(0), 46);
        assert!(row.get::<_, Option<i32>>(1).unwrap() >= 1);
        assert!(
            row.get::<_, Option<i32>>(2).unwrap() >= 2,
            "must measure recurring parking"
        );
        assert_eq!(
            row.get::<_, i64>(4),
            0,
            "unlisted chains and attempt budgets must survive"
        );
        report(format!(
            "old backlog retained: jobs=46; parking_attempts={}; max_per_job={}",
            row.get::<_, Option<i64>>(3).unwrap(),
            row.get::<_, Option<i32>>(2).unwrap()
        ));
    }
    let elapsed = started.elapsed();
    let loaded_cpu = (cpu_seconds(&mut db.su) - first) / elapsed.as_secs_f64();
    let (samples, committed, overruns) = load.finish();
    let busy = Window {
        samples,
        committed,
        overruns,
        elapsed,
    };
    let share = loaded_cpu - control_cpu;
    report(format!(
        "{} database CPUs busy: control={control_cpu:.3}; loaded={loaded_cpu:.3}; worker={share:.3} (at most {MAX_SHARE}); steepest_10_s={steepest:.3}; all_admitted_by_s={admitted_s:?}; first_pass_s={:.0}",
        shape.name,
        elapsed.as_secs_f64()
    ));

    // Listed work is done; unlisted jobs continue parking while participation is gone.
    thread::sleep(Duration::from_secs(35));
    let idle = Instant::now();
    let idle_before = cpu_seconds(&mut db.su);
    thread::sleep(window.max(Duration::from_secs(60)));
    let with_worker = (cpu_seconds(&mut db.su) - idle_before) / idle.elapsed().as_secs_f64();
    ending.store(true, Ordering::Relaxed);
    assert_eq!(worker.join().unwrap(), 0);
    stored = stored_results(&mut db.su);
    if backlog {
        let unlisted: i64 = db
            .su
            .query_one(
                "SELECT count(*) FROM math_job_results WHERE env=$1 AND zid > $2",
                &[&ENV, &listed],
            )
            .unwrap()
            .get(0);
        assert_eq!(unlisted, 0, "unlisted computation during the idle window");
    }
    let idle = Instant::now();
    let idle_before = cpu_seconds(&mut db.su);
    thread::sleep(Duration::from_secs(30));
    let without = (cpu_seconds(&mut db.su) - idle_before) / idle.elapsed().as_secs_f64();
    let mut c = db.login();
    for _ in 0..3 {
        due::due(&mut c, &settings).unwrap();
    }
    let (started, before) = (Instant::now(), cpu_seconds(&mut db.su));
    for _ in 0..100 {
        assert!(due::due(&mut c, &settings).unwrap().due.is_empty());
    }
    report(format!(
        "{} idle: worker={:.4} of one CPU (at most {MAX_IDLE_SHARE}); one due query over {listed} with stored chains: ms={:.2}; database_cpu_ms={:.2}",
        shape.name,
        with_worker - without,
        started.elapsed().as_secs_f64() * 10.0,
        (cpu_seconds(&mut db.su) - before) * 10.0
    ));
    let idle_share = with_worker - without;

    let mut failures = compare(shape, &control, &busy);
    assert_none_lost(&mut db, &control.committed);
    assert_none_lost(&mut db, &busy.committed);
    let refused: i64 = db
        .su
        .query_one(
            "SELECT count(*) FROM math_job_chains WHERE refused_order_key IS NOT NULL OR state <> 'active'",
            &[],
        )
        .unwrap()
        .get(0);
    if refused > 0 || stored.values().sum::<i64>() != all {
        failures.push(format!(
            "{refused} chains refused or ended; results {stored:?}"
        ));
    }
    if share > MAX_SHARE {
        failures.push(format!(
            "the worker took {share:.3} of a CPU of the database"
        ));
    }
    if idle_share > MAX_IDLE_SHARE {
        failures.push(format!(
            "the idle worker took {idle_share:.4} of a CPU of the database"
        ));
    }
    let again = admission::pass(&mut c, &settings).unwrap();
    assert!(
        again.acted.is_empty() && again.failed.is_empty(),
        "{again:?}"
    );
    assert!(failures.is_empty(), "{failures:?}");
}
