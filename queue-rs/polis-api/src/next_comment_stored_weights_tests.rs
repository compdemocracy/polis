//! Live PostgreSQL tests for the `GET /api/v3/nextComment` stored-weights
//! selector: exact pick parity against today's `math_main` draw, zero reads of
//! `math_main` on a 7 MB math document, all five non-waiting fallback paths,
//! and switch-OFF parity.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;
use crate::routing_weights::load_database_tests::Db;
use crate::routing_weights::start::StoredScores;
use polis_routing_draw::chain::ChainState;

const MATH_ENV: &str = "test";

fn seed_conversation(
    su: &mut Client,
    zid: i32,
    code: &str,
    tids: &[i32],
    math_doc: &str,
    math_tick: i64,
) {
    su.execute(
        "INSERT INTO public.conversations(zid, topic, is_active, strict_moderation) \
         VALUES($1, $2, true, false) ON CONFLICT (zid) DO NOTHING",
        &[&zid, &format!("selector-test-{code}")],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.zinvites(zinvite, zid) VALUES($1, $2) ON CONFLICT DO NOTHING",
        &[&code, &zid],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.users(uid) VALUES(1) ON CONFLICT DO NOTHING",
        &[],
    )
    .unwrap();
    su.execute(
        "INSERT INTO public.participants(zid, pid, uid, mod) VALUES($1, 0, 1, 0) ON CONFLICT DO NOTHING",
        &[&zid],
    )
    .unwrap();
    for (idx, tid) in tids.iter().enumerate() {
        let created = 1_700_000_000_000i64 + i64::try_from(idx).unwrap() * 1000;
        su.execute(
            "INSERT INTO public.comments(zid, tid, pid, uid, txt, created, mod, active, velocity) \
             VALUES($1, $2, 0, 1, $3, $4, 1, true, 1) ON CONFLICT DO NOTHING",
            &[&zid, tid, &format!("comment {tid}"), &created],
        )
        .unwrap();
    }
    su.execute(
        "INSERT INTO public.math_main(zid, math_env, data, last_vote_timestamp, math_tick, caching_tick, modified)          VALUES($1, $2, $3::text::jsonb, 1700000010000, $4, 1, 1700000010000)          ON CONFLICT (zid, math_env) DO UPDATE SET data = EXCLUDED.data, math_tick = EXCLUDED.math_tick",
        &[&zid, &MATH_ENV, &math_doc, &math_tick],
    )
    .unwrap();
    su.batch_execute("ANALYZE public.conversations, public.zinvites, public.comments, public.math_main, public.votes_latest_unique")
        .unwrap();
}

#[test]
fn selector_pick_parity_with_todays_math_main_draw() {
    let db = Db::new();
    let mut su = db.su();
    let fixtures = crate::routing_weights::start::tests::conversations();
    let units = [0.0, 0.01, 0.125, 0.25, 0.5, 0.75, 0.875, 0.99, 0.999_999];
    let mut compared = 0usize;

    for (idx, conv) in fixtures.iter().enumerate() {
        let Some(priorities_json) = &conv.priorities else {
            continue;
        };
        let zid = 9100 + i32::try_from(idx).unwrap();
        let code = format!("2par{idx}");
        let doc = format!(r#"{{"comment-priorities":{priorities_json}}}"#);
        seed_conversation(&mut su, zid, &code, &conv.tids, &doc, 7);

        let scores = StoredScores::holding(zid, Some((&conv.stored, 7, ChainState::Active)));

        for unit in units {
            let cache_on = Priorities::new(16);
            let cache_off = Priorities::new(16);
            let q = Query {
                cid: code.clone(),
                lang: None,
                not_voted_by: None,
                without: vec![],
                initial: None,
            };
            // Enforce exact production DEADLINE (75 ms) on both paths.
            let parity_deadline = DEADLINE;
            let on = read_until(
                &mut su,
                q.clone(),
                MATH_ENV,
                unit,
                &cache_on,
                Some(&scores),
                None,
                Instant::now() + parity_deadline,
            )
            .unwrap();
            let off = read_until(
                &mut su,
                q,
                MATH_ENV,
                unit,
                &cache_off,
                None,
                None,
                Instant::now() + parity_deadline,
            )
            .unwrap();
            let describe = |r: &Read| match r {
                Read::Answer(_, f) => format!(
                    "Answer(zid={}, selected={}, weights_tick={:?})",
                    f.zid, f.selected, f.weights_tick
                ),
                Read::Handback(reason, zid) => format!("Handback(reason={reason:?}, zid={zid:?})"),
            };
            let on_desc = describe(&on);
            let off_desc = describe(&off);
            let (Read::Answer(js_on, facts_on), Read::Answer(js_off, facts_off)) = (on, off) else {
                panic!(
                    "expected Answer for both paths on {} unit={unit}; on={on_desc}, off={off_desc}",
                    conv.name,
                );
            };
            assert_eq!(
                js_on, js_off,
                "selector pick JSON differed on {} unit={unit}",
                conv.name
            );
            assert_eq!(facts_on.zid, facts_off.zid);
            assert_eq!(facts_on.selected, facts_off.selected);
            assert_eq!(facts_on.remaining, facts_off.remaining);
            assert_eq!(facts_on.total, facts_off.total);
            assert_eq!(facts_on.weights_tick, Some(7));
            compared += 1;
        }
    }
    assert!(
        compared >= 18,
        "expected at least 18 fixture picks compared, got {compared}"
    );
}

#[test]
fn selector_answers_7mb_math_doc_with_zero_math_main_reads() {
    let db = Db::new();
    let mut su = db.su();
    su.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .unwrap();

    let conv = crate::routing_weights::start::tests::conversations()
        .into_iter()
        .find(|c| c.priorities.is_some())
        .expect("fixture with priorities");
    let zid = 9200;
    let code = "2big7mb";
    let pad = "x".repeat(7_200_000);
    let doc = format!(
        r#"{{"comment-priorities":{},"padding":"{pad}"}}"#,
        conv.priorities.as_deref().unwrap()
    );
    assert!(doc.len() > 7_000_000);
    seed_conversation(&mut su, zid, code, &conv.tids, &doc, 42);

    let scores = StoredScores::holding(zid, Some((&conv.stored, 42, ChainState::Active)));
    let cache = Priorities::new(16);

    let preload: String = su
        .query_one("SHOW shared_preload_libraries", &[])
        .unwrap()
        .get(0);
    let has_pss = preload.split(',').any(|s| s.trim() == "pg_stat_statements");
    // Hold ACCESS EXCLUSIVE on public.math_main on a separate session so ANY
    // request-side math_main read from req_conn is blocked and fails even on
    // stock PostgreSQL 17 without pg_stat_statements preloaded.
    let mut lock_conn = db.su();
    let mut lock_tx = lock_conn.transaction().unwrap();
    lock_tx
        .batch_execute(
            "SET LOCAL lock_timeout = '5s'; LOCK TABLE public.math_main IN ACCESS EXCLUSIVE MODE",
        )
        .unwrap();
    let mut req_conn = db.su();
    {
        let mut probe_tx = req_conn.transaction().unwrap();
        probe_tx
            .batch_execute("SET LOCAL lock_timeout = '20ms'")
            .unwrap();
        assert_eq!(
            probe_tx
                .query(
                    "SELECT math_tick FROM public.math_main WHERE zid = $1",
                    &[&zid],
                )
                .unwrap_err()
                .code(),
            Some(&postgres::error::SqlState::LOCK_NOT_AVAILABLE),
            "positive control: ACCESS EXCLUSIVE lock must block math_main reads"
        );
        probe_tx.rollback().unwrap();
    }
    if has_pss {
        su.batch_execute(
            "CREATE EXTENSION IF NOT EXISTS pg_stat_statements;
             SELECT pg_stat_statements_reset(0, (SELECT oid FROM pg_database WHERE datname=current_database()), 0);",
        )
        .unwrap();
    }

    for i in 0..20 {
        let unit = (f64::from(i) + 0.5) / 20.0;
        let q = Query {
            cid: code.into(),
            lang: None,
            not_voted_by: None,
            without: vec![],
            initial: None,
        };
        let res = read_until(
            &mut req_conn,
            q,
            MATH_ENV,
            unit,
            &cache,
            Some(&scores),
            None,
            Instant::now() + DEADLINE,
        )
        .unwrap();
        match res {
            Read::Answer(js, facts) => {
                assert!(js.as_obj().unwrap().get("tid").is_some());
                assert_eq!(facts.weights_tick, Some(42));
            }
            Read::Handback(why, _) => panic!("unexpected handback on 7 MB stored hit: {why}"),
        }
    }
    lock_tx.rollback().unwrap();

    if has_pss {
        let math_main_calls: i64 = su
            .query_one(
                "SELECT COALESCE(SUM(calls), 0)::bigint FROM pg_stat_statements \
                 WHERE dbid = (SELECT oid FROM pg_database WHERE datname=current_database()) \
                 AND query ILIKE '%math_main%' AND query NOT ILIKE '%pg_stat_statements%'",
                &[],
            )
            .unwrap()
            .get(0);
        assert_eq!(
            math_main_calls, 0,
            "expected ZERO math_main reads when serving 7 MB conversation from stored weights"
        );
    }
}

#[test]
fn selector_fallbacks_never_wait_and_switch_off_matches_base() {
    let db = Db::new();
    let mut su = db.su();
    let conv = crate::routing_weights::start::tests::conversations()
        .into_iter()
        .find(|c| c.priorities.is_some())
        .expect("fixture with priorities");
    let zid = 9300;
    let code = "2fbtest";
    let doc = format!(
        r#"{{"comment-priorities":{}}}"#,
        conv.priorities.as_deref().unwrap()
    );
    seed_conversation(&mut su, zid, code, &conv.tids, &doc, 9);

    let q = Query {
        cid: code.into(),
        lang: None,
        not_voted_by: None,
        without: vec![],
        initial: None,
    };

    // Baseline switch OFF (`None`).
    let Read::Answer(base_js, _) = read_until(
        &mut su,
        q.clone(),
        MATH_ENV,
        0.37,
        &Priorities::new(16),
        None,
        None,
        Instant::now() + DEADLINE,
    )
    .unwrap() else {
        panic!("expected base Answer");
    };

    // 1. Cold start (`not_started`) falls back without waiting.
    let waiting = StoredScores::waiting();
    let Read::Answer(js1, _) = read_until(
        &mut su,
        q.clone(),
        MATH_ENV,
        0.37,
        &Priorities::new(16),
        Some(&waiting),
        None,
        Instant::now() + DEADLINE,
    )
    .unwrap() else {
        panic!("expected cold-start fallback Answer");
    };
    assert_eq!(js1, base_js);

    // 2. Unlisted conversation (`not_configured`) falls back without waiting.
    let unlisted = StoredScores::holding(zid + 1, Some((&conv.stored, 9, ChainState::Active)));
    let Read::Answer(js2, _) = read_until(
        &mut su,
        q.clone(),
        MATH_ENV,
        0.37,
        &Priorities::new(16),
        Some(&unlisted),
        None,
        Instant::now() + DEADLINE,
    )
    .unwrap() else {
        panic!("expected unlisted fallback Answer");
    };
    assert_eq!(js2, base_js);

    // 3. Missing plan (`no_plan`) falls back without waiting.
    let no_plan = StoredScores::holding(zid, None);
    let Read::Answer(js3, _) = read_until(
        &mut su,
        q.clone(),
        MATH_ENV,
        0.37,
        &Priorities::new(16),
        Some(&no_plan),
        None,
        Instant::now() + DEADLINE,
    )
    .unwrap() else {
        panic!("expected no_plan fallback Answer");
    };
    assert_eq!(js3, base_js);

    // 4. Busy cache lock (`lock_busy`) falls back without waiting.
    let held = StoredScores::holding(zid, Some((&conv.stored, 9, ChainState::Active)));
    let Read::Answer(js4, _) = held.while_locked(|| {
        read_until(
            &mut su,
            q.clone(),
            MATH_ENV,
            0.37,
            &Priorities::new(16),
            Some(&held),
            None,
            Instant::now() + DEADLINE,
        )
        .unwrap()
    }) else {
        panic!("expected lock_busy fallback Answer");
    };
    assert_eq!(js4, base_js);

    // 5. Brand-new comment unseen by stored plan falls back cleanly to Answer.
    let brand_new_tid = conv.tids.iter().copied().max().unwrap_or(0) + 500;
    su.execute(
        "INSERT INTO public.comments(zid, tid, pid, uid, txt, created, mod, active, velocity) \
         VALUES($1, $2, 0, 1, 'brand new comment', 1700009999000, 1, true, 1)",
        &[&zid, &brand_new_tid],
    )
    .unwrap();
    let r5 = read_until(
        &mut su,
        q,
        MATH_ENV,
        0.37,
        &Priorities::new(16),
        Some(&held),
        None,
        Instant::now() + DEADLINE,
    )
    .unwrap();
    assert!(
        matches!(r5, Read::Answer(_, _)),
        "new comment unseen by stored plan must fall back cleanly to Answer"
    );
}

/// Shared test-only parity helper invoking production `read_until` with exact
/// production `DEADLINE` (75 ms) so acceptance suites compare stored vs base
/// draws byte-for-byte without duplicating `Query` setup.
pub(crate) fn compare_draw_parity(
    c: &mut Client,
    code: &str,
    not_voted_by: Option<i32>,
    unit: f64,
    scores: &StoredScores,
    cache_off: &Priorities,
) -> (crate::js::Js, crate::js::Js) {
    let q = Query {
        cid: code.to_owned(),
        lang: None,
        not_voted_by,
        without: vec![],
        initial: None,
    };
    let cache_on = Priorities::new(0);
    let on = read_until(
        c,
        q.clone(),
        MATH_ENV,
        unit,
        &cache_on,
        Some(scores),
        None,
        Instant::now() + DEADLINE,
    )
    .unwrap();
    let off = read_until(
        c,
        q,
        MATH_ENV,
        unit,
        cache_off,
        None,
        None,
        Instant::now() + DEADLINE,
    )
    .unwrap();
    let desc = |r: &Read| match r {
        Read::Answer(_, f) => format!(
            "Answer(zid={}, sel={}, tick={:?})",
            f.zid, f.selected, f.weights_tick
        ),
        Read::Handback(reason, zid) => format!("Handback(reason={reason:?}, zid={zid:?})"),
    };
    let on_d = desc(&on);
    let off_d = desc(&off);
    let (Read::Answer(js_on, _), Read::Answer(js_off, _)) = (on, off) else {
        panic!("expected Answer on both paths for {code} unit={unit}; on={on_d} off={off_d}");
    };
    (js_on, js_off)
}

pub(crate) fn read_stored_only(
    c: &mut Client,
    code: &str,
    unit: f64,
    scores: &StoredScores,
) -> crate::js::Js {
    let q = Query {
        cid: code.to_owned(),
        lang: None,
        not_voted_by: None,
        without: vec![],
        initial: None,
    };
    let cache = Priorities::new(0);
    let res = read_until(
        c,
        q,
        MATH_ENV,
        unit,
        &cache,
        Some(scores),
        None,
        Instant::now() + DEADLINE,
    )
    .unwrap();
    match res {
        Read::Answer(js, _) => js,
        Read::Handback(reason, zid) => {
            panic!(
                "expected stored Answer on {code} unit={unit}, got Handback({reason:?}, {zid:?})"
            )
        }
    }
}
