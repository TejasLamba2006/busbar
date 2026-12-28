//! Lenient reading of provider JSON frames, matching the Go handlers' decoder options: unpaired
//! surrogate escapes are repaired and member names match without regard to case.

use serde_json::Value;

fn hex4(chars: &[char], at: usize) -> Option<u32> {
    let digits = chars.get(at..at + 4)?;
    u32::from_str_radix(&digits.iter().collect::<String>(), 16).ok()
}

/// Replaces every unpaired surrogate `\uXXXX` escape with U+FFFD so the text parses.
pub fn replace_lone_surrogates(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '\\' {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        let Some(&next) = chars.get(index + 1) else {
            out.push('\\');
            break;
        };
        if next != 'u' {
            out.push('\\');
            out.push(next);
            index += 2;
            continue;
        }
        match hex4(&chars, index + 2) {
            Some(0xD800..=0xDBFF)
                if chars.get(index + 6) == Some(&'\\')
                    && chars.get(index + 7) == Some(&'u')
                    && matches!(hex4(&chars, index + 8), Some(0xDC00..=0xDFFF)) =>
            {
                out.extend(&chars[index..index + 12]);
                index += 12;
            }
            Some(0xD800..=0xDFFF) => {
                out.push_str("\\ufffd");
                index += 6;
            }
            _ => {
                out.push_str("\\u");
                index += 2;
            }
        }
    }
    out
}

/// Lowercases every member name, recursively.
fn lowercase_keys(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, mut inner) in std::mem::take(map) {
                lowercase_keys(&mut inner);
                map.insert(key.to_ascii_lowercase(), inner);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(lowercase_keys),
        _ => {}
    }
}

/// Go `parseChatChunk`: a Chat Completions chunk read the way a provider may have spelled it.
/// Repeated members keep the last value, unpaired surrogates become U+FFFD, and a chunk whose
/// member names differ from the canonical lowercase ones only in case is read as the canonical
/// chunk. `None` when the text is no JSON at all.
pub fn parse_chat_chunk(text: &str) -> Option<Value> {
    let mut chunk = serde_json::from_str::<Value>(text)
        .or_else(|_| serde_json::from_str(&replace_lone_surrogates(text)))
        .ok()?;
    if let Some(object) = chunk.as_object()
        && !object.contains_key("choices")
        && object.keys().any(|key| key.eq_ignore_ascii_case("choices"))
    {
        lowercase_keys(&mut chunk);
    }
    Some(chunk)
}
