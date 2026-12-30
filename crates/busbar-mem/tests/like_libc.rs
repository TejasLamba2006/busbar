#![cfg(target_arch = "x86_64")]

const ROOM: usize = 9000;

fn pattern() -> Vec<u8> {
    (0..ROOM as u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect()
}

fn lengths() -> impl Iterator<Item = usize> {
    (0..=300).chain([511, 512, 513, 2046, 2047, 2048, 2049, 2055, 2063, 2064, 4096, 4099, 7000])
}

/// Every length and alignment, apart and overlapping both ways; nothing outside the target changes.
#[test]
fn copies_exactly_the_bytes_asked_for() {
    let source = pattern();
    for len in lengths() {
        for from in [0, 1, 7, 8, 15, 200] {
            for to in [0, 1, 3, 8, 9, 16, 31, 64, 190, 199, 201, 208, 264, 330, 1500] {
                let mut want = source.clone();
                let bytes: Vec<u8> = source[from..from + len].to_vec();
                want.splice(to..to + len, bytes);
                let mut got = source.clone();
                let base = got.as_mut_ptr();
                // SAFETY: both ranges end inside `got`.
                unsafe { busbar_mem::copy(base.add(to), base.add(from), len) };
                assert!(got == want, "overlapping: len {len} from {from} to {to}");

                let mut apart = vec![0xaa; ROOM];
                // SAFETY: as above, in two buffers.
                unsafe { busbar_mem::copy(apart.as_mut_ptr().add(to), source.as_ptr().add(from), len) };
                assert_eq!(apart[to..to + len], source[from..from + len]);
                assert!(apart[..to].iter().chain(&apart[to + len..]).all(|byte| *byte == 0xaa), "len {len} to {to}");
            }
        }
    }
}

#[test]
fn compares_like_slices_do() {
    let left = pattern();
    for len in lengths() {
        for (a, b) in [(0, 0), (1, 5), (8, 3)] {
            let mut right = vec![0; ROOM];
            right[b..b + len].copy_from_slice(&left[a..a + len]);
            // Past the end they differ, which must not be seen.
            right[b + len] = left[a + len].wrapping_add(1);
            // SAFETY: both ranges end inside their buffers.
            let compare = |right: &[u8]| unsafe { busbar_mem::compare(left.as_ptr().add(a), right.as_ptr().add(b), len) };
            assert_eq!(compare(&right), 0, "len {len}");
            for at in (0..len).step_by(1 + len / 40) {
                for change in [1, 0x80, 0xff] {
                    let old = right[b + at];
                    right[b + at] = old.wrapping_add(change);
                    // A later difference the other way must not count.
                    let later = (at + 1 < len).then(|| std::mem::replace(&mut right[b + len - 1], 0));
                    let want = left[a..a + len].cmp(&right[b..b + len]) as i32;
                    assert_eq!(compare(&right).signum(), want, "len {len} at {at}");
                    if let Some(later) = later {
                        right[b + len - 1] = later;
                    }
                    right[b + at] = old;
                }
            }
        }
    }
}
