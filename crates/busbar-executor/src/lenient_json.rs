//! Parse an upstream JSON document the way Go's `handlerutil.UpstreamBody` options do:
//! invalid UTF-8 and unpaired surrogate escapes are repaired instead of rejected, so a
//! provider frame carrying such a payload next to an `error` key is still seen.

use serde_json::{Map, Value};

pub(crate) fn parse(payload: &[u8]) -> Option<Value> {
    if let Ok(value) = serde_json::from_slice(payload) {
        return Some(value);
    }
    let text = String::from_utf8_lossy(payload);
    serde_json::from_str(&replace_lone_surrogates(&text)).ok()
}

/// Case-insensitive member lookup (Go matches names case-insensitively on upstream bodies).
pub(crate) fn field<'a>(object: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    object.get(name).or_else(|| {
        object
            .iter()
            .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
    })
}

pub(crate) use busbar_translator::shared::lenient_json::replace_lone_surrogates;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_invalid_utf8_and_lone_surrogates() {
        assert!(parse(b"{\"a\":\"x\xff\"}").is_some());
        assert!(parse(br#"{"a":"\ud83d"}"#).is_some());
        assert_eq!(
            parse(br#"{"a":"\ud83d\ude00"}"#).unwrap()["a"],
            Value::String("\u{1F600}".into())
        );
        assert!(parse(br#"{"a":"#).is_none());
    }
}
