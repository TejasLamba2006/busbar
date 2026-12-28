use busbar_core::{Error, Result};

const RATE: usize = 136;
const DIGEST: usize = 32;
const MAX_DIFFICULTY: usize = 250_000;
const ROUND_CONSTANTS: [u64; 24] = [
    0x0000000000000001,
    0x0000000000008082,
    0x800000000000808a,
    0x8000000080008000,
    0x000000000000808b,
    0x0000000080000001,
    0x8000000080008081,
    0x8000000000008009,
    0x000000000000008a,
    0x0000000000000088,
    0x0000000080008009,
    0x000000008000000a,
    0x000000008000808b,
    0x800000000000008b,
    0x8000000000008089,
    0x8000000000008003,
    0x8000000000008002,
    0x8000000000000080,
    0x000000000000800a,
    0x800000008000000a,
    0x8000000080008081,
    0x8000000000008080,
    0x0000000080000001,
    0x8000000080008008,
];
const ROTATIONS: [u32; 25] = [
    0, 1, 62, 28, 27, 36, 44, 6, 55, 20, 3, 10, 43, 25, 39, 41, 45, 15, 21, 8, 18, 2, 61, 56, 14,
];

type State = [u64; 25];

fn permute(state: &mut State) {
    let mut b = [0_u64; 25];
    for &round_constant in &ROUND_CONSTANTS[1..24] {
        let mut c = [0_u64; 5];
        for x in 0..5 {
            c[x] = state[x] ^ state[x + 5] ^ state[x + 10] ^ state[x + 15] ^ state[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                state[x + 5 * y] ^= d;
            }
        }
        for y in 0..5 {
            for x in 0..5 {
                let lane = x + 5 * y;
                b[y + 5 * ((2 * x + 3 * y) % 5)] = state[lane].rotate_left(ROTATIONS[lane]);
            }
        }
        for y in 0..5 {
            let row = 5 * y;
            for x in 0..5 {
                state[x + row] = b[x + row] ^ (!b[(x + 1) % 5 + row] & b[(x + 2) % 5 + row]);
            }
        }
        state[0] ^= round_constant;
    }
}

fn xor_byte(state: &mut State, pos: usize, byte: u8) {
    state[pos / 8] ^= u64::from(byte) << (8 * (pos % 8));
}

#[cfg_attr(not(test), expect(dead_code, reason = "Go deepseek_web_pow.go:151 reference digest verifies nonce solver"))]
pub(super) fn hash_v1(input: &[u8]) -> [u8; DIGEST] {
    let mut state = [0_u64; 25];
    let mut offset = 0;
    while offset + RATE <= input.len() {
        for (pos, byte) in input[offset..offset + RATE].iter().enumerate() {
            xor_byte(&mut state, pos, *byte);
        }
        permute(&mut state);
        offset += RATE;
    }
    let tail = &input[offset..];
    for (pos, byte) in tail.iter().enumerate() {
        xor_byte(&mut state, pos, *byte);
    }
    xor_byte(&mut state, tail.len(), 0x06);
    xor_byte(&mut state, RATE - 1, 0x80);
    permute(&mut state);
    let mut out = [0_u8; DIGEST];
    for (index, lane) in state[..DIGEST / 8].iter().enumerate() {
        out[index * 8..index * 8 + 8].copy_from_slice(&lane.to_le_bytes());
    }
    out
}

pub(super) fn solve(prefix: &str, challenge: &str, difficulty: usize) -> Result<usize> {
    if !(1..=MAX_DIFFICULTY).contains(&difficulty) {
        return Err(Error::bad_request(format!(
            "deepseek-web: pow difficulty {difficulty} out of range 1-{MAX_DIFFICULTY}"
        )));
    }
    let target = hex::decode(challenge).map_err(|_| {
        Error::bad_request(format!(
            "deepseek-web: pow challenge must be {} hex characters",
            DIGEST * 2
        ))
    })?;
    let target: [u8; DIGEST] = target.try_into().map_err(|_| {
        Error::bad_request(format!(
            "deepseek-web: pow challenge must be {} hex characters",
            DIGEST * 2
        ))
    })?;
    let prefix = prefix.as_bytes();
    let mut base = [0_u64; 25];
    let mut offset = 0;
    while offset + RATE <= prefix.len() {
        for (pos, byte) in prefix[offset..offset + RATE].iter().enumerate() {
            xor_byte(&mut base, pos, *byte);
        }
        permute(&mut base);
        offset += RATE;
    }
    let tail_len = prefix.len() - offset;
    for nonce in 0..difficulty {
        let mut state = base;
        for (pos, byte) in prefix[offset..].iter().enumerate() {
            xor_byte(&mut state, pos, *byte);
        }
        let digits = nonce.to_string();
        let mut pos = tail_len;
        for byte in digits.bytes() {
            xor_byte(&mut state, pos, byte);
            pos += 1;
            if pos == RATE {
                permute(&mut state);
                pos = 0;
            }
        }
        xor_byte(&mut state, pos, 0x06);
        xor_byte(&mut state, RATE - 1, 0x80);
        permute(&mut state);
        let mut matches = true;
        for (index, lane) in state[..DIGEST / 8].iter().enumerate() {
            let mut expected = [0_u8; 8];
            expected.copy_from_slice(&target[index * 8..index * 8 + 8]);
            if *lane != u64::from_le_bytes(expected) {
                matches = false;
                break;
            }
        }
        if matches {
            return Ok(nonce);
        }
    }
    Err(Error::bad_request(format!(
        "deepseek-web: no proof-of-work nonce within {difficulty} candidates"
    )))
}

#[cfg(test)]
#[path = "deepseek_web_pow_go_test.rs"]
mod go_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    // go: internal/proxy/executor/deepseek_web_pow_test.go::TestDeepSeekHashV1Vectors
    fn deepseek_hash_v1_vectors() {
        for (input, expected) in [
            (
                "1122334455667788_1778891543095_0",
                "311b26ae1e0fe7375e242958ce46db5552a6c67fea3f96880dcd846c63a74286",
            ),
            (
                "1122334455667788_1778891543095_1",
                "526f9103dfe22bcda9481b7f304a157b8edb18c5bb96a2061eefec1fbd0db706",
            ),
            (
                "vector_42_0",
                "1813da791ddac0da3a225e5878ff3d3ea07577e048f8e9575b82a274b71e3810",
            ),
            (
                "vector_42_1",
                "b582fdb4f83662baec734e23373efc860515c03c40decbef076697eb5832f83c",
            ),
            (
                "vector_42_2",
                "48b348ad54c372f78ccb6a26cbf156668f4c6a5b7d5a1cf19ccd78888586019b",
            ),
            (
                "vector_42_3",
                "2ffed26ea9e1d6f4bbe49a266d98fe04ad9a5ad4c6d765862de8d18c513c3815",
            ),
            (
                "bb_1778891543095_0",
                "705e5d630f02d09a8179c6a0fcb0caf7265f08fb206fadca0301224f4422fc64",
            ),
        ] {
            assert_eq!(hex::encode(hash_v1(input.as_bytes())), expected);
        }
    }

    #[test]
    // go: internal/proxy/executor/deepseek_web_pow_test.go::TestFindDeepSeekPowNonce
    fn finds_nonce_with_incremental_prefix() {
        let prefix = "1122334455667788_1778891543095_";
        assert_eq!(
            solve(
                prefix,
                "311b26ae1e0fe7375e242958ce46db5552a6c67fea3f96880dcd846c63a74286",
                2
            )
            .unwrap(),
            0
        );
        assert!(
            solve(
                prefix,
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                64
            )
            .is_err()
        );
        assert!(solve(prefix, "not-hex", 2).is_err());
        assert!(solve(prefix, "00", 2).is_err());
        assert!(
            solve(
                prefix,
                "311b26ae1e0fe7375e242958ce46db5552a6c67fea3f96880dcd846c63a74286",
                MAX_DIFFICULTY + 1
            )
            .is_err()
        );
    }
}
