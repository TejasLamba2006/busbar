//! Recovery from a thinking block Anthropic refuses: its signature belongs to the account that
//! wrote it, so a conversation that moved to another account is answered with a 400.

use serde_json::Value;

/// Whether `status` and `body` are Anthropic's "Invalid `signature` in `thinking` block".
pub(crate) fn rejected(provider: &str, status: u16, body: &[u8]) -> bool {
    if status != 400
        || !(matches!(provider, "claude" | "anthropic") || provider.starts_with("anthropic-compatible-"))
    {
        return false;
    }
    let text = String::from_utf8_lossy(body)
        .to_ascii_lowercase()
        .replace(['`', '\'', '"', '\\'], "");
    text.contains("invalid signature in thinking block")
}

fn has_block(message: &Value, kind: &str) -> bool {
    message["content"]
        .as_array()
        .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == kind))
}

/// Drops the thinking of past assistant turns; `None` when there was none to drop. The turns of
/// the tool call still running keep theirs, because Anthropic requires it there.
pub(crate) fn without_past_thinking(body: &Value) -> Option<Value> {
    let messages = body.get("messages")?.as_array()?;
    let mut active = messages.len();
    if messages.last().is_some_and(|last| last["role"] == "assistant" && has_block(last, "tool_use")) {
        active -= 1;
    }
    while active > 0 && messages[active - 1]["role"] == "user" && has_block(&messages[active - 1], "tool_result") {
        match messages[..active - 1].iter().rposition(|message| message["role"] == "assistant") {
            Some(call) if has_block(&messages[call], "tool_use") => active = call,
            _ => break,
        }
    }
    let past = |block: &Value| matches!(block["type"].as_str(), Some("thinking" | "redacted_thinking"));
    if !messages[..active]
        .iter()
        .any(|message| message["role"] == "assistant" && message["content"].as_array().is_some_and(|blocks| blocks.iter().any(past)))
    {
        return None;
    }
    let mut body = body.clone();
    let messages = body["messages"].as_array_mut()?;
    let running = messages.split_off(active);
    messages.retain_mut(|message| {
        if message["role"] != "assistant" {
            return true;
        }
        let Some(blocks) = message["content"].as_array_mut() else {
            return true;
        };
        let before = blocks.len();
        blocks.retain(|block| !past(block));
        // A turn that held only thinking has nothing left to say, and empty content is refused.
        before == blocks.len() || !blocks.is_empty()
    });
    messages.extend(running);
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn drops_past_thinking_and_keeps_the_running_tool_call() {
        let thinking = json!({"type":"thinking","thinking":"t","signature":"s"});
        let call = |id: &str| json!({"role":"assistant","content":[thinking, {"type":"tool_use","id":id,"name":"n","input":{}}]});
        let result = |id: &str| json!({"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":"ok"}]});
        let body = json!({"messages":[
            {"role":"user","content":"a"},
            {"role":"assistant","content":[thinking, {"type":"text","text":"b"}]},
            {"role":"assistant","content":[{"type":"redacted_thinking","data":"x"}]},
            {"role":"user","content":"c"},
            call("1"), result("1"), call("2"), result("2"),
        ]});
        let out = without_past_thinking(&body).expect("changed");
        assert_eq!(out["messages"].as_array().unwrap().len(), 7);
        assert_eq!(out["messages"][1]["content"], json!([{"type":"text","text":"b"}]));
        assert_eq!(out["messages"][3], call("1"));
        assert_eq!(out["messages"][5], call("2"));
        assert!(without_past_thinking(&out).is_none());
    }

    #[test]
    fn matches_only_the_signature_refusal() {
        let body = br#"{"type":"error","error":{"type":"invalid_request_error","message":"messages.1.content.0: Invalid `signature` in `thinking` block"}}"#;
        assert!(rejected("claude", 400, body));
        assert!(rejected("anthropic-compatible-x", 400, body));
        assert!(!rejected("openai", 400, body));
        assert!(!rejected("claude", 429, body));
        assert!(!rejected("claude", 400, b"max_tokens is too large"));
    }
}
