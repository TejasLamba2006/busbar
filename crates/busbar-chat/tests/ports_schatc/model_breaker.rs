//! Go `model_breaker_test.go` and `model_breaker_combo_test.go`: the per-model admission gate.

use std::time::Duration;

use busbar_resilience::modelbreaker::{self, Options, State};
use serde_json::Value;

use crate::common::{Reply, call, chat, fixture, spawn_mock};

/// One failure parks the pair for good, so no fake clock is needed.
fn one_failure() -> Options {
    Options {
        failure_threshold: 1,
        cooldown_base: Duration::from_secs(60),
        cooldown_max: Duration::from_secs(600),
        cooldowns_before_disable: 1,
    }
}

/// Parks `provider/model` in the disabled state; the registry keeps the options it was created with.
fn disable_pair(provider: &str, model: &str) {
    modelbreaker::breaker_for(provider, model, one_failure()).record_failure();
}

fn done() -> Reply {
    Reply::json(200, r#"{"id":"ok","choices":[{"message":{"content":"done"}}]}"#)
}

// go: internal/handlers/chat/model_breaker_test.go::TestTryForwardWithConnection_ModelBreakerRefusesDisabledPair
#[tokio::test]
async fn a_disabled_pair_is_refused_before_the_upstream_is_dialled() {
    let up = spawn_mock(|_, _| done()).await;
    let (provider, model) = ("deepseek", "breaker-disabled-model");
    disable_pair(provider, model);
    let f = fixture();
    f.upstream_conn(provider, "conn-mb", 1, &up.url);
    let (status, headers, body) =
        call(&f.app(), "/chat/completions", &chat(&format!("{provider}/{model}"))).await;
    assert_eq!(status.as_u16(), 503, "{body}");
    // A disabled model does not come back on a timer, so no wait is promised.
    assert!(!headers.contains_key("retry-after"), "{headers:?}");
    let parsed: Value = serde_json::from_str(&body).expect("the refusal is JSON");
    assert_eq!(parsed["error"]["code"], "model_cooling_down", "{body}");
    assert_eq!(up.hits(), 0, "the gate must refuse before dispatch");
}

// go: internal/handlers/chat/model_breaker_test.go::TestTryForwardWithConnection_ModelBreakerProbeContextBypassesGate
#[tokio::test]
async fn a_probe_bypasses_the_gate() {
    let up = spawn_mock(|_, _| done()).await;
    let (provider, model) = ("deepseek", "breaker-probe-model");
    disable_pair(provider, model);
    let f = fixture();
    f.upstream_conn(provider, "conn-mbp", 1, &up.url);
    let body = chat(model).to_string().into_bytes();
    let response = busbar_chat::service::handle_ping(
        f.state.clone(),
        provider.into(),
        model.into(),
        "conn-mbp".into(),
        body,
    )
    .await;
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(up.hits(), 1);
}

// go: internal/handlers/chat/model_breaker_test.go::TestTryForwardWithConnection_ModelBreakerRefusalLeavesPairDisabled
#[tokio::test]
async fn a_refusal_leaves_the_pair_disabled() {
    let up = spawn_mock(|_, _| done()).await;
    let (provider, model) = ("deepseek", "breaker-stays-disabled");
    disable_pair(provider, model);
    let f = fixture();
    f.upstream_conn(provider, "conn-mbs", 1, &up.url);
    let app = f.app();
    for _ in 0..2 {
        let (status, _, _) = call(&app, "/chat/completions", &chat(&format!("{provider}/{model}"))).await;
        assert_eq!(status.as_u16(), 503);
    }
    assert_eq!(
        modelbreaker::breaker_for(provider, model, one_failure()).state(),
        State::Disabled
    );
}

// go: internal/handlers/chat/model_breaker_test.go::TestModelBreakerUnavailableBodyIsParseableJSON
#[tokio::test]
async fn the_unavailable_body_is_parseable_json_and_carries_retry_after() {
    let up = spawn_mock(|_, _| done()).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-mbj", 1, &up.url);
    let app = f.app();

    // A cooling pair names its wait in the header, in seconds.
    let cooling = Options {
        cooldowns_before_disable: 3,
        ..one_failure()
    };
    modelbreaker::breaker_for("deepseek", "breaker-json-cooling", cooling).record_failure();
    let (status, headers, body) =
        call(&app, "/chat/completions", &chat("deepseek/breaker-json-cooling")).await;
    assert_eq!(status.as_u16(), 503, "{body}");
    let parsed: Value =
        serde_json::from_str(&body).unwrap_or_else(|error| panic!("not JSON ({error}): {body}"));
    assert_eq!(parsed["error"]["code"], "model_cooling_down");
    assert!(!parsed["error"]["type"].as_str().unwrap_or("").is_empty(), "{body}");
    assert!(!parsed["error"]["message"].as_str().unwrap_or("").is_empty(), "{body}");
    let wait: u64 = headers
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("no retry-after: {headers:?}"));
    assert!((55..=60).contains(&wait), "retry-after {wait}");

    // A disabled pair carries none.
    disable_pair("deepseek", "breaker-json-disabled");
    let (_, headers, _) = call(&app, "/chat/completions", &chat("deepseek/breaker-json-disabled")).await;
    assert!(!headers.contains_key("retry-after"), "{headers:?}");
    assert_eq!(up.hits(), 0);
}

// go: internal/handlers/chat/model_breaker_combo_test.go::TestIsModelBreakerRefusal
#[tokio::test]
async fn only_our_own_breaker_body_is_a_breaker_refusal() {
    // The breaker's refusal never dials: no account is tried for the pair.
    let up = spawn_mock(|_, _| done()).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-mr-a", 1, &up.url);
    f.upstream_conn("deepseek", "conn-mr-b", 2, &up.url);
    disable_pair("deepseek", "breaker-refusal-own");
    let (status, _, _) = call(&f.app(), "/chat/completions", &chat("deepseek/breaker-refusal-own")).await;
    assert_eq!(status.as_u16(), 503);
    assert_eq!(up.hits(), 0, "breaker refusal with and without retry-after is ours");

    // An upstream that echoes the breaker's body is an ordinary 503: both accounts are tried.
    let echo = r#"{"error":{"message":"model is cooling down after repeated failures","type":"server_error","code":"model_cooling_down"}}"#;
    let echoing_c = spawn_mock(move |_, _| Reply::json(503, echo)).await;
    let echoing_d = spawn_mock(move |_, _| Reply::json(503, echo)).await;
    let g = fixture();
    g.upstream_conn("deepseek", "conn-mr-c", 1, &echoing_c.url);
    g.upstream_conn("deepseek", "conn-mr-d", 2, &echoing_d.url);
    let (status, _, _) = call(&g.app(), "/chat/completions", &chat("deepseek/breaker-refusal-echo")).await;
    assert_eq!(status.as_u16(), 503);
    // A 503 is retried on the same account first (Go `transientRetryPolicy`), so count accounts.
    assert!(
        echoing_c.hits() > 0 && echoing_d.hits() > 0,
        "an echoed breaker body is not local, so the next account is tried"
    );

    // A local queue refusal is not the breaker either: a 429 with queue_full reaches the client as one.
    let queue = spawn_mock(|_, _| Reply::json(429, r#"{"error":{"code":"queue_full"}}"#)).await;
    let h = fixture();
    h.upstream_conn("deepseek", "conn-mr-e", 1, &queue.url);
    let (status, _, body) = call(&h.app(), "/chat/completions", &chat("deepseek/breaker-refusal-queue")).await;
    assert_eq!(status.as_u16(), 429, "{body}");
    assert!(!body.contains("model_cooling_down"), "{body}");
}

// go: internal/handlers/chat/model_breaker_combo_test.go::TestComboLockRetryableModelBreakerKeepsAccountForSiblingModels
#[tokio::test]
async fn an_open_breaker_keeps_the_account_for_sibling_models() {
    let up = spawn_mock(|_, _| Reply::ok("from-sibling")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-healthy", 1, &up.url);
    disable_pair("deepseek", "breaker-broken-keeps");
    f.combo(
        "keep-account",
        &["deepseek/breaker-broken-keeps", "deepseek/healthy-sibling"],
        "fallback",
    );
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("keep-account")).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(up.hits(), 1, "only the sibling model is dialled");
    assert_eq!(up.bodies.lock()[0]["model"], "healthy-sibling");
    let data = f.connection_data("conn-healthy");
    assert!(!data.contains("rateLimitedUntil") && !data.contains("modelLock_"), "{data}");
}
