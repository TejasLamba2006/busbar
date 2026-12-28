//! Go `live_catalog_flight_test.go`, `live_catalog_pinned_test.go`, `live_catalog_prewarm_test.go`:
//! the shared fetch, stale-while-revalidate, the negative cache and the prewarm pass.

use std::time::Duration;

use busbar_chat::live_catalog::{Config, Endpoints, prewarm, resolve};

use crate::{Answer, Gate, catalog_with, conn, fixture_with, upstream};

async fn pause(millis: u64) {
    tokio::time::sleep(Duration::from_millis(millis)).await;
}

// go: internal/handlers/chat/live_catalog_flight_test.go::TestLiveCatalogFlightSurvivesLeaderCancellation
#[tokio::test]
async fn shared_fetch_survives_the_leader_hanging_up() {
    let gate = Gate::closed();
    let held = gate.clone();
    // Any second call means the flight was not shared: it would find nothing, which is exactly
    // the regression this test guards.
    let up = upstream(move |_, hit| {
        if hit == 1 {
            Answer::json(r#"{"data":[{"id":"m-one"}]}"#).after(&held)
        } else {
            Answer::status(404)
        }
    })
    .await;
    let fixture = fixture_with(Endpoints::default());
    let data = serde_json::json!({"apiKey": "sk-flight", "providerSpecificData": {"baseUrl": up.url}});
    let row = conn("conn-flight-cancel", "openai-compatible-flight", &data.to_string());
    const PROVIDER: &str = "openai-compatible-flight";

    let leader = {
        let (state, row) = (fixture.state.clone(), row.clone());
        tokio::spawn(async move { resolve(&state, &row, PROVIDER).await })
    };
    // The shared fetch is now in flight; hang the leader's client up.
    while up.hits() == 0 {
        pause(5).await;
    }
    leader.abort();
    assert!(leader.await.is_err(), "the leader was cancelled");
    pause(50).await;

    let follower = {
        let (state, row) = (fixture.state.clone(), row.clone());
        tokio::spawn(async move { resolve(&state, &row, PROVIDER).await })
    };
    // Let the follower reach the in-flight call, then let the upstream answer.
    pause(50).await;
    gate.open();

    let follower = follower.await.expect("follower").expect("the leader's shared result");
    assert_eq!(follower.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(), ["m-one"]);
    assert_eq!(up.hits(), 1, "the follower should join the leader's flight");
}

// go: internal/handlers/chat/live_catalog_flight_test.go::TestResolveLiveCatalogStaleServesImmediately
#[tokio::test]
async fn an_expired_catalog_is_served_while_one_refresh_runs() {
    let gate = Gate::closed();
    let held = gate.clone();
    let up = upstream(move |_, hit| {
        if hit == 1 {
            Answer::json(r#"{"data":[{"id":"stale-model","context_length":128000}]}"#)
        } else {
            Answer::json(r#"{"data":[{"id":"fresh-model","context_length":128000}]}"#).after(&held)
        }
    })
    .await;
    let mut fixture = fixture_with(Endpoints::default());
    fixture.state.live_catalog = catalog_with(Config {
        ttl: Duration::from_millis(50),
        ..Config::default()
    });
    let data = serde_json::json!({"apiKey": "sk-nous", "baseUrl": format!("{}/v1/chat/completions", up.url)});
    let row = conn("conn-stale-swr", "nous", &data.to_string());

    let first = resolve(&fixture.state, &row, "nous").await.expect("cold fetch");
    assert_eq!(first[0].id, "stale-model");
    // The good catalogue's TTL has now passed.
    pause(80).await;

    let served = tokio::time::timeout(
        Duration::from_millis(500),
        resolve(&fixture.state, &row, "nous"),
    )
    .await
    .expect("stale catalog request blocked on the slow upstream refresh")
    .expect("the stale catalogue");
    assert_eq!(served.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(), ["stale-model"]);

    // Release the background refresh and wait for the cache to pick it up.
    gate.open();
    let mut refreshed = Vec::new();
    for _ in 0..200 {
        refreshed = fixture
            .state
            .live_catalog
            .peek(&row)
            .map(|models| models.iter().map(|model| model.id.clone()).collect())
            .unwrap_or_default();
        if refreshed == ["fresh-model"] {
            break;
        }
        pause(10).await;
    }
    assert_eq!(refreshed, ["fresh-model"], "refreshed cache");
    assert_eq!(up.hits(), 2, "the cold fetch plus exactly one background refresh");
}

// go: internal/handlers/chat/live_catalog_pinned_test.go::TestResolveLiveCatalogPinnedEnabledModelsSkipsFetch
#[tokio::test]
async fn a_pinned_connection_never_reaches_the_provider() {
    let up = upstream(|_, _| Answer::json(r#"{"data":[{"id":"m-one"}]}"#)).await;
    let fixture = fixture_with(Endpoints::default());
    let data = serde_json::json!({
        "apiKey": "sk-pinned",
        "providerSpecificData": {"baseUrl": up.url, "enabledModels": ["m-one"]},
    });
    let row = conn("conn-pinned-skip", "openai-compatible-pinned", &data.to_string());
    assert!(
        resolve(&fixture.state, &row, "openai-compatible-pinned").await.is_none(),
        "a pinned connection must not return a live catalog"
    );
    assert_eq!(up.hits(), 0, "upstream calls for a pinned connection");
}

// go: internal/handlers/chat/live_catalog_pinned_test.go::TestResolveLiveCatalogCachesFailure
#[tokio::test]
async fn a_failed_fetch_is_cached() {
    let up = upstream(|_, _| Answer::status(500)).await;
    let fixture = fixture_with(Endpoints::default());
    let data = serde_json::json!({"apiKey": "sk-neg", "providerSpecificData": {"baseUrl": up.url}});
    let row = conn("conn-negative-cache", "openai-compatible-negcache", &data.to_string());
    for _ in 0..3 {
        assert!(
            resolve(&fixture.state, &row, "openai-compatible-negcache").await.is_none(),
            "a failed fetch must resolve nothing"
        );
    }
    assert_eq!(up.hits(), 1, "a failed fetch must be cached");
}

// go: internal/handlers/chat/live_catalog_prewarm_test.go::TestPrewarmLiveCatalogs_WarmsActiveConnections
#[tokio::test]
async fn prewarm_fills_the_cache_for_active_connections() {
    let up = upstream(|_, _| {
        Answer::json(r#"{"data":[{"id":"prewarmed-model","context_length":128000}]}"#)
    })
    .await;
    let fixture = fixture_with(Endpoints::default());
    let data = serde_json::json!({"apiKey": "sk-nous", "baseUrl": format!("{}/v1/chat/completions", up.url)});
    fixture.insert_conn("nous", "conn-prewarm", 1, &data.to_string());

    prewarm(&fixture.state).await;

    let row = fixture
        .repo
        .get_provider_connection_by_id("conn-prewarm")
        .expect("read")
        .expect("row");
    let cached = fixture.state.live_catalog.peek(&row).expect("the prewarmed catalogue");
    assert_eq!(cached.iter().map(|model| model.id.as_str()).collect::<Vec<_>>(), ["prewarmed-model"]);

    // A normal resolve now returns from cache without another upstream call.
    let got = resolve(&fixture.state, &row, "nous").await.expect("cache hit");
    assert_eq!(got[0].id, "prewarmed-model");
    assert_eq!(up.hits(), 1, "exactly the prewarm fetch");
}

// go: internal/handlers/chat/live_catalog_prewarm_test.go::TestPrewarmLiveCatalogs_SkipsInactive
#[tokio::test]
async fn prewarm_skips_inactive_connections() {
    let up = upstream(|_, _| Answer::json(r#"{"data":[{"id":"should-not-fetch"}]}"#)).await;
    let fixture = fixture_with(Endpoints::default());
    let data = serde_json::json!({"apiKey": "sk-nous", "baseUrl": format!("{}/v1/chat/completions", up.url)});
    fixture.insert_conn("nous", "conn-inactive", 1, &data.to_string());
    fixture.exec(
        "UPDATE providerConnections SET isActive = 0 WHERE id = ?1",
        vec!["conn-inactive".into()],
    );

    prewarm(&fixture.state).await;
    assert_eq!(up.hits(), 0, "an inactive connection must not trigger an upstream fetch");
}
