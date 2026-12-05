//! Stored report reads beside participation and the actual derived workers.
//! This uses the first-contact load test's routes, cadence and latency rules.
//! All conversation data is generated; no production exports are needed.
use super::*;
use crate::delphi_topic_map::tests::{
    self as map, database_tests, migrated_database_tests::Migrated,
};
use numbers::votes::{StorageConvention, VoteChoice};
use polis_topic_map::{blocs_storage as blocs, report_numbers as numbers, worker};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

// Run alone, on an idle host, with --release --features db-tests and --test-threads=1.
// The request rate is open-loop; report 503s are counted, never retried.
const TEST: &str = "post_votes::tests::first_contact_load::report_blocs_load::stored_reports_and_workers_preserve_participation";
const CHILD: &str = "POLIS_REPORT_LOAD_CHILD";
const REPORT_ID: &str = "r0generatedloadtest";
const PEOPLE: i32 = 600;
const COMMENTS: i32 = 60;
const READ_PERIOD: Duration = Duration::from_millis(10);
const PHASE_ROUNDS: usize = 50;

fn generated(db: &Migrated) -> blocs::Inputs {
    let mut c = db.connect("postgres");
    c.batch_execute(&format!(
        "INSERT INTO users(uid) SELECT generate_series(2,{});
         INSERT INTO users(uid) VALUES(1001);
         SELECT setval(pg_get_serial_sequence('users','uid'),10000);
         INSERT INTO conversations(zid,owner,topic,is_active,modified) VALUES({},1001,'Generated public transport discussion',true,0);
         INSERT INTO zinvites(zid,zinvite) VALUES({},'2plain');
         INSERT INTO reports(report_id,zid) VALUES('{REPORT_ID}',{});",
        PEOPLE + 1, map::ZID, map::ZID, map::ZID
    )).unwrap();
    let mut tx = c.transaction().unwrap();
    for pid in 0..PEOPLE {
        tx.execute(
            "INSERT INTO participants(zid,pid,uid,nsli) VALUES($1,$2,$3,0)",
            &[&map::ZID, &pid, &(pid + 2)],
        )
        .unwrap();
    }
    for tid in 0..COMMENTS {
        let assigned: i32 = tx.query_one("INSERT INTO comments(zid,pid,uid,txt,mod,active,velocity) VALUES($1,0,2,$2,1,true,1) RETURNING tid", &[&map::ZID,&format!("Generated transport proposal {tid}: improve service in district {}",tid%6)]).unwrap().get(0);
        assert_eq!(assigned, tid);
    }
    let insert = tx
        .prepare("INSERT INTO votes(zid,pid,tid,vote,created) VALUES($1,$2,$3,$4,$5)")
        .unwrap();
    let mut votes = vec![];
    for pid in 0..PEOPLE {
        for tid in 0..COMMENTS {
            // Three quarters observed, with both shared and group-specific views.
            if (pid * 17 + tid * 13) % 4 == 0 {
                continue;
            }
            let choice = if tid == 0
                || (pid * 37 + tid * 11) % 100 < if tid % 3 == pid % 3 { 85 } else { 30 }
            {
                VoteChoice::Agree
            } else if (pid + tid) % 13 == 0 {
                VoteChoice::Pass
            } else {
                VoteChoice::Disagree
            };
            let stored = i16::try_from(StorageConvention::CURRENT.encode(choice)).unwrap();
            tx.execute(&insert, &[&map::ZID, &pid, &tid, &stored, &1_000_000_i64])
                .unwrap();
            votes.push(blocs::SparseVote {
                person: pid,
                statement: tid,
                choice,
            });
        }
    }
    let groups: Vec<_> = (0..3)
        .map(|g| json!({"id":g,"members":PEOPLE/3,"representative":[]}))
        .collect();
    let math = json!({"base-clusters":{"id":[0,1,2],"members":(0..3).map(|g|(0..PEOPLE).filter(|p|p%3==g).collect::<Vec<_>>()).collect::<Vec<_>>()},"group-clusters":(0..3).map(|g|json!({"id":g,"members":[g]})).collect::<Vec<_>>(),"repness":{"0":[],"1":[],"2":[]}});
    tx.execute("INSERT INTO math_main(zid,math_env,math_tick,data,last_vote_timestamp) VALUES($1,'test',7,$2,1000000)",&[&map::ZID,&math]).unwrap();
    tx.execute(
        "INSERT INTO math_bidtopid(zid,math_env,math_tick,data) VALUES($1,'test',7,$2)",
        &[
            &map::ZID,
            &json!({"bidToPid":math["base-clusters"]["members"]}),
        ],
    )
    .unwrap();
    tx.commit().unwrap();
    let map_wire = map::document(COMMENTS as usize, "j");
    let family = database_tests::map_family(map::ZID, &database_tests::stored(map_wire));
    let source = db.writer_families(
        "delphi",
        json!({"selection":"participant_visible/1"}),
        &[("Delphi_TopicMapDocument", &family)],
    );
    let map_value: Value =
        serde_json::from_str(&map::document(COMMENTS as usize, &source)).unwrap();
    let mut comments = vec![];
    for tid in 0..COMMENTS {
        let mut counts = [numbers::contract::Votes::default(); 3];
        for vote in votes.iter().filter(|v| v.statement == tid) {
            let count = &mut counts[(vote.person % 3) as usize];
            match vote.choice {
                VoteChoice::Agree => count.agree += 1,
                VoteChoice::Disagree => count.disagree += 1,
                VoteChoice::Pass => count.pass += 1,
            }
        }
        comments.push(json!({"id":tid,"text":format!("Generated transport proposal {tid}: improve service in district {}",tid%6),"votes":{"agree":counts.iter().map(|v|v.agree).sum::<u32>(),"disagree":counts.iter().map(|v|v.disagree).sum::<u32>(),"pass":counts.iter().map(|v|v.pass).sum::<u32>()},"important":0,"groups":counts}));
    }
    let report: numbers::contract::Inputs = serde_json::from_value(json!({
        "run":{"job_id":source,"created_at":null,"selection":"participant_visible/1","topic_model":null},
        "read_at_ms":2_000_000,"math":{"env":"test","tick":7},
        "freshness":{"vote_count":votes.len(),"comment_count":COMMENTS,"newest_vote_created_ms":1_000_000},
        "conversation":{"title":"Generated public transport discussion","participants":PEOPLE,"comments":{"submitted":COMMENTS,"moderated_out":0,"waiting":0},"first_vote_ms":1_000_000,"last_vote_ms":1_000_000},
        "groups":groups,"comments":comments,
        "topics":(0..6).map(|g|json!({"level":0,"cluster":g,"name":format!("Transport topic {g}"),"comments":(0..COMMENTS).filter(|t|t%6==g).collect::<Vec<_>>()})).collect::<Vec<_>>()
    })).unwrap();
    // A known unanimously agreed statement catches a sign inversion in storage.
    let agree = i16::try_from(StorageConvention::CURRENT.encode(VoteChoice::Agree)).unwrap();
    let stored: i64 = c
        .query_one(
            "SELECT count(*) FROM votes WHERE zid=$1 AND tid=0 AND vote=$2",
            &[&map::ZID, &agree],
        )
        .unwrap()
        .get(0);
    assert_eq!(stored, 450);
    assert_eq!(report.comments[0].votes.agree, 450);
    let embeddings = report
        .comments
        .iter()
        .map(|c| {
            let mut vector = vec![0.0; 66];
            vector[(c.id % 6) as usize] = 0.8;
            vector[6 + c.id as usize] = 0.6;
            blocs::Embedding {
                id: c.id,
                text_sha256: format!("{:x}", Sha256::digest(c.text.as_bytes())),
                vector,
            }
        })
        .collect();
    blocs::Inputs {
        report,
        source: blocs::Source {
            env: "test".into(),
            conversation_id: map::ZID,
            artifact_id: uuid::Uuid::new_v4().to_string(),
            batch_id: uuid::Uuid::new_v4().to_string(),
            scope: "delphi".into(),
            selection: Some("participant_visible/1".into()),
            map_sha256: format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&map_value).unwrap())
            ),
            map: map_value,
            embedding_receipt: json!({"sha256":"a".repeat(64)}),
        },
        embeddings,
        votes,
        people: (0..PEOPLE).collect(),
        membership: (0..PEOPLE).map(|p| (p, (p % 3) as usize)).collect(),
        math_geometry: math,
        rule_version: "1".into(),
    }
}

fn admit(c: &mut Client, inputs: &blocs::Inputs, is_blocs: bool) {
    let mut spec = if is_blocs {
        blocs::specification("test", map::ZID, inputs)
    } else {
        numbers::specification("test", map::ZID, &inputs.report)
    }
    .unwrap();
    let atom = spec["atom"]
        .as_object_mut()
        .unwrap()
        .remove("wire")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    let function = if is_blocs {
        "pd_blocs_admit"
    } else {
        "pd_topic_report_admit"
    };
    let code = if is_blocs {
        blocs::code_digest()
    } else {
        numbers::code_digest()
    };
    let result: Value = c
        .query_one(
            &format!("SELECT {function}($1,$2,$3::text::uuid,$4,$5,$6,$7)"),
            &[
                &"test",
                &spec["key"].as_str().unwrap(),
                &inputs.report.run.job_id,
                &map::ZID,
                &spec,
                &atom,
                &code,
            ],
        )
        .unwrap()
        .get(0);
    assert_eq!(result["outcome"], "enqueued", "{result}");
}

fn worker(dsn: String) -> worker::Worker {
    let get = move |name: &str| match name {
        "QUEUE_DATABASE_URL" => Some(dsn.clone()),
        "POLIS_JOBS_TRANSPORT" => Some("loopback".into()),
        _ => None,
    };
    worker::Worker::new(worker::Config {
        env: "test".into(),
        connector: Arc::new(worker::connector(&get).unwrap()),
        reader: Box::new(move |deadline| {
            worker::connector(&get)
                .unwrap()
                .connect_bounded(deadline, Duration::from_secs(30))
                .map_err(|e| e.to_string())
        }),
        lease_seconds: 60,
        bounds: worker::Bounds::default(),
    })
    .unwrap()
}
fn pass(w: &mut worker::Worker) {
    let result = w.pass().unwrap();
    assert!(
        matches!(result,worker::Pass::Stored {ref finalize,..} if finalize=="succeeded"),
        "{result:?}"
    );
}

#[test]
fn stored_reports_and_workers_preserve_participation() {
    if let Ok(dir) = std::env::var(CHILD) {
        run(std::path::Path::new(&dir));
        return;
    }
    let _participation_lock = super::database::exclusive_fixture_lock();
    let db = Migrated::new();
    let inputs = generated(&db);
    for is_blocs in [false, true] {
        admit(&mut db.connect(&db.writer), &inputs, is_blocs);
        pass(&mut worker(db.url(&db.writer)));
    }
    let dir = std::env::temp_dir().join(format!("report-blocs-load-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    for (name, bytes) in [
        ("private.pem", rsa.private_key_to_pem().unwrap()),
        ("public.pem", rsa.public_key_to_pem().unwrap()),
        ("dsn", db.url("postgres").into_bytes()),
        ("worker-dsn", db.url(&db.writer).into_bytes()),
        ("inputs", serde_json::to_vec(&inputs).unwrap()),
    ] {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
        .env_clear()
        .env(CHILD, &dir)
        .env("POLIS_API_POST_COMMENTS", "1")
        .env("SHOULD_USE_TRANSLATION_API", "false")
        .env("POLIS_API_POST_COMMENTS_DATABASE_URL", db.url("postgres"))
        .env("POLIS_API_DB_TRANSPORT", "loopback")
        .env(
            "POLIS_API_PARTICIPANT_PUBLIC_KEY_FILE",
            dir.join("public.pem"),
        )
        .env("POLIS_JWT_ISSUER", "fixture")
        .env("POLIS_JWT_AUDIENCE", "fixture")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    println!("{}", String::from_utf8_lossy(&result.stdout));
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn stored_body(index: usize, body: &str) {
    let value: Value = serde_json::from_str(body).unwrap();
    assert!(value["version"].as_str().is_some_and(|s| s.len() == 64));
    if index == 0 {
        assert_eq!(value["schema"], "polis-topic-report/1");
        assert_eq!(
            value["comments"].as_array().unwrap().len(),
            COMMENTS as usize
        );
    } else {
        assert_eq!(value["schema"], "polis-blocs/1");
        assert_eq!(value["counts"]["conversation_people"], PEOPLE);
        assert_eq!(value["counts"]["latest_pairs"], 27000);
    }
}

fn stats(label: &str, answers: &[Answer], seconds: f64) {
    let mut statuses = std::collections::BTreeMap::new();
    for a in answers {
        *statuses.entry(a.status).or_insert(0usize) += 1;
    }
    if let Some(a) = answers.iter().find(|a| !answered(a)) {
        println!(
            "REPORT_LOAD {}",
            json!({"kind":label,"first_error_status":a.status,"dispatch":a.dispatch,"body":a.body})
        );
    }
    println!(
        "REPORT_LOAD {}",
        json!({"kind":label,"count":answers.len(),"statuses":statuses,"errors":answers.iter().filter(|a|!answered(a)).count(),"rps":answers.len() as f64/seconds,"answered_rps":answers.iter().filter(|a|answered(a)).count() as f64/seconds,"p50_ms":percentile(answers,50).as_secs_f64()*1000.0,"p95_ms":percentile(answers,95).as_secs_f64()*1000.0,"p99_ms":percentile(answers,99).as_secs_f64()*1000.0,"max_ms":slowest_ms(answers)})
    );
}

fn run(dir: &std::path::Path) {
    let file = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    let stage = Stage {
        _db: None,
        config: file("dsn").parse().unwrap(),
        private: file("private.pem"),
        public: file("public.pem"),
    };
    let inputs: blocs::Inputs = serde_json::from_str(&file("inputs")).unwrap();
    let rt = runtime();
    let mut app = app_with(&stage, &rt, true);
    let a = Arc::get_mut(&mut app).unwrap();
    a.delphi_topic_report_db = Some(db::Pool::new(
        Connector::Plain(Box::new(stage.config.clone())),
        crate::delphi_topic_report::pool_limits(),
    ));
    a.delphi_blocs_db = Some(db::Pool::new(
        Connector::Plain(Box::new(stage.config.clone())),
        crate::delphi_blocs::pool_limits(),
    ));
    a.delphi_topic_report_env = "test".into();
    a.delphi_blocs_env = "test".into();
    let paths = [
        format!("/api/v3/delphi/topicReport?report_id={REPORT_ID}"),
        format!("/api/v3/delphi/blocs?report_id={REPORT_ID}"),
    ];
    for (index, path) in paths.iter().enumerate() {
        let response = rt.block_on(send(app.clone(), map::get(path)));
        assert!(answered(&response), "{}", response.body);
        stored_body(index, &response.body);
        let body: Value = serde_json::from_str(&response.body).unwrap();
        assert!(
            body["version"].as_str().is_some_and(|s| s.len() == 64),
            "{body}"
        );
        if index == 0 {
            assert_eq!(
                body["comments"].as_array().unwrap().len(),
                COMMENTS as usize
            );
        } else {
            assert_eq!(body["counts"]["conversation_people"], PEOPLE);
        }
        println!(
            "REPORT_LOAD {}",
            json!({"stored_route":index,"bytes":response.body.len(),"version":body["version"]})
        );
    }
    let writer = app.post_votes.as_ref().unwrap();
    let mut pools = vec![
        ("vote append", writer.pool.clone()),
        ("vote admission", writer.reads.clone()),
        ("vote notifications", writer.background.pool.clone()),
        ("next comment", app.next_comment_db.clone().unwrap()),
        ("comment list", app.comments_db.clone().unwrap()),
        ("comment count", app.comments_count_db.clone().unwrap()),
    ];
    for (name, pool) in [
        "comment insert",
        "comment admission",
        "comment notifications",
    ]
    .into_iter()
    .zip(app.post_comments.as_ref().unwrap().startup_pools())
    {
        pools.push((name, pool.clone()));
    }
    let snapshots = || {
        pools
            .iter()
            .map(|(_, p)| p.evidence.snapshot())
            .collect::<Vec<_>>()
    };
    let members = [member_token(&stage, 2, 0), member_token(&stage, 3, 1)];
    let phase = |name: &str| {
        let start = Instant::now();
        let mut rounds = vec![];
        let mut cadence = Cadence {
            overruns: 0,
            longest: Duration::ZERO,
        };
        for round in 0..PHASE_ROUNDS {
            let due = start + ROUND_PERIOD * round as u32;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            let began = Instant::now();
            // Alternate a stored choice every round: repeated identical votes
            // are idempotent receipts and would not exercise appending votes.
            let ballots = (0..MEMBER_VOTES)
                .map(|i| {
                    let mut request = ballot((i % 3) as i32, Some(&members[i % 2]));
                    let mut body: Value = serde_json::from_slice(&request.body).unwrap();
                    body["vote"] = json!(if round % 2 == 0 {
                        crate::votes::WIRE_DISAGREE
                    } else {
                        crate::votes::WIRE_AGREE
                    });
                    request.body = serde_json::to_vec(&body).unwrap();
                    request
                })
                .collect();
            let answers = participation_with_votes(
                &rt,
                &app,
                &members,
                ballots,
                0,
                &format!("{name} {round}"),
            );
            cadence.longest = cadence.longest.max(began.elapsed());
            if Instant::now() > due + ROUND_PERIOD {
                cadence.overruns += 1;
            }
            rounds.push(answers);
        }
        for (i, kind_name) in KINDS.iter().enumerate() {
            stats(
                &format!("{name} {kind_name}"),
                &kind(&rounds, i),
                start.elapsed().as_secs_f64(),
            );
        }
        (rounds, cadence)
    };
    // Warm every participation route identically before the measured control.
    participation(&rt, &app, &members, 0, "warmup");
    let before = stage
        .connect()
        .query_one("SELECT count(*) FROM votes WHERE zid=$1", &[&map::ZID])
        .unwrap()
        .get::<_, i64>(0);
    let comments_before = stage
        .connect()
        .query_one("SELECT count(*) FROM comments WHERE zid=$1", &[&map::ZID])
        .unwrap()
        .get::<_, i64>(0);
    let (idle, idle_cadence) = phase("idle");
    let pool_before = snapshots();
    let stop = Arc::new(AtomicBool::new(false));
    let (ready, waiting) = std::sync::mpsc::channel();
    let go = Arc::new(std::sync::Barrier::new(3));
    let jobs:Vec<_>=(0..2).map(|index| {
        let (stop,ready,go)=(stop.clone(),ready.clone(),go.clone());
        let mut inputs=inputs.clone(); let dsn=file("worker-dsn");
        std::thread::spawn(move || {
            let config: postgres::Config = dsn.parse().unwrap();
            let mut w=worker(dsn);
            w.before_calculation=Some(Box::new(move || {ready.send(()).unwrap();go.wait();}));
            let start=Instant::now(); let mut count=0;
            while !stop.load(Ordering::Relaxed) {
                inputs.report.read_at_ms+=1+index as u64;
                admit(&mut config.connect(postgres::NoTls).unwrap(),&inputs,index==1);
                pass(&mut w); count+=1;
            }
            println!("REPORT_LOAD {}",json!({"worker":index,"jobs_completed":count,"elapsed_ms":start.elapsed().as_millis()}));
            count
        })
    }).collect();
    drop(ready);
    for _ in 0..2 {
        waiting
            .recv_timeout(Duration::from_secs(60))
            .expect("both workers reached calculation");
    }
    let held: i64 = stage.connect().query_one(
        "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database() AND state LIKE 'idle in transaction%'", &[]
    ).unwrap().get(0);
    println!(
        "REPORT_LOAD {}",
        json!({"workers_ready":2,"held_transactions":held})
    );
    assert_eq!(
        held, 0,
        "workers must release their snapshots before calculation"
    );
    // Both actual workers have read and released their input connections.
    // Release both computations only when all report clients are ready too.
    let clients: Vec<_> = paths
        .into_iter()
        .enumerate()
        .map(|(index, path)| {
            let (app, stop) = (app.clone(), stop.clone());
            rt.spawn(async move {
                let started = Instant::now();
                let mut interval = tokio::time::interval(READ_PERIOD);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let mut tasks = tokio::task::JoinSet::new();
                while !stop.load(Ordering::Relaxed) {
                    interval.tick().await;
                    let (app, path) = (app.clone(), path.clone());
                    tasks.spawn(async move { send(app, map::get(&path)).await });
                }
                let mut answers = vec![];
                while let Some(answer) = tasks.join_next().await {
                    answers.push(answer.unwrap());
                }
                let elapsed = started.elapsed();
                stats(
                    &format!("loaded report route {index}"),
                    &answers,
                    elapsed.as_secs_f64(),
                );
                let successes = answers.iter().filter(|a| answered(a)).count();
                let mut valid = 0;
                for a in &answers {
                    if answered(a) {
                        let value: Value = serde_json::from_str(&a.body).unwrap();
                        if value["version"].as_str().is_some_and(|s| s.len() == 64) {
                            stored_body(index, &a.body);
                            valid += 1;
                        }
                    }
                }
                (answers, successes, valid, elapsed)
            })
        })
        .collect();
    go.wait();
    let (loaded, loaded_cadence) = phase("loaded");
    let pool_after = snapshots();
    stop.store(true, Ordering::Relaxed);
    for job in jobs {
        assert!(job.join().unwrap() > 0);
    }
    let reads: Vec<_> = rt.block_on(async {
        let mut v = vec![];
        for client in clients {
            v.push(client.await.unwrap());
        }
        v
    });
    // Print all evidence before checking, including failed participation.
    let (failures, strict) = latency_failures(
        "report load",
        (&idle, idle_cadence),
        (&loaded, loaded_cadence),
    );
    let after = stage
        .connect()
        .query_one("SELECT count(*) FROM votes WHERE zid=$1", &[&map::ZID])
        .unwrap()
        .get::<_, i64>(0);
    let comments_after = stage
        .connect()
        .query_one("SELECT count(*) FROM comments WHERE zid=$1", &[&map::ZID])
        .unwrap()
        .get::<_, i64>(0);
    println!(
        "REPORT_LOAD {}",
        json!({"people":PEOPLE,"comments":COMMENTS,"seed_votes":inputs.votes.len(),"stored_votes_added":after-before,"stored_comments_added":comments_after-comments_before,"idle_overruns":idle_cadence.overruns,"loaded_overruns":loaded_cadence.overruns})
    );
    for (((name, _), before), after) in pools.iter().zip(pool_before).zip(pool_after) {
        println!(
            "REPORT_LOAD {}",
            json!({"pool":name,"before":before,"after":after})
        );
        assert_eq!(
            after[2] - before[2],
            0,
            "{name}: acquire timed out under report load"
        );
    }
    // Check participation before report throughput: shedding a report is not
    // interchangeable with a lost write or a delayed next-comment request.
    for rounds in [&idle, &loaded] {
        for (i, name) in KINDS.iter().enumerate() {
            assert!(
                kind(rounds, i).iter().all(answered),
                "participation errors in {name}"
            );
        }
        for vote in kind(rounds, 0) {
            let value: Value = serde_json::from_str(&vote.body).unwrap();
            assert_eq!(
                value["vote"]["replayed"], false,
                "every measured vote must write"
            );
        }
    }
    assert_eq!(
        after - before,
        (PHASE_ROUNDS * 2 * MEMBER_VOTES) as i64,
        "every vote stored"
    );
    assert_eq!(
        comments_after - comments_before,
        (PHASE_ROUNDS * 2 * COMMENT_WRITES) as i64,
        "every comment stored"
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert!(strict.is_empty(), "{strict:?}");
    assert_eq!(idle_cadence.overruns, 0);
    assert_eq!(loaded_cadence.overruns, 0);
    for (answers, successes, valid, elapsed) in reads {
        assert_eq!(
            successes, valid,
            "a successful read was not a stored document"
        );
        assert!(
            successes as f64 / elapsed.as_secs_f64() >= 50.0,
            "fewer than 50 stored documents per second"
        );
        assert!(
            answers.iter().all(|a| a.status == 200 || a.status == 503),
            "unexpected report error"
        );
    }
}
