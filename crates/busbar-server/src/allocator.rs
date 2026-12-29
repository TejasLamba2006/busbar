//! mimalloc for the musl builds, SQLite's C allocations included (the `override` feature).

use libmimalloc_sys::{mi_option_get, mi_option_set, mi_option_t};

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
