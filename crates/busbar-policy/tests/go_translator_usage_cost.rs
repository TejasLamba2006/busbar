use busbar_core::sse::SseEvent;
use busbar_policy::pricing::WireCostEstimator;
use busbar_translator::StreamTranslator;
use busbar_translator::claude::{
    OpenAiToClaudeStream, PricingSeed, translate_openai_response_to_claude_priced,
};
use serde_json::{Value, json};
use std::sync::Arc;

fn seed(provider: &str, model: &str) -> PricingSeed {
    PricingSeed::new(provider, model, Arc::new(WireCostEstimator))
}

/// Drives one usage-carrying finish chunk through the translated lane and
/// returns the terminal `message_delta`'s usage member.
fn stream_terminal_usage(provider: &str, model: &str) -> Value {
    let mut stream = OpenAiToClaudeStream::new().with_pricing(seed(provider, model));
    let chunk = json!({"id": "c1", "model": model,
        "choices": [{"index": 0, "delta": {"role": "assistant", "content": "hi"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 1000, "completion_tokens": 2000}});
    let mut events = stream.feed(SseEvent::data(chunk.to_string()));
    events.extend(stream.finish());
    events
        .iter()
        .filter_map(|event| serde_json::from_str::<Value>(&event.data).ok())
        .find(|event| event["type"] == "message_delta")
        .map(|event| event["usage"].clone())
        .expect("a message_delta with usage in the terminal events")
}

const NON_STREAM_BODY: &str = r#"{"id":"r1","model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000,"completion_tokens":2000}}"#;

// go: internal/translator/usage_cost_test.go::TestStreamTerminalUsageCarriesCost
#[test]
fn stream_terminal_usage_carries_cost() {
    let usage = stream_terminal_usage("openai", "gpt-4o");
    assert!(
        usage["cost"].as_f64().is_some_and(|cost| cost > 0.0),
        "terminal usage carries no cost: {usage}"
    );
    let details = &usage["cost_details"];
    assert!(
        details["upstream_inference_prompt_cost"]
            .as_f64()
            .is_some_and(|v| v > 0.0),
        "no input side: {details}"
    );
    assert!(
        details["upstream_inference_completions_cost"]
            .as_f64()
            .is_some_and(|v| v > 0.0),
        "no output side: {details}"
    );
}

// go: internal/translator/usage_cost_test.go::TestStreamTerminalUnpricedModelOmitsCost
#[test]
fn stream_terminal_unpriced_model_omits_cost() {
    let usage = stream_terminal_usage("openai", "no-such-priced-model");
    assert!(
        usage.get("cost").is_none(),
        "unpriced model must not render cost: {usage}"
    );
    assert!(
        usage.get("cost_details").is_none(),
        "unpriced model must not render cost_details: {usage}"
    );
}

// go: internal/translator/usage_cost_test.go::TestNonStreamUsageCarriesCost
#[test]
fn non_stream_usage_carries_cost() {
    let body: Value = serde_json::from_str(NON_STREAM_BODY).unwrap();
    let out = translate_openai_response_to_claude_priced(&body, &seed("openai", "gpt-4o"));
    let usage = &out["usage"];
    assert!(
        usage["cost"].as_f64().is_some_and(|cost| cost > 0.0),
        "rendered usage carries no cost: {usage}"
    );
    let details = &usage["cost_details"];
    assert!(
        details["upstream_inference_prompt_cost"]
            .as_f64()
            .is_some_and(|v| v > 0.0),
        "{details}"
    );
    assert!(
        details["upstream_inference_completions_cost"]
            .as_f64()
            .is_some_and(|v| v > 0.0),
        "{details}"
    );
    // The stamped total is the ledger's own calculation for the same counts.
    let counts = busbar_policy::pricing::TokenCounts {
        prompt_tokens: 1000,
        completion_tokens: 2000,
        ..Default::default()
    };
    let (_, total) = busbar_policy::pricing::estimate_cost_breakdown("openai", "gpt-4o", &counts)
        .expect("gpt-4o is priced");
    assert_eq!(usage["cost"].as_f64(), Some(total));
}

// go: internal/translator/usage_cost_test.go::TestNonStreamZeroSeedOmitsCost
#[test]
fn non_stream_zero_seed_omits_cost() {
    let body: Value = serde_json::from_str(NON_STREAM_BODY).unwrap();
    let out = translate_openai_response_to_claude_priced(&body, &PricingSeed::default());
    assert!(
        !out.to_string().contains("\"cost\""),
        "zero seed must not render cost: {out}"
    );
}
