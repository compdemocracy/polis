//! The request's side of the held plans: a memory lookup that never waits,
//! never reads and notes nothing, and the loader's settings, which never
//! borrow another database setting.

use super::cache::{PlanRef, RoutingWeightsCache};
use super::load::{
    ENV_CACHE_BYTES, ENV_DATABASE_URL, ENV_PASSWORD_FILE, Settings, WIDE_LOGIN_STATEMENT,
};
use polis_routing_draw::cache::{HeldPlan, Lookup, MissReason, StatedUpdate, WeightsKey};
use polis_routing_draw::chain::{ChainState, routing_chain_key};
use polis_routing_draw::{ParamSet, STORED_FORMAT, StoredPlan, rule_text_digest};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A stored-weights plan's bytes in the stored layout: `n` comments.
pub(super) fn stored_weights_bytes(source: &str, n: u32) -> Vec<u8> {
    let priorities = (0..n).map(|i| (i + 1, f64::from(i + 1) * 0.5));
    stored_weights_for(source, priorities)
}

pub(super) fn stored_weights_for(
    source: &str,
    priorities: impl ExactSizeIterator<Item = (u32, f64)>,
) -> Vec<u8> {
    let n = u32::try_from(priorities.len()).unwrap();
    let plain = ParamSet::StoredWeights1.to_plain();
    let mut b = vec![u8::try_from(STORED_FORMAT.len()).unwrap()];
    b.extend_from_slice(STORED_FORMAT.as_bytes());
    b.extend_from_slice(&u32::try_from(plain.len()).unwrap().to_be_bytes());
    b.extend_from_slice(plain.as_bytes());
    b.extend_from_slice(&rule_text_digest(&plain));
    b.push(0);
    b.extend_from_slice(&u32::try_from(source.len()).unwrap().to_be_bytes());
    b.extend_from_slice(source.as_bytes());
    b.push(1);
    let map_source = "math-engine:comment-priorities";
    b.extend_from_slice(&u32::try_from(map_source.len()).unwrap().to_be_bytes());
    b.extend_from_slice(map_source.as_bytes());
    b.push(0);
    b.extend_from_slice(&n.to_be_bytes());
    for (id, weight) in priorities {
        b.extend_from_slice(&id.to_be_bytes());
        b.push(0);
        b.extend_from_slice(&weight.to_bits().to_be_bytes());
    }
    b
}

pub(super) fn stored_weights_digest() -> [u8; 32] {
    rule_text_digest(&ParamSet::StoredWeights1.to_plain())
}

fn key(zid: i32) -> WeightsKey {
    WeightsKey {
        zid,
        chain_key: routing_chain_key(zid, "prod", &stored_weights_digest()),
    }
}

fn plan(k: WeightsKey, order_key: i64) -> PlanRef {
    let bytes = stored_weights_bytes("plan-source/1:test", 10);
    PlanRef::new(HeldPlan::new(
        k,
        StatedUpdate {
            job_id: [1; 16],
            root_job_id: [1; 16],
            order_key,
            math_tick: Some(order_key),
            output_sha256: [0; 32],
            skipped_updates: None,
            chain_state: ChainState::Active,
        },
        StoredPlan::read(&bytes).unwrap(),
    ))
}

fn loaded(k: WeightsKey) -> RoutingWeightsCache {
    let c = RoutingWeightsCache::new(16 * 1024 * 1024, [k]).unwrap();
    let p = plan(k, 3);
    let r = c.reserve(p.charge()).unwrap().unwrap();
    assert_eq!(c.install(p, r).unwrap(), Ok(false));
    assert!(c.is_stale());
    assert!(matches!(c.lookup(&k), Lookup::Miss(MissReason::NoPlan)));
    c.set_verified_deadline(Instant::now() + Duration::from_secs(60));
    c
}

#[test]
fn no_weights_loaded_draws_todays_way() {
    let k = key(1);
    let c = RoutingWeightsCache::new(16 * 1024 * 1024, [k]).unwrap();
    assert!(matches!(c.lookup(&k), Lookup::Miss(MissReason::NoPlan)));
    assert!(matches!(
        c.lookup(&key(2)),
        Lookup::Miss(MissReason::NotConfigured)
    ));
}

/// While the loader holds the lock, a lookup misses at once (lock busy)
/// and never waits for it.
#[test]
fn request_never_takes_a_blocking_lock() {
    let k = key(1);
    let c = Arc::new(loaded(k));
    let held = c.locked().unwrap();
    let c2 = Arc::clone(&c);
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        let start = Instant::now();
        let mut busy = 0;
        for _ in 0..1000 {
            if matches!(c2.lookup(&k), Lookup::Miss(MissReason::LockBusy)) {
                busy += 1;
            }
        }
        let _ = tx.send((busy, start.elapsed()));
    });
    // A lookup that waits for the lock fails here by the limit; the lock is
    // let go before anything is asserted, so nothing hangs.
    let answered = rx.recv_timeout(Duration::from_secs(5));
    drop(held);
    t.join().unwrap();
    let (busy, took) = answered.expect("no answer while the lock was held: a lookup waited for it");
    assert_eq!(busy, 1000);
    assert!(took < Duration::from_millis(500), "{took:?}");
    assert!(matches!(c.lookup(&k), Lookup::Hit(_)));
}

/// A lookup reads memory only: no loader, no connection and no channel
/// exists for it to reach, and many lookups change nothing held. The
/// module's sources name no `note_seen`, no head-lag clock and nothing the
/// web side once built plans with.
#[test]
fn request_never_triggers_a_read() {
    let k = key(1);
    let c = loaded(k);
    let before = c.locked().unwrap().budget().used();
    for _ in 0..10_000 {
        assert!(matches!(c.lookup(&k), Lookup::Hit(_)));
    }
    assert_eq!(c.locked().unwrap().budget().used(), before);
    let cache = include_str!("cache.rs");
    for name in ["Sender", "mpsc", "Client", "query", "Connector", "spawn"] {
        let code: String = cache
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect();
        assert!(!code.contains(name), "cache.rs names {name}");
    }
}

#[test]
fn request_never_calls_note_seen() {
    for (file, source) in [
        ("mod.rs", include_str!("mod.rs")),
        ("cache.rs", include_str!("cache.rs")),
        ("load.rs", include_str!("load.rs")),
    ] {
        for name in [
            "note_seen(",
            "head_lag",
            "Monotonic",
            "Freshness",
            "Projection",
            "Plan::build",
            "frames(",
        ] {
            assert!(!source.contains(name), "{file} names {name}");
        }
    }
}

/// The loader never reads the math result: its statement names only the
/// view, and the module names no math table and none of the participation
/// path's. The statement that asks how wide the login is reads the catalog
/// alone, by privilege, with every function named in `pg_catalog`.
#[test]
fn loader_never_reads_math_main() {
    let load = include_str!("load.rs");
    let code: String = load
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(WIDE_LOGIN_STATEMENT.contains("pg_catalog.has_any_column_privilege("));
    // Its two lists, the one subquery and that one call, and no other call.
    assert_eq!(WIDE_LOGIN_STATEMENT.matches('(').count(), 4);
    for name in ["pg_class", "pg_namespace", "pg_depend", "regclass", "text "] {
        let named = WIDE_LOGIN_STATEMENT.matches(name).count();
        let qualified = format!("pg_catalog.{name}");
        assert!(named > 0, "{name}");
        assert_eq!(WIDE_LOGIN_STATEMENT.matches(&qualified).count(), named);
    }
    assert!(!WIDE_LOGIN_STATEMENT.contains("public."));
    for name in [
        "math_main",
        "math_ticks",
        "votes",
        "comments",
        "math_job_results",
        "math_job_chains",
    ] {
        assert!(!code.contains(name), "load.rs names {name}");
    }
    assert!(super::load::READ_STATEMENT.contains("public.math_routing_weights"));
}

/// Its own setting or nothing: with every other database setting present
/// and its own absent, the loader does not start.
#[test]
fn loader_uses_no_participation_pool() {
    let others = |name: &str| match name {
        "DATABASE_URL" | "POLIS_API_DATABASE_URL" | "READ_ONLY_DATABASE_URL" => {
            Some("postgres://app@127.0.0.1/polis".to_string())
        }
        _ => None,
    };
    assert_eq!(Settings::from(others).unwrap(), None);
    let own = |name: &str| match name {
        ENV_DATABASE_URL => Some("postgres://reader@127.0.0.1/polis".to_string()),
        ENV_CACHE_BYTES => Some("1048576".to_string()),
        _ => others(name),
    };
    let s = Settings::from(own).unwrap().unwrap();
    assert_eq!(s.database_url, "postgres://reader@127.0.0.1/polis");
    assert_eq!(s.cache_bytes, 1_048_576);
    assert_eq!(s.password_file, None);
    let bad = |name: &str| match name {
        ENV_DATABASE_URL => Some("postgres://reader@127.0.0.1/polis".to_string()),
        ENV_CACHE_BYTES => Some("lots".to_string()),
        _ => None,
    };
    assert!(Settings::from(bad).is_err());
    // The loader's source opens only its own connector.
    let load = include_str!("load.rs");
    for name in [
        "pool",
        "Pool",
        "DATABASE_URL\")",
        "votes_read",
        "next_comment",
    ] {
        let code: String = load
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!code.contains(name), "load.rs names {name}");
    }
}

/// The loader's login has a password of its own: the API's password file
/// never applies to it, and its own setting does.
#[test]
fn the_loader_password_file_is_its_own() {
    let api_only = |name: &str| match name {
        ENV_DATABASE_URL => Some("postgres://reader@127.0.0.1/polis".to_string()),
        "POLIS_API_DB_PASSWORD_FILE" => Some("/run/secrets/api".to_string()),
        _ => None,
    };
    let s = Settings::from(api_only).unwrap().unwrap();
    assert_eq!(s.password_file, None);
    let own = |name: &str| match name {
        ENV_PASSWORD_FILE => Some("/run/secrets/routing-reader".to_string()),
        _ => api_only(name),
    };
    let s = Settings::from(own).unwrap().unwrap();
    assert_eq!(
        s.password_file.as_deref(),
        Some(std::path::Path::new("/run/secrets/routing-reader"))
    );
    // The loader builds its connector with its own password file, never
    // through the API's.
    let load = include_str!("load.rs");
    assert!(load.contains("connector_for_dsn_with_password("));
    assert!(!load.contains("POLIS_API_DB_PASSWORD_FILE"));
    assert!(!load.contains("connector_for_dsn("));
}
