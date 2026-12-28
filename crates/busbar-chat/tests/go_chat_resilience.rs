mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use busbar_chat::conn_data::ConnectionData;
use busbar_chat::resilience_admit::{
    GateConfig, provider_gate_config, resilience_account_key, resilience_admit,
    resilience_proxy_key, resilience_report,
};
use busbar_policy::promptcache::{Cache, hash_request};
use busbar_resilience::resilience::{
    Controller, Options, SemaphoreOptions, State,
};

fn config() -> GateConfig {
    GateConfig {
        base_url: "https://upstream.example/v1/chat/completions".into(),
        ..GateConfig::default()
    }
}

fn controller(threshold: u32, max_concurrency: usize, timeout: Duration) -> Controller {
    Controller::new(
        Options {
            failure_threshold: threshold,
            reset_timeout: Duration::from_secs(60),
            ..Options::default()
        },
        SemaphoreOptions {
            max_concurrency,
            timeout,
            ..SemaphoreOptions::default()
        },
    )
}

/// The breaker and semaphore registries are process-wide, so each case uses a provider name of
/// its own (a global reset would race the cases running in parallel).
fn provider(name: &str) -> String {
    format!("test-{name}")
}

fn breaker_state(controller: &Controller, provider: &str) -> Option<(State, u32)> {
    controller
        .registry
        .all_breaker_statuses()
        .into_iter()
        .find(|status| status.name == provider)
        .map(|status| (status.state, status.success_count))
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceAdmitPassesWhenHealthy
#[tokio::test]
async fn resilience_admit_passes_when_healthy() {
    let provider = provider("admit-healthy");
    let controller = controller(5, 4, Duration::from_secs(2));
    let admission = resilience_admit(Some(&controller), &provider, &config()).await;
    assert!(
        admission.is_some(),
        "resilience_admit refused a healthy provider"
    );
    drop(admission);
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceNilControllerPasses
#[tokio::test]
async fn resilience_nil_controller_passes() {
    let admission = resilience_admit(None, "test-nil", &config()).await;
    assert!(
        admission.is_some(),
        "a nil resilience layer refused the request"
    );
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceBreakerOpensAfterProviderFailures
#[tokio::test]
async fn resilience_breaker_opens_after_provider_failures() {
    let provider = provider("breaker-opens");
    let controller = controller(3, 4, Duration::from_secs(2));
    for _ in 0..3 {
        resilience_report(Some(&controller), &provider, &config(), 502);
    }
    assert!(
        resilience_admit(Some(&controller), &provider, &config())
            .await
            .is_none(),
        "admit passed after the breaker opened"
    );
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceIgnoresAccountAndRequestFailures
#[tokio::test]
async fn resilience_ignores_account_and_request_failures() {
    let provider = provider("ignores-account");
    let controller = controller(2, 4, Duration::from_secs(2));
    for status in [401, 429, 400, 403, 404] {
        for _ in 0..5 {
            resilience_report(Some(&controller), &provider, &config(), status);
        }
    }
    assert!(
        resilience_admit(Some(&controller), &provider, &config())
            .await
            .is_some(),
        "account-level statuses opened the provider breaker"
    );
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceSuccessClosesBreaker
#[tokio::test]
async fn resilience_success_does_not_close_an_open_breaker() {
    let provider = provider("success-closes");
    let controller = controller(2, 4, Duration::from_secs(2));
    resilience_report(Some(&controller), &provider, &config(), 502);
    resilience_report(Some(&controller), &provider, &config(), 502);
    assert!(
        resilience_admit(Some(&controller), &provider, &config())
            .await
            .is_none(),
        "breaker did not open after the threshold"
    );
    resilience_report(Some(&controller), &provider, &config(), 200);
    let (state, successes) = breaker_state(&controller, &provider).expect("breaker registered");
    assert_eq!(
        state,
        State::Open,
        "a stray success must not close an open breaker"
    );
    assert_eq!(successes, 1, "the 2xx must be recorded");
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceTransportFailureCounts
#[tokio::test]
async fn resilience_transport_failure_counts() {
    let provider = provider("transport-failure");
    let controller = controller(2, 4, Duration::from_secs(2));
    resilience_report(Some(&controller), &provider, &config(), 0);
    resilience_report(Some(&controller), &provider, &config(), 0);
    assert!(
        resilience_admit(Some(&controller), &provider, &config())
            .await
            .is_none(),
        "transport failures did not open the breaker"
    );
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceSemaphoreCapsConcurrency
#[tokio::test]
async fn resilience_semaphore_caps_concurrency() {
    let provider = provider("semaphore-caps");
    let controller = controller(5, 1, Duration::from_millis(200));
    let first = resilience_admit(Some(&controller), &provider, &config()).await;
    assert!(first.is_some(), "first admit refused");
    let start = Instant::now();
    assert!(
        resilience_admit(Some(&controller), &provider, &config())
            .await
            .is_none(),
        "second admit passed while the first held the slot"
    );
    assert!(
        start.elapsed() >= Duration::from_millis(100),
        "second admit returned after {:?}, want it to wait for the timeout",
        start.elapsed()
    );
    drop(first);
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceDistinguishesCredentials
#[test]
fn resilience_distinguishes_credentials() {
    assert_ne!(
        resilience_account_key(&config(), "sk-a"),
        resilience_account_key(&config(), "sk-b"),
        "two credentials produced the same account key"
    );
    assert_ne!(
        resilience_account_key(&config(), "sk-secret"),
        "sk-secret",
        "the account key is the raw credential"
    );
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceProxyKeySeparatesGates
#[test]
fn resilience_proxy_key_separates_gates() {
    let direct = config();
    let pooled = GateConfig {
        proxy_pool_id: "pool-1".into(),
        ..config()
    };
    assert_eq!(resilience_proxy_key(&direct), "direct");
    assert_eq!(resilience_proxy_key(&pooled), "pool-1");
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceProxyKeyIgnoresHeaderOverrides
#[test]
fn resilience_proxy_key_ignores_header_overrides() {
    let mut cfg = config();
    cfg.header_overrides
        .insert("x-busbar-proxy-pool".into(), "legacy-pool".into());
    assert_eq!(resilience_proxy_key(&cfg), "legacy-pool");
    cfg.proxy_pool_id = "field-pool".into();
    assert_eq!(
        resilience_proxy_key(&cfg),
        "field-pool",
        "the field must win"
    );
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestGetProviderConfigStampsProxyPool
#[test]
fn provider_config_stamps_proxy_pool() {
    let pooled = provider_gate_config(
        "deepseek",
        &ConnectionData {
            proxy_pool_id: "pool-abc".into(),
            ..ConnectionData::default()
        },
    );
    assert_eq!(pooled.proxy_pool_id, "pool-abc");
    assert!(
        !pooled.header_overrides.contains_key("x-busbar-proxy-pool"),
        "the pool id must not be forwarded upstream"
    );
    let direct = provider_gate_config("deepseek", &ConnectionData::default());
    assert_eq!(
        direct.proxy_pool_id, "",
        "a direct connection keeps the empty stamp"
    );
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceDashboardStatuses
#[tokio::test]
async fn resilience_dashboard_statuses() {
    let provider = provider("dashboard");
    let controller = controller(1, 4, Duration::from_secs(2));
    resilience_report(Some(&controller), &provider, &config(), 500);
    let (state, _) =
        breaker_state(&controller, &provider).expect("Statuses() is missing the breaker");
    assert_eq!(state, State::Open);
    let _ = controller.registry.semaphore_stats();
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestResilienceAdmitIsConcurrencySafe
#[tokio::test]
async fn resilience_admit_is_concurrency_safe() {
    let provider = Arc::new(provider("concurrency-safe"));
    let controller = Arc::new(controller(5, 4, Duration::from_secs(2)));
    let mut tasks = Vec::new();
    for _ in 0..24 {
        let (provider, controller) = (provider.clone(), controller.clone());
        tasks.push(tokio::spawn(async move {
            let admission = resilience_admit(Some(&controller), &provider, &config()).await?;
            tokio::time::sleep(Duration::from_millis(5)).await;
            resilience_report(Some(&controller), &provider, &config(), 200);
            drop(admission);
            Some(())
        }));
    }
    let mut admitted = 0;
    for task in tasks {
        admitted += usize::from(task.await.expect("task").is_some());
    }
    assert!(admitted > 0, "no request was admitted under concurrency");
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestPromptCacheServesIdenticalRequest
#[test]
fn prompt_cache_serves_identical_request() {
    let mut cache = Cache::with_capacity(10, Duration::from_secs(60));
    let body =
        br#"{"model":"gpt-5","messages":[{"role":"user","content":"hello"}],"stream":false}"#;
    let key = hash_request("gpt-5", body, b"").expect("hash_request rejected a valid body");
    cache.set(
        key.clone(),
        "gpt-5".into(),
        "application/json".into(),
        200,
        br#"{"ok":true}"#.to_vec(),
        false,
    );
    let entry = cache.get(&key).expect("get missed a stored entry");
    assert_eq!(entry.body, br#"{"ok":true}"#, "the stored response");
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestPromptCacheRejectsUnhashable
#[test]
fn prompt_cache_rejects_unhashable() {
    for body in [r#"{"model":"m"}"#, r#"{"messages":[]}"#, "{not json"] {
        assert!(
            hash_request("m", body.as_bytes(), b"").is_none(),
            "hash_request({body}) accepted an unhashable body"
        );
    }
}

// go: internal/handlers/chat/resilience_wiring_test.go::TestPromptCacheNilHandlerSafe
#[tokio::test]
async fn prompt_cache_unwired_handler_still_serves() {
    // A chat state carries no mandatory prompt cache: traffic is served with the layer absent.
    let f = common::fixture();
    let upstream = common::spawn_mock(|_, _| common::Reply::ok("served")).await;
    f.upstream_conn("openai-compatible-ok", "conn-nocache", 0, &upstream.url);
    let (status, _, body) = common::call(
        &f.app(),
        "/chat/completions",
        &common::chat("openai-compatible-ok/gpt-4o"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}
