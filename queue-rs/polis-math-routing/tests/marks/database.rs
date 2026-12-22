//! Throwaway PostgreSQL 17 only. Read the release schema as the worker.
#[path = "../../../tests/support/teardown.rs"]
mod teardown;
#[path = "../../../tests/support/timing.rs"]
mod timing;

use crate::{
    marks::{self, Availability, Captured, Limits},
    measured, visible,
};
use anyhow::{Context, Result, ensure};
use polis_pca_kmeans::votes::{StorageConvention, VoteChoice};
use polis_queue_adapter::math::votes::PAGE_ROWS;
use polis_routing_plan::SourceLimits;
use postgres::{Client, Config, IsolationLevel, NoTls, Transaction, config::Host, types::ToSql};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

struct Database {
    admin: Client,
    name: String,
    config: Config,
}

impl Drop for Database {
    fn drop(&mut self) {
        teardown::database(Ok(&mut self.admin), &self.name, None);
    }
}

impl Database {
    fn new() -> Result<Self> {
        // The release creates cluster-wide roles even for separate databases.
        static MIGRATIONS: Mutex<()> = Mutex::new(());
        let _guard = MIGRATIONS.lock().unwrap_or_else(|e| e.into_inner());
        let mut config: Config = std::env::var("POLIS_JOBS_TEST_DATABASE_URL")?.parse()?;
        ensure!(
            matches!(config.get_hosts(), [Host::Tcp(h)] if h == "localhost" ||
            h.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()))
                && config.get_hostaddrs().is_empty(),
            "expected loopback test database"
        );
        let mut admin = config.connect(NoTls)?;
        let name = format!("marks_{}", Uuid::new_v4().simple());
        admin.batch_execute(&format!("CREATE DATABASE {name}"))?;
        config.dbname(&name);
        let db = Self {
            admin,
            name,
            config,
        };
        let release = polis_migrate::load(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/postgres/migrations"),
        )?;
        let mut client = db.connect()?;
        polis_migrate::apply(&mut client, &release)?;
        client.batch_execute(
            "INSERT INTO users(uid) VALUES (1000);
             INSERT INTO conversations(zid,owner,strict_moderation) VALUES(1,1000,NULL),(2,1000,true);
             INSERT INTO participants(zid,uid) VALUES(1,1000);
             INSERT INTO comments(zid,pid,uid,txt,mod,velocity,active,is_meta) VALUES
                 (1,0,1000,'ordinary',0,1,true,false),
                 (1,0,1000,'metadata',1,1,true,true),
                 (1,0,1000,'hidden',1,0,true,true),
                 (1,0,1000,'inactive',1,1,false,true);
             INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick)
                 VALUES(1,'example','{}',100,5);"
        )?;
        Ok(db)
    }

    fn connect(&self) -> Result<Client> {
        Ok(self.config.connect(NoTls)?)
    }
}

fn worker_snapshot(client: &mut Client) -> Result<Transaction<'_>> {
    let mut tx = client
        .build_transaction()
        .read_only(true)
        .isolation_level(IsolationLevel::RepeatableRead)
        .start()?;
    tx.batch_execute(
        "SET LOCAL ROLE polis_math_worker; SET LOCAL statement_timeout='2s'; SET LOCAL lock_timeout='1s';
        SET LOCAL max_parallel_workers_per_gather=0",
    )?;
    Ok(tx)
}

fn snapshot(client: &mut Client) -> Result<Transaction<'_>> {
    let mut tx = worker_snapshot(client)?;
    tx.batch_execute("SET LOCAL enable_seqscan=off")?;
    Ok(tx)
}

fn limits(rows: u32) -> Limits {
    Limits {
        source: SourceLimits::default(),
        history_rows: rows,
        history_bytes: 1_000_000,
    }
}

fn read(tx: &mut Transaction<'_>, limits: Limits) -> Result<marks::Pending> {
    marks::read(
        tx,
        1,
        "example",
        5,
        limits,
        Instant::now() + Duration::from_secs(10),
    )
}

fn capture(client: &mut Client, limits: Limits) -> Result<Captured> {
    let mut tx = snapshot(client)?;
    let pending = read(&mut tx, limits)?;
    tx.commit()?;
    pending.finish(4, |_, _, _| panic!("no groups"))
}

fn encoded(choice: VoteChoice) -> i16 {
    StorageConvention::CURRENT.encode(choice) as i16
}

#[test]
fn snapshot_includes_current_metadata_and_only_votes_through_t() -> Result<()> {
    let _timer = timing::start();
    let db = Database::new()?;
    let mut writer = db.connect()?;
    let mut reader = db.connect()?;
    let groups = json!({
        "base-clusters":{"id":[10,11],"members":[[9112345],[9112346]],"x":[0,0]},
        "group-clusters":[{"id":7,"members":[10]},{"id":8,"members":[11]}],
        "group-votes":{
            "7":{"n-members":1,"votes":{"0":{"A":1,"D":0,"S":1}}},
            "8":{"n-members":1,"votes":{"0":{"A":0,"D":0,"S":1}}}
        },
        "meta-tids":[2]
    });
    writer.execute("UPDATE math_main SET data=$1", &[&groups])?;
    for (pid, t, choice, flag) in [
        (9112345, Some(100_i64), VoteChoice::Agree, true),
        (9112345, Some(100), VoteChoice::Agree, false),
        (9112345, Some(101), VoteChoice::Disagree, false),
        (9112346, Some(98), VoteChoice::Pass, false),
        (9112346, None, VoteChoice::Agree, true),
    ] {
        writer.execute(
            "INSERT INTO votes(zid,pid,tid,vote,created,high_priority)
            VALUES(1,$1,0,$2,$3,$4)",
            &[&pid, &encoded(choice), &t, &flag],
        )?;
    }
    let mut tx = snapshot(&mut reader)?;
    tx.query_one("SELECT math_tick FROM math_main", &[])?;
    writer.batch_execute("UPDATE conversations SET strict_moderation=true WHERE zid=1")?;
    let pending = read(&mut tx, limits(3))?;
    tx.commit()?;
    let captured = pending.finish(4, |v, u, d| {
        assert_eq!((v, u, d), (1, 1, 4));
        0.25
    })?;
    let bytes = captured.bytes()?;
    let value: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(value["visible"], json!([0, 1]));
    assert_eq!(value["metadata"], json!([1]));
    assert_eq!(value["marks"], json!([[7, 0, 0.25]]));
    assert_eq!(value["base-clusters"]["members"], json!([[0], [0]]));
    assert!(!std::str::from_utf8(&bytes)?.contains("911234"));

    let mut tx = snapshot(&mut reader)?;
    let after = read(&mut tx, limits(3))?;
    tx.commit()?;
    let bytes = after.finish(4, |_, _, _| 0.25)?.bytes()?;
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes)?["visible"],
        json!([1])
    );
    let mut tx = snapshot(&mut reader)?;
    let deadline = Instant::now() + Duration::from_secs(10);
    assert!(marks::read(&mut tx, 1, "example", 5, limits(3), Instant::now()).is_err());
    assert!(marks::read(&mut tx, 1, "example", 6, limits(3), deadline).is_err());
    assert!(marks::read(&mut tx, 1, "absent", 5, limits(3), deadline).is_err());
    let mut small = limits(3);
    small.source.max_bytes = 10;
    assert!(read(&mut tx, small).is_err());
    small = limits(3);
    small.source.max_comments = 3;
    assert!(read(&mut tx, small).is_err());
    tx.rollback()?;
    Ok(())
}

#[test]
fn history_cutoff_leaves_the_session_and_the_counts_available() -> Result<()> {
    let _timer = timing::start();
    let db = Database::new()?;
    let mut reader = db.connect()?;
    let mut tx = snapshot(&mut reader)?;
    let p = marks::read(
        &mut tx,
        1,
        "example",
        5,
        limits(10),
        Instant::now() + Duration::from_secs(2),
    )?;
    tx.query_one("SELECT math_tick FROM math_main", &[])?;
    tx.commit()?;
    let captured = p.finish(4, |_, _, _| panic!("no history"))?;
    assert_eq!(captured.aggregates.history, Availability::Timeout);
    assert!(captured.aggregates.marks.is_empty());
    Ok(())
}

#[test]
fn timeout_discards_history_and_preserves_the_read_only_snapshot() -> Result<()> {
    let _timer = timing::start();
    let db = Database::new()?;
    let mut holder = db.connect()?;
    let mut reader = db.connect()?;
    let mut lock = holder.transaction()?;
    lock.batch_execute("LOCK TABLE votes IN ACCESS EXCLUSIVE MODE")?;
    let mut tx = snapshot(&mut reader)?;
    tx.batch_execute("SET LOCAL lock_timeout='50ms'")?;
    let pending = read(&mut tx, limits(10))?;
    // A statement failed inside the savepoint. The outer snapshot still works.
    tx.query_one("SELECT math_tick FROM math_main", &[])?;
    tx.commit()?;
    lock.rollback()?;
    let captured = pending.finish(4, |_, _, _| panic!("no history"))?;
    assert_eq!(captured.aggregates.history, Availability::Timeout);
    let value: Value = serde_json::from_slice(&captured.bytes()?)?;
    assert!(value["pooled"].is_null());
    assert_eq!(value["visible"], json!([0, 1]));
    Ok(())
}

fn explain(tx: &mut Transaction<'_>, sql: &str, args: &[&(dyn ToSql + Sync)]) -> Result<Value> {
    let query =
        format!("EXPLAIN (ANALYZE, BUFFERS, SERIALIZE BINARY, TIMING OFF, FORMAT JSON) {sql}");
    let mut plan: Value = tx.query_one(&query, args)?.try_get(0)?;
    eprintln!("{plan}");
    Ok(plan[0]["Plan"].take())
}

// Actual Rows counts output, even when a scan discards most of the table.
// Check the index condition and discarded rows as well as the result size.
fn zid_scan<'a>(scan: &'a Value, table: &str, rows: i64) -> &'a Value {
    assert_eq!(scan["Relation Name"], table, "{scan}");
    assert_eq!(scan["Actual Loops"], 1, "{scan}");
    assert_eq!(scan["Actual Rows"], rows, "{scan}");
    assert!(scan["Filter"].is_null(), "{scan}");
    let index = match scan["Node Type"].as_str() {
        Some("Index Scan" | "Index Only Scan") => scan,
        Some("Bitmap Heap Scan") => {
            assert_eq!(scan["Rows Removed by Index Recheck"], 0, "{scan}");
            let index = &scan["Plans"][0];
            assert_eq!(index["Node Type"], "Bitmap Index Scan", "{scan}");
            assert_eq!(index["Actual Loops"], 1, "{scan}");
            assert_eq!(index["Actual Rows"], rows, "{scan}");
            index
        }
        _ => panic!("expected an indexed read of {table}: {scan}"),
    };
    assert!(
        index["Index Cond"]
            .as_str()
            .is_some_and(|c| c.contains("zid =")),
        "{scan}"
    );
    index
}

fn check_plans(tx: &mut Transaction<'_>, n: i64) -> Result<()> {
    explain(
        tx,
        marks::GROUPS_SQL,
        &[&1_i32, &"example", &5_i64, &8192_i32],
    )?;
    let moderation = explain(tx, visible::MODERATION_SQL, &[&1_i32])?;
    let index = zid_scan(&moderation, "conversations", 1);
    assert_eq!(index["Index Name"], "conversations_zid_key");

    let comments = explain(tx, visible::COMMENTS_SQL, &[&1_i32, &40001_i64])?;
    assert_eq!(comments["Node Type"], "Limit");
    let index = zid_scan(&comments["Plans"][0], "comments", 4);
    assert!(
        index["Index Name"]
            .as_str()
            .is_some_and(|s| s.starts_with("comments_zid_"))
    );

    // At T the page boundary splits a timestamp tie. Beyond T the same
    // limit must stop the scan at the overflow row, even with more to read.
    for (t, rows) in [(100_i64, n), (101, n + 1)] {
        let plan = explain(tx, marks::HISTORY_SQL, &[&1_i32, &t, &(n + 1)])?;
        assert_eq!(plan["Node Type"], "Limit");
        assert_eq!(plan["Actual Rows"], rows);
        assert_eq!(plan["Temp Written Blocks"], 0);
        assert!(!plan.to_string().contains("\"Node Type\":\"Sort\""));
        let scan = &plan["Plans"][0];
        // The limit must consume the ordered scan directly. A bitmap
        // would have to collect the whole range before returning a row.
        assert_eq!(scan["Index Name"], "votes_zid_created_idx", "{plan}");
        zid_scan(scan, "votes", rows);
        assert!(
            scan["Index Cond"]
                .as_str()
                .is_some_and(|c| c.contains("created <=")),
            "{plan}"
        );
        // Allow a heap visit per row and a page of slack for the B-tree.
        // Count misses too so the bound is independent of cache warmth.
        let blocks = scan["Shared Hit Blocks"].as_i64().context("missing hits")?
            + scan["Shared Read Blocks"]
                .as_i64()
                .context("missing reads")?;
        assert!(blocks <= n + i64::from(PAGE_ROWS), "{plan}");
    }
    Ok(())
}

fn check_recent_history_plans(writer: &mut Client, reader: &mut Client) -> Result<()> {
    // Keep the entire fixture within ANALYZE's default sample. Time follows
    // insertion order, but all the votes for the busiest conversation are
    // at the end. A scan by time must discard every older vote to reach it.
    writer.batch_execute("TRUNCATE votes")?;
    writer.execute(
        "INSERT INTO votes(zid,pid,tid,vote,created)
         SELECT 2 + p % 4,p,0,$1,p FROM generate_series(1,6000) p ORDER BY p",
        &[&encoded(VoteChoice::Disagree)],
    )?;
    writer.execute(
        "INSERT INTO votes(zid,pid,tid,vote,created)
         SELECT 1,p,0,$1,p FROM generate_series(6001,30000) p ORDER BY p",
        &[&encoded(VoteChoice::Agree)],
    )?;
    writer.batch_execute("ANALYZE votes")?;

    let mut tx = worker_snapshot(reader)?;
    let limit = i64::from(PAGE_ROWS) + 1;
    let args: &[&(dyn ToSql + Sync)] = &[&1_i32, &30000_i64, &limit];
    let plain = explain(
        &mut tx,
        "SELECT pid, tid, created, vote, high_priority FROM public.votes
         WHERE zid = $1 AND created IS NOT NULL AND created <= $2
         ORDER BY created LIMIT $3",
        args,
    )?;
    let history = explain(&mut tx, marks::HISTORY_SQL, args)?;
    tx.commit()?;

    // The limit must sit directly over the ordered conversation scan.
    assert_eq!(history["Node Type"], "Limit", "{history}");
    let scan = &history["Plans"][0];
    assert_eq!(scan["Index Name"], "votes_zid_created_idx", "{history}");
    zid_scan(scan, "votes", limit);

    assert_eq!(plain["Node Type"], "Limit", "{plain}");
    let scan = &plain["Plans"][0];
    assert_eq!(scan["Index Name"], "votes_created_idx", "{plain}");
    assert_eq!(scan["Filter"], "(zid = 1)", "{plain}");
    assert_eq!(scan["Rows Removed by Filter"], 6000, "{plain}");
    assert_eq!(scan["Actual Rows"], limit, "{plain}");
    Ok(())
}

#[test]
fn paged_history_enforces_cap_and_reports_read_plans_and_peak_bytes() -> Result<()> {
    let _timer = timing::start();
    let db = Database::new()?;
    let mut writer = db.connect()?;
    let mut reader = db.connect()?;
    let n = PAGE_ROWS + 1;
    writer.batch_execute(
        "INSERT INTO conversations(zid,owner) SELECT z,1000 FROM generate_series(3,1000) z;
         INSERT INTO math_main(zid,math_env,data,last_vote_timestamp,math_tick)
         SELECT z,'example','{}',100,5 FROM generate_series(2,1000) z;
         INSERT INTO participants(zid,uid) SELECT z,1000 FROM generate_series(2,1000) z;
         INSERT INTO comments(zid,pid,uid,txt)
         SELECT z,0,1000,'comment ' || t FROM generate_series(2,1000) z, generate_series(1,4) t;",
    )?;
    // Four larger conversations share every timestamp through the fence.
    writer.execute(
        "INSERT INTO votes(zid,pid,tid,vote,created)
        SELECT 1,p,0,$1,1 + p % 100 FROM generate_series(1,$2::int) p",
        &[&encoded(VoteChoice::Agree), &n],
    )?;
    writer.execute(
        "INSERT INTO votes(zid,pid,tid,vote,created)
        SELECT z,p,0,$1,1 + p % 100 FROM generate_series(1,$2::int) p, generate_series(2,5) z",
        &[&encoded(VoteChoice::Disagree), &(n * 20)],
    )?;
    // Make the time fence selective even within the conversation.
    writer.execute(
        "INSERT INTO votes(zid,pid,tid,vote,created)
        SELECT 1,p,0,$1,101 FROM generate_series(1,$2::int) p",
        &[&encoded(VoteChoice::Agree), &(n * 10)],
    )?;
    writer.batch_execute(
        "ANALYZE votes; ANALYZE comments; ANALYZE conversations; ANALYZE math_main",
    )?;
    let (bytes, peak) = measured(|| capture(&mut reader, limits(n as u32))?.bytes());
    let bytes = bytes?;
    let value: Value = serde_json::from_slice(&bytes)?;
    assert_eq!(value["pooled"]["votes"]["0"], json!({"A":n,"D":0,"S":n}));
    eprintln!(
        "{n} history rows, peak {peak} bytes, aggregate {} bytes",
        bytes.len()
    );
    let capped = capture(&mut reader, limits(n as u32 - 1))?;
    assert_eq!(capped.aggregates.history, Availability::Limited);
    assert!(serde_json::from_slice::<Value>(&capped.bytes()?)?["pooled"].is_null());
    let mut byte_cap = limits(n as u32);
    byte_cap.history_bytes = n as usize * 46;
    assert_eq!(
        capture(&mut reader, byte_cap)?.aggregates.history,
        Availability::Limited
    );

    // Check both normal planning and the capture session's existing settings.
    let mut tx = worker_snapshot(&mut reader)?;
    check_plans(&mut tx, i64::from(n))?;
    tx.commit()?;
    let mut tx = snapshot(&mut reader)?;
    check_plans(&mut tx, i64::from(n))?;
    tx.commit()?;
    check_recent_history_plans(&mut writer, &mut reader)
}
