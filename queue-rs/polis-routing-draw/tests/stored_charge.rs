//! What a stored plan read back holds, measured on the heap, is within its
//! charge. One test alone in its binary, so no other test's allocations are
//! counted.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use polis_routing_draw::{ParamSet, STORED_FORMAT, StoredPlan, rule_text_digest};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

/// Counts the bytes live on this process's heap.
struct Counting;
static LIVE: AtomicI64 = AtomicI64::new(0);
// SAFETY: forwards every call to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size() as i64, Ordering::SeqCst);
        // SAFETY: the caller's layout, as given.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as i64, Ordering::SeqCst);
        // SAFETY: the pointer and layout the caller had from `alloc`.
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static GLOBAL: Counting = Counting;

/// A stored-weights plan's bytes, written by hand in the stored layout:
/// `n` comments from id 1, each weight a number.
fn stored_weights_bytes(source: &str, n: u32) -> Vec<u8> {
    let plain = ParamSet::StoredWeights1.to_plain();
    let mut b = vec![STORED_FORMAT.len() as u8];
    b.extend_from_slice(STORED_FORMAT.as_bytes());
    b.extend_from_slice(&(plain.len() as u32).to_be_bytes());
    b.extend_from_slice(plain.as_bytes());
    b.extend_from_slice(&rule_text_digest(&plain));
    b.push(0);
    b.extend_from_slice(&(source.len() as u32).to_be_bytes());
    b.extend_from_slice(source.as_bytes());
    b.push(1);
    let map_source = "math-engine:comment-priorities";
    b.extend_from_slice(&(map_source.len() as u32).to_be_bytes());
    b.extend_from_slice(map_source.as_bytes());
    b.push(0);
    b.extend_from_slice(&n.to_be_bytes());
    for id in 1..=n {
        b.extend_from_slice(&id.to_be_bytes());
        b.push(0);
        b.extend_from_slice(&(f64::from(id) * 0.5).to_bits().to_be_bytes());
    }
    b
}

/// What a read holds, measured on the heap, is within the plan's charge.
#[test]
fn a_read_plan_charge_bounds_what_it_holds() {
    for n in [0u32, 1, 10, 1000, 40_000] {
        let bytes = stored_weights_bytes("plan-source/1:x", n);
        let before = LIVE.load(Ordering::SeqCst);
        let plan = Arc::new(StoredPlan::read(&bytes).unwrap());
        let held = LIVE.load(Ordering::SeqCst) - before;
        let charge = plan.charged_bytes();
        assert!(
            held >= 0 && (held as u64) <= charge,
            "n={n}: held {held}, charged {charge}"
        );
        drop(plan);
    }
}
