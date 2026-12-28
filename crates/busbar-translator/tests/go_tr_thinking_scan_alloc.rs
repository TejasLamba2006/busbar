use busbar_translator::thinking::body_mentions_thinking;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct CountingAllocator;

thread_local! {
    // Const-initialised, destructor-free: touching it never allocates.
    static TRACK: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<usize> = const { Cell::new(0) };
}

fn count_one() {
    if TRACK.with(Cell::get) {
        ALLOCATIONS.with(|count| count.set(count.get() + 1));
    }
}

// Counts only allocations the measuring thread makes: the test harness allocates on others.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_one();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }
    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count_one();
        unsafe { System.realloc(pointer, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

// go: internal/thinking/scan_test.go::TestBodyMentionsThinkingDoesNotCopyTheBody
#[test]
fn body_mentions_thinking_does_not_copy_the_body() {
    // The scan runs on every request, so it must not allocate (the string conversion it
    // replaced copied the whole body per call).
    let body = r#"{"model":"gpt-5","messages":[{"role":"user","content":"hello"}],"#
        .repeat(2000)
        .replace("],", "],\n");
    let body = body.as_bytes();
    TRACK.with(|track| track.set(true));
    for _ in 0..20 {
        assert!(!body_mentions_thinking(body), "unexpected hit");
    }
    TRACK.with(|track| track.set(false));
    assert_eq!(
        ALLOCATIONS.with(Cell::get),
        0,
        "body_mentions_thinking allocated; it must scan the borrowed body"
    );
}
