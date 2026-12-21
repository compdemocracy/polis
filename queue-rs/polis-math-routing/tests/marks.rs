//! Compile the capture independently of job admission.
#[path = "../src/marks.rs"]
pub mod marks;
#[path = "../src/visible.rs"]
pub mod visible;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[cfg(feature = "jobs-integration")]
#[path = "marks/database.rs"]
mod database;

struct Counting;
thread_local! {
    static USAGE: Cell<Option<(i64, i64)>> = const { Cell::new(None) };
}

fn account(delta: i64) {
    USAGE.with(|usage| {
        if let Some((live, peak)) = usage.get() {
            let now = live + delta;
            usage.set(Some((now, peak.max(now))));
        }
    });
}

// SAFETY: Forward the original layouts to System. The const thread-local
// counters allocate nothing. GlobalAlloc's default realloc counts both buffers.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller supplied this layout for allocation.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            account(layout.size() as i64);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        account(-(layout.size() as i64));
        // SAFETY: same system allocator, pointer and layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn measured<T>(f: impl FnOnce() -> T) -> (T, i64) {
    USAGE.with(|u| u.set(Some((0, 0))));
    let result = f();
    let peak = USAGE.with(|u| u.take().unwrap_or_default().1);
    (result, peak)
}

#[test]
fn peak_bytes_for_history_membership_and_aggregate_output() -> anyhow::Result<()> {
    let (result, peak) = measured(|| {
        let capture = marks::tests::many_responses()?;
        assert!(!capture.aggregates.marks.is_empty());
        capture.bytes()
    });
    let bytes = result?;
    assert!(peak > bytes.len() as i64);
    eprintln!(
        "10000 responses, 1000 group members, 10 comments: peak {peak} bytes, aggregate {} bytes",
        bytes.len()
    );
    Ok(())
}
