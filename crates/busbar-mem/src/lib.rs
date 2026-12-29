//! `memcpy`, `memmove` and `memcmp` for the x86_64 musl build. musl's own start `rep movsq` and a byte
//! loop for every copy and compare one byte at a time; a request makes thousands of copies, most of
//! them under 33 bytes. musl's arm64 versions are fast already.
//!
//! Only SSE2, which every x86_64 has.

// Without it the compiler may turn these loops into calls to the functions they implement.
#![no_builtins]
#![cfg(target_arch = "x86_64")]

use core::arch::asm;
use core::arch::x86_64::{__m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_storeu_si128};

/// From here on `rep movsq` is faster than the loop.
const LARGE: usize = 2048;

type Block = [__m128i; 4];

#[inline(always)]
unsafe fn load(from: *const u8) -> __m128i {
    unsafe { _mm_loadu_si128(from.cast()) }
}

#[inline(always)]
unsafe fn store(to: *mut u8, value: __m128i) {
    unsafe { _mm_storeu_si128(to.cast(), value) }
}

#[inline(always)]
unsafe fn load_block(from: *const u8) -> Block {
    unsafe { [load(from), load(from.add(16)), load(from.add(32)), load(from.add(48))] }
}

#[inline(always)]
unsafe fn store_block(to: *mut u8, block: Block) {
    unsafe {
        store(to, block[0]);
        store(to.add(16), block[1]);
        store(to.add(32), block[2]);
        store(to.add(48), block[3]);
    }
}

/// Copies the first and the last bytes as two values of `T`, which overlap in the middle. Both are
/// read before either is written.
#[inline(always)]
unsafe fn copy_ends<T: Copy>(to: *mut u8, from: *const u8, len: usize) {
    unsafe {
        let last = len - size_of::<T>();
        let (head, tail) = (from.cast::<T>().read_unaligned(), from.add(last).cast::<T>().read_unaligned());
        to.cast::<T>().write_unaligned(head);
        to.add(last).cast::<T>().write_unaligned(tail);
    }
}

/// `memmove`.
///
/// # Safety
/// `from` must be readable and `to` writable for `len` bytes. They may overlap.
#[inline(always)]
pub unsafe fn copy(to: *mut u8, from: *const u8, len: usize) {
    unsafe {
        match len {
            0 => {}
            1 => *to = *from,
            2..4 => copy_ends::<u16>(to, from, len),
            4..8 => copy_ends::<u32>(to, from, len),
            8..16 => copy_ends::<u64>(to, from, len),
            16..=32 => copy_ends::<__m128i>(to, from, len),
            33..=64 => copy_ends::<[__m128i; 2]>(to, from, len),
            65..=128 => copy_ends::<Block>(to, from, len),
            _ => copy_long(to, from, len),
        }
    }
}

#[inline(never)]
unsafe fn copy_long(to: *mut u8, from: *const u8, len: usize) {
    unsafe {
        if to.addr().wrapping_sub(from.addr()) < len {
            // `to` starts inside the source: from the end down.
            let head = load_block(from);
            let mut left = len;
            while left > 64 {
                left -= 64;
                store_block(to.add(left), load_block(from.add(left)));
            }
            store_block(to, head);
            return;
        }
        let apart = from.addr().wrapping_sub(to.addr()) >= len;
        if len >= LARGE && apart {
            let head = 16 - to.addr() % 16;
            store(to, load(from));
            asm!(
                "rep movsq",
                inout("rcx") (len - head) / 8 => _,
                inout("rdi") to.add(head) => _,
                inout("rsi") from.add(head) => _,
                options(nostack, preserves_flags),
            );
            to.add(len - 8).cast::<u64>().write_unaligned(from.add(len - 8).cast::<u64>().read_unaligned());
            return;
        }
        let tail = load_block(from.add(len - 64));
        let mut done = 0;
        while done + 64 < len {
            store_block(to.add(done), load_block(from.add(done)));
            done += 64;
        }
        store_block(to.add(len - 64), tail);
    }
}

/// `memcmp`.
///
/// # Safety
/// Both must be readable for `len` bytes.
#[inline(always)]
pub unsafe fn compare(a: *const u8, b: *const u8, len: usize) -> i32 {
    unsafe {
        if len < 16 {
            let mut at = 0;
            if len >= 8 {
                let (x, y) = (a.cast::<u64>().read_unaligned(), b.cast::<u64>().read_unaligned());
                if x != y {
                    return order(x.swap_bytes(), y.swap_bytes());
                }
                at = 8;
            }
            if len - at >= 4 {
                let (x, y) = (a.add(at).cast::<u32>().read_unaligned(), b.add(at).cast::<u32>().read_unaligned());
                if x != y {
                    return order(x.swap_bytes().into(), y.swap_bytes().into());
                }
                at += 4;
            }
            while at < len {
                let (x, y) = (*a.add(at), *b.add(at));
                if x != y {
                    return i32::from(x) - i32::from(y);
                }
                at += 1;
            }
            return 0;
        }
        let mut at = 0;
        loop {
            let same = _mm_movemask_epi8(_mm_cmpeq_epi8(load(a.add(at)), load(b.add(at))));
            if same != 0xffff {
                let first = at + (!same).trailing_zeros() as usize;
                return i32::from(*a.add(first)) - i32::from(*b.add(first));
            }
            if at + 16 == len {
                return 0;
            }
            at = (at + 16).min(len - 16);
        }
    }
}

#[inline(always)]
fn order(x: u64, y: u64) -> i32 {
    if x < y { -1 } else { 1 }
}

#[cfg(target_env = "musl")]
mod exported {
    use core::ffi::{c_int, c_void};

    #[unsafe(no_mangle)]
    unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, len: usize) -> *mut c_void {
        unsafe { super::copy(to.cast(), from.cast(), len) };
        to
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn memmove(to: *mut c_void, from: *const c_void, len: usize) -> *mut c_void {
        unsafe { super::copy(to.cast(), from.cast(), len) };
        to
    }

    #[unsafe(no_mangle)]
    unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, len: usize) -> c_int {
        unsafe { super::compare(a.cast(), b.cast(), len) }
    }
}
