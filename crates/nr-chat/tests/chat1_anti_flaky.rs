mod common;

use common::{Reply, call, chat, fixture, spawn_mock};

const HEADER: &str = "x-9router-antiflaky-retries";

fn completion(content: &str) -> String {
    serde_json::json!({"choices":[{"message":{"role":"assistant","content":content},"finish_reason":"stop"}]}).to_string()
}

/// A combo whose first member is `hot-model` on `conns` accounts and whose second is a distinct
/// provider nobody should need to dial.
fn setup(name: &str, conns: usize, upstream: &str) -> common::Fixture {
    let f = fixture();
    for index in 0..conns {
        f.upstream_conn(
            "openai-compatible-bench",
            &format!("conn-a-{index}"),
            1,
            upstream,
        );
    }
    f.upstream_conn("openai-compatible-spare", "conn-spare", 1, upstream);
    f.combo(
        name,
        &[
            "openai-compatible-bench/hot-model",
            "openai-compatible-spare/cool-model",
        ],
        "fallback",
    );
    f
}

fn flaky_then_healthy(
    flaky: usize,
) -> impl Fn(usize, &serde_json::Value) -> Reply + Send + Sync + 'static {
    move |n, _| {
        if n <= flaky {
            Reply::json(200, &completion(&"OK.".repeat(30)))
        } else {
            Reply::json(200, &completion("from-healthy"))
        }
    }
}

// go: internal/handlers/chat/anti_flaky_test.go::TestComboAntiFlakyGuardRetriesOnAnotherAccount
#[tokio::test]
async fn combo_anti_flaky_guard_retries_on_another_account() {
    let mock = spawn_mock(flaky_then_healthy(1)).await;
    let f = setup("c-af-retry", 2, &mock.url);
    let (status, headers, body) = call(&f.app(), "/chat/completions", &chat("c-af-retry")).await;
    assert_eq!(status, 200, "want the healthy retry: {body}");
    assert!(
        body.contains("from-healthy"),
        "body = {body}, want the healthy retry answer, not the degenerate 200"
    );
    assert_eq!(headers.get(HEADER).and_then(|v| v.to_str().ok()), Some("1"));
    assert_eq!(
        mock.hits(),
        2,
        "one flaky answer, one healthy retry on another account"
    );
}

// go: internal/handlers/chat/anti_flaky_test.go::TestComboAntiFlakyGuardCapDeliversLastFlakyResponse
#[tokio::test]
async fn combo_anti_flaky_guard_cap_delivers_last_flaky_response() {
    let mock = spawn_mock(flaky_then_healthy(100)).await;
    let f = setup("c-af-cap", 3, &mock.url);
    let (status, headers, body) = call(&f.app(), "/chat/completions", &chat("c-af-cap")).await;
    assert_eq!(status, 200, "the last flaky response is rescued: {body}");
    assert!(
        body.contains(&"OK.".repeat(3)),
        "body = {body}, want the rescued last flaky response"
    );
    assert_eq!(
        headers.get(HEADER).and_then(|v| v.to_str().ok()),
        Some("2"),
        "the cap"
    );
    assert_eq!(mock.hits(), 3, "cap = 2 retries, then the guard fails open");
}

// go: internal/handlers/chat/anti_flaky_test.go::TestComboAntiFlakyGuardServesFlakyWhenPoolRunsOut
#[tokio::test]
async fn combo_anti_flaky_guard_serves_flaky_when_pool_runs_out() {
    let mock = spawn_mock(flaky_then_healthy(1)).await;
    let f = fixture();
    f.upstream_conn("openai-compatible-bench", "conn-solo", 1, &mock.url);
    f.combo(
        "c-af-solo",
        &["openai-compatible-bench/hot-model"],
        "fallback",
    );
    let (status, headers, body) = call(&f.app(), "/chat/completions", &chat("c-af-solo")).await;
    assert_eq!(status, 200, "single member serves its flaky answer: {body}");
    assert!(
        body.contains(&"OK.".repeat(3)),
        "body = {body}, want the single member's flaky answer served as-is"
    );
    assert!(
        headers.get(HEADER).is_none(),
        "no retry happened, header must be absent"
    );
    assert_eq!(mock.hits(), 1, "no other account exists");
}

// go: internal/handlers/chat/anti_flaky_test.go::TestComboAntiFlakyGuardNeverFlagsToolCalls
#[tokio::test]
async fn combo_anti_flaky_guard_never_flags_tool_calls() {
    let mock = spawn_mock(|_, _| {
        Reply::json(
            200,
            &serde_json::json!({"choices":[{"message":{"role":"assistant","content":"OK.".repeat(30),"tool_calls":[{"id":"call_1","function":{"name":"get_weather","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}).to_string(),
        )
    })
    .await;
    let f = setup("c-af-tool", 2, &mock.url);
    let (status, headers, body) = call(&f.app(), "/chat/completions", &chat("c-af-tool")).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.contains("get_weather"),
        "body = {body}, want the tool-call turn served intact"
    );
    assert_eq!(mock.hits(), 1, "a tool-call turn is never flaky");
    assert!(headers.get(HEADER).is_none());
}
