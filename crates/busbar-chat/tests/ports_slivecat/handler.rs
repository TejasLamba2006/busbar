//! Go `live_catalog_handler_test.go`: `/v1/models` over live catalogues.

use std::sync::Arc;

use axum::{body::Body, http::Request};
use busbar_chat::live_catalog::Endpoints;
use serde_json::Value;
use tower::ServiceExt;

use crate::{Answer, Gate, fixture_with, has, ids, models, upstream};

fn kiro_endpoint(url: &str) -> Endpoints {
    Endpoints {
        kiro: Some(format!("{url}/%s")),
        ..Endpoints::default()
    }
}

// go: internal/handlers/chat/live_catalog_handler_test.go::TestHandleModels_KiroLiveCatalogReplacesStatic
#[tokio::test]
async fn kiro_live_catalog_replaces_the_static_registry() {
    let up = upstream(|_, _| {
        Answer::json(
            r#"{"models":[{"modelId":"auto","modelName":"Auto","rateMultiplier":1,"tokenLimits":{"maxInputTokens":300000}},{"modelId":"claude-sonnet-4","modelName":"Sonnet 4","rateMultiplier":1}]}"#,
        )
    })
    .await;
    let fixture = fixture_with(kiro_endpoint(&up.url));
    // eu-central-1 is a region the q.* host serves, so the request must carry it.
    fixture.insert_conn(
        "kiro",
        "conn-kiro-live",
        1,
        r#"{"accessToken":"ya29.kiro-test","providerSpecificData":{"profileArn":"arn:aws:codewhisperer:eu-central-1:123456789012:profile/ABC"}}"#,
    );

    let all = ids(&models(&fixture).await);
    assert!(
        has(&all, "kr/auto") && has(&all, "kr/auto-thinking"),
        "live catalog models missing: {all:?}"
    );
    assert!(has(&all, "kr/claude-sonnet-4-agentic"), "kiro agentic variant missing: {all:?}");
    assert!(
        !has(&all, "kr/claude-opus-5"),
        "static registry entry leaked next to a live catalog: {all:?}"
    );
    let seen = up.last();
    assert_eq!(seen.header("authorization"), "Bearer ya29.kiro-test");
    assert!(seen.header("user-agent").contains("KiroIDE-"), "{}", seen.header("user-agent"));
    assert!(seen.path.contains("eu-central-1"), "the served profileArn region: {}", seen.path);
}

// go: internal/handlers/chat/live_catalog_handler_test.go::TestHandleModels_EnabledModelsSkipLiveCatalog
#[tokio::test]
async fn pinned_enabled_models_are_never_replaced_by_a_live_catalog() {
    let up = upstream(|_, _| Answer::json(r#"{"models":[{"modelId":"auto"}]}"#)).await;
    let fixture = fixture_with(kiro_endpoint(&up.url));
    fixture.insert_conn(
        "kiro",
        "conn-kiro-pinned",
        1,
        r#"{"accessToken":"ya29.kiro-test","providerSpecificData":{"enabledModels":["pinned-model"]}}"#,
    );
    let all = ids(&models(&fixture).await);
    assert_eq!(up.hits(), 0, "live catalog must not be fetched when enabledModels is pinned");
    assert!(has(&all, "kr/pinned-model"), "pinned model must be listed: {all:?}");
}

// go: internal/handlers/chat/live_catalog_handler_test.go::TestHandleModels_LiveCatalogFailureFallsBackToStatic
#[tokio::test]
async fn a_failed_live_catalog_falls_back_to_the_static_registry() {
    let up = upstream(|_, _| Answer::status(401)).await;
    let fixture = fixture_with(kiro_endpoint(&up.url));
    fixture.insert_conn("kiro", "conn-kiro-dead", 1, r#"{"accessToken":"ya29.dead"}"#);
    let all = ids(&models(&fixture).await);
    assert!(
        has(&all, "kr/claude-opus-5"),
        "static catalog must be used when the live catalog fails: {all:?}"
    );
}

// go: internal/handlers/chat/live_catalog_handler_test.go::TestHandleModels_GrokCLILiveCatalog
#[tokio::test]
async fn grok_cli_publishes_only_what_the_account_may_use() {
    let up = upstream(|_, _| Answer::json(r#"{"data":[{"id":"grok-4.7","context_length":256000}]}"#)).await;
    let fixture = fixture_with(Endpoints {
        grok_cli: Some(format!("{}/v1/models", up.url)),
        ..Endpoints::default()
    });
    fixture.insert_conn(
        "grok-cli",
        "conn-grok-live",
        1,
        r#"{"accessToken":"xai-test-token","providerSpecificData":{"email":"dev@example.com"}}"#,
    );
    let all = ids(&models(&fixture).await);
    assert!(has(&all, "gcli/grok-4.7"), "live grok model missing: {all:?}");
    assert!(
        !has(&all, "gcli/grok-4.5-high"),
        "static grok entries must be replaced by the live catalog: {all:?}"
    );
    let seen = up.last();
    assert_eq!(seen.header("x-grok-client-identifier"), "grok-shell");
    assert_eq!(seen.header("x-email"), "dev@example.com");
}

// go: internal/handlers/chat/live_catalog_handler_test.go::TestHandleModels_AnthropicLiveCatalog
#[tokio::test]
async fn anthropic_live_catalog_lists_with_the_api_key_headers() {
    let up = upstream(|_, _| {
        Answer::json(
            r#"{"data":[{"id":"claude-opus-5-5-20260101","name":"Claude Opus 5.5"},{"id":"claude-sonnet-5-5-20260101","name":"Claude Sonnet 5.5"}]}"#,
        )
    })
    .await;
    let fixture = fixture_with(Endpoints {
        anthropic: Some(format!("{}/v1/models", up.url)),
        ..Endpoints::default()
    });
    fixture.insert_conn("anthropic", "conn-anthropic-live", 1, r#"{"apiKey":"anthropic-test-key","providerSpecificData":{}}"#);
    let all = ids(&models(&fixture).await);
    assert!(has(&all, "anthropic/claude-opus-5-5-20260101"), "{all:?}");
    assert!(has(&all, "anthropic/claude-sonnet-5-5-20260101"), "{all:?}");
    let seen = up.last();
    assert_eq!(seen.header("x-api-key"), "anthropic-test-key");
    assert_eq!(seen.header("anthropic-version"), "2023-06-01");
}

// go: internal/handlers/chat/live_catalog_handler_test.go::TestHandleModels_AnthropicLiveCatalogFallsBackToStatic
#[tokio::test]
async fn a_failed_anthropic_catalog_falls_back_to_the_static_registry() {
    let up = upstream(|_, _| Answer::status(401)).await;
    let fixture = fixture_with(Endpoints {
        anthropic: Some(format!("{}/v1/models", up.url)),
        ..Endpoints::default()
    });
    fixture.insert_conn("anthropic", "conn-anthropic-dead", 1, r#"{"apiKey":"anthropic-dead-key"}"#);
    let all = ids(&models(&fixture).await);
    assert!(
        has(&all, "anthropic/claude-sonnet-4-20250514"),
        "static catalog must be used when the live catalog fails: {all:?}"
    );
}

// go: internal/handlers/chat/live_catalog_handler_test.go::TestHandleModels_LiveCatalogCoalescesConcurrentRequests
#[tokio::test]
async fn concurrent_listings_share_one_upstream_fetch() {
    let gate = Gate::closed();
    let held = gate.clone();
    let up = upstream(move |_, _| Answer::json(r#"{"models":[{"modelId":"auto"}]}"#).after(&held)).await;
    let fixture = Arc::new(fixture_with(kiro_endpoint(&up.url)));
    fixture.insert_conn("kiro", "conn-kiro-storm", 1, r#"{"accessToken":"ya29.storm"}"#);

    const CALLERS: usize = 10;
    let listings = (0..CALLERS)
        .map(|_| {
            let fixture = fixture.clone();
            tokio::spawn(async move {
                let response = fixture
                    .app()
                    .oneshot(Request::builder().uri("/v1/models").body(Body::empty()).expect("request"))
                    .await
                    .expect("route");
                let bytes = axum::body::to_bytes(response.into_body(), 32 << 20).await.expect("body");
                let body: Value = serde_json::from_slice(&bytes).expect("models JSON");
                ids(body["data"].as_array().map_or(&[][..], Vec::as_slice))
            })
        })
        .collect::<Vec<_>>();
    // Let every caller reach the resolver before the single fetch completes.
    while up.hits() == 0 {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    gate.open();

    for (caller, listing) in listings.into_iter().enumerate() {
        let got = listing.await.expect("caller");
        assert!(has(&got, "kr/auto"), "caller {caller} did not receive the live catalog: {got:?}");
    }
    assert_eq!(up.hits(), 1, "expected exactly 1 upstream fetch for {CALLERS} concurrent callers");
}

// A route-level view of the whole feature: a Codex and a Kiro account each publish what the
// account really has, and each falls back to its static list when its feed fails.
#[tokio::test]
async fn models_route_lists_live_codex_and_kiro_and_falls_back_when_feeds_fail() {
    let _globals = crate::PROVIDER_GLOBALS.lock().await;
    let codex = upstream(|_, _| {
        Answer::json(r#"{"models":[{"slug":"gpt-6.4-nova","display_name":"GPT-6.4 Nova","context_window":300000}]}"#)
    })
    .await;
    let kiro = upstream(|_, _| Answer::json(r#"{"models":[{"modelId":"auto"}]}"#)).await;
    let live = fixture_with(Endpoints {
        codex: Some(codex.url.clone()),
        kiro: Some(format!("{}/%s", kiro.url)),
        ..Endpoints::default()
    });
    live.insert_conn("codex", "conn-codex", 1, r#"{"accessToken":"codex-token"}"#);
    live.insert_conn("kiro", "conn-kiro", 2, r#"{"accessToken":"kiro-token"}"#);
    let all = ids(&models(&live).await);
    assert!(has(&all, "cx/gpt-6.4-nova") && has(&all, "kr/auto"), "{all:?}");
    assert!(!has(&all, "cx/gpt-6-astra") && !has(&all, "kr/claude-opus-5"), "{all:?}");

    let down = upstream(|_, _| Answer::status(500)).await;
    let failing = fixture_with(Endpoints {
        codex: Some(down.url.clone()),
        kiro: Some(format!("{}/%s", down.url)),
        ..Endpoints::default()
    });
    failing.insert_conn("codex", "conn-codex", 1, r#"{"accessToken":"codex-token"}"#);
    failing.insert_conn("kiro", "conn-kiro", 2, r#"{"accessToken":"kiro-token"}"#);
    let all = ids(&models(&failing).await);
    assert!(has(&all, "cx/gpt-6-astra") && has(&all, "kr/claude-opus-5"), "{all:?}");
}

// A node past its spend budget's alert threshold labels the response it serves (Go
// `writeProviderBudgetAlert`); an under-threshold node does not.
#[tokio::test]
async fn a_node_past_its_budget_alert_labels_the_response() {
    use crate::common::{Reply, call, chat, fixture, spawn_mock};
    use busbar_db::repo::ProviderLimits;

    let mock = spawn_mock(|_, _| Reply::ok("served")).await;
    for (spent, want) in [(0.6, "approaching"), (0.1, "")] {
        let f = fixture();
        let data = serde_json::json!({"prefix": "node-nara", "apiType": "openai-compatible", "baseUrl": mock.url});
        f.repo
            .create_provider_node("node-nara", Some("openai-compatible"), Some("node-nara"), data.as_object().unwrap())
            .expect("node");
        f.repo
            .set_provider_limits(
                "node-nara",
                &ProviderLimits {
                    cost_limit_micros: 1_000_000,
                    cost_period: "daily".into(),
                    cost_alert_pct: 50,
                    ..Default::default()
                },
            )
            .expect("limits");
        f.upstream_conn("node-nara", "conn-nara", 1, &mock.url);
        f.exec(
            "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES (?, 'node-nara', 'glm-5.3', 'conn-1', 'sk-test', '/v1/chat/completions', 10, 5, ?, 'success', '{}', '')",
            vec![chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true), spent.to_string()],
        );
        let (status, headers, body) = call(&f.app(), "/chat/completions", &chat("node-nara/glm-5.3")).await;
        assert_eq!(status.as_u16(), 200, "{body}");
        let label = headers.get("x-budget-status").map_or("", |value| value.to_str().unwrap_or(""));
        assert_eq!(label, want, "spent {spent}");
    }
}
