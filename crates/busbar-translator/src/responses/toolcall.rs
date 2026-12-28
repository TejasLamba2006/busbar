//! Tool-call item naming and custom freeform input helpers.
use serde_json::Value;

/// Extract `input` string from a Chat custom-tool argument wrapper.
pub(super) fn custom_input(arguments: &str) -> String {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|value| {
            value
                .get("input")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| arguments.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unwraps_only_string_input() {
        assert_eq!(custom_input(r#"{"input":"run"}"#), "run");
        assert_eq!(custom_input(r#"{"cmd":"ls"}"#), r#"{"cmd":"ls"}"#);
        assert_eq!(custom_input("bad"), "bad");
    }
}
