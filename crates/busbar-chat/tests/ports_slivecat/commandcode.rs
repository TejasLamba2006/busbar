//! Go `live_catalog_commandcode_test.go`: the CLI feed (`view=client`), dialled with the registry's
//! CLI identity, filtered by its `hidden` flag.

use busbar_chat::live_catalog::{Endpoints, resolve};

use crate::{Answer, conn, fixture_with, has, ids, models, upstream};

fn endpoint(url: &str) -> Endpoints {
    Endpoints {
        commandcode: Some(format!("{url}?view=client")),
        ..Endpoints::default()
    }
}

// go: internal/handlers/chat/live_catalog_commandcode_test.go::TestResolveLiveCatalogCommandcode
#[tokio::test]
async fn commandcode_catalog_is_dialled_with_the_cli_identity() {
    let up = upstream(|_, _| {
        Answer::json(
            r#"{"object":"list","data":[
            {"id":"claude-sonnet-5-5","name":"Claude Sonnet 5.5","context_length":1000000},
            {"id":"reflection/beam:free","name":"Beam 1.0","context_length":1048576,"hidden":true}
        ]}"#,
        )
    })
    .await;
    let fixture = fixture_with(endpoint(&up.url));
    let row = conn("conn-cmc-live", "commandcode", r#"{"apiKey":"user_dead_key"}"#);

    for provider_id in ["commandcode", "cmc"] {
        let got = resolve(&fixture.state, &row, provider_id)
            .await
            .unwrap_or_else(|| panic!("{provider_id}: resolved nothing"));
        assert_eq!(got.len(), 1, "{provider_id}: only the visible model");
        assert_eq!(got[0].id, "claude-sonnet-5-5");
        assert_eq!(got[0].context_length, 1_000_000);
        assert!(got[0].limits_authoritative, "{provider_id}: the feed's own window");
    }
    // Two calls because the cache key is seeded with the requested provider id, not its canonical
    // form: one entry per spelling, as for every other resolver.
    assert!(fixture.state.live_catalog.peek(&row).is_some(), "the fetched catalogue must be cached");
    assert_eq!(up.hits(), 2, "one upstream call per provider spelling");
    let seen = up.last();
    assert_eq!(seen.query, "view=client");
    assert_eq!(seen.header("user-agent"), "cli");
    assert!(!seen.header("x-command-code-version").is_empty(), "CLI identity headers missing");
    assert_eq!(seen.header("authorization"), "Bearer user_dead_key");
}

// go: internal/handlers/chat/live_catalog_commandcode_test.go::TestHandleModels_CommandcodeLiveCatalogOvertakesStatic
#[tokio::test]
async fn commandcode_live_catalog_overtakes_the_static_snapshot() {
    let up = upstream(|_, _| {
        Answer::json(
            r#"{"object":"list","data":[
            {"id":"claude-sonnet-5-5","name":"Claude Sonnet 5.5","context_length":1000000},
            {"id":"gemini-4-argon","name":"Gemini 4 Argon","context_length":1000000},
            {"id":"xiaomi/mimo-v2.5","name":"MiMo v2.5","context_length":262144,"hidden":true}
        ]}"#,
        )
    })
    .await;
    let fixture = fixture_with(endpoint(&up.url));
    // The feed gates on CLI identity, not on the bearer: a revoked key still discovers.
    fixture.insert_conn("commandcode", "conn-cmc-live", 1, r#"{"apiKey":"user_revoked"}"#);

    let all = ids(&models(&fixture).await);
    assert!(
        has(&all, "cmc/claude-sonnet-5-5") && has(&all, "cmc/gemini-4-argon"),
        "live commandcode models missing: {all:?}"
    );
    assert!(!has(&all, "cmc/xiaomi/mimo-v2.5"), "hidden model was published");
    assert!(
        !has(&all, "cmc/moonshotai/Kimi-K2.5"),
        "static commandcode entry leaked next to the live catalog"
    );
}
