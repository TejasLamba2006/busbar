use base64::{Engine as _, engine::general_purpose::STANDARD};

pub(crate) const STANDARD_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
pub(crate) const CUSTOM_ALPHABET: &[u8; 64] =
    b"_doRTgHZBKcGVjlvpC,@aFSx#DPuNJme&i*MzLOEn)sUrthbf%Y^w.(kIQyXqWA!";

const fn character_map() -> [u8; 128] {
    let mut map = [0; 128];
    let mut i = 0;
    while i < 128 {
        map[i] = i as u8;
        i += 1;
    }
    i = 0;
    while i < 64 {
        map[STANDARD_ALPHABET[i] as usize] = CUSTOM_ALPHABET[i];
        i += 1;
    }
    map[b'=' as usize] = b'$';
    map
}

const CHARACTER_MAP: [u8; 128] = character_map();

pub(crate) fn encode_body(plaintext: &[u8]) -> Vec<u8> {
    let standard = STANDARD.encode(plaintext);
    let bytes = standard.as_bytes();
    let third = bytes.len() / 3;
    let mut encoded = Vec::with_capacity(bytes.len());
    encoded.extend_from_slice(&bytes[bytes.len() - third..]);
    encoded.extend_from_slice(&bytes[third..bytes.len() - third]);
    encoded.extend_from_slice(&bytes[..third]);
    encoded.iter_mut().for_each(|byte| {
        if *byte < 128 {
            *byte = CHARACTER_MAP[*byte as usize];
        }
    });
    encoded
}

/// Inverse of [`encode_body`], for asserting on what Qoder receives.
#[cfg(test)]
pub(crate) fn decode_body(encoded: &[u8]) -> Option<Vec<u8>> {
    let mut inverse = [0u8; 128];
    for (index, custom) in CUSTOM_ALPHABET.iter().enumerate() {
        inverse[*custom as usize] = STANDARD_ALPHABET[index];
    }
    inverse[b'$' as usize] = b'=';
    let reversed: Vec<u8> = encoded
        .iter()
        .map(|byte| match *byte {
            byte if byte < 128 && inverse[byte as usize] != 0 => inverse[byte as usize],
            byte => byte,
        })
        .collect();
    let third = reversed.len() / 3;
    let len = reversed.len();
    let rotated = [
        &reversed[len - third..],
        &reversed[third..len - third],
        &reversed[..third],
    ]
    .concat();
    STANDARD.decode(rotated).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qoder_encoding_reorders_and_substitutes_base64() {
        let custom = encode_body(b"Qoder WAF body");
        let mut inverse = [0u8; 128];
        for (index, encoded) in CUSTOM_ALPHABET.iter().enumerate() {
            inverse[*encoded as usize] = STANDARD_ALPHABET[index];
        }
        inverse[b'$' as usize] = b'=';
        let mut standard: Vec<u8> = custom.iter().map(|byte| inverse[*byte as usize]).collect();
        let third = standard.len() / 3;
        let len = standard.len();
        let decoded_order = [
            &standard[len - third..],
            &standard[third..len - third],
            &standard[..third],
        ]
        .concat();
        standard = decoded_order;
        assert_eq!(STANDARD.decode(standard).unwrap(), b"Qoder WAF body");
    }
}
