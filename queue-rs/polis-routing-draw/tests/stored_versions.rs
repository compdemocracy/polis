//! The original format through the cache, including the exact refusals,
//! receipts, and retained charges of the committed bytes.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use polis_routing_draw::cache::{CachedPlan, ENTRY_OVERHEAD, HeldPlan, StatedUpdate, WeightsKey};
use polis_routing_draw::chain::{ChainState, hex, routing_chain_key};
use polis_routing_draw::{StoredPair, StoredPlan, StoredRefusal};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[test]
fn original_bytes_keep_their_charges_and_cached_receipt_bits() {
    let fixture: Value =
        serde_json::from_str(include_str!("fixtures/stored-draws-1.json")).unwrap();
    let plans = fixture["plans"].as_array().unwrap();
    assert_eq!(plans.len(), 6);
    for p in plans {
        let (pairs, rest) = p["stored"].as_str().unwrap().as_bytes().as_chunks::<2>();
        assert!(rest.is_empty());
        let bytes: Vec<u8> = pairs
            .iter()
            .map(|s| u8::from_str_radix(std::str::from_utf8(s).unwrap(), 16).unwrap())
            .collect();
        let plan = StoredPlan::read(&bytes).unwrap();
        assert_eq!(
            StoredPair::read(
                &bytes,
                plan.source(),
                &polis_routing_draw::DivisiveGicParams::default()
            ),
            Err(StoredRefusal::UnknownFormat)
        );
        let key = WeightsKey {
            zid: 7,
            chain_key: routing_chain_key(7, "example", plan.rule_digest()),
        };
        let update = StatedUpdate {
            job_id: [3; 16],
            root_job_id: [2; 16],
            order_key: 4,
            math_tick: Some(4),
            output_sha256: Sha256::digest(&bytes).into(),
            skipped_updates: None,
            chain_state: ChainState::Active,
        };
        // Original charge on the supported 64-bit hosts. The outer cache
        // variant must fit without an extra allocation or tag charge.
        #[cfg(target_pointer_width = "64")]
        {
            assert_eq!(size_of::<CachedPlan>(), 456);
            let body = if let Some(map) = plan.stored_weights() {
                128 + (12 + map.entries().count()) * 76
            } else if let Some(f) = plan.floor() {
                512 + f.scored().len() * 16
                    + (f.unscored().len() + f.excluded().len() + f.meta().len()) * 4
            } else {
                0
            };
            assert_eq!(plan.charged_bytes(), 1624 + body as u64);
        }
        let charge = plan.charged_bytes();
        let held = HeldPlan::new(key, update, plan);
        assert_eq!(held.charge(), charge + ENTRY_OVERHEAD);
        for case in p["cases"].as_array().unwrap() {
            let ids: Vec<i32> = serde_json::from_value(case["candidates"].clone()).unwrap();
            let mut receipts = Sha256::new();
            let mut outcomes = Vec::new();
            for bits in fixture["unit_bits"].as_array().unwrap() {
                let unit = f64::from_bits(u64::from_str_radix(bits.as_str().unwrap(), 16).unwrap());
                match held.plan().draw(&ids, unit) {
                    Ok(draw) => {
                        outcomes.push(json!(draw.tid()));
                        receipts.update(draw.drawn().to_plain());
                    }
                    Err(reason) => {
                        outcomes.push(json!(reason.name()));
                        receipts.update(reason.name());
                    }
                }
                receipts.update(b"\n");
            }
            assert_eq!(json!(outcomes), case["draws"]);
            assert_eq!(json!(hex(&receipts.finalize())), case["receipts_sha256"]);
        }
    }
}
