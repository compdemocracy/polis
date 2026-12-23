//! The math jobs' readers (`src/math`) against a throwaway PostgreSQL 17
//! holding the release migration chain (000051 included). Each test copies
//! a template database; the readers connect as a login granted only
//! `polis_math_worker` (000051), so the tests also prove its grants suffice.
//! Run with `--features jobs-integration` and `POLIS_JOBS_TEST_DATABASE_URL`
//! (a superuser DSN on a loopback port), as `tests/jobs_integration.rs`.
//!
//! Every valid vote these tests store is written as
//! `StorageConvention::CURRENT.encode(choice)`, never as a number spelled here.
#![cfg(feature = "jobs-integration")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "support/teardown.rs"]
mod teardown;

use polis_pca_kmeans::votes::{SEMANTIC_AGREE, StorageConvention};
use polis_pca_kmeans::{Order, Tid, VoteChoice, fold};
use polis_queue_adapter::math::canonical::canonical_json;
use polis_queue_adapter::math::capture::{
    CAPTURE_SQL, Capture, CaptureError, CaptureLimits, DEFAULT_PROJECTION_LIMIT, FIELDS, LEFT_OUT,
    read_capture,
};
use polis_queue_adapter::math::votes::{ReadLimits, VotesError, VotesRead, read_votes_up_to};
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use uuid::Uuid;

const READER: &str = "math_capture_reader";
const ENV: &str = "prod";
const ZID: i32 = 1;
const OTHER_ZID: i32 = 2;
static TEMPLATE: Mutex<Option<String>> = Mutex::new(None);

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

/// The template: the release chain, two conversations, and the reader login.
fn template() -> String {
    let mut slot = TEMPLATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(name) = slot.as_ref() {
        return name.clone();
    }
    let name = format!("math_tpl_{}", &Uuid::new_v4().simple().to_string()[..16]);
    let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
    admin
        .batch_execute(&format!("CREATE DATABASE {name}"))
        .unwrap();
    let dsn = url_for(&name, "postgres");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../server/postgres/migrations");
    let release = polis_migrate::load(&root).unwrap();
    let mut runner = polis_migrate::connect(&format!("{dsn}?sslmode=disable")).unwrap();
    polis_migrate::apply(&mut runner, &release).unwrap();
    drop(runner);
    let mut c = Client::connect(&dsn, NoTls).unwrap();
    c.batch_execute(&format!(
        "INSERT INTO users(uid,hname) VALUES(1,'generated math owner');
         INSERT INTO conversations(zid,owner,topic) VALUES({ZID},1,'generated math proof'),({OTHER_ZID},1,'generated other');
         DO $$ BEGIN IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname='{READER}') THEN
           CREATE ROLE {READER} LOGIN; END IF; END $$;
         GRANT polis_math_worker TO {READER};"
    ))
    .unwrap();
    drop(c);
    *slot = Some(name.clone());
    name
}

struct Db {
    name: String,
}

impl Drop for Db {
    fn drop(&mut self) {
        teardown::database(Client::connect(&admin_url(), NoTls), &self.name, None);
    }
}

impl Db {
    fn new() -> Self {
        let template = template();
        let name = format!("math_{}", &Uuid::new_v4().simple().to_string()[..16]);
        let _one = TEMPLATE.lock().unwrap_or_else(|e| e.into_inner());
        let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
        let mut tries = 0;
        // The template's last session may still be closing on the server.
        while let Err(e) =
            admin.batch_execute(&format!("CREATE DATABASE {name} TEMPLATE {template}"))
        {
            tries += 1;
            assert!(tries < 100, "{e}");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Db { name }
    }

    fn admin(&self) -> Client {
        Client::connect(&url_for(&self.name, "postgres"), NoTls).unwrap()
    }

    /// A session as the reader login (a member of polis_math_worker only).
    fn reader(&self) -> Client {
        Client::connect(&url_for(&self.name, READER), NoTls).unwrap()
    }

    fn math_main(&self, tick: Option<i64>, t: i64, data: &Value) {
        let mut c = self.admin();
        match tick {
            Some(tick) => c.execute(
                "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
                 VALUES($1,$2,$3,$4,$5,7,99)",
                &[&ZID, &ENV, data, &t, &tick],
            ),
            // The column's default: no math committed.
            None => c.execute(
                "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp) VALUES($1,$2,$3,$4)",
                &[&ZID, &ENV, data, &t],
            ),
        }
        .unwrap();
    }

    /// One vote, stored through the convention.
    fn vote(&self, zid: i32, pid: i32, tid: i32, choice: VoteChoice, created: Option<i64>) {
        let stored = StorageConvention::CURRENT.encode(choice) as i16;
        self.admin()
            .execute(
                "INSERT INTO votes(zid,pid,tid,vote,created) VALUES($1,$2,$3,$4,$5)",
                &[&zid, &pid, &tid, &stored, &created],
            )
            .unwrap();
    }

    fn read_votes(&self, t: i64) -> VotesRead {
        read_votes_up_to(&mut self.reader(), ZID, t, &ReadLimits::default()).unwrap()
    }
}

/// A document as the Python engine writes it, with the fields the capture
/// reads and some it does not.
fn document(tick: i64) -> Value {
    json!({
        "zid": ZID,
        "math_tick": tick,
        "lastVoteTimestamp": 1000 + tick,
        "n": 3,
        "tids": [1, 2, 3],
        "mod-out": [tick],
        "mod-in": [],
        "meta-tids": [tick + 1],
        "in-conv": [tick, tick + 2],
        "pca": {"center": [tick as f64 / 4.0, 0.5], "comps": [[1.0, 0.0], [0.0, 1.0]],
                "comment-projection": [[0.0]], "comment-extremity": [0.0]},
        "base-clusters": {"x": [0.5], "y": [-0.5], "id": [0], "count": [2], "members": [[tick, tick + 2]]},
        "group-clusters": [{"id": 0, "members": [0], "center": [0.5, -0.5]}],
        "user-vote-counts": {"1": tick},
        "votes-base": {"1": {"A": [1], "D": [0], "S": [1]}},
        "repness": {"0": []},
        "consensus": {"agree": [], "disagree": []},
        "comment-priorities": {"1": 1.5},
        "group-votes": {"0": {"n-members": 2}}
    })
}

#[test]
fn capture_reads_tick_t_and_fields_in_one_statement() {
    let db = Db::new();
    db.math_main(Some(1), 1001, &document(1));
    let first = read_capture(&mut db.reader(), ZID, ENV, &CaptureLimits::default()).unwrap();
    assert_eq!(
        (
            first.math_tick(),
            first.t(),
            first.caching_tick(),
            first.modified()
        ),
        (1, 1001, 7, Some(99))
    );
    assert_eq!(
        first.moderated_out(),
        &[Tid(1)].into_iter().collect::<BTreeSet<_>>()
    );
    assert_eq!(
        first.meta_tids(),
        &[Tid(2)].into_iter().collect::<BTreeSet<_>>()
    );
    assert_eq!(first.in_conv().len(), 2);
    assert_eq!(
        first.field("pca"),
        Some(&json!({"center": [0.25, 0.5], "comps": [[1.0, 0.0], [0.0, 1.0]]}))
    );
    for name in [
        "tids",
        "base-clusters",
        "group-clusters",
        "repness",
        "consensus",
    ] {
        assert_eq!(first.field(name), Some(&document(1)[name]), "{name}");
    }
    // Fields not named are not read, the left-out ones included.
    assert!(first.field("group-votes").is_none());
    for name in LEFT_OUT {
        assert!(first.field(name).is_none(), "{name}");
    }
    assert!(
        String::from_utf8(first.canonical_bytes())
            .unwrap()
            .find("comment-projection")
            .is_none()
    );

    // Read under READ COMMITTED while another session moves the row through
    // ticks, every column and field written from the same tick: a read made
    // of more than one statement could mix two ticks. Every read must see one.
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let (stop, url) = (stop.clone(), url_for(&db.name, "postgres"));
        std::thread::spawn(move || {
            let mut c = Client::connect(&url, NoTls).unwrap();
            let mut tick = 1i64;
            while !stop.load(Ordering::Relaxed) && tick < 5_000 {
                tick += 1;
                c.execute(
                    "UPDATE math_main SET math_tick=$1::bigint, last_vote_timestamp=1000+$1::bigint, caching_tick=2000+$1::bigint,
                     modified=3000+$1::bigint, data=$2 WHERE zid=$3 AND math_env=$4",
                    &[&tick, &document(tick), &ZID, &ENV],
                )
                .unwrap();
            }
            tick
        })
    };
    let mut reader = db.reader();
    let mut seen = BTreeSet::new();
    // 400 reads, and on until the row was seen to move, however slowly its
    // writer gets through its commits.
    let until = Instant::now() + Duration::from_secs(120);
    let mut reads = 0;
    while reads < 400 || (seen.len() <= 10 && Instant::now() < until) {
        reads += 1;
        let c = read_capture(&mut reader, ZID, ENV, &CaptureLimits::default()).unwrap();
        let k = c.math_tick();
        assert_eq!(
            (c.t(), c.caching_tick(), c.modified()),
            (
                1000 + k,
                if k == 1 { 7 } else { 2000 + k },
                Some(if k == 1 { 99 } else { 3000 + k })
            )
        );
        let k32 = i32::try_from(k).unwrap();
        assert_eq!(
            c.moderated_out(),
            &[Tid(k32)].into_iter().collect::<BTreeSet<_>>(),
            "tick {k}"
        );
        assert_eq!(
            c.meta_tids(),
            &[Tid(k32 + 1)].into_iter().collect::<BTreeSet<_>>(),
            "tick {k}"
        );
        assert_eq!(c.field("in-conv"), Some(&json!([k, k + 2])), "tick {k}");
        assert_eq!(
            c.field("pca").map(|p| p["center"][0].clone()),
            Some(json!(k as f64 / 4.0)),
            "tick {k}"
        );
        seen.insert(k);
    }
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    // The writer moved the row while the reads ran.
    assert!(
        seen.len() > 10,
        "only {} ticks seen in {reads} reads",
        seen.len()
    );

    // The projection limit is checked in the statement: past it only the
    // length is read.
    let tiny = CaptureLimits {
        projection_bytes: 64,
        ..CaptureLimits::default()
    };
    match read_capture(&mut db.reader(), ZID, ENV, &tiny) {
        Err(CaptureError::TooLarge {
            bytes,
            limit: 64,
            math_tick,
        }) => assert!(bytes > 64 && math_tick >= 1),
        other => panic!("{other:?}"),
    }
}

/// `votes-base` as the Python engine writes it (agrees, disagrees and votes
/// per comment per base cluster), for `comments` comments and 100 base
/// clusters, the most the engine makes.
fn large_votes_base(comments: i64) -> Value {
    let row = |tid: i64, k: i64| -> Vec<i64> { (0..100).map(|b| (tid + b + k) % 7).collect() };
    Value::Object(
        (0..comments)
            .map(|tid| {
                (
                    tid.to_string(),
                    json!({"A": row(tid, 0), "D": row(tid, 1), "S": row(tid, 2)}),
                )
            })
            .collect(),
    )
}

#[test]
fn capture_of_a_document_with_a_large_votes_base_fits_and_leaves_it_out() {
    let db = Db::new();
    let mut data = document(1);
    data["votes-base"] = large_votes_base(7_000);
    db.math_main(Some(1), 1001, &data);
    // The field alone, as the statement would have cast it, is past the limit.
    let alone: i64 = db
        .admin()
        .query_one(
            "SELECT octet_length((data -> 'votes-base')::json::text)::bigint FROM math_main WHERE zid=$1",
            &[&ZID],
        )
        .unwrap()
        .get(0);
    assert!(alone > i64::from(DEFAULT_PROJECTION_LIMIT), "{alone}");
    let c = read_capture(&mut db.reader(), ZID, ENV, &CaptureLimits::default()).unwrap();
    assert!(
        c.canonical_bytes().len() < 4096,
        "{}",
        c.canonical_bytes().len()
    );
    for name in LEFT_OUT {
        assert!(c.field(name).is_none(), "{name}");
    }
    assert!(
        !String::from_utf8(c.canonical_bytes())
            .unwrap()
            .contains("votes-base")
    );
    // Every kept field is byte-for-byte the document's, and the capture is the
    // one a document without the large field gives.
    for name in FIELDS.into_iter().filter(|n| *n != "pca") {
        assert_eq!(
            c.field(name).map(canonical_json),
            Some(canonical_json(&data[name])),
            "{name}"
        );
    }
    let db2 = Db::new();
    db2.math_main(Some(1), 1001, &document(1));
    let small = read_capture(&mut db2.reader(), ZID, ENV, &CaptureLimits::default()).unwrap();
    assert_eq!(c.canonical_bytes(), small.canonical_bytes());
}

#[test]
fn capture_refuses_uncommitted_math() {
    let db = Db::new();
    assert!(matches!(
        read_capture(&mut db.reader(), ZID, ENV, &CaptureLimits::default()),
        Err(CaptureError::Absent)
    ));
    db.math_main(None, 1001, &document(1));
    match read_capture(&mut db.reader(), ZID, ENV, &CaptureLimits::default()) {
        Err(CaptureError::Uncommitted { math_tick }) => assert!(math_tick < 0),
        other => panic!("{other:?}"),
    }
    // Another label is another row.
    assert!(matches!(
        read_capture(&mut db.reader(), ZID, "other", &CaptureLimits::default()),
        Err(CaptureError::Absent)
    ));
}

#[test]
fn capture_treats_null_mod_out_as_empty() {
    let db = Db::new();
    let mut data = document(3);
    data["mod-out"] = Value::Null;
    data.as_object_mut().unwrap().remove("meta-tids");
    db.math_main(Some(3), 1003, &data);
    let c = read_capture(&mut db.reader(), ZID, ENV, &CaptureLimits::default()).unwrap();
    assert!(c.moderated_out().is_empty());
    assert!(c.meta_tids().is_empty());
    assert_eq!(c.field("mod-out"), Some(&Value::Null));
    // An empty list is also the empty set, but a different read.
    let db2 = Db::new();
    data["mod-out"] = json!([]);
    db2.math_main(Some(3), 1003, &data);
    let c2 = read_capture(&mut db2.reader(), ZID, ENV, &CaptureLimits::default()).unwrap();
    assert!(c2.moderated_out().is_empty());
    assert_ne!(c.digest(), c2.digest());
}

#[test]
fn votes_decode_storage_minus_one_as_agree() {
    let db = Db::new();
    db.vote(ZID, 10, 1, VoteChoice::Agree, Some(100));
    db.vote(ZID, 11, 1, VoteChoice::Disagree, Some(100));
    // The stored value is the storage convention's agree.
    let stored: i16 = db
        .admin()
        .query_one("SELECT vote FROM votes WHERE zid=$1 AND pid=10", &[&ZID])
        .unwrap()
        .get(0);
    assert_eq!(i32::from(stored), StorageConvention::CURRENT.agree);
    let read = db.read_votes(100);
    assert_eq!(read.votes.len(), 2);
    let agree = read.votes.iter().find(|v| v.pid.0 == 10).unwrap();
    assert_eq!(agree.choice, VoteChoice::Agree);
    // The matrix built from it holds the matrix's agree (plus one).
    let matrix = fold(&Order::default(), &read.votes, &BTreeSet::new());
    let row = matrix.rows().iter().position(|p| p.0 == 10).unwrap();
    let other = matrix.rows().iter().position(|p| p.0 == 11).unwrap();
    assert_eq!(matrix.get(row, 0), Some(SEMANTIC_AGREE));
    assert_eq!(
        matrix.get(other, 0),
        Some(VoteChoice::Disagree.semantic_value())
    );
    assert_ne!(matrix.get(row, 0), matrix.get(other, 0));
}

#[test]
fn votes_read_only_created_at_or_below_t_and_not_null() {
    let db = Db::new();
    db.vote(ZID, 1, 1, VoteChoice::Agree, Some(99));
    db.vote(ZID, 2, 1, VoteChoice::Pass, Some(100));
    db.vote(ZID, 3, 1, VoteChoice::Disagree, Some(101));
    db.vote(ZID, 4, 1, VoteChoice::Agree, None);
    db.vote(OTHER_ZID, 5, 1, VoteChoice::Agree, Some(50));
    let read = db.read_votes(100);
    let pids: Vec<i32> = read.votes.iter().map(|v| v.pid.0).collect();
    assert_eq!(pids, vec![1, 2]);
    assert_eq!((read.identity.t, read.identity.rows), (100, 2));
    assert!(read.votes.iter().all(|v| v.created <= 100));

    // More than one page: every row, in the read's order.
    let mut c = db.admin();
    let stored = StorageConvention::CURRENT.encode(VoteChoice::Pass) as i16;
    c.execute(
        "INSERT INTO votes(zid,pid,tid,vote,created) SELECT $1, p, 2, $2, 10 FROM generate_series(1,12001) p",
        &[&ZID, &stored],
    )
    .unwrap();
    let big = db.read_votes(100);
    assert_eq!(big.identity.rows, 12_003);
    assert!(
        big.votes
            .windows(2)
            .all(|w| (w[0].tid, w[0].pid, w[0].created) <= (w[1].tid, w[1].pid, w[1].created))
    );
}

#[test]
fn votes_digest_changes_when_a_late_vote_lands_below_t() {
    let db = Db::new();
    db.vote(ZID, 1, 1, VoteChoice::Agree, Some(90));
    db.vote(ZID, 2, 1, VoteChoice::Disagree, Some(95));
    let before = db.read_votes(100);
    // A vote above T changes nothing.
    db.vote(ZID, 3, 1, VoteChoice::Agree, Some(101));
    assert_eq!(db.read_votes(100).identity, before.identity);
    // A vote that arrives late with a created below T changes the identity.
    db.vote(ZID, 4, 1, VoteChoice::Pass, Some(92));
    let after = db.read_votes(100);
    assert_eq!(after.identity.rows, before.identity.rows + 1);
    assert_ne!(after.identity.sha256, before.identity.sha256);
    assert_eq!(after.identity.t, before.identity.t);
}

#[test]
fn votes_digest_is_stable_across_reads_with_equal_created() {
    // The same rows, all at one millisecond, stored in opposite orders in two
    // databases, with an exact duplicate and two votes of one participant on
    // one comment at the same millisecond.
    let rows = [
        (1, 2, VoteChoice::Agree),
        (2, 1, VoteChoice::Disagree),
        (3, 1, VoteChoice::Pass),
        (3, 1, VoteChoice::Pass),
        (4, 2, VoteChoice::Agree),
        (4, 2, VoteChoice::Disagree),
        (2, 2, VoteChoice::Agree),
    ];
    let forward = Db::new();
    for (pid, tid, choice) in rows {
        forward.vote(ZID, pid, tid, choice, Some(77));
    }
    let backward = Db::new();
    for (pid, tid, choice) in rows.iter().rev() {
        backward.vote(ZID, *pid, *tid, *choice, Some(77));
    }
    let a = forward.read_votes(77);
    assert_eq!(a, forward.read_votes(77));
    let b = backward.read_votes(77);
    assert_eq!(a.identity, b.identity);
    assert_eq!(a.votes, b.votes);
    assert_eq!((a.identity.rows, a.identity.exact_duplicates), (7, 1));
}

/// Writes a stored value no convention can give, to prove the reader refuses
/// it. The one place these tests write a value not taken from the convention
/// (the named exception for invalid fixtures in the vote-sign rules); it
/// refuses anything the convention decodes.
fn corrupt_vote_fixture(db: &Db, pid: i32, raw: Option<i16>) {
    assert!(
        StorageConvention::CURRENT
            .decode(raw.map(i32::from))
            .is_none()
    );
    db.admin()
        .execute(
            "INSERT INTO votes(zid,pid,tid,vote,created) VALUES($1,$2,1,$3,10)",
            &[&ZID, &pid, &raw],
        )
        .unwrap();
}

#[test]
fn votes_refuse_null_and_out_of_range_with_counts() {
    let db = Db::new();
    db.vote(ZID, 1, 1, VoteChoice::Agree, Some(10));
    corrupt_vote_fixture(&db, 2, None);
    corrupt_vote_fixture(&db, 3, Some(2));
    corrupt_vote_fixture(&db, 4, Some(2));
    match read_votes_up_to(&mut db.reader(), ZID, 10, &ReadLimits::default()) {
        Err(VotesError::Undecodable {
            null: 1,
            invalid: 2,
        }) => {}
        other => panic!("{other:?}"),
    }
}

#[test]
fn readers_hold_no_transaction_and_write_nothing() {
    let db = Db::new();
    db.math_main(Some(1), 1001, &document(1));
    db.vote(ZID, 1, 1, VoteChoice::Agree, Some(10));
    let mut c = db.reader();
    read_capture(&mut c, ZID, ENV, &CaptureLimits::default()).unwrap();
    read_votes_up_to(&mut c, ZID, 10, &ReadLimits::default()).unwrap();
    // Both reads ended their transactions, and their limits did not leak
    // into the caller's session.
    let state: String = db
        .admin()
        .query_one(
            "SELECT state FROM pg_stat_activity WHERE usename=$1 AND datname=$2",
            &[&READER, &db.name],
        )
        .unwrap()
        .get(0);
    assert_eq!(state, "idle");
    let timeout: String = c.query_one("SHOW statement_timeout", &[]).unwrap().get(0);
    assert_eq!(timeout, "0");
    let read_only: String = c
        .query_one("SHOW transaction_read_only", &[])
        .unwrap()
        .get(0);
    assert_eq!(read_only, "off");
}

/// The statement as it was before it read the document once: each value by
/// its own `->` on the column, which fetched and parsed a `json` document
/// again each time. Kept here only to hold the one that replaced it to it.
const FIRST_CAPTURE_SQL: &str = "\
SELECT m.math_tick, m.last_vote_timestamp, m.caching_tick, m.modified, \
       octet_length(p.doc)::bigint AS doc_bytes, \
       CASE WHEN m.math_tick >= 0 AND octet_length(p.doc) <= $3::integer \
            THEN p.doc END AS doc \
FROM public.math_main m \
CROSS JOIN LATERAL (SELECT json_build_object( \
    'mod-out', (m.data -> 'mod-out')::json, \
    'meta-tids', (m.data -> 'meta-tids')::json, \
    'in-conv', (m.data -> 'in-conv')::json, \
    'tids', (m.data -> 'tids')::json, \
    'pca', json_build_object( \
        'center', (m.data -> 'pca' -> 'center')::json, \
        'comps', (m.data -> 'pca' -> 'comps')::json), \
    'base-clusters', (m.data -> 'base-clusters')::json, \
    'group-clusters', (m.data -> 'group-clusters')::json, \
    'repness', (m.data -> 'repness')::json, \
    'consensus', (m.data -> 'consensus')::json \
  )::text AS doc) p \
WHERE m.zid = $1::integer AND m.math_env = $2::text";

/// Documents Python wrote: its writer's own row, and the whole stored
/// documents of the two public conversations.
fn recorded() -> Vec<(String, String)> {
    let repository = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    let fixture = repository.join("delphi/tests/poller/fixtures/math-main-priorities.json");
    let row: Value = serde_json::from_slice(&std::fs::read(fixture).unwrap()).unwrap();
    let mut out = vec![(
        "the Python writer's row".to_owned(),
        row["math_main"].to_string(),
    )];
    for folder in std::fs::read_dir(repository.join("delphi/real_data")).unwrap() {
        let folder = folder.unwrap().path();
        if !folder.is_dir() {
            continue;
        }
        for path in std::fs::read_dir(folder).unwrap() {
            let path = path.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.ends_with("_math_blob.json") {
                out.push((name, std::fs::read_to_string(path).unwrap()));
            }
        }
    }
    assert_eq!(
        out.len(),
        3,
        "the writer's row and the two public documents"
    );
    out
}

/// A document whose centre is the numbers given, as written.
fn with_numbers(numbers: &str) -> String {
    format!(
        r#"{{"tids": [1, 2], "mod-out": [2], "meta-tids": [], "in-conv": [5, 3], "votes-base": {{"1": {{"A": [1]}}}},
            "pca": {{"center": [{numbers}], "comps": [[1.0, 0.0]], "comment-projection": [[{numbers}]]}},
            "base-clusters": {{"x": [{numbers}], "id": [0]}}, "group-clusters": [], "repness": {{}}, "consensus": {{}}}}"#
    )
}

/// Every way JSON lets a number be written that both columns keep.
const NUMBERS: &str = "0, -1, 7, 2147483648, 9007199254740993, 18446744073709551615, 0.5, -0.25, 1.50, 0.0, \
     0.1234567890123456789012345, -1.5e-05, 1e-7, 1e-300, 4.9e-324, 12345.678e-2";

/// The captures of one document, by the statement as it was and as it is, on
/// whichever type the column has.
fn both(c: &mut Client, data: &str) -> [Result<Vec<u8>, String>; 2] {
    let column: String = c
        .query_one(
            "SELECT data_type::text FROM information_schema.columns
             WHERE table_name='math_main' AND column_name='data'",
            &[],
        )
        .unwrap()
        .get(0);
    c.batch_execute("TRUNCATE math_main").unwrap();
    c.execute(
        &format!(
            "INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick,caching_tick,modified)
             VALUES($1,$2,$3::text::{column},1000,4,7,99)"
        ),
        &[&ZID, &ENV, &data],
    )
    .unwrap();
    [FIRST_CAPTURE_SQL, CAPTURE_SQL].map(|sql| {
        let row = c
            .query_one(sql, &[&ZID, &ENV, &DEFAULT_PROJECTION_LIMIT])
            .map_err(|e| polis_queue_adapter::math::named(&e))?;
        let doc: String = row.get("doc");
        assert_eq!(row.get::<_, i64>("doc_bytes"), doc.len() as i64);
        Capture::from_row(
            ZID,
            ENV,
            row.get("math_tick"),
            row.get("last_vote_timestamp"),
            row.get("caching_tick"),
            row.get("modified"),
            &doc,
        )
        .map(|c| c.canonical_bytes())
        .map_err(|e| e.to_string())
    })
}

const TO_JSON: &str = "ALTER TABLE math_main ALTER COLUMN data TYPE json USING data::json";

#[test]
fn the_old_and_new_statement_give_the_same_capture() {
    let db = Db::new();
    let mut c = db.admin();
    let each = |value: &str| {
        let fields = FIELDS.map(|f| format!("\"{f}\": {value}"));
        format!("{{{}}}", fields.join(","))
    };
    let mut documents = recorded();
    for (name, data) in [
        ("every number both columns keep", with_numbers(NUMBERS)),
        (
            "the numbers each column keeps its own way",
            with_numbers("-0.0, 1e+16, 1e22, 1.5E+3, -0, 1.7976931348623157e308"),
        ),
        ("a number no float holds", with_numbers("1e400")),
        ("no field at all", "{}".into()),
        ("every field null", each("null")),
        ("every field a string", each(r#""\u00e9 \"q\" \n \\""#)),
        ("every field true", each("true")),
        ("pca a list", r#"{"pca": [1, 2], "repness": "x"}"#.into()),
        (
            "pca a number",
            r#"{"pca": 5, "repness": {"0": ["\u00e9"]}}"#.into(),
        ),
        (
            "a field named twice",
            r#"{"tids": [1], "tids": [2, 3], "pca": {"center": [1], "center": [2]}}"#.into(),
        ),
        (
            "fields inside other fields",
            r#"{"votes-base": {"tids": [9], "pca": {"center": [9]}}, "tids": [1]}"#.into(),
        ),
    ] {
        documents.push((name.to_owned(), data));
    }
    for column in ["jsonb", "json"] {
        if column == "json" {
            c.batch_execute("TRUNCATE math_main").unwrap();
            c.batch_execute(TO_JSON).unwrap();
        }
        let mut read = 0;
        for (name, data) in &documents {
            let [before, now] = both(&mut c, data);
            assert_eq!(now, before, "{name} on a {column} column");
            read += usize::from(now.is_ok());
        }
        assert!(read >= 8, "{read} documents captured on a {column} column");
    }
}

#[test]
fn the_capture_of_a_json_and_a_jsonb_column_is_the_same_bytes() {
    let (a, b) = (Db::new(), Db::new());
    let (mut on_jsonb, mut on_json) = (a.admin(), b.admin());
    on_json.batch_execute(TO_JSON).unwrap();
    let text = |r: Result<Vec<u8>, String>| String::from_utf8(r.unwrap()).unwrap();
    let mut documents = recorded();
    documents.push(("the numbers".into(), with_numbers(NUMBERS)));
    let mut with_a_negative_zero = vec![];
    for (name, data) in &documents {
        let [_, jsonb] = both(&mut on_jsonb, data);
        let [_, json] = both(&mut on_json, data);
        let (mut json, jsonb) = (text(json), text(jsonb));
        if json != jsonb {
            with_a_negative_zero.push(name.as_str());
            for end in [',', ']', '}'] {
                json = json.replace(&format!("-0.0{end}"), &format!("0.0{end}"));
            }
        }
        assert!(json == jsonb, "{name}");
    }
    // Python writes a negative zero now and then (the writer's own row has
    // one): the one difference between the columns in what it wrote here.
    assert_eq!(with_a_negative_zero, ["the Python writer's row"]);
    // The two ways of writing a number that differ, as they did before: jsonb
    // stores a numeric, which has no negative zero and no exponent, and json
    // keeps the text. The stored capture is each column's own.
    for (number, on_a_json, on_a_jsonb) in [
        ("-0.0", "-0.0", "0.0"),
        ("1e+16", "1e+16", "10000000000000000"),
    ] {
        let data = with_numbers(number);
        let [_, jsonb] = both(&mut on_jsonb, &data);
        let [_, json] = both(&mut on_json, &data);
        let (json, jsonb) = (text(json), text(jsonb));
        let centre = |n: &str| format!("\"center\":[{n}]");
        assert!(json.contains(&centre(on_a_json)), "{json}");
        assert!(jsonb.contains(&centre(on_a_jsonb)), "{jsonb}");
    }
}

#[test]
fn the_statement_reads_the_document_once() {
    // A document that takes 150 ms to fetch, whoever asks for it: one read is
    // 150 ms, and the thirty of the statement as it was are 4.5 s.
    let db = Db::new();
    let mut c = db.admin();
    db.math_main(Some(4), 1000, &document(4));
    c.batch_execute(
        "ALTER TABLE math_main RENAME TO math_main_rows;
         ALTER TABLE math_main_rows ALTER COLUMN data TYPE json USING data::json;
         CREATE FUNCTION fetched(d json) RETURNS json LANGUAGE plpgsql STABLE AS
           'BEGIN PERFORM pg_sleep(0.15); RETURN d; END';
         CREATE VIEW math_main AS SELECT zid, math_env, fetched(data) AS data,
           last_vote_timestamp, math_tick, caching_tick, modified FROM math_main_rows;",
    )
    .unwrap();
    let mut took = |sql: &str| {
        let started = std::time::Instant::now();
        c.query_one(sql, &[&ZID, &ENV, &DEFAULT_PROJECTION_LIMIT])
            .unwrap();
        started.elapsed().as_millis()
    };
    let (now, before) = (took(CAPTURE_SQL), took(FIRST_CAPTURE_SQL));
    assert!((150..300).contains(&now), "{now} ms");
    assert!(before >= 4_500, "{before} ms");
}

#[test]
fn fixture_releases_its_database_copy() {
    let db = Db::new();
    let name = db.name.clone();
    drop(db);
    let mut admin = Client::connect(&admin_url(), NoTls).unwrap();
    assert!(
        admin
            .query_opt("SELECT FROM pg_database WHERE datname=$1", &[&name])
            .unwrap()
            .is_none()
    );
}
