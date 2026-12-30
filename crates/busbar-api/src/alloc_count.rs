//! What the current thread allocates while a measurement is open; other threads (the parallel test
//! harness) never move it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[derive(Clone, Copy, Default)]
struct Seen {
    count: usize,
    bytes: isize,
    peak: isize,
}

thread_local! {
    static SEEN: Cell<Option<Seen>> = const { Cell::new(None) };
}

fn note(bytes: isize) {
    SEEN.with(|seen| {
        if let Some(mut now) = seen.get() {
            now.count += usize::from(bytes > 0);
            now.bytes += bytes;
            now.peak = now.peak.max(now.bytes);
            seen.set(Some(now));
        }
    });
}

struct Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size() as isize);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        note(-(layout.size() as isize));
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn measure(run: impl FnOnce()) -> Seen {
    SEEN.with(|seen| seen.set(Some(Seen::default())));
    run();
    SEEN.with(|seen| seen.replace(None)).unwrap_or_default()
}

pub fn allocations_in(run: impl FnOnce()) -> usize {
    measure(run).count
}

/// The most bytes `run` held at one time.
pub fn peak_bytes_in(run: impl FnOnce()) -> usize {
    measure(run).peak.unsigned_abs()
}
