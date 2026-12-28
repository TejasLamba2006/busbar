use busbar_chat::lanes::{claude, codex};
use serde_json::{Value, json};

// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_PrecedenceLevel1_Fast
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_PrecedenceLevel1_Standard
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_PrecedenceLevel1_OtherValuesBlockAccount
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_PrecedenceLevel2_SpeedFastDoesNotPromote
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_PrecedenceLevel3_SpeedStandard
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_PrecedenceLevel4_SpeedCustom
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_PrecedenceLevel4_OtherSpeedValuesBlockAccount
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_PrecedenceLevel5_AccountDefaultTrue
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_PrecedenceLevel5_AccountDefaultFalse
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_NonCodexProvider
// go: internal/handlers/chat/codex_fast_test.go::TestApplyCodexFastMode_ModelSuffixTier
#[test]
fn codex_service_tier_precedence() {
    let fast = || json!("priority");
    for (provider, body, suffix, account_fast, want) in [
        ("codex", json!({"service_tier": "fast"}), None, false, Some(fast())),
        ("codex", json!({"service_tier": "standard"}), None, true, Some(json!("standard"))),
        ("codex", json!({"service_tier": "flex"}), None, true, Some(json!("flex"))),
        ("codex", json!({"service_tier": null}), None, true, Some(Value::Null)),
        ("codex", json!({"service_tier": 123}), None, true, Some(json!(123))),
        ("codex", json!({"service_tier": "priority"}), None, true, Some(fast())),
        ("codex", json!({"speed": "fast"}), None, false, None),
        ("codex", json!({"speed": "standard"}), None, true, None),
        ("codex", json!({"speed": "custom"}), None, true, None),
        ("codex", json!({"speed": null}), None, true, None),
        ("codex", json!({"speed": 456}), None, true, None),
        ("codex", json!({"speed": ""}), None, true, None),
        ("codex", json!({}), None, true, Some(fast())),
        ("codex", json!({}), None, false, None),
        ("codex", json!({"service_tier": "standard"}), Some("priority"), false, Some(fast())),
        ("openai", json!({}), Some("default"), false, Some(json!("default"))),
        ("openai", json!({"service_tier": "fast"}), None, true, Some(json!("fast"))),
        ("openai", json!({"speed": "fast"}), None, true, None),
        ("openai", json!({}), None, true, None),
        ("claude", json!({"service_tier": "fast"}), None, true, Some(json!("fast"))),
        ("claude", json!({}), Some("priority"), true, None),
    ] {
        let mut out = body.as_object().expect("object").clone();
        codex::apply_fast_mode(&mut out, provider, suffix, account_fast);
        assert_eq!(out.get("service_tier"), want.as_ref(), "{provider} {body} {suffix:?}");
        assert_eq!(out.get("speed"), body.get("speed"), "{provider} {body}");
    }
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestXXHash64
#[test]
fn claude_xxhash64_known_vectors() {
    for (input, expected) in [
        ("", 0xEF46DB3751D8E999),
        ("abc", 0x44BC2CF5AD770999),
        ("hello", 0x26C7827D889F6DA3),
        ("the quick brown fox jumps over lazy", 0xA229DD77938E153C),
    ] {
        assert_eq!(claude::xxhash64(input.as_bytes(), 0), expected, "{input:?}");
    }
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestComputeClaudeBuildHash
#[test]
fn claude_build_hash_samples_message_positions() {
    assert_eq!(claude::build_hash("hello world", "2.1.337"), "576");
    assert_eq!(claude::build_hash("", "2.1.337"), "089");
    assert_eq!(claude::build_hash("hi", "2.1.337"), "089");
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestExtractFirstUserMessageText
#[test]
fn claude_first_user_message_text_skips_reminder_blocks() {
    let request = json!({"messages":[
        {"role":"assistant","content":"skip me"},
        {"role":"user","content":[
            {"type":"text","text":"<system-reminder>x</system-reminder>"},
            {"type":"text","text":"the real first question"}
        ]}
    ]});
    assert_eq!(
        claude::first_user_message_text(&request),
        "the real first question"
    );
    assert_eq!(
        claude::first_user_message_text(&json!({"messages":[{"role":"user","content":"plain"}]})),
        "plain"
    );
    assert_eq!(claude::first_user_message_text(&json!({"messages":[]})), "");
}

// go: internal/handlers/chat/claude_fingerprint_test.go::TestComputeClaudeCCH
// go: internal/handlers/chat/claude_fingerprint_test.go::TestSignClaudeBillingReplacesPlaceholder
#[test]
fn claude_content_signature_ignores_model_and_token_limit() {
    let first = json!({
        "max_tokens":4096,
        "messages":[{"content":"hello","role":"user"}],
        "model":"claude-opus-5-5",
        "system":[{"text":"x-anthropic-billing-header: cc_version=2.1.337.576; cc_entrypoint=cli; cch=00000;","type":"text"}]
    });
    assert_eq!(claude::content_hash(&first), "2b920");
    let mut second = first.clone();
    second["model"] = json!("claude-sonnet-4-5");
    second.as_object_mut().unwrap().remove("max_tokens");
    assert_eq!(claude::content_hash(&second), "2b920");
    let mut signed = json!({
        "model":"claude-opus-5-5", "max_tokens":1024,
        "system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.337.576; cc_entrypoint=cli; cch=00000;"}],
        "messages":[{"role":"user","content":"hi"}]
    });
    assert!(claude::sign_billing(&mut signed));
    assert!(
        signed["system"][0]["text"]
            .as_str()
            .unwrap()
            .contains("cch=45d07;")
    );
}

// go: internal/handlers/chat/claude_compact_test.go::TestClaudeCompactModel_OnlyMarkedTriggersOverride
#[test]
fn claude_compact_model_requires_recognized_markers() {
    assert_eq!(
        claude::compact_model("groq/model", "auto", ""),
        Some("groq/model".into())
    );
    assert_eq!(
        claude::compact_model("groq/model", "manual", "compaction"),
        Some("groq/model".into())
    );
    assert_eq!(
        claude::compact_model("groq/model", "reactive", "summarize"),
        None
    );
    assert_eq!(
        claude::compact_model("groq/model", "always", "compaction"),
        None
    );
    assert_eq!(claude::compact_model("groq,other", "auto", ""), None);
}
