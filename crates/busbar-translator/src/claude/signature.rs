//! Claude thinking-signature verification used to retain valid history blocks.

use base64::{Engine, engine::general_purpose::STANDARD};

const MAX_SIGNATURE_BYTES: usize = 32 * 1024 * 1024;

/// Checks Claude's E/R signature envelopes and CAIS/CAQS protobuf envelope.
pub fn is_valid_claude_signature(raw: &str) -> bool {
    let signature = strip_cache_prefix(raw);
    let compact = normalize_signature(signature);
    if compact.is_empty() || compact.len() > MAX_SIGNATURE_BYTES {
        return false;
    }
    match compact.as_bytes()[0] {
        b'E' => STANDARD
            .decode(compact)
            .is_ok_and(|bytes| bytes.first() == Some(&0x12)),
        b'R' => STANDARD
            .decode(compact)
            .ok()
            .filter(|outer| outer.first() == Some(&b'E'))
            .and_then(|outer| {
                std::str::from_utf8(&outer)
                    .ok()
                    .and_then(|inner| STANDARD.decode(inner).ok())
            })
            .is_some_and(|inner| inner.first() == Some(&0x12)),
        b'C' => compact
            .strip_prefix('C')
            .and_then(|payload| STANDARD.decode(payload).ok())
            .is_some_and(|payload| valid_cais(&payload)),
        _ => false,
    }
}

/// Reports whether signature has a known Claude envelope prefix.
pub fn has_claude_signature_prefix(raw: &str) -> bool {
    matches!(
        strip_cache_prefix(raw).as_bytes().first(),
        Some(b'E' | b'R' | b'C')
    )
}

fn strip_cache_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .split_once('#')
        .map_or(trimmed, |(_, suffix)| suffix.trim())
}

fn normalize_signature(raw: &str) -> String {
    raw.chars()
        .filter(|character| {
            !matches!(
                character,
                ' ' | '\t'
                    | '\n'
                    | '\r'
                    | '\u{200b}'
                    | '\u{200c}'
                    | '\u{200d}'
                    | '\u{2060}'
                    | '\u{feff}'
            )
        })
        .collect()
}

fn valid_cais(payload: &[u8]) -> bool {
    if payload.first() != Some(&0x0a) {
        return false;
    }
    let Some(fields) = protobuf_fields(payload) else {
        return false;
    };
    let magic = fields.iter().any(|(number, wire, value)| {
        *number == 1 && *wire == 2 && value.starts_with(b"claude.ai ")
    });
    let caqs = fields.iter().any(|(number, wire, value)| {
        *number == 2
            && *wire == 2
            && protobuf_fields(value).is_some_and(|inner| {
                inner
                    .iter()
                    .any(|(field, kind, text)| *field == 1 && *kind == 2 && *text == b"CAQS")
            })
    });
    magic && caqs
}

fn protobuf_fields(mut input: &[u8]) -> Option<Vec<(u64, u8, &[u8])>> {
    let mut fields = Vec::new();
    while !input.is_empty() {
        let (tag, count) = varint(input)?;
        input = input.get(count..)?;
        let number = tag >> 3;
        let wire = (tag & 7) as u8;
        if number == 0 {
            return None;
        }
        let value: &[u8];
        match wire {
            0 => {
                let (_, size) = varint(input)?;
                value = &[];
                input = input.get(size..)?;
            }
            1 => {
                value = input.get(..8)?;
                input = input.get(8..)?;
            }
            2 => {
                let (size, width) = varint(input)?;
                input = input.get(width..)?;
                let size = usize::try_from(size).ok()?;
                value = input.get(..size)?;
                input = input.get(size..)?;
            }
            5 => {
                value = input.get(..4)?;
                input = input.get(4..)?;
            }
            _ => return None,
        }
        fields.push((number, wire, value));
    }
    Some(fields)
}

fn varint(input: &[u8]) -> Option<(u64, usize)> {
    let mut result = 0_u64;
    for (index, byte) in input.iter().copied().take(10).enumerate() {
        let shift = (index * 7) as u32;
        let part = u64::from(byte & 0x7f).checked_shl(shift)?;
        result |= part;
        if byte & 0x80 == 0 {
            return Some((result, index + 1));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    fn cais(magic: &str, inner_magic: &str) -> String {
        let mut inner = vec![0x0a, inner_magic.len() as u8];
        inner.extend(inner_magic.as_bytes());
        let mut outer = vec![0x0a, magic.len() as u8];
        outer.extend(magic.as_bytes());
        outer.extend([0x12, inner.len() as u8]);
        outer.extend(inner);
        STANDARD.encode(outer)
    }

    #[test]
    fn validates_all_envelopes_prefix_normalization_and_cache_key() {
        let valid = format!("C{}", cais("claude.ai 2026-01-08", "CAQS"));
        assert!(is_valid_claude_signature(&valid));
        assert!(has_claude_signature_prefix(&valid));
        assert!(!is_valid_claude_signature(&format!(
            "C{}",
            cais("evil.example", "CAQS")
        )));
        assert!(!is_valid_claude_signature(&format!(
            "C{}",
            cais("claude.ai version", "XAQS")
        )));
        let encoded = STANDARD.encode([0x12, 1, 2, 3]);
        let signature = format!("E{}", encoded.trim_start_matches('E'));
        assert!(is_valid_claude_signature(&format!("cache#{}", signature)));
        let spaced = signature.replace('A', "A\u{200d}");
        assert!(is_valid_claude_signature(&spaced));
        assert!(!is_valid_claude_signature("EAAAA"));
        assert!(!is_valid_claude_signature(&format!(
            "E{}",
            "A".repeat(MAX_SIGNATURE_BYTES)
        )));
        assert!(!is_valid_claude_signature("R"));
    }
}
