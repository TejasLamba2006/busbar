use busbar_auth::middleware::ratelimit::estimate_prompt_tokens_from_map;
use busbar_chat::context_limit::apply_key_context_limit;
use serde_json::{Value, json};

/// A conversation of alternating user and assistant turns, each `width` characters wide.
fn long_request(turns: usize, width: usize, budget: &[(&str, i64)]) -> Value {
    let messages: Vec<Value> = (0..turns)
        .map(|i| json!({"role": if i % 2 == 1 { "assistant" } else { "user" }, "content": "x".repeat(width)}))
        .collect();
    let mut body = json!({"model": "test/model", "messages": messages});
    for (field, value) in budget {
        body[*field] = json!(value);
    }
    body
}

fn tokens_of(body: &Value) -> i64 {
    estimate_prompt_tokens_from_map(body.as_object().expect("object body"))
}

fn apply(body: &Value, limit: usize, window: usize, max_output: usize) -> Result<Value, String> {
    let mut out = body.clone();
    apply_key_context_limit(&mut out, limit, window, max_output)
        .map(|_| out)
        .map_err(|error| error.to_string())
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitTrimsABudgetlessRequest
#[test]
fn context_limit_trims_a_budgetless_request() {
    let body = long_request(30, 8000, &[]);
    let out = apply(&body, 20000, 200000, 4096).expect("apply");
    assert!(
        tokens_of(&out) <= 20000,
        "trimmed request is {} tokens",
        tokens_of(&out)
    );
    assert!(
        out.to_string().len() < body.to_string().len(),
        "request was not trimmed"
    );
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitTrimsARequestWithAMaxTokens
#[test]
fn context_limit_trims_a_request_with_a_max_tokens() {
    let body = long_request(30, 8000, &[("max_tokens", 4096)]);
    let out = apply(&body, 20000, 200000, 4096).expect("apply");
    assert!(
        tokens_of(&out) <= 20000,
        "trimmed request is {} tokens",
        tokens_of(&out)
    );
    assert!(
        out["max_tokens"].as_i64().unwrap_or(i64::MAX) <= 4096,
        "max_tokens = {}",
        out["max_tokens"]
    );
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitLeavesASmallRequestAlone
#[test]
fn context_limit_leaves_a_small_request_alone() {
    let body = long_request(4, 100, &[("max_tokens", 1024)]);
    assert_eq!(apply(&body, 20000, 200000, 4096).expect("apply"), body);
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitRefusesARequestThatCannotFit
#[test]
fn context_limit_refuses_a_request_that_cannot_fit() {
    // One user message far wider than the whole ceiling: no history to drop.
    let body = long_request(1, 400000, &[]);
    assert!(
        apply(&body, 20000, 200000, 4096).is_err(),
        "an untrimmable request over the ceiling was accepted"
    );
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitClampsTheOutputWhenItEatsTheWindow
#[test]
fn context_limit_clamps_the_output_when_it_eats_the_window() {
    let body = long_request(4, 4000, &[("max_tokens", 128000)]);
    let out = apply(&body, 1024, 200000, 128000).expect("apply");
    let max_tokens = out["max_tokens"]
        .as_i64()
        .expect("max_tokens is gone from the request");
    assert!(
        max_tokens <= 1024,
        "max_tokens = {max_tokens}, want it clamped inside the 1024-token ceiling"
    );
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitClampsEveryOutputSpelling
#[test]
fn context_limit_clamps_every_output_spelling() {
    let body = long_request(
        30,
        8000,
        &[("max_tokens", 64000), ("max_completion_tokens", 64000)],
    );
    let out = apply(&body, 20000, 200000, 4096).expect("apply");
    for field in ["max_tokens", "max_completion_tokens"] {
        if let Some(value) = out[field].as_i64() {
            assert!(
                value <= 20000,
                "{field} = {value}, want it clamped inside the ceiling"
            );
        }
    }
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitClampsTheResponsesSpelling
#[test]
fn context_limit_clamps_the_responses_spelling() {
    let input: Vec<Value> = (0..30)
        .map(|i| json!({"role": if i % 2 == 1 { "assistant" } else { "user" }, "content": "x".repeat(8000)}))
        .collect();
    let body = json!({"model": "test/model", "input": input, "max_output_tokens": 64000});
    let out = apply(&body, 20000, 200000, 4096).expect("apply");
    let value = out["max_output_tokens"]
        .as_i64()
        .expect("max_output_tokens is gone from the request");
    assert!(
        value <= 20000,
        "max_output_tokens = {value}, want it clamped inside the ceiling"
    );
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitKeepsTheToolPairingIntact
#[test]
fn context_limit_keeps_the_tool_pairing_intact() {
    let body = json!({
        "model": "test/model",
        "messages": [
            {"role": "user", "content": "a".repeat(40000)},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "call_1", "name": "lookup", "input": {}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_1", "content": "done"}]},
            {"role": "user", "content": "b".repeat(40000)},
        ],
        "max_tokens": 4096,
    });
    let out = apply(&body, 20000, 200000, 4096).expect("apply");
    for message in out["messages"].as_array().into_iter().flatten() {
        for block in message["content"].as_array().into_iter().flatten() {
            assert_ne!(
                block["type"], "tool_result",
                "an orphaned tool_result survived the trim"
            );
        }
    }
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitKeepsTheOpenAIToolPairingIntact
#[test]
fn context_limit_keeps_the_openai_tool_pairing_intact() {
    let body = json!({
        "model": "test/model",
        "messages": [
            {"role": "user", "content": "a".repeat(40000)},
            {"role": "assistant", "tool_calls": [{"id": "call_openai_1", "type": "function", "function": {"name": "search"}}]},
            {"role": "tool", "tool_call_id": "call_openai_1", "content": "search results"},
            {"role": "user", "content": "b".repeat(40000)},
        ],
        "max_tokens": 4096,
    });
    let out = apply(&body, 20000, 200000, 4096).expect("apply");
    for message in out["messages"].as_array().into_iter().flatten() {
        assert_ne!(
            message["role"], "tool",
            "an orphaned role:\"tool\" message survived the trim: {message}"
        );
    }
}

// go: internal/handlers/chat/key_context_limit_test.go::TestContextLimitWithoutACeilingLeavesTheBodyAlone
#[test]
fn context_limit_without_a_ceiling_leaves_the_body_alone() {
    let body = long_request(30, 8000, &[]);
    assert_eq!(apply(&body, 0, 200000, 4096).expect("apply"), body);
}
