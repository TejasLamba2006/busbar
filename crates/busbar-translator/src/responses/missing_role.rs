//! Responses message-role validation.
use serde_json::Value;

/// Name required field when a Responses message cannot be bridged to Chat.
pub(super) fn missing_role_parameter(items: &[Value]) -> Option<String> {
    items
        .iter()
        .enumerate()
        .find_map(|(index, item)| roleless(item).then(|| format!("input[{index}].role")))
}
fn roleless(item: &Value) -> bool {
    let Some(fields) = item.as_object() else {
        return false;
    };
    let role = fields.get("role");
    let missing = role.is_none_or(Value::is_null) || role.is_some_and(|v| v.as_str() == Some(""));
    if !missing {
        return false;
    }
    match fields.get("type") {
        Some(Value::String(kind)) => kind == "message",
        Some(_) => false,
        None => fields.contains_key("content"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_only_malformed_messages() {
        assert_eq!(
            missing_role_parameter(&[serde_json::json!({"type":"message"})]),
            Some("input[0].role".into())
        );
        assert_eq!(
            missing_role_parameter(&[serde_json::json!({"type":"function_call"})]),
            None
        );
    }

    #[test]
    fn roleless_message_matrix_matches_go_cases() {
        for (item, want) in [
            (serde_json::json!({"type":"message","content":"hi"}), true),
            (
                serde_json::json!({"type":"message","role":null,"content":"hi"}),
                true,
            ),
            (
                serde_json::json!({"type":"message","role":"","content":"hi"}),
                true,
            ),
            (serde_json::json!({"content":"hi"}), true),
            (
                serde_json::json!({"type":"message","role":"user","content":"hi"}),
                false,
            ),
            (serde_json::json!({"role":"user","content":"hi"}), false),
            (
                serde_json::json!({"type":"function_call","content":"hi"}),
                false,
            ),
            (
                serde_json::json!({"type":"message","role":7,"content":"hi"}),
                false,
            ),
            (serde_json::json!({"id":"item_1"}), false),
        ] {
            assert_eq!(roleless(&item), want, "{item}");
        }
        assert_eq!(
            missing_role_parameter(&[
                serde_json::json!({"role":"user"}),
                serde_json::json!({"content":"hi"})
            ]),
            Some("input[1].role".into())
        );
    }
}
