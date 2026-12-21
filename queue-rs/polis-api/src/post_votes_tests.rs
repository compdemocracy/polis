#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::http::Headers;
#[cfg(feature = "db-tests")]
use crate::votes::VoteChoice;

fn req(body: &str) -> Request {
    Request {
        method: "POST".into(),
        target: PATH.into(),
        headers: Headers::from_raw([
            ("content-type", "application/json"),
            ("x-forwarded-proto", "https"),
        ]),
        body: body.as_bytes().to_vec(),
    }
}

#[test]
fn unsupported_shapes_are_handed_back_before_identity_or_database_work() {
    for body in [
        "{}",
        "[]",
        r#"{"conversation_id":"a","xid":"external"}"#,
        r#"{"conversation_id":"a","unknown":true}"#,
        r#"{"conversation_id":"a/b"}"#,
    ] {
        assert!(request(&req(body)).is_none());
    }
    let body = r#"{"conversation_id":"a","tid":0,"vote":null}"#;
    assert!(request(&req(body)).is_some());
    let mut r = req(body);
    r.method = "GET".into();
    assert!(request(&r).is_none());
    r.method = "POST".into();
    r.target.push_str("?xid=external");
    assert!(request(&r).is_none());
}

/// A well-formed vote under one Content-Type (`None`: the header is absent).
fn typed(content_type: Option<&str>) -> Request {
    let mut headers = vec![("x-forwarded-proto", "https")];
    if let Some(content_type) = content_type {
        headers.push(("content-type", content_type));
    }
    let mut r = req(r#"{"conversation_id":"a","tid":0,"vote":0}"#);
    r.headers = Headers::from_raw(headers);
    r
}

/// The command-line client: its HTTP library sets the bare media type.
#[test]
fn content_type_of_the_command_line_client_is_admitted() {
    assert!(request_reasoned(&typed(Some("application/json"))).is_ok());
}

/// The participation client built on `fetch`: the browser sends the header
/// as the page wrote it.
#[test]
fn content_type_of_the_fetch_participation_client_is_admitted() {
    assert!(request_reasoned(&typed(Some("application/json; charset=utf-8"))).is_ok());
}

/// The participation client built on jQuery writes the same header, but it
/// sends a string through XMLHttpRequest, and the browser then rewrites the
/// charset value to upper case.
#[test]
fn content_type_of_the_jquery_participation_client_is_admitted() {
    assert!(request_reasoned(&typed(Some("application/json; charset=UTF-8"))).is_ok());
}

/// No client of this repository sends these. Node parses some of them as a
/// vote (the first six, and the form body), answers 415 to the foreign
/// charset, and reads no body at all from the rest; each stays Node's.
#[test]
fn content_types_no_client_sends_are_handed_back() {
    for content_type in [
        Some("application/json;charset=UTF-8"),
        Some("application/json;charset=utf-8"),
        Some("application/json; charset=Utf-8"),
        Some("application/json; charset=\"utf-8\""),
        Some("Application/JSON"),
        Some("application/vnd.api+json"),
        Some("application/json; charset=utf-16"),
        Some("application/json; charset=utf-8; boundary=x"),
        Some("application/x-www-form-urlencoded"),
        Some("application/json; charset=iso-8859-1"),
        Some("application/json;"),
        Some("application/json; charset"),
        Some("text/plain;charset=UTF-8"),
        Some("multipart/form-data; boundary=x"),
        Some(""),
        None,
    ] {
        assert_eq!(
            request_reasoned(&typed(content_type)).err(),
            Some("shape_content_type"),
            "{content_type:?}"
        );
    }
}

/// An encoded body is handed back under every admitted Content-Type.
#[test]
fn content_encoding_is_handed_back_under_every_admitted_content_type() {
    for content_type in [
        "application/json",
        "application/json; charset=utf-8",
        "application/json; charset=UTF-8",
    ] {
        for encoding in ["gzip", "identity"] {
            let mut r = typed(Some(content_type));
            r.headers = Headers::from_raw([
                ("x-forwarded-proto", "https"),
                ("content-type", content_type),
                ("content-encoding", encoding),
            ]);
            assert_eq!(
                request_reasoned(&r).err(),
                Some("shape_encoding"),
                "{content_type} {encoding}"
            );
        }
    }
}

#[cfg(all(feature = "db-tests", feature = "fixture-clock"))]
#[path = "post_votes_replay.rs"]
mod replay;

#[cfg(feature = "db-tests")]
pub(in crate::post_votes) mod database {
    use super::*;
    use postgres::NoTls;
    use std::sync::Barrier;

    // Ordinary vote fixtures share this lock through database teardown. Timing
    // fixtures take it exclusively before creating their database, keeping
    // other fixtures' migrations and database drops out of their measurements.
    static FIXTURE_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

    /// A shared hold of the fixture lock, for a fixture another module builds:
    /// a timing fixture takes the lock exclusively, so it never runs beside
    /// one.
    pub(in crate::post_votes) fn shared_fixture_lock() -> Box<dyn std::any::Any> {
        Box::new(FIXTURE_LOCK.read().unwrap_or_else(|e| e.into_inner()))
    }

    /// A separately owned database uses the published table definitions and
    /// rule, rather than mocking the append or latest-state SQL.
    pub(super) struct Database {
        _fixture_lock: Box<dyn std::any::Any>,
        admin: Client,
        name: String,
        pub(super) config: postgres::Config,
    }
    impl Database {
        pub(super) fn new(label: &str) -> Self {
            Self::create(
                label,
                Box::new(FIXTURE_LOCK.read().unwrap_or_else(|e| e.into_inner())),
            )
        }
        pub(super) fn exclusive(label: &str) -> Self {
            Self::create(
                label,
                Box::new(FIXTURE_LOCK.write().unwrap_or_else(|e| e.into_inner())),
            )
        }
        fn create(label: &str, fixture_lock: Box<dyn std::any::Any>) -> Self {
            let mut config: postgres::Config = std::env::var("POLIS_API_TEST_DATABASE_URL")
                .unwrap()
                .parse()
                .unwrap();
            let mut admin = config.connect(NoTls).unwrap();
            let name = format!("post_votes_{label}_{}", std::process::id());
            // An optional, fully migrated disposable template exercises the
            // current release in addition to the recorded Node baseline.
            let template = std::env::var("POLIS_API_VOTE_TEST_TEMPLATE").ok();
            let create = if let Some(template) = &template {
                assert!(
                    template
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                );
                format!("CREATE DATABASE {name} TEMPLATE {template}")
            } else {
                format!("CREATE DATABASE {name}")
            };
            admin.batch_execute(&create).unwrap();
            config.dbname(&name);
            let db = Self {
                _fixture_lock: fixture_lock,
                admin,
                name,
                config,
            };
            if template.is_some() {
                return db;
            }
            let mut c = db.connect();
            c.batch_execute(include_str!(
                "../../../server/postgres/migrations/000000_initial.sql"
            ))
            .unwrap();
            c.batch_execute(include_str!(
                "../../../server/postgres/migrations/000006_update_votes_rule.sql"
            ))
            .unwrap();
            c.batch_execute(include_str!(
                "../../../server/postgres/migrations/000008_add_comment_priority.sql"
            ))
            .unwrap();
            c.batch_execute(include_str!(
                "../../../server/postgres/migrations/000016_add_orig_id.sql"
            ))
            .unwrap();
            c.batch_execute(
                "ALTER TABLE conversations ADD treevite_enabled boolean DEFAULT false;
                ALTER TABLE conversations ADD xid_required boolean DEFAULT false;",
            )
            .unwrap();
            db
        }
        pub(super) fn connect(&self) -> Client {
            self.config.connect(NoTls).unwrap()
        }
        /// This database with `math_main.data` of the given type: `jsonb`, as
        /// the migrations build it, or `json`, as installations older than
        /// the migrations have it. Rows already stored are converted.
        pub(super) fn math_data(self, column_type: &str) -> Self {
            assert!(MATH_DATA_TYPES.contains(&column_type));
            self.connect()
                .batch_execute(&format!(
                    "ALTER TABLE math_main ALTER COLUMN data TYPE {column_type}"
                ))
                .unwrap();
            self
        }
    }
    /// The two types `math_main.data` has across installations.
    const MATH_DATA_TYPES: [&str; 2] = ["jsonb", "json"];
    impl Drop for Database {
        fn drop(&mut self) {
            self.admin
                .batch_execute(&format!("DROP DATABASE {} WITH (FORCE)", self.name))
                .unwrap();
        }
    }
    pub(super) fn wait_for_query(c: &mut Client, sql: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !c.query_one(sql, &[]).unwrap().get::<_, bool>(0) {
            assert!(
                std::time::Instant::now() < deadline,
                "database event not observed: {sql}"
            );
            std::thread::yield_now();
        }
    }

    pub(super) fn unbounded_key_wait(db: &Database) {
        // These tests prove serialization once a transaction reaches the key.
        // The fixture removes only its lock-wait cutoff, so a delayed observer
        // cannot turn the intended overlap into a legitimate overload rejection.
        // Keep the full append/commit path and the real history/latest rule.
        db.connect()
            .batch_execute(
                "CREATE FUNCTION test_key_wait() RETURNS trigger
            LANGUAGE plpgsql AS $$ BEGIN
                PERFORM set_config('lock_timeout', '0', true);
                RETURN NEW;
            END $$;
            CREATE TRIGGER test_key_wait BEFORE INSERT ON votes_latest_unique
            FOR EACH ROW EXECUTE FUNCTION test_key_wait();",
            )
            .unwrap();
    }

    pub(super) fn fields(choice: VoteChoice) -> ParsedFields {
        ParsedFields {
            tid: 7.0,
            vote: choice,
            starred: None,
            high_priority: false,
            lang: None,
        }
    }
    pub(super) fn actor() -> Admitted {
        Admitted {
            zid: 1,
            pid: 0,
            uid: 1,
            active: true,
            _priority_lease: None,
            stored_plan: None,
            priorities: Arc::default(),
            follow_on: Arc::new(FollowOnLane::default()),
        }
    }

    #[test]
    fn append_preserves_sign_history_latest_weight_and_rollback() {
        let db = Database::new("transaction");
        let mut c = db.connect();
        let a = actor();
        for (choice, replayed, expected_count) in [
            (VoteChoice::Agree, false, 1_i64),
            (VoteChoice::Agree, true, 1),
            (VoteChoice::Disagree, false, 2),
            (VoteChoice::Disagree, true, 2),
            (VoteChoice::Pass, false, 3),
        ] {
            assert_eq!(
                append(&mut c, &a, &fields(choice)).unwrap().replayed,
                replayed
            );
            assert_eq!(
                c.query_one("select count(*) from votes", &[])
                    .unwrap()
                    .get::<_, i64>(0),
                expected_count
            );
            let value: i16 = c
                .query_one("select vote from votes_latest_unique", &[])
                .unwrap()
                .get(0);
            assert_eq!(i32::from(value), contract::stored_vote(choice));
        }
        let count: i64 = c
            .query_one("select count(*) from votes", &[])
            .unwrap()
            .get(0);
        assert_eq!(count, 3);
        c.batch_execute("UPDATE votes_latest_unique SET weight_x_32767=42;
            CREATE OR REPLACE FUNCTION now_as_millis() RETURNS bigint LANGUAGE sql AS 'SELECT 10::bigint'").unwrap();
        let created = append(&mut c, &a, &fields(VoteChoice::Agree)).unwrap();
        assert_eq!(created.created, 10);
        let latest = c
            .query_one(
                "select vote,modified,weight_x_32767 from votes_latest_unique",
                &[],
            )
            .unwrap();
        assert_eq!(
            i32::from(latest.get::<_, i16>(0)),
            contract::stored_vote(VoteChoice::Agree)
        );
        assert_eq!(
            latest.get::<_, i64>(1),
            10,
            "older timestamps still replace latest"
        );
        assert_eq!(latest.get::<_, i16>(2), 42, "latest weight is retained");
        let mut tx = c.transaction().unwrap();
        append_in_transaction(&mut tx, &a, &fields(VoteChoice::Pass)).unwrap();
        tx.rollback().unwrap();
        assert_eq!(
            c.query_one("select count(*) from votes", &[])
                .unwrap()
                .get::<_, i64>(0),
            4
        );
        assert_eq!(
            i32::from(
                c.query_one("select vote from votes_latest_unique", &[])
                    .unwrap()
                    .get::<_, i16>(0)
            ),
            contract::stored_vote(VoteChoice::Agree)
        );
    }

    #[test]
    fn two_writers_append_same_key_without_losing_history_or_latest() {
        let db = Database::new("concurrent");
        unbounded_key_wait(&db);
        let barrier = Arc::new(Barrier::new(2));
        let threads: Vec<_> = [VoteChoice::Agree, VoteChoice::Disagree]
            .into_iter()
            .map(|choice| {
                let mut c = db.connect();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    (0..25)
                        .filter(|_| !append(&mut c, &actor(), &fields(choice)).unwrap().replayed)
                        .count()
                })
            })
            .collect();
        let appended: usize = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .sum();
        let mut c = db.connect();
        let row = c
            .query_one("select count(*),count(distinct vote) from votes", &[])
            .unwrap();
        assert_eq!(row.get::<_, i64>(0), appended as i64);
        assert!((2..=50).contains(&appended));
        assert_eq!(row.get::<_, i64>(1), 2);
        assert_eq!(
            c.query_one("select count(*) from votes_latest_unique", &[])
                .unwrap()
                .get::<_, i64>(0),
            1
        );
        let mut important = fields(VoteChoice::Pass);
        important.high_priority = true;
        assert!(!append(&mut c, &actor(), &important).unwrap().replayed);
        assert!(
            c.query_one(
                "select high_priority from votes order by ctid desc limit 1",
                &[]
            )
            .unwrap()
            .get::<_, bool>(0)
        );
    }
}

#[cfg(feature = "db-tests")]
#[path = "post_votes_safety_tests.rs"]
mod safety;

#[cfg(feature = "db-tests")]
#[path = "post_votes_identity_serve_tests.rs"]
mod identity_serve;

#[cfg(feature = "db-tests")]
#[path = "post_votes_first_contact_tests.rs"]
mod first_contact;

#[cfg(feature = "db-tests")]
#[path = "post_comments_first_contact_tests.rs"]
mod comment_first_contact;

#[cfg(feature = "db-tests")]
#[path = "post_votes_first_contact_load_tests.rs"]
mod first_contact_load;

#[cfg(feature = "db-tests")]
#[path = "post_votes_lost_vote_tests.rs"]
mod lost_vote;

// The route observer installs a caller's state for exactly one synchronous
// poll. Dispatch creation captures it; the detached task retains it to Drop.
// Other callers and blocking SQL workers cannot borrow this thread-local state.
#[cfg(feature = "db-tests")]
#[derive(Default)]
pub(super) struct DispatchState {
    created: bool,
    pub(super) finished: bool,
    pub(super) acquire_alarm_after: Option<Duration>,
    pub(super) acquire_alarms: u64,
    pub(super) receipt: Option<Arc<Mutex<Option<AcceptedVote>>>>,
    pub(super) notification_scheduled: bool,
    pub(super) selection_started: bool,
    /// A panic or a pause to inject into this caller's first-contact task.
    pub(super) fault: Option<Fault>,
    /// This caller's first-contact task, for a test that waits until it
    /// exists.
    pub(super) task: Option<tokio::task::AbortHandle>,
    /// The creating operation's blocking work is waiting at a pause.
    pub(super) worker_paused: bool,
    /// The test lets that work go on.
    pub(super) worker_released: bool,
    /// The places this caller's first vote is held (`Hold`), until the test
    /// lets each go on.
    pub(super) hold: Vec<Hold>,
    /// The places it has reached, held or not.
    pub(super) reached: Vec<Hold>,
    /// The held places the test has let go on.
    pub(super) let_go: Vec<Hold>,
    /// What this caller's first-vote outcome was counted as, each time it was
    /// counted: `handed_back`, `aborted`, `confirmed`, `unresolved` or
    /// `unknown`.
    pub(super) counted: Vec<&'static str>,
    /// How long this caller's second look asks (`look_until`); 300 ms when
    /// unset.
    pub(super) look_window: Option<Duration>,
    /// The second look's reads that `StatusInProgressThenReal` answered.
    pub(super) status_reads: u32,
}

/// A place a first vote can be held, for a test that orders its worker, its
/// second look and its request against each other. Nothing is held unless the
/// test asks; every place is recorded when it is reached.
#[cfg(feature = "db-tests")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hold {
    /// Inside the transaction, right after the worker claimed its COMMIT and
    /// before the transaction's id is read and COMMIT is sent.
    AfterClaim,
    /// In the second look's task, after it read and before it writes the
    /// outcome.
    BeforeLookSettles,
    /// In the request, after its wait ran out and before it abandons the
    /// vote.
    AfterRequestWait,
}

/// Records that `place` was reached; true when it may be passed.
#[cfg(feature = "db-tests")]
fn passes(observation: &DispatchObservation, place: Hold) -> bool {
    let mut state = observation.lock().unwrap();
    if !state.reached.contains(&place) {
        state.reached.push(place);
    }
    !state.hold.contains(&place) || state.let_go.contains(&place)
}

/// Inside blocking work: waits at `place` while the test holds it.
#[cfg(feature = "db-tests")]
pub(super) fn hold(observation: &Option<DispatchObservation>, place: Hold) {
    let Some(observation) = observation else {
        return;
    };
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !passes(observation, place) {
        assert!(
            std::time::Instant::now() < until,
            "{place:?} was never let go on"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// In a task: waits at `place` while the test holds it, without blocking the
/// runtime's threads.
#[cfg(feature = "db-tests")]
pub(super) async fn hold_async(observation: &Option<DispatchObservation>, place: Hold) {
    let Some(observation) = observation else {
        return;
    };
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !passes(observation, place) {
        assert!(
            std::time::Instant::now() < until,
            "{place:?} was never let go on"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// Records what a caller's first-vote outcome was counted as.
#[cfg(feature = "db-tests")]
pub(super) fn counted(observation: &Option<DispatchObservation>, counter: &'static str) {
    if let Some(observation) = observation {
        observation.lock().unwrap().counted.push(counter);
    }
}

/// Where a first-contact task fails or waits, for a caller that asks for it.
#[cfg(feature = "db-tests")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fault {
    /// The task panics before its transaction.
    BeforeCreate,
    /// Inside the blocking work, before the transaction: the worker unwinds.
    InWorkerBeforeCommit,
    /// Inside the blocking work, before the transaction: the worker waits
    /// until the test lets it go on.
    PauseBeforeCommit,
    /// Inside the transaction, after the person's rows and before the vote's
    /// statements, holding the participant-number lock: the worker waits
    /// until the test lets it go on.
    PauseInTransaction,
    /// Inside the blocking work, after the acknowledged COMMIT is recorded:
    /// the worker waits until the test lets it go on.
    PauseAfterCommit,
    /// Inside the blocking work, after the acknowledged COMMIT is recorded:
    /// the worker unwinds.
    InWorkerAfterCommit,
    /// Inside the blocking work, after the acknowledged COMMIT is recorded:
    /// the pool's lock on its idle connections is poisoned, so the pool fails
    /// the operation after it succeeded.
    PoolErrorAfterCommit,
    /// The task panics after the commit, before the token is signed.
    AfterCommit,
    /// The task panics after the follow-on, before the request is told.
    AfterFollowOn,
    /// The COMMIT lands and its acknowledgement is reported lost, with the
    /// transaction's id: what a connection dropped after COMMIT was sent, and
    /// after the server committed, looks like to the writer.
    AckLostAfterCommit,
    /// `AckLostAfterCommit`, and the second look's read fails.
    StatusReadFails,
    /// `AckLostAfterCommit`, and every read of the second look finds the
    /// transaction still in progress.
    StatusInProgress,
    /// `AckLostAfterCommit`, and the second look's blocking work waits, as
    /// on a database that has stopped answering, until the test lets it go
    /// on.
    StatusReadStalls,
    /// `AckLostAfterCommit`, and the second look's first five reads find
    /// the transaction still in progress; the reads after them ask the
    /// database.
    StatusInProgressThenReal,
}

#[cfg(feature = "db-tests")]
fn fault_of(observation: &Option<DispatchObservation>) -> Option<Fault> {
    observation
        .as_ref()
        .and_then(|observation| observation.lock().unwrap().fault)
}

/// Waits until the test lets a paused worker go on.
#[cfg(feature = "db-tests")]
fn pause(observation: &DispatchObservation) {
    observation.lock().unwrap().worker_paused = true;
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while !observation.lock().unwrap().worker_released {
        assert!(
            std::time::Instant::now() < until,
            "the paused worker was never let go on"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Whether this caller's COMMIT is to land with its acknowledgement
/// reported lost.
#[cfg(feature = "db-tests")]
pub(super) fn loses_acknowledgement(observation: &Option<DispatchObservation>) -> bool {
    matches!(
        fault_of(observation),
        Some(
            Fault::AckLostAfterCommit
                | Fault::StatusReadFails
                | Fault::StatusInProgress
                | Fault::StatusReadStalls
                | Fault::StatusInProgressThenReal
        )
    )
}

/// A committed first contact, reported to the writer as a COMMIT whose
/// acknowledgement was lost, for a caller that asks for it: the
/// transaction committed, and the writer sees only its id.
#[cfg(feature = "db-tests")]
pub(super) fn lose_acknowledgement<T, E>(
    observation: &Option<DispatchObservation>,
    outcome: Result<polis_auth::admission::Then<T>, polis_auth::admission::ThenError<E>>,
    transaction: Option<i64>,
) -> Result<polis_auth::admission::Then<T>, polis_auth::admission::ThenError<E>> {
    match (outcome, transaction) {
        (Ok(polis_auth::admission::Then::Created { .. }), Some(transaction))
            if loses_acknowledgement(observation) =>
        {
            Err(polis_auth::admission::ThenError::CommitUnknown { transaction })
        }
        (outcome, _) => outcome,
    }
}

/// Inside the second look's blocking work: what a fault makes its read
/// answer instead of the database, or a wait before the read.
#[cfg(feature = "db-tests")]
pub(super) fn second_look_fault(
    observation: &Option<DispatchObservation>,
) -> Option<anyhow::Result<Option<String>>> {
    match fault_of(observation)? {
        Fault::StatusReadFails => Some(Err(anyhow::anyhow!("injected status read failure"))),
        Fault::StatusInProgress => Some(Ok(Some("in progress".into()))),
        Fault::StatusReadStalls => {
            pause(observation.as_ref().unwrap());
            None
        }
        Fault::StatusInProgressThenReal => {
            let mut state = observation.as_ref().unwrap().lock().unwrap();
            state.status_reads += 1;
            (state.status_reads <= 5).then(|| Ok(Some("in progress".into())))
        }
        _ => None,
    }
}

/// When this caller's second look stops asking: its `look_window`, or
/// 300 ms, from now. Production asks until the reply window ends
/// (`look_until`), which a test that cannot tell would wait out.
#[cfg(feature = "db-tests")]
pub(super) fn look_until(
    observation: &Option<DispatchObservation>,
) -> Option<tokio::time::Instant> {
    let window = observation
        .as_ref()?
        .lock()
        .unwrap()
        .look_window
        .unwrap_or(Duration::from_millis(300));
    Some(tokio::time::Instant::now() + window)
}

/// Panics when this caller asked for a fault at `at`. The observation's lock
/// is released first, so nothing that reads it later is poisoned.
#[cfg(feature = "db-tests")]
pub(super) fn inject(observation: &Option<DispatchObservation>, at: Fault) {
    let fault = observation
        .as_ref()
        .and_then(|observation| observation.lock().unwrap().fault);
    if fault == Some(at) {
        panic!("injected fault in a first-contact task: {at:?}");
    }
}

/// `inject`, inside the creating operation's blocking work, where `pool` is
/// the first contact's pool: a fault there is a panic, the pool's idle lock
/// poisoned, or a wait.
#[cfg(feature = "db-tests")]
pub(super) fn inject_in_creation(
    observation: &Option<DispatchObservation>,
    at: Fault,
    pool: &crate::db::Pool,
) {
    if fault_of(observation) != Some(at) {
        return;
    }
    match at {
        Fault::PoolErrorAfterCommit => pool.poison_idle(),
        Fault::PauseBeforeCommit | Fault::PauseInTransaction | Fault::PauseAfterCommit => {
            pause(observation.as_ref().unwrap());
        }
        _ => panic!("injected fault in a first contact's creation: {at:?}"),
    }
}

#[cfg(feature = "db-tests")]
pub(super) type DispatchObservation = Arc<Mutex<DispatchState>>;

#[cfg(feature = "db-tests")]
thread_local! {
    static DISPATCH_OBSERVATION: std::cell::RefCell<Option<DispatchObservation>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(feature = "db-tests")]
pub(super) fn current_dispatch_observation() -> Option<DispatchObservation> {
    DISPATCH_OBSERVATION.with(|current| {
        let observation = current.borrow().clone();
        if let Some(observation) = &observation {
            let mut state = observation.lock().unwrap();
            assert!(!state.created, "one dispatch per caller");
            state.created = true;
        }
        observation
    })
}

#[cfg(feature = "db-tests")]
fn observing_dispatch<T>(observation: &DispatchObservation, poll: impl FnOnce() -> T) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            DISPATCH_OBSERVATION.with(|current| {
                current.replace(None);
            });
        }
    }
    DISPATCH_OBSERVATION.with(|current| {
        assert!(current.replace(Some(observation.clone())).is_none());
    });
    let _clear = Clear;
    poll()
}

/// The first contact's connections fail when silent past
/// `FIRST_CONTACT_SILENCE` (unacknowledged data, or keepalives unanswered),
/// whatever the transport; the connector is otherwise unchanged.
#[test]
fn a_first_contacts_connections_fail_when_silent() {
    let base: postgres::Config = "host=db user=polis dbname=polis".parse().unwrap();
    let bounded = first_contact_connector(Connector::Plain(Box::new(base.clone())));
    let Connector::Plain(config) = bounded else {
        panic!("the transport is kept");
    };
    assert_eq!(config.get_tcp_user_timeout(), Some(&FIRST_CONTACT_SILENCE));
    assert!(config.get_keepalives());
    assert_eq!(config.get_keepalives_idle(), FIRST_CONTACT_KEEPALIVE);
    assert_eq!(
        config.get_keepalives_interval(),
        Some(FIRST_CONTACT_KEEPALIVE)
    );
    assert_eq!(
        config.get_keepalives_retries(),
        Some(FIRST_CONTACT_KEEPALIVE_PROBES)
    );
    assert_eq!(config.get_hosts(), base.get_hosts());
    assert_eq!(config.get_user(), base.get_user());
    assert_eq!(config.get_dbname(), base.get_dbname());
}

#[test]
fn vote_admission_discards_body_identity_hints_without_changing_fields() {
    let body = serde_json::json!({
        "conversation_id": "2fixture", "tid": 7, "vote": crate::votes::WIRE_AGREE,
        "starred": true, "high_priority": true
    });
    let (_, original) = request(&req(&body.to_string())).unwrap();
    for hint in [
        serde_json::json!(0),
        serde_json::json!(-1),
        serde_json::json!(999),
        serde_json::json!("untrusted"),
        serde_json::Value::Null,
        serde_json::json!({"nested": [true]}),
    ] {
        let mut with_hints = body.clone();
        with_hints["pid"] = hint.clone();
        with_hints["agid"] = hint;
        let (cid, parsed) = request(&req(&with_hints.to_string())).unwrap();
        assert_eq!(cid, "2fixture");
        assert_eq!(parsed.parse_fields(), original.parse_fields());
        assert_eq!(
            serde_json::to_value(parsed).unwrap(),
            serde_json::to_value(&original).unwrap()
        );
    }
}

#[cfg(feature = "db-tests")]
#[path = "post_votes_translation_tests.rs"]
mod translations;

#[cfg(feature = "db-tests")]
#[path = "post_votes_candidate_tests.rs"]
mod candidates;

#[cfg(feature = "db-tests")]
#[path = "post_votes_paired_tests.rs"]
mod paired;

#[path = "post_votes_stored_reply_tests.rs"]
mod stored_reply;

#[test]
fn vote_language_startup_requires_provider_off() {
    const CHILD: &str = "POLIS_VOTE_LANGUAGE_STARTUP_TEST";
    if std::env::var(CHILD).ok().as_deref() == Some("1") {
        let result = Writer::from_env();
        if std::env::var("SHOULD_USE_TRANSLATION_API").ok().as_deref() == Some("false") {
            assert!(result.unwrap().is_some());
        } else {
            let error = result.err().expect("provider must be explicitly off");
            assert!(
                error.to_string().contains("SHOULD_USE_TRANSLATION_API"),
                "{error}"
            );
        }
        return;
    }
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let dir = std::env::temp_dir().join(format!("vote-language-startup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("public.pem");
    std::fs::write(&key, rsa.public_key_to_pem().unwrap()).unwrap();
    for setting in [
        None,
        Some(""),
        Some("true"),
        Some("1"),
        Some("yes"),
        Some("on"),
        Some("unknown"),
        Some("false"),
    ] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "post_votes::tests::vote_language_startup_requires_provider_off",
                "--nocapture",
            ])
            .env_clear()
            .env(CHILD, "1")
            .env("POLIS_API_POST_VOTES", "1")
            .env("TOPICAL_COMMENT_RATIO", "0")
            .env(
                "POLIS_API_POST_VOTES_DATABASE_URL",
                "postgres://postgres@127.0.0.1:9/postgres",
            )
            .env("POLIS_API_DB_TRANSPORT", "loopback")
            .env("POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE", &key)
            .env("POLIS_JWT_ISSUER", "fixture")
            .env("POLIS_JWT_AUDIENCE", "fixture");
        if let Some(setting) = setting {
            child.env("SHOULD_USE_TRANSLATION_API", setting);
        }
        let result = child.output().unwrap();
        assert!(
            result.status.success(),
            "setting={setting:?}\n{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn first_contact_startup_requires_the_signing_key_to_match_the_verifier() {
    const CHILD: &str = "POLIS_FIRST_CONTACT_KEY_STARTUP_TEST";
    match std::env::var(CHILD).ok().as_deref() {
        Some("start") => {
            assert!(Writer::from_env().unwrap().is_some());
            return;
        }
        Some("refuse") => {
            let error = Writer::from_env()
                .err()
                .expect("mismatched keys must refuse to start");
            let message = format!("{error:#}");
            for setting in ["JWT_PRIVATE_KEY", "POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE"] {
                assert!(message.contains(setting), "{message}");
            }
            assert!(!message.contains("BEGIN"), "no key material: {message}");
            return;
        }
        _ => {}
    }
    let pem = |rsa: &openssl::rsa::Rsa<openssl::pkey::Private>| {
        (
            String::from_utf8(rsa.private_key_to_pem().unwrap()).unwrap(),
            String::from_utf8(rsa.public_key_to_pem().unwrap()).unwrap(),
        )
    };
    let (signing, public) = pem(&openssl::rsa::Rsa::generate(2048).unwrap());
    let (_, other) = pem(&openssl::rsa::Rsa::generate(2048).unwrap());
    let dir =
        std::env::temp_dir().join(format!("first-contact-key-startup-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let matching = dir.join("matching.pem");
    let mismatched = dir.join("mismatched.pem");
    std::fs::write(&matching, &public).unwrap();
    std::fs::write(&mismatched, &other).unwrap();
    // (first-contact switch, the legacy public key file, what startup does)
    for (first_contact, file, expect) in [
        (true, Some(&matching), "start"),
        (true, None, "start"),
        (true, Some(&mismatched), "refuse"),
        // Off, nothing is checked and startup is as before.
        (false, Some(&mismatched), "start"),
    ] {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args([
                "--exact",
                "post_votes::tests::first_contact_startup_requires_the_signing_key_to_match_the_verifier",
                "--nocapture",
            ])
            .env_clear()
            .env(CHILD, expect)
            .env("POLIS_API_POST_VOTES", "1")
            .env("POLIS_API_POST_VOTES_IDENTITY_NO_WRITE", "1")
            .env("TOPICAL_COMMENT_RATIO", "0")
            .env("SHOULD_USE_TRANSLATION_API", "false")
            .env(
                "POLIS_API_POST_VOTES_DATABASE_URL",
                "postgres://postgres@127.0.0.1:9/postgres",
            )
            .env("POLIS_API_DB_TRANSPORT", "loopback")
            .env("JWT_PRIVATE_KEY", &signing)
            .env("JWT_PUBLIC_KEY", &public)
            .env("POLIS_JWT_ISSUER", "fixture")
            .env("POLIS_JWT_AUDIENCE", "fixture");
        if first_contact {
            child.env(FIRST_CONTACT_SWITCH, "1");
        }
        if let Some(file) = file {
            child.env("POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE", file);
        }
        let result = child.output().unwrap();
        assert!(
            result.status.success(),
            "first_contact={first_contact} file={file:?} expect={expect}\n{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[path = "post_votes_observe_tests.rs"]
mod observe_tests;

#[path = "post_votes_conversations_tests.rs"]
mod conversations;

#[path = "post_votes_write_check_tests.rs"]
mod write_check;

#[path = "post_votes_two_route_shadow_tests.rs"]
mod two_route_shadow;

#[path = "post_votes_topical_tests.rs"]
mod topical;
