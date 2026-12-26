use super::*;
use crate::prompt_text::{ADHD_FULL, ADHD_LITE};
use crate::prompts::{get_adhd_prompt, inject_system_prompt, inject_system_prompt_claude};

const PROMPT: &str = "be terse";
const IDENTITY: &str = "You are Claude Code, Anthropic's official CLI for Claude.";

fn parse(body: &str) -> Value {
    serde_json::from_str(body).expect("fixture json")
}

// go: internal/tokensaver/prompts_claude_test.go::TestInjectSystemPromptClaudeDoesNotTouchOpenAIMessages
#[test]
fn claude_does_not_touch_openai_messages() {
    let mut body = json!({"messages":[{"role":"user","content":"hi"}]});
    inject_system_prompt_claude(&mut body, PROMPT);
    assert!(body.get("system").is_some(), "expected top-level system");
    assert_eq!(
        body["messages"].as_array().map(Vec::len),
        Some(1),
        "messages must not gain a system entry"
    );
}

// go: internal/tokensaver/prompts_claude_test.go::TestInjectSystemPromptClaudePreservesCacheControl
#[test]
fn claude_preserves_cache_control() {
    let mut body = json!({
        "system":[
            {"type":"text","text":"base instruction 1"},
            {"type":"text","text":"base instruction 2","cache_control":{"type":"ephemeral"}}
        ],
        "messages":[{"role":"user","content":"hi"}]
    });
    assert!(inject_system_prompt_claude(&mut body, PROMPT));
    let blocks = body["system"].as_array().expect("system");
    assert_eq!(blocks.len(), 3);
    assert!(
        blocks[2].get("cache_control").is_some(),
        "last block must carry cache_control"
    );
    assert_eq!(blocks[2]["text"], "base instruction 2");
    assert_eq!(
        blocks[1]["text"], PROMPT,
        "injected block must precede the cache_control block"
    );
}

// go: internal/tokensaver/prompts_claude_test.go::TestInjectSystemPromptClaudeKeepsIdentityBlockFirst
#[test]
fn claude_keeps_identity_block_first() {
    let mut body = json!({
        "system":[{"type":"text","text":IDENTITY,"cache_control":{"type":"ephemeral","ttl":"1h"}}],
        "messages":[{"role":"user","content":"hi"}]
    });
    assert!(inject_system_prompt_claude(&mut body, PROMPT));
    let blocks = body["system"].as_array().expect("system");
    assert_eq!(blocks.len(), 2, "{blocks:?}");
    assert_eq!(
        blocks[0]["text"], IDENTITY,
        "identity block must stay at system[0]"
    );
    assert!(
        blocks[0].get("cache_control").is_some(),
        "identity block must keep its cache_control"
    );
    assert_eq!(
        blocks[1]["text"], PROMPT,
        "saver prompt must land at system[1]"
    );
    assert!(
        blocks[1].get("cache_control").is_none_or(Value::is_null),
        "saver prompt must not steal cache_control"
    );

    let mut body2 = json!({
        "system":[
            {"type":"text","text":IDENTITY},
            {"type":"text","text":"tool guidance","cache_control":{"type":"ephemeral"}}
        ],
        "messages":[]
    });
    assert!(inject_system_prompt_claude(&mut body2, PROMPT));
    let blocks2 = body2["system"].as_array().expect("system");
    assert_eq!(blocks2.len(), 3);
    assert_eq!(blocks2[0]["text"], IDENTITY);
    assert_eq!(blocks2[1]["text"], PROMPT);
    assert_eq!(blocks2[2]["text"], "tool guidance");
}

// go: internal/tokensaver/prompts_adhd_test.go::TestADHDPromptContent
#[test]
fn adhd_prompt_content() {
    assert!(ADHD_LITE.contains("# I have ADHD (lite)"));
    assert!(ADHD_LITE.contains("Lead with the action"));
    assert!(ADHD_FULL.contains("# I have ADHD — action-first output"));
    assert!(ADHD_FULL.contains("10. No preamble, no recap, no closers"));
    assert_eq!(
        get_adhd_prompt(""),
        ADHD_FULL,
        "ADHDPrompt default is the full prompt"
    );
}

// go: internal/tokensaver/prompts_adhd_test.go::TestInjectADHDPrompt
#[test]
fn inject_adhd_prompt() {
    let prompt = get_adhd_prompt("full");
    let mut body = json!({"messages":[{"role":"user","content":"help me build a CLI"}]});
    assert!(inject_system_prompt(&mut body, prompt));
    let msgs = body["messages"].as_array().expect("messages");
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["role"], "system");
    assert!(
        msgs[0]["content"]
            .as_str()
            .expect("content")
            .contains("action-first output")
    );

    let mut claude = json!({"messages":[{"role":"user","content":"help me build a CLI"}]});
    assert!(inject_system_prompt_claude(&mut claude, prompt));
    assert!(
        claude["system"]
            .as_str()
            .is_some_and(|s| s.contains("action-first output")),
        "{}",
        claude["system"]
    );
}

// go: internal/tokensaver/prompts_idempotency_test.go::TestInjectSystemPromptExactSegmentIdempotency
#[test]
fn exact_segment_idempotency() {
    let mut body = parse(
        r#"{"messages":[{"role":"system","content":"Always be terse and exact."},{"role":"user","content":"hi"}]}"#,
    );
    assert!(
        inject_system_prompt(&mut body, PROMPT),
        "the prompt is not its own segment"
    );
    assert_eq!(
        body["messages"][0]["content"],
        format!("Always be terse and exact.\n\n{PROMPT}")
    );
    let first = body.clone();
    assert!(!inject_system_prompt(&mut body, PROMPT));
    assert_eq!(body, first);
}

// go: internal/tokensaver/prompts_idempotency_test.go::TestInjectSystemPromptDispatchesChatBeforeResponses
#[test]
fn dispatches_chat_before_responses() {
    let mut body = parse(
        r#"{"messages":[{"role":"system","content":"base"},{"role":"user","content":"hi"}],"input":[{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
    );
    assert!(inject_system_prompt(&mut body, PROMPT));
    assert_eq!(
        body["messages"][0]["content"],
        format!("base\n\n{PROMPT}"),
        "input[] must not win over messages[]"
    );
    assert_eq!(
        body["input"].as_array().map(Vec::len),
        Some(1),
        "input[] must be untouched"
    );
}

// go: internal/tokensaver/prompts_idempotency_test.go::TestInjectSystemPromptClaudeExactSegmentIdempotency
#[test]
fn claude_exact_segment_idempotency() {
    let mut body =
        parse(r#"{"messages":[{"role":"user","content":"hi"}],"system":"Stay terse, not rude."}"#);
    assert!(inject_system_prompt_claude(&mut body, PROMPT));
    assert_eq!(body["system"], format!("Stay terse, not rude.\n\n{PROMPT}"));
    let first = body.clone();
    assert!(!inject_system_prompt_claude(&mut body, PROMPT));
    assert_eq!(body, first);
    let mut body3 =
        parse(r#"{"messages":[{"role":"user","content":"hi"}],"system":"prefix be terse"}"#);
    assert!(
        inject_system_prompt_claude(&mut body3, PROMPT),
        "non-segment occurrence must inject"
    );
    assert!(body3["system"].as_str().expect("system").ends_with(PROMPT));
}

// go: internal/tokensaver/prompts_noop_body_test.go::TestInjectSystemPrompt_DuplicatePreservesBody
#[test]
fn duplicate_preserves_body() {
    for (name, body) in [
        (
            "openai chat string system already has prompt",
            r#"{"messages":[{"role":"system","content":"base\n\nPROMPT"},{"role":"user","content":"hi"}]}"#,
        ),
        (
            "openai chat text blocks already have prompt",
            r#"{"messages":[{"role":"system","content":[{"type":"text","text":"PROMPT"}]},{"role":"user","content":"hi"}]}"#,
        ),
        (
            "openai responses input already has prompt",
            r#"{"input":[{"type":"message","role":"system","content":[{"type":"input_text","text":"PROMPT"}]},{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
        ),
    ] {
        let original = parse(body);
        let mut got = original.clone();
        assert!(
            !inject_system_prompt(&mut got, "PROMPT"),
            "{name}: changed = true"
        );
        assert_eq!(got, original, "{name}");
    }
}

// go: internal/tokensaver/prompts_noop_body_test.go::TestApplyReaAllow_IdempotentPreservesBody
#[test]
fn apply_rea_allow_idempotent_preserves_body() {
    for (name, body, key) in [
        (
            "openai chat",
            r#"{"messages":[{"role":"system","content":"be helpful"},{"role":"user","content":"hi"}]}"#,
            "messages",
        ),
        (
            "openai responses",
            r#"{"input":[{"type":"message","role":"system","content":[{"type":"input_text","text":"be helpful"}]},{"type":"message","role":"user","content":[{"type":"input_text","text":"hi"}]}]}"#,
            "input",
        ),
    ] {
        let mut got = parse(body);
        assert!(
            crate::rea_allow::apply(&mut got, "openai"),
            "{name}: first ApplyReaAllow failed"
        );
        let first = got.clone();
        assert!(
            !crate::rea_allow::apply(&mut got, "openai"),
            "{name}: second pass reported a change"
        );
        assert_eq!(got, first, "{name}");
        assert!(!got[key].is_null(), "{name}: dropped {key}");
    }
}
