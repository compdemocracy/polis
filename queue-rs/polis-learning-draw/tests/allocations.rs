//! Test binary only. The library forbids unsafe code.
use polis_learning_draw::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

#[path = "../src/test_data.rs"]
mod test_data;
use test_data::*;

struct Count;
static ALLOC: AtomicUsize = AtomicUsize::new(0);
#[global_allocator]
static COUNTER: Count = Count;

// Safety: layout and pointers pass through unchanged to the same allocator.
// No formatting, callbacks or further allocations happen inside the counter.
unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC.fetch_add(1, Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[test]
fn preloaded_memory_only() -> Result<(), Refusal> {
    let (id, bytes) = fixture(Variant::Votes);
    let model = Snapshot::load(&bytes, id, 901).ok_or(Refusal::Generation)?;
    let active = Some(Active {
        snapshot: &model,
        expected: &id,
        now_ms: 901,
    });
    let c = candidates::<64>();
    let h = history();
    let query = ShadowInput {
        active,
        mode: Mode::Shadow,
        history: &h,
        candidates: &c,
    };
    let counts: Vec<_> = (0..72)
        .map(|tid| importance::Counts {
            tid,
            responses: 50,
            marked: (tid % 8) as u32,
        })
        .collect();
    let profile = importance::Profile::new(&model, &id, &counts)?;
    let before = ALLOC.load(Relaxed);
    for arm in [
        Arm::Learning,
        Arm::Base,
        Arm::Uniform,
        Arm::HalfLearning,
        Arm::TenthLearning,
        Arm::Guarded,
        Arm::ProtectedMax,
    ] {
        let plan = black_box(&query).plan(arm)?;
        black_box(plan.draw(0.43)?);
    }
    for arm in [Arm::Guarded, Arm::ProtectedMax] {
        black_box(black_box(&query).reserve(arm)?.draw(0.23)?);
    }
    for mode in importance::Weighting::ALL {
        black_box(black_box(&query).important(&profile, mode)?.draw(0.4)?);
    }
    let stage = pair::challenge(Mode::Shadow, Variant::Votes, black_box(c[0]), 0.55)
        .map_err(|_| Refusal::Off)?;
    let second = stage.second(black_box(&c), 0.6);
    let check = black_box(stage.finish(active, &h, second));
    assert_eq!(before, ALLOC.load(Relaxed));
    assert!(matches!(
        check.decision,
        pair::Decision::FirstBetter | pair::Decision::SecondBetter
    ));
    Ok(())
}
