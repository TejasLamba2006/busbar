//! Go `live_catalog_codex_test.go`: the Codex backend lists an account's models at
//! `backend-api/codex/models?client_version=<cli>`; a model released after the last gateway build
//! must appear in `/v1/models` without a new release.

use busbar_chat::live_catalog::{Endpoints, resolve};

use crate::{
    Answer, PROVIDER_GLOBALS, conn, fixture_with, has, ids, models, upstream,
};

fn codex_endpoint(url: &str) -> Endpoints {
    Endpoints {
        codex: Some(url.to_owned()),
        ..Endpoints::default()
    }
}

fn query_value(query: &str, name: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

// go: internal/handlers/chat/live_catalog_codex_test.go::TestFetchCodexLiveCatalog_RequestShape
#[tokio::test]
async fn codex_catalog_request_identifies_as_the_cli() {
    let _globals = PROVIDER_GLOBALS.lock().await;
    let up = upstream(|_, _| {
        Answer::json(r#"{"models":[{"slug":"gpt-6.4-nova","context_window":300000}]}"#)
    })
    .await;
    let fixture = fixture_with(codex_endpoint(&format!("{}/backend-api/codex/models", up.url)));
    let row = conn("conn-codex", "codex", r#"{"accessToken":"codex-oauth-token"}"#);
    let got = resolve(&fixture.state, &row, "codex")
        .await
        .expect("the feed entry with its window plus its review variant");

    let seen = up.last();
    assert_eq!(seen.path, "/backend-api/codex/models");
    assert!(
        query_value(&seen.query, "client_version").is_some_and(|version| !version.is_empty()),
        "the backend rejects a request without client_version"
    );
    assert_eq!(seen.header("authorization"), "Bearer codex-oauth-token");
    assert_eq!(seen.header("originator"), "codex_cli_rs");
    assert!(!seen.header("version").is_empty(), "model discovery must identify as the CLI");
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].id, "gpt-6.4-nova");
    assert_eq!(got[0].context_length, 300_000);
}

// go: internal/handlers/chat/live_catalog_codex_test.go::TestFetchCodexLiveCatalog_Non200
#[tokio::test]
async fn codex_catalog_rejection_keeps_the_static_registry() {
    let up = upstream(|_, _| Answer::status(401)).await;
    let fixture = fixture_with(codex_endpoint(&up.url));
    let row = conn("conn-codex", "codex", r#"{"accessToken":"expired"}"#);
    assert!(resolve(&fixture.state, &row, "codex").await.is_none());
    assert_eq!(up.hits(), 1);
}

// go: internal/handlers/chat/live_catalog_codex_test.go::TestHandleModels_CodexLiveCatalogReplacesStatic
#[tokio::test]
async fn codex_live_catalog_replaces_the_static_listing() {
    let _globals = PROVIDER_GLOBALS.lock().await;
    let up = upstream(|_, _| {
        Answer::json(
            r#"{"models":[
            {"slug":"gpt-6.4-nova","display_name":"GPT-6.4 Nova","context_window":300000,"max_context_window":900000,
             "supported_reasoning_levels":[{"effort":"low"},{"effort":"high"}]}
        ]}"#,
        )
    })
    .await;
    let fixture = fixture_with(codex_endpoint(&up.url));
    fixture.insert_conn("codex", "conn-codex-live", 1, r#"{"accessToken":"codex-oauth-token"}"#);

    let listed = models(&fixture).await;
    let window = |id: &str| {
        listed
            .iter()
            .find(|entry| entry["id"] == id)
            .map_or(0, |entry| entry["context_length"].as_i64().unwrap_or(0))
    };
    let all = ids(&listed);
    assert_eq!(window("cx/gpt-6.4-nova"), 300_000, "the feed's own window ({all:?})");
    assert_eq!(window("cx/gpt-6.4-nova[1m]"), 900_000, "max_context_window");
    assert!(!has(&all, "cx/gpt-6-astra"), "static registry entry leaked next to a live catalog");
}

// go: internal/handlers/chat/live_catalog_codex_test.go::TestHandleModels_CodexInactiveRowSkipsLiveCatalog
#[tokio::test]
async fn codex_inactive_row_is_never_asked() {
    let up = upstream(|_, _| Answer::json(r#"{"models":[{"slug":"gpt-6.4-nova"}]}"#)).await;
    let fixture = fixture_with(codex_endpoint(&up.url));
    fixture.insert_conn("codex", "conn-codex-off", 1, r#"{"accessToken":"codex-oauth-token"}"#);
    fixture.exec(
        "UPDATE providerConnections SET isActive = 0 WHERE id = ?1",
        vec!["conn-codex-off".into()],
    );
    let _ = models(&fixture).await;
    assert_eq!(up.hits(), 0, "the codex catalog was fetched for an inactive connection");
}

// go: internal/handlers/chat/live_catalog_codex_test.go::TestHandleModels_CodexPinnedModelsSkipLiveCatalog
#[tokio::test]
async fn codex_pinned_models_bypass_the_live_catalog() {
    let up = upstream(|_, _| Answer::json(r#"{"models":[{"slug":"gpt-6.4-nova"}]}"#)).await;
    let fixture = fixture_with(codex_endpoint(&up.url));
    fixture.insert_conn(
        "codex",
        "conn-codex-pinned",
        1,
        r#"{"accessToken":"codex-oauth-token","providerSpecificData":{"enabledModels":["gpt-6-luna"]}}"#,
    );
    let all = ids(&models(&fixture).await);
    assert_eq!(up.hits(), 0, "the codex catalog was fetched despite a pinned enabledModels list");
    assert!(has(&all, "cx/gpt-6-luna"), "pinned gpt-6-luna missing from the listing: {all:?}");
    assert!(
        !all.iter().any(|id| id.contains("gpt-6.4-nova")),
        "live model bypassed the pin: {all:?}"
    );
}
