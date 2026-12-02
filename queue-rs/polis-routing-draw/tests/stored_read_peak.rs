//! The heap one stored plan's read takes at its peak, measured, is within
//! `MAX_READ_PEAK_BYTES`, for the largest plan of each variant that has a
//! body. One test alone in its binary, so no other test's allocations are
//! counted.
#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::panic)]

use polis_routing_draw::{
    ConsensusForm, FloorParams, GicParams, MAX_PLAN_CANDIDATES, MAX_READ_PEAK_BYTES,
    MAX_STORED_BYTES, MetaPolicy, ParamSet, STORED_FORMAT, StoredPlan, SymmetricGicParams,
    SymmetricParams, rule_text_digest,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicI64, Ordering};

/// Counts the bytes live on this process's heap and the most live at once.
struct Counting;
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);
// SAFETY: forwards every call to the system allocator unchanged.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size() as i64, Ordering::SeqCst) + layout.size() as i64;
        PEAK.fetch_max(live, Ordering::SeqCst);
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

fn text(b: &mut Vec<u8>, s: &str) {
    b.extend_from_slice(&(s.len() as u32).to_be_bytes());
    b.extend_from_slice(s.as_bytes());
}

fn header(b: &mut Vec<u8>, plain: &str, kind: u8) {
    b.push(STORED_FORMAT.len() as u8);
    b.extend_from_slice(STORED_FORMAT.as_bytes());
    text(b, plain);
    b.extend_from_slice(&rule_text_digest(plain));
    b.push(kind);
    text(b, &format!("plan-source/1:{}", "s".repeat(100)));
}

/// Stored weights at the most comments a build makes.
fn largest_map() -> Vec<u8> {
    let mut b = Vec::new();
    header(&mut b, &ParamSet::StoredWeights1.to_plain(), 0);
    b.push(1);
    text(&mut b, "math-engine:comment-priorities");
    b.push(0);
    let n = MAX_PLAN_CANDIDATES as u32;
    b.extend_from_slice(&n.to_be_bytes());
    for id in 1..=n {
        b.extend_from_slice(&id.to_be_bytes());
        b.push(0);
        b.extend_from_slice(&(f64::from(id) * 0.5).to_bits().to_be_bytes());
    }
    b
}

/// A floor at the most comments a build makes: every comment scored, and
/// as many meta ids.
fn largest_floor() -> Vec<u8> {
    let base = SymmetricParams::new(1.0, 2.0, 1.0, 8.0, 5.0, 2, 7.0, MetaPolicy::Ordinary).unwrap();
    let params = FloorParams::new(
        SymmetricGicParams::new(base, ConsensusForm::GicGeomean1, GicParams::default()),
        0.1,
    )
    .unwrap();
    let mut b = Vec::new();
    header(&mut b, &ParamSet::SymmetricGicFloor2(params).to_plain(), 2);
    b.extend_from_slice(&params.floor_share().to_bits().to_be_bytes());
    b.push(1);
    text(&mut b, "math-engine:base-counts");
    text(&mut b, "math-engine:extremity");
    b.push(0);
    b.push(0);
    b.extend_from_slice(&0u32.to_be_bytes());
    let n = MAX_PLAN_CANDIDATES as u32;
    b.extend_from_slice(&n.to_be_bytes());
    for id in 1..=n {
        b.extend_from_slice(&id.to_be_bytes());
        b.extend_from_slice(&1.0f64.to_bits().to_be_bytes());
    }
    b.extend_from_slice(&0u32.to_be_bytes());
    b.extend_from_slice(&0u32.to_be_bytes());
    b.extend_from_slice(&n.to_be_bytes());
    for id in 1..=n {
        b.extend_from_slice(&id.to_be_bytes());
    }
    b
}

/// What a read takes on the heap at its peak, measured, is within the bound
/// a loader reserves before it reads, and the plan it leaves is within it
/// too.
#[test]
fn a_read_peak_is_within_the_bound_a_loader_reserves() {
    for (name, bytes) in [("map", largest_map()), ("floor", largest_floor())] {
        assert!(bytes.len() <= MAX_STORED_BYTES, "{name}: {}", bytes.len());
        let before = LIVE.load(Ordering::SeqCst);
        PEAK.store(before, Ordering::SeqCst);
        let plan = StoredPlan::read(&bytes);
        let peak = PEAK.load(Ordering::SeqCst) - before;
        let plan = plan.unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(
            peak >= 0 && (peak as u64) <= MAX_READ_PEAK_BYTES,
            "{name}: peak {peak}, bound {MAX_READ_PEAK_BYTES}"
        );
        assert!(plan.charged_bytes() <= MAX_READ_PEAK_BYTES, "{name}");
        drop(plan);
    }
}
