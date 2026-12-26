//! Go `context_headers_test.go`: the context budget a response carries.

use axum::http::HeaderMap;
use nr_auth::middleware::ratelimit::estimate_prompt_tokens;
use nr_chat::context_limit::{ContextBudget, inject_context_headers, resolve_context_budget};

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

const ALL: [&str; 6] = [
    "x-9router-context-window",
    "x-9router-max-input-tokens",
    "x-9router-max-output-tokens",
    "x-9router-input-tokens",
    "x-9router-remaining-input-tokens",
    "x-9router-remaining-output-tokens",
];

// go: internal/handlers/chat/context_headers_test.go::TestInjectContextHeadersWritesTheBudget
#[test]
fn the_budget_headers_carry_window_split_usage_and_room_left() {
    let mut headers = HeaderMap::new();
    inject_context_headers(
        &mut headers,
        &ContextBudget { window: 132096, max_output: 4096, input: 130000 },
    );
    for (name, want) in [
        ("x-9router-context-window", "132096"),
        ("x-9router-max-input-tokens", "128000"),
        ("x-9router-max-output-tokens", "4096"),
        ("x-9router-input-tokens", "130000"),
        ("x-9router-remaining-input-tokens", "0"),
        ("x-9router-remaining-output-tokens", "4096"),
    ] {
        assert_eq!(header(&headers, name), Some(want), "{name}");
    }
}

// go: internal/handlers/chat/context_headers_test.go::TestInjectContextHeadersSkipsAnUnknownWindow
#[test]
fn an_unknown_window_writes_nothing() {
    let mut headers = HeaderMap::new();
    inject_context_headers(&mut headers, &ContextBudget { input: 10, ..ContextBudget::default() });
    assert_eq!(header(&headers, "x-9router-context-window"), None);
}

const HI: &[u8] = br#"{"messages":[{"role":"user","content":"hi"}]}"#;

// go: internal/handlers/chat/context_headers_test.go::TestResolveContextBudgetPrefersTheKeyCeiling
#[test]
fn the_keys_ceiling_replaces_the_models_wider_window() {
    let limit = 4096;
    let budget = resolve_context_budget(limit, "deepseek", "deepseek-chat", || estimate_prompt_tokens(HI) as usize);
    assert_eq!(budget.window, limit, "window is the key's ceiling");
    assert!(budget.max_input() <= limit, "maxInput {} above the ceiling", budget.max_input());
}

// go: internal/handlers/chat/context_headers_test.go::TestResolveContextBudgetWithoutAKeyCeilingKeepsTheModelWindow
#[test]
fn a_key_without_a_ceiling_keeps_the_models_window() {
    let budget = resolve_context_budget(0, "deepseek", "deepseek-chat", || estimate_prompt_tokens(HI) as usize);
    assert!(budget.window > 0, "window = {}, want the model's own window", budget.window);
}

// go: internal/handlers/chat/context_headers_test.go::TestClearContextHeadersRemovesThem
#[tokio::test]
async fn a_failed_attempt_carries_no_budget_header() {
    use crate::common::{Reply, call, fixture, spawn_mock};
    let f = fixture();
    let mock = spawn_mock(|_, _| Reply::json(400, r#"{"error":{"message":"bad request"}}"#)).await;
    f.upstream_conn("deepseek", "conn-ctx-fail", 0, &mock.url);
    let (status, headers, text) = call(&f.app(), "/chat/completions", &crate::util::user_turn("deepseek/deepseek-chat", "hello")).await;
    assert_eq!(status, 400, "{text}");
    for name in ALL {
        assert_eq!(header(&headers, name), None, "{name} on an error response");
    }
}

// go: internal/handlers/chat/context_headers_test.go::TestResolveContextBudgetCountsTheRequestInput
#[test]
fn the_reported_input_is_the_requests_own_size() {
    let body = format!(r#"{{"messages":[{{"role":"user","content":"{}"}}]}}"#, "word ".repeat(200));
    let budget = resolve_context_budget(0, "deepseek", "deepseek-chat", || estimate_prompt_tokens(body.as_bytes()) as usize);
    assert!(budget.input > 0, "input = {}", budget.input);
    assert!(budget.remaining_input() < budget.max_input());
}

// go: internal/handlers/chat/context_headers_test.go::TestResolveContextBudgetIgnoresABrokenBody
#[test]
fn a_broken_body_still_yields_a_budget() {
    let budget = resolve_context_budget(0, "deepseek", "deepseek-chat", || estimate_prompt_tokens(b"not json") as usize);
    assert!(budget.input > 0, "input = {}, want a fallback count", budget.input);
}

// go: internal/handlers/chat/context_headers_test.go::TestInjectContextHeadersWritesTheBudget
#[tokio::test]
async fn a_served_chat_reply_carries_the_budget_headers() {
    use crate::common::{Reply, call, fixture, spawn_mock};
    let f = fixture();
    let mock = spawn_mock(|_, _| Reply::ok("hi")).await;
    f.upstream_conn("deepseek", "conn-ctx", 0, &mock.url);
    let (status, headers, text) = call(&f.app(), "/chat/completions", &crate::util::user_turn("deepseek/deepseek-chat", "hello")).await;
    assert_eq!(status, 200, "{text}");
    let window: usize = header(&headers, "x-9router-context-window").expect("window header").parse().expect("number");
    assert!(window > 0);
    assert!(header(&headers, "x-9router-input-tokens").is_some());
    assert!(header(&headers, "x-9router-remaining-input-tokens").is_some());
}
