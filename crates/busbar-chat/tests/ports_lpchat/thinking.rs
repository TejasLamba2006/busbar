use busbar_chat::thinking_pass::ThinkingPass;
use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::json;
use busbar_translator::thinking::{Intent, parse_suffix};

fn pass() -> ThinkingPass {
    ThinkingPass::default()
}

// go: internal/handlers/chat/thinking_wire_test.go::TestPrepareInboundKeepsAnUnchangedBodyByteIdentical
#[test]
fn unchanged_body_keeps_large_integer_exact() {
    // Inbound half: the operator override ("high") has nothing to add because the client already
    // sent its own effort, so the body stays as it came, a large integer included.
    let mut body: serde_json::Value = serde_json::from_str(r#"{"model":"m","user_id":9007199254740993,"reasoning_effort":"low","messages":[{"role":"user","content":"hi"}]}"#)
        .expect("request JSON");
    let before = body.clone();
    let changed = busbar_translator::thinking::normalize_thinking_config(&mut body);
    let injected = busbar_translator::thinking::inject_provider_mode(&mut body, "high", false, "openai", "m");
    assert!(!changed && !injected, "the inbound pass must report no change");
    assert_eq!(body, before);
    // The operator override ("high" for openai) must not overwrite the client's own effort either.
    let operator = ThinkingPass { provider_mode: "high".into(), ..ThinkingPass::default() };
    operator.apply(&mut body, "openai", "gpt-5.4", ClientFormat::Chat, ProviderFormat::OpenAi);
    assert_eq!(body["reasoning_effort"], "low", "{body}");
    assert_eq!(body["user_id"].as_u64(), Some(9_007_199_254_740_993));
}

// go: internal/handlers/chat/thinking_wire_test.go::TestPrepareInboundFastPath
#[test]
fn thinking_fast_path_keeps_body_and_model() {
    let mut body = json!({"model":"m","messages":[{"role":"user","content":"hi"}]});
    let before = body.clone();
    let model = pass().apply(&mut body, "openai", "m", ClientFormat::Chat, ProviderFormat::OpenAi);
    assert_eq!(body, before);
    assert_eq!(model, "m");
}

// go: internal/handlers/chat/thinking_wire_test.go::TestPrepareInboundSuffix
#[test]
fn model_suffix_is_removed_and_applied_as_effort() {
    let mut body = json!({"model":"x","messages":[]});
    let model = pass().apply(&mut body, "deepseek", "deepseek-chat(high)", ClientFormat::Chat, ProviderFormat::OpenAi);
    assert_eq!(model, "deepseek-chat");
    // The suffix is the request's intent (Go returns it; the outbound half writes the effort, and
    // here the same pass does both on a model that reasons).
    let (wire, suffix) = parse_suffix("deepseek-chat(high)");
    assert_eq!(wire, "deepseek-chat");
    assert_eq!(suffix.and_then(|suffix| suffix.intent), Some(Intent::Level("high".into())));
    let mut body = json!({"model":"x","messages":[]});
    let model = pass().apply(&mut body, "openai", "gpt-5.4(high)", ClientFormat::Chat, ProviderFormat::OpenAi);
    assert_eq!(model, "gpt-5.4");
    assert_eq!(body["reasoning_effort"], "high");
}

// go: internal/handlers/chat/thinking_wire_test.go::TestInjectProviderThinkingUsesTheClaudeDialectForAClaudeClient
#[test]
fn provider_override_uses_claude_thinking_dialect_for_claude_client() {
    let mut body = json!({"model":"claude-x","messages":[{"role":"user","content":"hi"}]});
    assert!(busbar_translator::thinking::inject_provider_mode(&mut body, "high", true, "anthropic", "claude-haiku-4.5"));
    assert!(body.get("reasoning_effort").is_none());
    assert!(body["thinking"].get("type").is_some());
}

// go: internal/handlers/chat/thinking_wire_test.go::TestPrepareInboundTakesTheSuffixFromTheRequestedModel
#[test]
fn requested_combo_suffix_is_carried_with_resolved_model() {
    let mut body = json!({"model":"mycombo(high)","messages":[{"role":"user","content":"hi"}]});
    let (_, suffix) = parse_suffix("mycombo(high)");
    let mut thinking = pass();
    thinking.request_suffix = suffix.expect("requested model suffix");
    let wire_model = thinking.apply(&mut body, "openai", "gpt-5.4", ClientFormat::Chat, ProviderFormat::OpenAi);
    assert_eq!(wire_model, "gpt-5.4");
    // The suffix of the client's own model name is the intent, and it reaches the wire.
    assert_eq!(body["reasoning_effort"], "high", "{body}");
}

// go: internal/handlers/chat/thinking_wire_test.go::TestPrepareInboundCapture
#[test]
fn inbound_capture_keeps_client_effort_and_resolves_requested_model() {
    let mut body = json!({"reasoning_effort":"high","messages":[{"role":"user","content":"hi"}]});
    let intent = busbar_translator::thinking::extract(&body);
    let model = pass().apply(&mut body, "claude", "claude-haiku-4.5", ClientFormat::Chat, ProviderFormat::OpenAi);
    assert_eq!(model, "claude-haiku-4.5");
    assert_eq!(intent, Some(Intent::Level("high".into())));
    // Go keeps the client field in the inbound pass and converts it outbound; one pass here, so the
    // body ends in the Claude dialect the target speaks.
    assert!(body.get("reasoning_effort").is_none(), "{body}");
    assert!(body.get("thinking").is_some(), "{body}");
    assert_eq!(
        busbar_translator::thinking::capture_thinking(&json!({"reasoning_effort":"high"})).map(|c| c.display),
        Some("summarized")
    );
}

// go: internal/handlers/chat/thinking_wire_test.go::TestPrepareInboundMalformed
#[test]
fn malformed_inbound_json_passes_through_unchanged() {
    let body = b"{nope";
    let got = busbar_translator::thinking::apply_json(body, "openai", "openai", "m(none)", None);
    assert_eq!(got.as_ref(), body);
    assert_eq!(parse_suffix("m(none)").0, "m");
}

// go: internal/handlers/chat/thinking_wire_test.go::TestInjectProviderThinking
#[test]
fn default_thinking_pass_does_not_inject_provider_mode() {
    let mut body = json!({});
    let before = body.clone();
    pass().apply(&mut body, "deepseek", "deepseek-chat", ClientFormat::Chat, ProviderFormat::OpenAi);
    assert_eq!(body, before);
}

// go: internal/handlers/chat/thinking_wire_test.go::TestPrepareInboundKeepsTheOperatorOverrideOnAPrefill
#[test]
fn provider_override_survives_prefill_and_reaches_openai_wire() {
    let mut body = json!({"model":"deepseek-v4-pro","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"prefill"}]});
    let pass = ThinkingPass { provider_mode: "on".into(), ..ThinkingPass::default() };
    // Inbound half: the conversation shape is normalised first, the override injected after it.
    let mut inbound = body.clone();
    busbar_translator::thinking::normalize_thinking_config(&mut inbound);
    busbar_translator::thinking::inject_provider_mode(&mut inbound, "on", false, "deepseek", "deepseek-v4-pro");
    assert_eq!(inbound["thinking"]["budget_tokens"], 10000);
    // And it reaches the wire.
    pass.apply(&mut body, "deepseek", "deepseek-v4-pro", ClientFormat::Chat, ProviderFormat::OpenAi);
    assert!(body["reasoning_effort"].is_string(), "{body}");
}

// go: internal/handlers/chat/thinking_wire_test.go::TestPrepareInboundThinking_ToolResultTurnKeepsThinking
#[test]
fn tool_result_turn_keeps_thinking_configuration() {
    let mut body = json!({"model":"gpt-4o","thinking":{"type":"enabled"},"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":null,"tool_calls":[]},{"role":"tool","content":"result"}]});
    let intent = busbar_translator::thinking::extract(&body);
    // Inbound half only: the outbound strip of the OpenAI wire is a separate step.
    busbar_translator::thinking::normalize_thinking_config(&mut body);
    assert_eq!(intent, Some(Intent::Auto));
    assert!(body.get("thinking").is_some());
}
