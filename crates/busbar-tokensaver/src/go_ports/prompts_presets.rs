use super::*;
use crate::prompts_presets::{PromptPair, inject_prompt_pairs};

fn lane(body: &Value, key: &str) -> Vec<String> {
    body[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m.is_object())
        .map(|m| {
            let text = m["content"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| {
                    m["content"].as_array().map(|b| {
                        b.iter()
                            .filter_map(|b| b["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n\n")
                    })
                })
                .unwrap_or_default();
            format!("{}:{text}", m["role"].as_str().unwrap_or(""))
        })
        .collect()
}

fn pair() -> Vec<PromptPair> {
    vec![PromptPair {
        user: "EX USER".into(),
        assistant: "EX ASSISTANT".into(),
    }]
}

// go: internal/tokensaver/prompts_presets_test.go::TestInjectPromptPairs
#[test]
fn inject_prompt_pairs_cases() {
    for (name, body, claude, key, want) in [
        (
            "claude prepends pairs before the original messages",
            r#"{"system":"base","messages":[{"role":"user","content":"hi"}]}"#,
            true,
            "messages",
            vec!["user:EX USER", "assistant:EX ASSISTANT", "user:hi"],
        ),
        (
            "chat prepends pairs after the leading system turn",
            r#"{"messages":[{"role":"system","content":"base"},{"role":"user","content":"hi"}]}"#,
            false,
            "messages",
            vec![
                "system:base",
                "user:EX USER",
                "assistant:EX ASSISTANT",
                "user:hi",
            ],
        ),
        (
            "chat prepends pairs when the body has no system turn",
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            false,
            "messages",
            vec!["user:EX USER", "assistant:EX ASSISTANT", "user:hi"],
        ),
        (
            "responses prepends pair items before the original input",
            r#"{"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
            false,
            "input",
            vec!["user:EX USER", "assistant:EX ASSISTANT", "user:hi"],
        ),
    ] {
        let mut got: Value = serde_json::from_str(body).expect("fixture");
        assert!(
            inject_prompt_pairs(&mut got, &pair(), claude),
            "{name}: did = false"
        );
        assert_eq!(lane(&got, key), want, "{name}: {got}");
    }
}

// go: internal/tokensaver/prompts_presets_test.go::TestInjectPromptPairsNoOps
#[test]
fn inject_prompt_pairs_no_ops() {
    for (name, body, no_pair) in [
        (
            "empty pair list",
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            true,
        ),
        (
            "continued responses session",
            r#"{"previous_response_id":"r","messages":[{"role":"user","content":"hi"}]}"#,
            false,
        ),
        (
            "continued conversation",
            r#"{"conversation":"c","messages":[{"role":"user","content":"hi"}]}"#,
            false,
        ),
        ("no message lane", r#"{"model":"gpt"}"#, false),
        (
            "tool result leads the lane",
            r#"{"messages":[{"role":"tool","content":"out"},{"role":"user","content":"hi"}]}"#,
            false,
        ),
        (
            "claude tool result leads the lane",
            r#"{"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"out"}]},{"role":"user","content":"hi"}]}"#,
            false,
        ),
        (
            "responses tool output leads the lane",
            r#"{"input":[{"type":"function_call_output","call_id":"c","output":"out"}]}"#,
            false,
        ),
    ] {
        let original: Value = serde_json::from_str(body).expect("fixture");
        let mut got = original.clone();
        let pairs = if no_pair { Vec::new() } else { pair() };
        assert!(
            !inject_prompt_pairs(&mut got, &pairs, false),
            "{name}: did = true"
        );
        assert_eq!(got, original, "{name}: body changed");
    }
    let mut not_json = Value::String("not json".into());
    assert!(!inject_prompt_pairs(&mut not_json, &pair(), false));
}

// go: internal/tokensaver/prompts_presets_test.go::TestInjectPromptPairsIdempotent
#[test]
fn inject_prompt_pairs_idempotent() {
    let mut body = json!({"messages":[{"role":"user","content":"hi"}]});
    assert!(inject_prompt_pairs(&mut body, &pair(), false));
    let first = body.clone();
    assert!(
        !inject_prompt_pairs(&mut body, &pair(), false),
        "second injection did = true"
    );
    assert_eq!(body, first);
}
