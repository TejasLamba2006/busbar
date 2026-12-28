//! Go `live_catalog_minimax_test.go`: both authenticated MiniMax feeds, merged over the static
//! registry, with the partial-refresh rule.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use busbar_chat::live_catalog::{Config, Endpoints, LiveModel, resolve};

use crate::{Answer, PROVIDER_GLOBALS, catalog_with, conn, fixture_with, upstream};

fn feeds(url: &str) -> Endpoints {
    Endpoints {
        minimax_openai: Some(format!("{url}/openai/v1/models")),
        minimax_anthropic: Some(format!("{url}/anthropic/v1/models")),
        ..Endpoints::default()
    }
}

fn live_ids(models: &[LiveModel]) -> Vec<&str> {
    models.iter().map(|model| model.id.as_str()).collect()
}

// go: internal/handlers/chat/live_catalog_minimax_test.go::TestMiniMaxLiveCatalogMergesFeeds
#[tokio::test]
async fn minimax_merges_both_feeds_over_the_static_registry() {
    let _globals = PROVIDER_GLOBALS.lock().await;
    let up = upstream(|seen, _| match seen.path.as_str() {
        "/openai/v1/models" => Answer::json(
            r#"{"data":[{"id":"MiniMax-M3.1-Flash"},{"id":"MiniMax-OpenAI-Only"},{"id":null},
                {"id":"MiniMax-LiveOnly","context_length":1000000,"max_output_tokens":524288}]}"#,
        ),
        "/anthropic/v1/models" => Answer::json(
            r#"{"data":[{"id":"MiniMax-M3.1-Flash","display_name":"M3.1 Flash"},{"id":"MiniMax-Messages-Only"}]}"#,
        ),
        other => panic!("unexpected path {other:?}"),
    })
    .await;
    let fixture = fixture_with(feeds(&up.url));
    let row = conn("conn-minimax-live", "minimax", r#"{"apiKey":"fixture-minimax-key"}"#);

    let got = resolve(&fixture.state, &row, "minimax")
        .await
        .expect("the merged live catalogue");
    let seen = up.seen();
    let feed = |path: &str| seen.iter().find(|seen| seen.path == path).expect("both feeds are probed");
    assert_eq!(feed("/openai/v1/models").header("authorization"), "Bearer fixture-minimax-key");
    assert_eq!(feed("/anthropic/v1/models").header("x-api-key"), "fixture-minimax-key");
    assert_eq!(feed("/anthropic/v1/models").header("anthropic-version"), "2023-06-01");

    let by_id = |id: &str| got.iter().find(|model| model.id == id);
    for model in got.iter() {
        assert!(
            !format!("{}{}", model.id, model.name).contains("fixture-minimax-key"),
            "credential leaked into {model:?}"
        );
    }
    assert_eq!(
        by_id("MiniMax-M3.1-Flash").map(|model| model.name.as_str()),
        Some("M3.1 Flash"),
        "the Anthropic display_name wins"
    );
    for id in ["MiniMax-OpenAI-Only", "MiniMax-Messages-Only", "speech-2.8-hd", "MiniMax-M4"] {
        assert!(by_id(id).is_some(), "merged catalogue missing {id} (have {:?})", live_ids(&got));
    }
    let live_only = by_id("MiniMax-LiveOnly").expect("MiniMax-LiveOnly");
    assert_eq!((live_only.context_length, live_only.max_output), (1_000_000, 524_288));
    assert!(live_only.limits_authoritative);
    // The stated limits reach the capability chain.
    let detail = busbar_providers::caps::get_capabilities_detail_for_model("minimax", "MiniMax-LiveOnly");
    assert_eq!((detail.context_window, detail.max_output), (1_000_000, 524_288));

    // A second resolve is a cache hit.
    let before = up.hits();
    let again = resolve(&fixture.state, &row, "minimax").await.expect("cache hit");
    assert_eq!(again.len(), got.len());
    assert_eq!(up.hits(), before, "upstream calls grew on a cache hit");
}

// go: internal/handlers/chat/live_catalog_minimax_test.go::TestMiniMaxLiveCatalogPartialRefreshKeepsList
#[tokio::test]
async fn minimax_partial_refresh_keeps_the_feed_that_failed() {
    let _globals = PROVIDER_GLOBALS.lock().await;
    let fail_openai = Arc::new(AtomicBool::new(false));
    let failing = fail_openai.clone();
    let up = upstream(move |seen, _| {
        let failing = failing.load(Ordering::SeqCst);
        match (seen.path.as_str(), failing) {
            ("/openai/v1/models", true) => Answer::status(503),
            ("/openai/v1/models", false) => Answer::json(r#"{"data":[{"id":"MiniMax-A"}]}"#),
            ("/anthropic/v1/models", true) => Answer::json(r#"{"data":[{"id":"MiniMax-C"}]}"#),
            ("/anthropic/v1/models", false) => Answer::json(r#"{"data":[{"id":"MiniMax-B"}]}"#),
            _ => Answer::status(404),
        }
    })
    .await;
    let short = Duration::from_millis(50);
    let mut fixture = fixture_with(Endpoints::default());
    fixture.state.live_catalog = catalog_with(Config {
        endpoints: feeds(&up.url),
        ttl: short,
        minimax_ttl: short,
        minimax_partial_ttl: short,
        ..Config::default()
    });
    let row = conn("conn-minimax-stale", "minimax", r#"{"apiKey":"fixture-stale-key"}"#);

    let first = resolve(&fixture.state, &row, "minimax").await.expect("first resolve");
    let ids = live_ids(&first);
    assert!(ids.contains(&"MiniMax-A") && ids.contains(&"MiniMax-B"), "{ids:?}");

    // Expire both caches, then fail the OpenAI feed: its list must survive. An expired entry takes
    // the stale path (the old catalogue now, one background refresh), so read until it lands.
    tokio::time::sleep(Duration::from_millis(80)).await;
    fail_openai.store(true, Ordering::SeqCst);
    let mut ids = Vec::new();
    for _ in 0..500 {
        let current = resolve(&fixture.state, &row, "minimax").await.expect("catalogue");
        ids = current.iter().map(|model| model.id.clone()).collect::<Vec<_>>();
        if ids.iter().any(|id| id == "MiniMax-C") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ids.iter().any(|id| id == "MiniMax-A"), "refresh dropped the OpenAI list: {ids:?}");
    assert!(ids.iter().any(|id| id == "MiniMax-C"), "refresh missed the new Anthropic list: {ids:?}");
    assert!(!ids.iter().any(|id| id == "MiniMax-B"), "refresh kept the replaced Anthropic list: {ids:?}");
}

// go: internal/handlers/chat/live_catalog_minimax_test.go::TestMiniMaxLiveCatalogBothFeedsDown
#[tokio::test]
async fn minimax_with_both_feeds_down_keeps_the_static_registry() {
    let up = upstream(|_, _| Answer::status(503)).await;
    let fixture = fixture_with(feeds(&up.url));
    let row = conn("conn-minimax-down", "minimax", r#"{"apiKey":"fixture-down-key"}"#);
    assert!(
        resolve(&fixture.state, &row, "minimax").await.is_none(),
        "both feeds down must resolve nothing (static fallback)"
    );
    assert!(
        busbar_providers::models::provider_models_for("minimax")
            .unwrap_or_default()
            .iter()
            .any(|id| id == "MiniMax-M3.1-Flash"),
        "static minimax registry missing the MiniMax-M3.1-Flash fallback entry"
    );
}

/// A redirecting feed is dropped: following it would hand `x-api-key` to another host.
#[tokio::test]
async fn minimax_feed_does_not_follow_redirects() {
    let elsewhere = upstream(|_, _| Answer::json(r#"{"data":[{"id":"MiniMax-Elsewhere"}]}"#)).await;
    let target = format!("{}/v1/models", elsewhere.url);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let redirect = move || async move { axum::response::Redirect::temporary(&target) };
    tokio::spawn(async move { axum::serve(listener, axum::Router::new().fallback(redirect)).await });

    let fixture = fixture_with(feeds(&url));
    let row = conn("conn-minimax-redirect", "minimax", r#"{"apiKey":"fixture-redirect-key"}"#);
    assert!(resolve(&fixture.state, &row, "minimax").await.is_none());
    assert!(elsewhere.seen().is_empty(), "the key followed the redirect");
}
