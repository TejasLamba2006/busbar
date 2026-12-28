use serde_json::Value;
use sha2::{Digest, Sha256};

pub fn conversation_fingerprint(body: &Value) -> String {
    if let Some(session) = body
        .pointer("/metadata/user_id")
        .and_then(Value::as_str)
        .and_then(claude_session)
    {
        return fingerprint(&format!("claude-session:{session}"));
    }
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return String::new();
    };
    for message in messages {
        if message.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(content) = message.get("content") else {
            continue;
        };
        let text = typed_user_text(content);
        if !text.is_empty() {
            return fingerprint(&text);
        }
        if !content.is_null() {
            return fingerprint(&content.to_string());
        }
    }
    String::new()
}

pub fn detect_new_turn(body: &Value) -> bool {
    let Some(messages) = body.get("messages").and_then(Value::as_array) else {
        return true;
    };
    for message in messages.iter().rev() {
        match message.get("role").and_then(Value::as_str) {
            Some("tool") => return false,
            Some("user") => return content_has_text(message.get("content")),
            _ => continue,
        }
    }
    true
}

pub fn binds_conversation(members: &[String]) -> bool {
    members
        .iter()
        .filter_map(|member| {
            member
                .split_once('/')
                .map(|(provider, _)| busbar_providers::registry::resolve_alias(provider))
        })
        .any(|provider| {
            busbar_providers::registry::get(provider).is_some_and(|config| config.binds_conversations)
        })
}

fn claude_session(user_id: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<Value>(user_id)
        && let Some(session) = value.get("session_id").and_then(Value::as_str)
    {
        return Some(session.to_owned());
    }
    user_id
        .strip_prefix("claude:")
        .filter(|session| !session.is_empty())
        .map(str::to_owned)
}

fn typed_user_text(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.trim().to_owned();
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|part| {
            matches!(
                part.get("type").and_then(Value::as_str),
                None | Some("text")
            )
        })
        .filter_map(|part| part.get("text").and_then(Value::as_str))
        .map(str::trim)
        .filter(|text| !text.is_empty() && !text.starts_with("<system-reminder>"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn content_has_text(content: Option<&Value>) -> bool {
    let Some(content) = content else {
        return false;
    };
    if content.as_str().is_some_and(|text| !text.is_empty()) {
        return true;
    }
    content.as_array().is_some_and(|parts| {
        parts.iter().any(|part| {
            part.get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty())
        })
    })
}

fn fingerprint(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    hex::encode(digest)[..32].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn metadata_and_typed_prompt_keep_identity_stable_across_tool_results() {
        let first = json!({"metadata":{"user_id":"{\"session_id\":\"sess-1\"}"},"messages":[{"role":"user","content":"first"}]});
        let second = json!({"metadata":{"user_id":"claude:sess-1"},"messages":[{"role":"user","content":[{"type":"text","text":"<system-reminder>changed</system-reminder>"},{"type":"text","text":"first"},{"type":"tool_result","content":"new"}]}]});
        assert_eq!(
            conversation_fingerprint(&first),
            conversation_fingerprint(&second)
        );
        let a = json!({"messages":[{"role":"user","content":[{"type":"text","text":"question"},{"type":"tool_result","content":"one"}]}]});
        let b = json!({"messages":[{"role":"user","content":[{"type":"tool_result","content":"two"},{"type":"text","text":"question"}]}]});
        assert_eq!(conversation_fingerprint(&a), conversation_fingerprint(&b));
        assert_ne!(
            conversation_fingerprint(&a),
            conversation_fingerprint(&json!({"messages":[{"role":"user","content":"other"}]}))
        );
    }

    #[test]
    fn turn_detection_and_provider_binding_are_explicit() {
        assert!(!detect_new_turn(
            &json!({"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"x"},{"role":"tool","content":"ok"}]})
        ));
        assert!(!binds_conversation(&["deepseek/model".into()]));
        assert!(binds_conversation(&["free-pi/model".into()]));
    }
}
