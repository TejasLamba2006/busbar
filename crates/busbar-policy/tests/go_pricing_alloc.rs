use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use busbar_policy::pricing::match_pricing_pattern;

struct CountingAllocator;
static TRACK: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);

// Count only allocations made during the matcher loop; the Rust test harness allocates concurrently.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if TRACK.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

// go: internal/pricing/cost_test.go::TestMatchPricingPatternDoesNotAllocate
#[test]
fn matcher_does_not_allocate() {
    std::hint::black_box(match_pricing_pattern(
        "claude-*-sonnet-*",
        "claude-3-5-sonnet-20241022",
    ));
    let before = ALLOCATIONS.load(Ordering::Relaxed);
    TRACK.store(true, Ordering::Relaxed);
    for _ in 0..100 {
        std::hint::black_box(match_pricing_pattern(
            "claude-*-sonnet-*",
            "claude-3-5-sonnet-20241022",
        ));
    }
    TRACK.store(false, Ordering::Relaxed);
    assert_eq!(ALLOCATIONS.load(Ordering::Relaxed), before);
}
