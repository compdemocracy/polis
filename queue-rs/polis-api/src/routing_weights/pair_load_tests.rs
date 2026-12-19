#![allow(clippy::unwrap_used)]
use super::*;
use crate::routing_weights::{
    load_database_tests::{At, Db, ENV, insert_output},
    start::pair_tests::{SOURCE, bytes, chain, params},
};
use polis_routing_draw::{cache::Lookup, chain::hex};
use serde_json::json;

#[test]
fn latest_pair_requires_the_published_source_and_digest_on_refresh() {
    let db = Db::new();
    let chain = chain();
    db.chain_of(&chain, 1, "active");
    let mut su = db.su();
    let output = bytes(40_000);
    assert!(output.len() > MAX_STORED_BYTES && output.len() <= MAX_PREFETCH_BYTES);
    let source = hex(&SOURCE);
    insert_output(
        &mut su,
        At {
            chain: &chain,
            root: 1,
            job: 10,
            order_key: 7,
        },
        &output,
        &json!({"math_tick":7, "plan_source": source}),
    );
    let mut reader = Client::connect(&db.reader_url(), postgres::NoTls).unwrap();
    let cache = Arc::new(RoutingWeightsCache::new(64 * 1024 * 1024, [chain.key()]).unwrap());
    let mut loader = Loader::new(db.connector(), ENV.into(), [chain.clone()], cache.clone())
        .with_pair(Some(params()));
    let mut loaded = || {
        loader.reconcile_metadata(&mut reader).unwrap();
        matches!(cache.lookup(&chain.key()), Lookup::Hit(_))
    };
    assert!(loaded());
    // Change just the independent source, leaving job, tick and bytes alone.
    for bad in [
        json!(hex(&[0; 32])),
        json!(format!("{source}0")),
        json!(null),
    ] {
        su.execute(
            "UPDATE public.math_job_results SET facts=$1::text::jsonb",
            &[&json!({"math_tick":7,"plan_source":bad}).to_string()],
        )
        .unwrap();
        assert!(!loaded());
        su.execute(
            "UPDATE public.math_job_results SET facts=$1::text::jsonb",
            &[&json!({"math_tick":7,"plan_source":source}).to_string()],
        )
        .unwrap();
        assert!(loaded());
    }
    // The table checks its own digest. Substitute a false statement only
    // in the projected row, then exercise the actual loader's row decoder.
    let wrong = READ_STATEMENT.replacen("r.output_sha256,", "repeat('0',64) AS output_sha256,", 1);
    let row = reader
        .query_one(
            &wrong,
            &[
                &ENV,
                &vec![chain.zid],
                &vec![chain.key().chain_key.to_hex()],
                &(MAX_PREFETCH_BYTES as i32),
            ],
        )
        .unwrap();
    assert!(loader.held(&row).is_none());
    insert_output(
        &mut su,
        At {
            chain: &chain,
            root: 1,
            job: 11,
            order_key: 8,
        },
        &output[1..],
        &json!({"math_tick":8, "plan_source": source}),
    );
    loader.reconcile_metadata(&mut reader).unwrap();
    assert!(matches!(cache.lookup(&chain.key()), Lookup::Miss(_)));
}

// Started by the scores integration test while its disposable database is
// still alive. No scoring crate, replicated metadata parser or fixture rows.
#[test]
#[ignore = "run paired::published_pair_reaches_the_api_loader in the scores integration suite"]
fn read_the_scores_workers_publication() {
    use polis_queue_adapter::jobs::config::TransportKind;
    use polis_routing_draw::rule_text_digest;
    let url = std::env::var("PUBLISHED_PAIR_TEST_URL").unwrap();
    let plain = std::env::var("PUBLISHED_PAIR_TEST_RULE").unwrap();
    let params = DivisiveGicParams::from_plain(&plain).unwrap();
    let mut reader = Client::connect(&url, postgres::NoTls).unwrap();
    reader
        .batch_execute("SET ROLE polis_routing_latest_reader")
        .unwrap();
    for label in ["wrong", "prod", "prod"] {
        let chain = Chain {
            zid: 1,
            math_env: label.into(),
            rule_digest: rule_text_digest(&plain),
        };
        let cache = Arc::new(RoutingWeightsCache::new(64 * 1024 * 1024, [chain.key()]).unwrap());
        let connector =
            Connector::from_parts(&url, &TransportKind::Loopback, None, APPLICATION_NAME).unwrap();
        let mut loader = Loader::new(connector, "test".into(), [chain.clone()], cache.clone())
            .with_pair(Some(params));
        assert!(matches!(cache.lookup(&chain.key()), Lookup::Miss(_)));
        loader.reconcile_metadata(&mut reader).unwrap();
        if label == "wrong" {
            assert!(matches!(cache.lookup(&chain.key()), Lookup::Miss(_)));
            assert_eq!(
                loader
                    .stats()
                    .different_rule_or_label
                    .load(Ordering::Relaxed),
                1
            );
        } else {
            let Lookup::Hit(held) = cache.lookup(&chain.key()) else {
                panic!("missing published pair")
            };
            assert_eq!(held.update().math_tick, Some(7));
            assert!(matches!(
                held.plan(),
                polis_routing_draw::cache::CachedPlan::Pair(_)
            ));
            assert_eq!(
                loader
                    .stats()
                    .different_rule_or_label
                    .load(Ordering::Relaxed),
                0
            );
        }
    }
}

#[test]
fn a_failed_diagnostic_never_prevents_refresh_or_renewal() {
    struct BrokenDiagnostic;
    impl Hooks for BrokenDiagnostic {
        fn diagnostic_statement(&self) -> &'static str {
            "SELECT 1/0 FROM unnest($2::int4[], $3::text[]) WHERE $1::text IS NOT NULL"
        }
    }
    let db = Db::new();
    let listed = chain();
    let missing = Chain {
        zid: 2,
        ..listed.clone()
    };
    db.chain_of(&listed, 1, "active");
    let mut reader = Client::connect(&db.reader_url(), postgres::NoTls).unwrap();
    let cache = Arc::new(
        RoutingWeightsCache::new(64 * 1024 * 1024, [listed.key(), missing.key()]).unwrap(),
    );
    let mut loader = Loader::new(
        db.connector(),
        ENV.into(),
        [listed.clone(), missing],
        cache.clone(),
    )
    .with_pair(Some(params()))
    .with_hooks(Box::new(BrokenDiagnostic));
    for pass in 1..=3u8 {
        if pass != 2 {
            insert_output(
                &mut db.su(),
                At {
                    chain: &listed,
                    root: 1,
                    job: 10 + pass,
                    order_key: pass.into(),
                },
                &bytes(4),
                &json!({"math_tick":pass,"plan_source":hex(&SOURCE)}),
            );
        }
        cache.set_stale(true);
        let before = Instant::now();
        loader.reconcile_metadata(&mut reader).unwrap();
        assert!(loader.last_verified.unwrap() >= before);
        assert!(!cache.is_stale());
        let Lookup::Hit(plan) = cache.lookup(&listed.key()) else {
            panic!("lost verified pair")
        };
        assert_eq!(plan.update().math_tick, Some(if pass == 3 { 3 } else { 1 }));
        assert_eq!(
            loader.stats.diagnostic_failures.load(Ordering::Relaxed),
            u64::from(pass)
        );
    }
}
