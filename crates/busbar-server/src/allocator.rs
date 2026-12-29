//! mimalloc for the musl builds, SQLite's C allocations included (the `override` feature).

use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use libmimalloc_sys::{mi_collect, mi_option_get, mi_option_set, mi_option_t};

#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

// The bindings do not name these two.
const PURGE_DELAY: mi_option_t = 15;
const GENERIC_COLLECT: mi_option_t = 34;

/// mimalloc keeps freed memory for speed: twice the peak memory of musl's malloc. Call it before
/// other threads start.
pub fn keep_memory_low() {
    // SAFETY: plain system and option calls; no other thread exists yet.
    unsafe {
        // Where the system uses huge pages for everything, each thread's few kilobytes would take 2 MB.
        libc::prctl(libc::PR_SET_THP_DISABLE, 1, 0, 0, 0);
        // Only a value still at its default is changed, so MIMALLOC_* variables keep working.
        for (option, default, value) in [(PURGE_DELAY, 1000, 0), (GENERIC_COLLECT, 10_000, 500)] {
            if mi_option_get(option) == default {
                mi_option_set(option, value);
            }
        }
    }
}

/// How long an idle blocking thread stays (tokio: 10 s). Its free memory goes back when it ends.
pub const BLOCKING_THREAD_LIFE: Duration = Duration::from_secs(2);

/// Raised when idle threads should give their free memory back.
static TRIM: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static TRIMMED: Cell<usize> = const { Cell::new(0) };
}

/// Runs whenever a runtime thread goes idle. A thread's free memory can only be given back by the
/// thread itself.
pub fn trim_if_asked() {
    let asked = TRIM.load(Ordering::Relaxed);
    if TRIMMED.replace(asked) != asked {
        // SAFETY: collects this thread's own heap.
        unsafe { mi_collect(true) };
    }
}

/// After a busy stretch, asks every runtime thread to give back its free memory: at once, and again
/// as blocking threads and unused connections end and leave more behind.
pub async fn trim_after_load() {
    const TICK: Duration = Duration::from_secs(1);
    let runtime = tokio::runtime::Handle::current().metrics();
    let busy = || (0..runtime.num_workers()).map(|worker| runtime.worker_total_busy_duration(worker)).sum::<Duration>();
    let (mut before, mut idle_ticks) = (busy(), usize::MAX);
    loop {
        tokio::time::sleep(TICK).await;
        let now = busy();
        if now - before > TICK / 20 {
            idle_ticks = 0;
        } else {
            idle_ticks = idle_ticks.saturating_add(1);
        }
        if matches!(idle_ticks, 1 | 3 | 9 | 27) {
            TRIM.fetch_add(1, Ordering::Relaxed);
            // A sleeping worker has to wake to do it: keep each one busy for a moment.
            for _ in 0..runtime.num_workers() {
                tokio::spawn(async { std::thread::sleep(Duration::from_millis(1)) });
            }
        }
        before = busy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_option_numbers_match_this_version_of_mimalloc() {
        // SAFETY: reads and writes two process-wide numbers.
        unsafe {
            assert_eq!(mi_option_get(PURGE_DELAY), 1000);
            assert_eq!(mi_option_get(GENERIC_COLLECT), 10_000);
            keep_memory_low();
            assert_eq!(mi_option_get(PURGE_DELAY), 0);
            assert_eq!(mi_option_get(GENERIC_COLLECT), 500);
        }
    }

    #[test]
    fn sqlite_allocates_from_mimalloc() {
        // SAFETY: a fresh block from C's malloc, freed once.
        unsafe {
            let block = libc::malloc(100);
            assert!(libmimalloc_sys::mi_is_in_heap_region(block));
            libc::free(block);
        }
    }
}
