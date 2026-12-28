mod common;

use common::{Fixture, fixture};
use serde_json::{Value, json};
use std::collections::HashSet;
use tower::ServiceExt;

fn hidden_prefixes() -> HashSet<String> {
    let mut hidden = busbar_providers::registry::iter()
        .filter(|(_, config)| config.hidden)
        .map(|(id, _)| id.to_owned())
        .collect::<HashSet<_>>();
    for (alias, canonical) in busbar_providers::registry::aliases() {
        if hidden.contains(canonical) {
            hidden.insert(alias.to_owned());
        }
    }
    hidden
}

async fn models(f: &Fixture, query: &str) -> Vec<Value> {
    let response = f
        .app()
        .oneshot(
            axum::http::Request::builder()
                .uri(format!("/models{query}"))
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("models body");
    serde_json::from_slice::<Value>(&bytes).expect("models JSON")["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn assert_no_hidden(entries: &[Value], hidden: &HashSet<String>) {
    for entry in entries {
        let Some(id) = entry["id"].as_str() else {
            continue;
        };
        if let Some((prefix, _)) = id.split_once('/') {
            assert!(!hidden.contains(prefix), "hidden model published: {id}");
        }
    }
}

// go: internal/handlers/chat/models_hidden_test.go::TestHandleModels_HiddenProviderIsNotAdvertised
#[tokio::test]
async fn hidden_noauth_provider_is_not_advertised_but_remains_registered() {
    let Some(config) = busbar_providers::registry::get("mimo-free") else {
        return;
    };
    if !config.hidden || !config.no_auth {
        return;
    }
    let f = fixture();
    f.insert_conn("deepseek", "deepseek-on", 1, r#"{"apiKey":"key"}"#);
    let hidden = hidden_prefixes();
    let entries = models(&f, "?connected=1").await;
    assert_no_hidden(&entries, &hidden);
    assert!(
        entries.iter().any(|entry| {
            let Some((prefix, _)) = entry["id"].as_str().and_then(|id| id.split_once('/')) else {
                return false;
            };
            !hidden.contains(prefix)
                && !matches!(prefix, "ds" | "groq")
                && busbar_providers::registry::get(busbar_providers::registry::resolve_alias(prefix))
                    .is_some_and(|provider| provider.no_auth)
        }),
        "connected listing did not publish visible no-auth models"
    );
    assert_eq!(busbar_providers::registry::resolve_alias("mmf"), "mimo-free");
    assert!(!busbar_providers::registry::provider_alias("mimo-free").is_empty());
}

// go: internal/handlers/chat/models_hidden_test.go::TestHandleModels_HiddenProviderAbsentFromEveryMode
#[tokio::test]
async fn hidden_provider_is_absent_in_every_listing_mode() {
    let hidden = hidden_prefixes();
    for (name, query) in [("fresh", ""), ("fresh-catalog", "?all=1")] {
        let f = fixture();
        let entries = models(&f, query).await;
        assert_no_hidden(&entries, &hidden);
        assert!(!entries.is_empty(), "{name} listing empty");
    }
    let f = fixture();
    f.insert_conn("mmf", "hidden-active", 1, "{}");
    f.insert_conn("deepseek", "deepseek-active", 2, r#"{"apiKey":"key"}"#);
    f.exec("INSERT INTO kv(scope,key,value) VALUES('customModels','mimo-free|probe-model|llm',?1)", vec![json!({"providerAlias":"mimo-free","id":"probe-model","type":"llm","name":"probe-model"}).to_string()]);
    assert_no_hidden(&models(&f, "").await, &hidden);
    assert_no_hidden(&models(&f, "?connected=1").await, &hidden);
    assert_no_hidden(&models(&f, "?all=1").await, &hidden);
    f.exec("UPDATE providerConnections SET isActive=0", vec![]);
    assert_no_hidden(&models(&f, "").await, &hidden);
    assert_no_hidden(&models(&f, "?connected=1").await, &hidden);
    assert_no_hidden(&models(&f, "?all=1").await, &hidden);
}
