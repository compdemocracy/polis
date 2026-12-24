//! The reader against a throwaway PostgreSQL 17 carrying the release
//! migration chain, on runs stored the way the job system stores them: a
//! Postgres writer run admitted (`pd_writer_admit`) and claimed
//! (`pq_claim`); the attempt directory Python leaves (the family files, the
//! embeddings spool and its output manifest, made here with Python's own
//! `json.dumps` the way `canonical_bytes` makes it) staged by the job
//! daemon's own `stage_writer_results` (families, embeddings, seal, sealed
//! manifest); the attempt's standard output and error stored through the
//! daemon's `LogBuffer` and `insert_logs`, then the sealed manifest's row;
//! the exit confirmed and the run finalized. The bytes the test wrote are
//! the capture the reader's directory is held to.
//!
//! The run's content is the generated contract directory
//! (`tests/fixtures/contract/directory`): 300 public comments, their
//! vectors and the five stored families of a Python run of them.
//!
//! Needs `--features db-tests`, POLIS_JOBS_TEST_DATABASE_URL (a superuser URL
//! to a throwaway cluster on a loopback address) and python3
//! (POLIS_JOBS_TEST_PYTHON to name another).
#![cfg(feature = "db-tests")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::*;
use serde_json::{Value, json};
use uuid::Uuid;

#[test]
fn a_straight_run_is_rebuilt_byte_for_byte_and_nothing_is_written_to_the_database() {
    let db = Db::new();
    let c = content();
    let spec = Spec::new(&c);
    let stored = store(&db, &spec);
    let before = db.counts();
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let line = r.run_line(&stored.job);
    assert_eq!(line["outcome"], "request", "{line}");
    assert_eq!(line["attempt_id"], stored.attempt.to_string().as_str());
    assert_eq!(line["texts_total"], 300);
    assert_eq!(line["texts_bound"], 300);
    assert_eq!(db.counts(), before, "the reader wrote to the database");

    // Every file is the capture's bytes.
    assert_eq!(r.file(&stored.job, "embeddings.spool"), stored.spool);
    for (family, wire) in &spec.families {
        assert_eq!(
            r.file(&stored.job, &format!("{family}.jsonl")),
            wire.as_bytes(),
            "{family}"
        );
    }
    assert_eq!(
        r.file(&stored.job, "output-manifest.json"),
        stored.sealed.as_bytes()
    );
    let comments = r.file(&stored.job, "inputs/comments.json");
    let parsed: Value = serde_json::from_slice(&comments).unwrap();
    let texts: Vec<(i32, String)> = parsed
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            assert_eq!(c["zid"], ZID);
            (
                c["tid"].as_i64().unwrap() as i32,
                c["txt"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(texts, c.texts);
    assert_eq!(
        String::from_utf8(r.file(&stored.job, "topic-compare-request.json")).unwrap(),
        daemon_request(&stored, &spec, &sha(&comments))
    );
    // The manifest Python wrote is the sealed one less its batch and plus its
    // two spools: the receipt it printed is what the reader proved.
    let sealed: Value = serde_json::from_str(&stored.sealed).unwrap();
    assert!(sealed.get("results").is_some() && sealed.get("family_spool").is_none());
    assert!(!stored.python.is_empty());

    // Above the bound, the same run is declined before its vectors are read.
    let small = read(&db, "299");
    assert_eq!(small.code, Some(0), "{}", small.stderr);
    assert_eq!(small.run_line(&stored.job)["reason"], "above_max_comments");
    assert!(!small.out.join(stored.job.to_string()).exists());
}

#[test]
fn the_contract_fixture_s_request_is_made_from_rows() {
    let db = Db::new();
    let c = content();
    let mut spec = Spec::new(&c);
    spec.job = Uuid::parse_str("00000000-0000-4000-8000-000000000001").unwrap();
    spec.run = Uuid::parse_str("00000000-0000-4000-8000-000000000002").unwrap();
    spec.attempt = Uuid::parse_str("00000000-0000-4000-8000-000000000003").unwrap();
    spec.models = json!({"embed": MODEL, "topic": null, "narrative": null,
                         "cluster": "umap+evoc", "cluster_seed": 42});
    // The step lines Python printed: the fixture's, byte for byte.
    let fixture_steps = std::fs::read_to_string(fixtures().join("step-lines.txt")).unwrap();
    spec.steps = Some(fixture_steps.lines().map(str::to_owned).collect());
    let stored = store(&db, &spec);

    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.run_line(&stored.job)["outcome"], "request");
    let made = String::from_utf8(r.file(&stored.job, "topic-compare-request.json")).unwrap();
    let fixture = std::fs::read_to_string(fixtures().join("request.json")).unwrap();
    let made_v: Value = serde_json::from_str(&made).unwrap();
    let fixture_v: Value = serde_json::from_str(&fixture).unwrap();
    // Two digests are the reader's own: the comments file it writes (the
    // text login reads a comment's text, not the rest of the bundle's row),
    // and the sealed manifest (a writer run is finalized only with a manifest
    // that carries its batch, which the fixture's stand-in manifest does not).
    let ours_comments = made_v["comments"]["sha256"].as_str().unwrap();
    let ours_manifest = made_v["manifest"]["sha256"].as_str().unwrap();
    let expected = fixture
        .replace(
            fixture_v["comments"]["sha256"].as_str().unwrap(),
            ours_comments,
        )
        .replace(
            fixture_v["manifest"]["sha256"].as_str().unwrap(),
            ours_manifest,
        );
    assert_eq!(made, expected, "every other byte is the fixture's");
    assert_eq!(made_v["embeddings"], fixture_v["embeddings"]);
    assert_eq!(made_v["families"], fixture_v["families"]);
    // The manifest the reader wrote names the fixture's job, attempt and seed.
    let manifest: Value =
        serde_json::from_slice(&r.file(&stored.job, "output-manifest.json")).unwrap();
    let stand_in: Value = serde_json::from_slice(
        &std::fs::read(fixtures().join("directory/output-manifest.json")).unwrap(),
    )
    .unwrap();
    for key in ["job_id", "attempt_id", "outcome", "schema", "stage"] {
        assert_eq!(manifest[key], stand_in[key], "{key}");
    }
    assert_eq!(
        manifest["models"]["cluster_seed"],
        stand_in["models"]["cluster_seed"]
    );
    assert_eq!(r.run_line(&stored.job)["texts_bound"], 300);
}

#[test]
fn a_changed_vector_under_a_valid_set_digest_is_not_compared() {
    let db = Db::new();
    let c = content();
    // An earlier run stored another vector for the same comment and text.
    let mut earlier = Spec::new(&c);
    earlier.rows[0].vector[0] = f32::from_bits(earlier.rows[0].vector[0].to_bits() ^ 1);
    let first = store(&db, &earlier);
    // This run's Python embedded the fixture's vector; the table kept the
    // earlier one (a stored row is never replaced), so the set's digest is
    // right for what it holds and its rows are not what Python laid out.
    let later = Spec::new(&c);
    let second = store(&db, &later);
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.run_line(&first.job)["outcome"], "request");
    let line = r.run_line(&second.job);
    assert_eq!(line["outcome"], "not_compared", "{line}");
    assert_eq!(line["reason"], "receipt_mismatch", "{line}");
    assert!(!r.out.join(second.job.to_string()).exists());
}

#[test]
fn a_step_line_of_another_attempt_or_any_key_twice_is_not_compared() {
    let db = Db::new();
    let c = content();
    // The evoc line names another attempt.
    let mut foreign = Spec::new(&c);
    let other = Uuid::new_v4();
    foreign.stdout.push(format!(
        "delphi_step/1 {}",
        json!({"attempt_id": other.to_string(), "job_id": foreign.job.to_string(),
               "n_comments": 300, "n_trees": 8, "status": "ok", "step": "evoc"})
    ));
    let foreign = store(&db, &foreign);
    // A step line names a key twice.
    let mut twice = Spec::new(&c);
    twice.stdout.push(format!(
        r#"delphi_step/1 {{"attempt_id":"{a}","job_id":"{j}","n_comments":300,"n_comments":3,"status":"ok","step":"umap"}}"#,
        a = twice.attempt,
        j = twice.job
    ));
    let twice = store(&db, &twice);
    // A stored family's row names a key twice (Postgres's jsonb copy of the
    // row keeps one; the codec file the program reads keeps both).
    let mut family = Spec::new(&c);
    let at = family
        .families
        .iter()
        .position(|(f, _)| f == "Delphi_CommentClustersFeatures")
        .unwrap();
    let wire = family.families[at].1.clone();
    let mut lines: Vec<String> = wire.lines().map(str::to_owned).collect();
    lines[1] = lines[1].replacen('{', r#"{"conversation_id":{"S":"1001"},"#, 1);
    family.families[at].1 = lines.join("\n") + "\n";
    let family = store(&db, &family);

    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.run_line(&foreign.job)["reason"], "step_identity");
    assert_eq!(r.run_line(&twice.job)["reason"], "duplicate_key");
    assert_eq!(r.run_line(&family.job)["reason"], "duplicate_key");
    assert_eq!(r.lines.last().unwrap()["requests"], 0);
}

#[test]
fn a_missing_or_null_tree_count_is_said_in_the_request() {
    let db = Db::new();
    let c = content();
    let mut unrecorded = Spec::new(&c);
    unrecorded.trees = None;
    let unrecorded = store(&db, &unrecorded);
    let mut null = Spec::new(&c);
    null.trees = Some(Value::Null);
    let null = store(&db, &null);
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    for (stored, word) in [(&unrecorded, "unrecorded"), (&null, "null")] {
        assert_eq!(r.run_line(&stored.job)["outcome"], "request");
        let request: Value =
            serde_json::from_slice(&r.file(&stored.job, "topic-compare-request.json")).unwrap();
        assert_eq!(request["evoc_trees"], Value::Null);
        assert_eq!(request["evoc_trees_source"], Value::Null);
        assert_eq!(request["evoc_trees_missing"], word);
        assert_eq!(request["python_comments"], 300);
    }
}

#[test]
fn a_login_that_can_write_or_lacks_a_privilege_is_refused_before_anything_is_read() {
    let db = Db::new();
    let c = content();
    let stored = store(&db, &Spec::new(&c));
    let refused = |r: &Reader, what: &str| {
        assert_eq!(r.code, Some(3), "{}", r.stderr);
        assert!(r.stderr.contains(what), "{}", r.stderr);
        assert!(r.lines.is_empty());
        assert!(!r.out.exists(), "nothing is written");
    };
    // The superuser can write everything.
    refused(
        &reader(&db, "postgres", &db.text, &["--max-comments", "1000"]),
        "the queue login is a superuser",
    );
    // A text login that may change a comment.
    db.admin()
        .batch_execute(&format!("GRANT UPDATE(txt) ON comments TO {}", db.text))
        .unwrap();
    refused(
        &reader(&db, &db.queue, &db.text, &["--max-comments", "1000"]),
        "the text login can write a column of public.comments",
    );
    db.admin()
        .batch_execute(&format!(
            "REVOKE UPDATE(txt) ON comments FROM {t}; GRANT INSERT ON comments TO {t}",
            t = db.text
        ))
        .unwrap();
    refused(
        &reader(&db, &db.queue, &db.text, &["--max-comments", "1000"]),
        "the text login can write public.comments",
    );
    // A login with no read of the texts, and the queue login in its place.
    refused(
        &reader(&db, &db.queue, &db.queue, &["--max-comments", "1000"]),
        "must name two logins",
    );
    db.admin()
        .batch_execute(&format!(
            "REVOKE INSERT ON comments FROM {t}; REVOKE polis_topic_report_reader FROM {t}",
            t = db.text
        ))
        .unwrap();
    refused(
        &reader(&db, &db.queue, &db.text, &["--max-comments", "1000"]),
        "the text login lacks SELECT on public.comments.zid",
    );
    // A queue login without the run record.
    db.admin()
        .batch_execute(&format!(
            "GRANT polis_topic_report_reader TO {t}; REVOKE polis_queue_executor FROM {q}; \
             GRANT SELECT ON delphi_result_jobs TO {q}",
            t = db.text,
            q = db.queue
        ))
        .unwrap();
    refused(
        &reader(&db, &db.queue, &db.text, &["--max-comments", "1000"]),
        "the queue login lacks EXECUTE on public.pd_run_record(text,uuid)",
    );
    // Put back, the same logins read the run.
    db.admin()
        .batch_execute(&format!(
            "REVOKE SELECT ON delphi_result_jobs FROM {q}; GRANT polis_queue_executor TO {q}",
            q = db.queue
        ))
        .unwrap();
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert_eq!(r.run_line(&stored.job)["outcome"], "request");
}

#[test]
fn a_text_edited_since_the_run_is_withheld_from_the_request() {
    let db = Db::new();
    let c = content();
    let stored = store(&db, &Spec::new(&c));
    let edited = c.texts[0].0;
    let changed = db
        .admin()
        .execute(
            "UPDATE comments SET txt = 'generated edit' WHERE zid = $1 AND tid = $2",
            &[&ZID, &edited],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let before = db.counts();
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let line = r.run_line(&stored.job);
    assert_eq!(line["outcome"], "request", "{line}");
    assert_eq!(line["texts_total"], 300);
    assert_eq!(line["texts_bound"], 299);
    assert_eq!(line["texts_withheld"], 1);
    assert_eq!(db.counts(), before, "the reader wrote to the database");
    // The edited bytes are nowhere in the request; every text written is
    // the run's own.
    let comments = r.file(&stored.job, "inputs/comments.json");
    assert!(!String::from_utf8_lossy(&comments).contains("generated edit"));
    let parsed: Value = serde_json::from_slice(&comments).unwrap();
    let written: Vec<(i32, String)> = parsed
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["tid"].as_i64().unwrap() as i32,
                c["txt"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let expected: Vec<(i32, String)> = c
        .texts
        .iter()
        .filter(|(t, _)| *t != edited)
        .cloned()
        .collect();
    assert_eq!(written, expected);
    // The request names the file the reader wrote, by its digest.
    let request: Value =
        serde_json::from_slice(&r.file(&stored.job, "topic-compare-request.json")).unwrap();
    assert_eq!(request["comments"]["sha256"], sha(&comments).as_str());
}

#[test]
fn a_run_that_fell_back_has_its_tree_count_withheld_and_says_so() {
    let db = Db::new();
    let c = content();
    let mut spec = Spec::new(&c);
    let mut steps = spec.step_lines();
    let fallback = steps[1].replace("\"fallback\":false", "\"fallback\":true");
    assert_ne!(fallback, steps[1]);
    steps[1] = fallback;
    spec.steps = Some(steps);
    let fell_back = store(&db, &spec);
    let straight = store(&db, &Spec::new(&c));
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let request = |s: &Stored| -> Value {
        serde_json::from_slice(&r.file(&s.job, "topic-compare-request.json")).unwrap()
    };
    // The run's step line says 8 trees; its layers came from KMeans, so the
    // count is withheld with the word for a forest that made no layers.
    let line = r.run_line(&fell_back.job);
    assert_eq!(line["outcome"], "request", "{line}");
    assert_eq!(line["python_fell_back"], true);
    let made = request(&fell_back);
    assert_eq!(made["evoc_trees"], Value::Null);
    assert_eq!(made["evoc_trees_source"], Value::Null);
    assert_eq!(made["evoc_trees_missing"], "null");
    assert_eq!(made["python_fell_back"], true);
    assert_eq!(made["python_comments"], 300);
    // A run that did not fall back is as before: its count, no flag.
    assert_eq!(r.run_line(&straight.job)["python_fell_back"], false);
    let made = request(&straight);
    assert_eq!(made["evoc_trees"], 8);
    assert!(made.get("python_fell_back").is_none(), "{made}");
}

#[test]
fn a_run_whose_step_lines_say_both_keeps_the_fallback_unknown_and_withholds_its_trees() {
    let db = Db::new();
    let c = content();
    let mut spec = Spec::new(&c);
    let mut steps = spec.step_lines();
    // One attempt, two ok evoc lines: one says it did not fall back, the
    // other that it did.
    let fallback = steps[1].replace("\"fallback\":false", "\"fallback\":true");
    assert_ne!(fallback, steps[1]);
    steps.push(fallback);
    spec.steps = Some(steps);
    let disputed = store(&db, &spec);
    let before = db.counts();
    let r = read(&db, "1000");
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    let line = r.run_line(&disputed.job);
    assert_eq!(line["outcome"], "request", "{line}");
    assert_eq!(line["python_fell_back"], Value::Null, "{line}");
    let made: Value =
        serde_json::from_slice(&r.file(&disputed.job, "topic-compare-request.json")).unwrap();
    assert_eq!(made["evoc_trees"], Value::Null, "{made}");
    assert_eq!(made["evoc_trees_source"], Value::Null);
    assert_eq!(made["evoc_trees_missing"], "unreadable");
    assert!(made.get("python_fell_back").is_none(), "{made}");
    assert_eq!(made["python_comments"], 300);
    assert_eq!(db.counts(), before);
}
