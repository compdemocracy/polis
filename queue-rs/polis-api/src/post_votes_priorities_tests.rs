use super::*;

#[test]
fn populated_priorities_admit_three_votes_and_another_conversation() {
    populated_priorities("jsonb");
}

/// The same with `math_main.data` as json, the type installations older than
/// the migrations have.
#[test]
fn populated_priorities_admit_three_votes_on_a_json_math_column() {
    populated_priorities("json");
}

fn populated_priorities(column_type: &str) {
    let db =
        Database::exclusive(&format!("priority_capacity_{column_type}")).math_data(column_type);
    let (mut app, _) = setup(&db);
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
    Arc::get_mut(&mut app)
        .unwrap()
        .post_votes
        .as_mut()
        .unwrap()
        .verifier =
        participant::Verifier::new(&rsa.public_key_to_pem().unwrap(), "fixture", "fixture")
            .unwrap();
    db.connect().batch_execute("INSERT INTO users(uid) VALUES(2),(3),(4),(5);
        INSERT INTO conversations(zid,is_active,modified) VALUES(2,true,0);
        INSERT INTO zinvites(zid,zinvite) VALUES(2,'3fixture');
        ALTER TABLE participants DISABLE TRIGGER USER;
        INSERT INTO participants(zid,pid,uid,nsli) VALUES(1,1,2,0),(1,2,3,0),(1,3,4,0),(2,0,5,0);
        ALTER TABLE participants ENABLE TRIGGER USER;
        ALTER TABLE comments DISABLE TRIGGER USER;
        INSERT INTO comments(zid,tid,pid,uid,txt,lang,created)
        SELECT 1,t,0,1,'Generated statement '||t,'en',1700000000000+t FROM generate_series(0,20000) t;
        INSERT INTO comments(zid,tid,pid,uid,txt,lang,created) VALUES(2,0,0,5,'Other conversation','en',10);
        ALTER TABLE comments ENABLE TRIGGER USER;
        INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,data)
        SELECT 1,'test',0,0,jsonb_build_object('comment-priorities',jsonb_object_agg(t::text,1.25)) FROM generate_series(0,19999) t;
        ANALYZE comments; ANALYZE participants;").unwrap();
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let request = |uid: i32, pid: i32, cid: &str, tid: i32| {
        let token = encode(&Header::new(Algorithm::RS256), &json!({
            "uid":uid,"pid":pid,"conversation_id":cid,"sub":format!("anon:{uid}"),
            "iss":"fixture","aud":"fixture","exp":now+3600,"iat":now,"anonymous_participant":true
        }), &key).unwrap();
        let mut r = req(
            &json!({"conversation_id":cid,"tid":tid,"vote":VoteChoice::Agree.wire()}).to_string(),
        );
        r.headers = Headers::from_raw([
            ("host", "localhost"),
            ("content-type", "application/json"),
            ("x-forwarded-proto", "https"),
            ("authorization", &format!("Bearer {token}")),
        ]);
        r
    };
    let requests = (2..=4)
        .map(|uid| request(uid, uid - 1, "2fixture", 20000))
        .collect::<Vec<_>>();
    runtime().block_on(async {
        use std::{future::Future, time::Instant};
        let mut pending = Vec::new();
        let mut observations = Vec::new();
        for r in requests {
            let app = app.clone();
            let observation = DispatchObservation::default();
            observations.push(observation.clone());
            pending.push(tokio::spawn(async move {
                let mut call = Box::pin(route::handle(app, r));
                std::future::poll_fn(|cx| observing_dispatch(&observation, || call.as_mut().poll(cx))).await
            }));
        }
        let overlapping = || observations.iter().filter(|o| {
            let o = o.lock().unwrap();
            o.receipt.as_ref().is_some_and(|r| r.lock().unwrap().is_some()) && !o.finished
        }).count();
        wait_for("two committed follow-ons or refused leaders", || overlapping() >= 2 || pending.iter().all(|p|p.is_finished())).await;
        let active = overlapping();
        let fourth_observation = DispatchObservation::default();
        let mut fourth = Box::pin(route::handle(app.clone(), request(5,0,"3fixture",0)));
        let start = Instant::now();
        let mut admission = None;
        let fourth = std::future::poll_fn(|cx| {
            let result = observing_dispatch(&fourth_observation, || fourth.as_mut().poll(cx));
            if fourth_observation.lock().unwrap().created && admission.is_none() { admission = Some(start.elapsed()); }
            result
        }).await;
        let mut statuses = Vec::new();
        for task in pending { statuses.push(task.await.unwrap().status); }
        wait_for_idle(app.post_votes.as_ref().unwrap()).await;
        let evidence = app.post_votes.as_ref().unwrap().reads.evidence.snapshot();
        eprintln!("populated priorities: statuses={statuses:?} reads={evidence:?} follow_ons={active} fourth={} admission={admission:?}", fourth.status);
        assert_eq!(statuses, vec![200,200,200], "all populated-priority votes must be admitted and stored");
        assert!(active >= 2, "fourth request must overlap two committed follow-ons");
        assert_eq!(fourth.status,200);
        assert!(admission.unwrap() < ADMISSION_DEADLINE);
    });
    let mut c = db.connect();
    assert_eq!(
        c.query_one("SELECT count(*) FROM votes", &[])
            .unwrap()
            .get::<_, i64>(0),
        4
    );
    assert_eq!(
        c.query_one("SELECT count(*) FROM votes_latest_unique", &[])
            .unwrap()
            .get::<_, i64>(0),
        4
    );
    for (zid, pid) in [(1, 1), (1, 2), (1, 3), (2, 0)] {
        let row = c
            .query_one(
                "SELECT vote FROM votes WHERE zid=$1 AND pid=$2",
                &[&zid, &pid],
            )
            .unwrap();
        assert_eq!(
            i32::from(row.get::<_, i16>(0)),
            contract::stored_vote(VoteChoice::Agree)
        );
    }
}

#[cfg(feature = "db-tests")]
#[test]
fn generation_reads_revalidate_without_reparsing_and_isolate_conversations() {
    generation_reads("jsonb");
}

#[cfg(feature = "db-tests")]
#[test]
fn generation_reads_revalidate_and_isolate_on_a_json_math_column() {
    generation_reads("json");
}

#[cfg(feature = "db-tests")]
fn generation_reads(column_type: &str) {
    use crate::post_votes::writer_priorities::Cache;
    let db = Database::new(&format!("priority_generations_{column_type}")).math_data(column_type);
    let mut c = db.connect();
    c.batch_execute("INSERT INTO conversations(zid,is_active,modified) VALUES(1,true,0),(2,true,0); INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,data)
            VALUES(1,'test',0,0,'{\"comment-priorities\":{\"0\":2}}'),(2,'test',0,0,'{\"comment-priorities\":{\"0\":3}}');").unwrap();
    let cache = Arc::new(Cache::default());
    let first = cache
        .snapshot(&mut c, 1, "test")
        .unwrap()
        .validate()
        .unwrap();
    let same = cache
        .snapshot(&mut c, 1, "test")
        .unwrap()
        .validate()
        .unwrap();
    assert!(Arc::ptr_eq(&first, &same));
    assert_eq!(first.select(&[0], 0.5).unwrap().1, 1.0);
    assert_eq!(
        cache
            .snapshot(&mut c, 2, "test")
            .unwrap()
            .validate()
            .unwrap()
            .select(&[0], 0.5)
            .unwrap()
            .1,
        1.5
    );
    c.batch_execute(
        "UPDATE math_main SET math_tick=1,data='{\"comment-priorities\":{\"0\":4}}' WHERE zid=1",
    )
    .unwrap();
    let next = cache
        .snapshot(&mut c, 1, "test")
        .unwrap()
        .validate()
        .unwrap();
    assert!(!Arc::ptr_eq(&first, &next));
    assert_eq!(next.select(&[0], 0.5).unwrap().1, 2.0);
    c.batch_execute("UPDATE math_main SET math_tick=-1 WHERE zid=1")
        .unwrap();
    assert_eq!(
        cache
            .snapshot(&mut c, 1, "test")
            .unwrap()
            .validate()
            .unwrap()
            .select(&[0], 0.5)
            .unwrap()
            .1,
        0.5
    );
}

#[cfg(not(debug_assertions))]
fn sustained_fixture(c: &mut Client, size: i32, participants: usize) {
    let last_priority = size.saturating_sub(1);
    c.batch_execute(&format!(
        "ALTER TABLE comments DISABLE TRIGGER USER;
        INSERT INTO comments(zid,tid,pid,uid,txt,lang,created)
        SELECT 1,t,0,1,'Generated statement ' || t,'en',1700000000000+t
        FROM generate_series(0,{size}) t ORDER BY t;
        ALTER TABLE comments ENABLE TRIGGER USER;
        INSERT INTO users(uid) SELECT u FROM generate_series(2,{n}) u;
        ALTER TABLE participants DISABLE TRIGGER USER;
        INSERT INTO participants(zid,pid,uid,nsli) SELECT 1,u-1,u,0 FROM generate_series(2,{n}) u;
        ALTER TABLE participants ENABLE TRIGGER USER;
        INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,data)
        SELECT 1,'test',0,0,jsonb_build_object('comment-priorities',jsonb_object_agg(t::text,0.5+(t%101)::double precision/107)) FROM generate_series(0,{last_priority}) t;
        ANALYZE comments; ANALYZE participants; ANALYZE users;",
        n = participants + 1
    ))
    .unwrap();
}

// Throughput is measured with optimized selection, as in the deployed binary.
// The local/hosted check entry point runs this release-only test explicitly.
#[cfg(not(debug_assertions))]
#[test]
fn sustained_votes_keep_delivering_next_statements_above_lane_capacity() {
    sustained_votes(Series::Ordinary);
}

// Run the test executable alone in the writer's cgroup, after compilation.
// The ordinary release check still runs its original series on every host.
#[cfg(not(debug_assertions))]
#[test]
#[ignore = "requires a dedicated Linux host with the writer CPU and memory limits"]
fn sustained_votes_keep_delivering_with_a_refreshing_paired_loader() {
    let membership = std::fs::read_to_string("/proc/self/cgroup").unwrap();
    let path = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .unwrap();
    let group = std::path::Path::new("/sys/fs/cgroup").join(path);
    let cpu = std::fs::read_to_string(group.join("cpu.max")).unwrap();
    let limits = cpu
        .split_whitespace()
        .map(|s| s.parse::<u64>().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(limits[0] * 4, limits[1]);
    let memory = std::fs::read_to_string(group.join("memory.max")).unwrap();
    assert_eq!(memory.trim().parse::<u64>().unwrap(), 256 * 1024 * 1024);
    sustained_votes(Series::Baseline);
    sustained_votes(Series::Paired);
    sustained_votes(Series::Stored);
}

#[cfg(not(debug_assertions))]
enum Series {
    Ordinary,
    Baseline,
    Paired,
    Stored,
}

#[cfg(not(debug_assertions))]
fn sustained_votes(series: Series) {
    use crate::routing_weights::start::pair_tests::sustained::Publication;
    // Judge the queue by this run's own full selections, not a machine's
    // absolute speed. At least 80% must reach their waiting participant in
    // each steady-state arrival cohort; selecting nothing cannot pass.
    let size: i32 = 20_000;
    let rate = 80.0;
    let seconds = 8.0;
    let total = 640;
    let db = Database::exclusive("sustained_follow_on");
    let (mut app, _) = setup(&db);
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
    Arc::get_mut(&mut app)
        .unwrap()
        .post_votes
        .as_mut()
        .unwrap()
        .verifier =
        participant::Verifier::new(&rsa.public_key_to_pem().unwrap(), "fixture", "fixture")
            .unwrap();
    sustained_fixture(&mut db.connect(), size, total);
    if !matches!(series, Series::Ordinary) {
        let state = Arc::get_mut(&mut app).unwrap();
        state.pca = crate::pca::Pca::with_budget(
            Arc::clone(&state.db),
            state.math_env.clone(),
            300,
            1024 * 1024,
        );
        state.post_votes.as_mut().unwrap().priorities =
            Arc::new(writer_priorities::Cache::with_max_bytes(64 * 1024 * 1024));
    }
    let paired = matches!(series, Series::Paired);
    let publication = match series {
        Series::Paired => Some(Publication::start(size as u32)),
        Series::Stored => Some(Publication::start_stored(&mut db.connect())),
        _ => None,
    };
    let publication = publication.map(|(database, publication, scores)| {
        Arc::get_mut(&mut app).unwrap().post_votes_stored_weights = Some(scores);
        (database, publication)
    });
    let (_database, publisher) = publication.unzip();
    if matches!(series, Series::Stored) {
        println!("SUSTAINED_STORED_LOADER true");
    } else if !matches!(series, Series::Ordinary) {
        println!("SUSTAINED_PAIRED_LOADER {paired}");
    }
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let tokens: Vec<String> = (2..=(total as i32 + 1))
        .map(|uid| {
            encode(
                &Header::new(Algorithm::RS256),
                &json!({"uid":uid,"pid":uid-1,"conversation_id":"2fixture","sub":format!("anon:{uid}"),
                    "iss":"fixture","aud":"fixture","exp":now+3600,"iat":now,"anonymous_participant":true}),
                &key,
            )
            .unwrap()
        })
        .collect();
    runtime().block_on(async {
        let writer = app.post_votes.as_ref().unwrap();
        let cache = writer.priorities.clone();
        let snap = writer
            .reads
            .with({
                let cache = cache.clone();
                move |c| cache.snapshot(c, 1, "test")
            })
            .await
            .unwrap();
        let _lease = tokio::task::spawn_blocking(move || snap.validate())
            .await
            .unwrap()
            .unwrap();
        let updates = publisher.map(|mut p| std::thread::spawn(move || p.refresh()));
        let start = tokio::time::Instant::now();
        let mut tasks = Vec::new();
        for (id, token) in tokens.iter().enumerate() {
            let at = start + Duration::from_secs_f64(id as f64 / rate);
            tokio::time::sleep_until(at).await;
            let mut r = req(
                &json!({"conversation_id":"2fixture","tid":size,"vote":VoteChoice::Agree.wire()})
                    .to_string(),
            );
            r.headers = Headers::from_raw([
                ("host", "localhost"),
                ("content-type", "application/json"),
                ("x-forwarded-proto", "https"),
                ("authorization", &format!("Bearer {token}")),
            ]);
            let app = app.clone();
            let second = (id as f64 / rate) as usize;
            tasks.push(tokio::spawn(async move {
                let sent = std::time::Instant::now();
                use std::future::Future;
                let observation = DispatchObservation::default();
                let mut call = Box::pin(route::handle(app, r));
                let out = std::future::poll_fn(|cx| observing_dispatch(&observation, || call.as_mut().poll(cx))).await;
                (second, out, sent.elapsed().as_secs_f64() * 1000.0, observation)
            }));
        }
        let mut rows = std::collections::BTreeMap::<usize, [usize; 5]>::new();
        let mut late = Vec::new();
        let mut observations = Vec::new();
        for task in tasks {
            let (second, out, ms, observation) = task.await.unwrap();
            observations.push((second, observation));
            let row = rows.entry(second).or_default();
            match out.status {
                200 => match accepted_body(&out).follow_on.next_comment {
                    FollowOnState::Complete => {
                        assert!(accepted_body(&out).next_comment.is_some());
                        row[0] += 1;
                    },
                    FollowOnState::Degraded => row[1] += 1,
                    _ => row[2] += 1,
                },
                502 => row[3] += 1,
                _ => row[4] += 1,
            }
            late.push(ms);
        }
        let finished_at = start.elapsed().as_secs_f64();
        wait_for("rate drained", || IN_FLIGHT.load(Ordering::SeqCst) == 0).await;
        let drained_at = start.elapsed().as_secs_f64();
        late.sort_by(f64::total_cmp);
        let mut selections = std::collections::BTreeMap::<usize, usize>::new();
        for (second, observation) in observations {
            *selections.entry(second).or_default() += usize::from(observation.lock().unwrap().selection_started);
        }
        let per_second: Vec<_> = rows
            .iter()
            .map(|(s, r)| json!({"second": s, "complete": r[0], "full_selections": selections[s], "degraded": r[1], "absent": r[2], "handed_back": r[3], "other": r[4]}))
            .collect();
        let sum = |i: usize| rows.values().map(|r| r[i]).sum::<usize>();
        if let Some(scores) = &app.post_votes_stored_weights {
            let stats = if paired {
                scores.pair_stats().unwrap()
            } else {
                scores.stored_stats().unwrap()
            };
            assert!(stats.installs.load(Ordering::Relaxed) > 1, "no refresh during votes");
            assert_eq!(stats.failures.load(Ordering::Relaxed), 0);
            let health = crate::routing_weights::replies::POST.health(scores);
            let counts: serde_json::Value = serde_json::from_str(&js::stringify(&health)).unwrap();
            println!("SUSTAINED_LOADER {counts}");
            if paired {
                assert!(counts["paired"].as_u64().unwrap() > 0, "no completed paired reply");
            } else {
                let returned = counts["stored"].as_u64().unwrap();
                assert!(returned > 0, "no completed stored reply");
                assert!(returned <= sum(0) as u64, "counted an unfinished stored reply");
                assert!(returned * 5 >= sum(0) as u64 * 4,
                    "only {returned} of {} completed replies used stored weights", sum(0));
            }
            scores.stop();
            updates.unwrap().join().unwrap();
        }
        println!(
            "SUSTAINED_FOLLOW_ON {}",
            json!({"size": size, "rate_per_s": rate, "seconds": seconds, "votes": total,
                "complete": sum(0), "degraded": sum(1), "absent": sum(2), "handed_back": sum(3), "other": sum(4),
                "response_p50_ms": late[late.len()/2], "response_max_ms": late[late.len()-1],
                "last_reply_s": finished_at, "lane_drained_s": drained_at, "per_second": per_second})
        );
        let stored: i64 = writer
            .reads
            .with(|c| Ok(c.query_one("select count(*) from votes", &[])?.get(0)))
            .await
            .unwrap();
        println!("SUSTAINED_STORED {stored}");
        assert_eq!(stored as usize, total, "every vote must be stored");
        assert_eq!(sum(3), 0, "no vote may be handed back");
        assert_eq!(sum(4), 0, "every vote must have a durable 200 receipt");
        assert_eq!(sum(2), 0, "eligible comments remain for every participant");
        let stored_agree = contract::stored_vote(VoteChoice::Agree) as i16;
        let (latest, correct) = writer.reads.with(move |c| {
            Ok((c.query_one("select count(*) from votes_latest_unique", &[])?.get::<_, i64>(0),
                c.query_one("select count(*) from votes where vote=$1", &[&stored_agree])?.get::<_, i64>(0)))
        }).await.unwrap();
        assert_eq!(latest as usize, total);
        assert_eq!(correct as usize, total);
        for second in 3..8 {
            let full = selections[&second];
            assert!(full > 0, "second {second}: the lane must perform full selections");
            assert!(rows[&second][0] * 5 >= full * 4,
                "second {second}: {} of {full} full selections reached the participant; floor is 80%", rows[&second][0]);
        }
    });
}

/// The live writer and a conversation whose math document cannot be read
/// within the reads pool's statement timeout. The first vote pays for the
/// failed read. Every vote after it in that generation is handed back before
/// dispatch without another read of the document, votes in another
/// conversation are served meanwhile, and no vote is stored for the
/// conversation that is handed back. Its next generation is read again.
#[test]
fn unreadable_math_document_is_read_once_and_other_conversations_are_served() {
    for column_type in ["jsonb", "json"] {
        unreadable_document(column_type);
    }
}

fn unreadable_document(column_type: &str) {
    use std::sync::atomic::Ordering::SeqCst;
    let db = Database::exclusive(&format!("unreadable_{column_type}")).math_data(column_type);
    let (mut app, _) = setup(&db);
    let rsa = openssl::rsa::Rsa::generate(2048).unwrap();
    let key = EncodingKey::from_rsa_pem(&rsa.private_key_to_pem().unwrap()).unwrap();
    Arc::get_mut(&mut app)
        .unwrap()
        .post_votes
        .as_mut()
        .unwrap()
        .verifier =
        participant::Verifier::new(&rsa.public_key_to_pem().unwrap(), "fixture", "fixture")
            .unwrap();
    // Conversation 1's document sleeps when it is read, so the statement
    // timeout always ends its first read; conversation 2's reads at once.
    db.connect().batch_execute(&format!("INSERT INTO users(uid) VALUES(2),(3),(4),(5);
        INSERT INTO conversations(zid,is_active,modified) VALUES(2,true,0);
        INSERT INTO zinvites(zid,zinvite) VALUES(2,'3fixture');
        ALTER TABLE participants DISABLE TRIGGER USER;
        INSERT INTO participants(zid,pid,uid,nsli) VALUES(1,1,2,0),(1,2,3,0),(2,0,4,0),(2,1,5,0);
        ALTER TABLE participants ENABLE TRIGGER USER;
        ALTER TABLE comments DISABLE TRIGGER USER;
        INSERT INTO comments(zid,tid,pid,uid,txt,lang,created)
        SELECT z,t,0,CASE z WHEN 1 THEN 1 ELSE 4 END,'Statement '||z||' '||t,'en',1700000000000+t
        FROM generate_series(1,2) z, generate_series(0,19) t;
        ALTER TABLE comments ENABLE TRIGGER USER;
        INSERT INTO math_main(zid,math_env,math_tick,last_vote_timestamp,data)
        VALUES(1,'test',0,0,'{{\"comment-priorities\":{{\"0\":2}}}}'),(2,'test',0,0,'{{\"comment-priorities\":{{\"0\":2}}}}');
        ALTER TABLE math_main RENAME TO published_math;
        CREATE FUNCTION unreadable(value {column_type}, zid integer) RETURNS {column_type} LANGUAGE plpgsql STABLE AS
        $$ BEGIN IF zid = 1 THEN PERFORM pg_sleep(5); END IF; RETURN value; END $$;
        CREATE VIEW math_main AS SELECT zid,math_env,math_tick,unreadable(data,zid) AS data FROM published_math;
        ANALYZE comments; ANALYZE participants;")).unwrap();
    let now = (crate::clock::now_ms() / 1000.0) as u64;
    let request = |uid: i32, pid: i32, cid: &str, tid: i32| {
        let token = encode(&Header::new(Algorithm::RS256), &json!({
            "uid":uid,"pid":pid,"conversation_id":cid,"sub":format!("anon:{uid}"),
            "iss":"fixture","aud":"fixture","exp":now+3600,"iat":now,"anonymous_participant":true
        }), &key).unwrap();
        let mut r = req(
            &json!({"conversation_id":cid,"tid":tid,"vote":VoteChoice::Agree.wire()}).to_string(),
        );
        r.headers = Headers::from_raw([
            ("host", "localhost"),
            ("content-type", "application/json; charset=UTF-8"),
            ("x-forwarded-proto", "https"),
            ("authorization", &format!("Bearer {token}")),
        ]);
        r
    };
    let writer = || app.post_votes.as_ref().unwrap();
    let first_reads = || writer().priorities.first_reads.load(SeqCst);
    runtime().block_on(async {
        // The other conversation's generation is read once and stays resident.
        let served = route::handle(app.clone(), request(4, 0, "3fixture", 0)).await;
        assert_eq!(served.status, 200, "{column_type}");
        wait_for_idle(writer()).await;
        assert_eq!(first_reads(), 1);
        // The unreadable conversation's first vote: one read, ended by the
        // statement timeout, and the vote handed back.
        assert_handback(&route::handle(app.clone(), request(2, 1, "2fixture", 0)).await);
        wait_for_idle(writer()).await;
        assert_eq!(first_reads(), 2);
        // Twelve more of its votes, twenty a second, with a vote in the
        // other conversation beside every second one.
        let before = writer().reads.evidence.snapshot();
        let mut unreadable = Vec::new();
        let mut other = Vec::new();
        for n in 0..12 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let r = request(2 + (n % 2), 1 + (n % 2), "2fixture", 1 + n);
            unreadable.push(tokio::spawn(route::handle(app.clone(), r)));
            if n % 2 == 0 {
                let member = (n / 2) % 2;
                let r = request(4 + member, member, "3fixture", 1 + n / 2);
                other.push(tokio::spawn(route::handle(app.clone(), r)));
            }
        }
        for vote in unreadable {
            assert_handback(&vote.await.unwrap());
        }
        for vote in other {
            assert_eq!(
                vote.await.unwrap().status,
                200,
                "a vote in another conversation was not served ({column_type})"
            );
        }
        wait_for_idle(writer()).await;
        assert_eq!(first_reads(), 2, "the failed read was repeated");
        let after = writer().reads.evidence.snapshot();
        assert_eq!(
            after[2], before[2],
            "a vote waited out the reads pool's acquire timeout"
        );
    });
    // The document becomes readable. The generation that failed is still not
    // read; the next generation is, and its vote is stored.
    db.connect()
        .batch_execute(&format!(
            "CREATE OR REPLACE FUNCTION unreadable(value {column_type}, zid integer)
             RETURNS {column_type} LANGUAGE plpgsql STABLE AS $$ BEGIN RETURN value; END $$"
        ))
        .unwrap();
    runtime().block_on(async {
        assert_handback(&route::handle(app.clone(), request(2, 1, "2fixture", 15)).await);
        wait_for_idle(writer()).await;
        assert_eq!(first_reads(), 2);
    });
    db.connect()
        .batch_execute("UPDATE published_math SET math_tick=1 WHERE zid=1")
        .unwrap();
    runtime().block_on(async {
        let served = route::handle(app.clone(), request(2, 1, "2fixture", 15)).await;
        assert_eq!(served.status, 200, "{column_type}");
        wait_for_idle(writer()).await;
        assert_eq!(first_reads(), 3);
    });
    let mut c = db.connect();
    for (zid, votes) in [(1, 1i64), (2, 7)] {
        let row = c
            .query_one(
                "SELECT count(*), min(vote), max(vote) FROM votes WHERE zid=$1",
                &[&zid],
            )
            .unwrap();
        assert_eq!(row.get::<_, i64>(0), votes, "zid {zid} ({column_type})");
        for column in [1, 2] {
            assert_eq!(
                i32::from(row.get::<_, i16>(column)),
                contract::stored_vote(VoteChoice::Agree)
            );
        }
    }
}
