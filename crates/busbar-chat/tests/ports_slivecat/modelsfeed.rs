//! Go `live_catalog_modelsfeed_test.go`: a provider's own OpenAI-style feed is the authority for
//! each window.

use busbar_chat::live_catalog::resolve;

use crate::{Answer, conn, fixture_with, upstream};

// go: internal/handlers/chat/live_catalog_modelsfeed_test.go::TestResolveLiveCatalogModelsFeed
#[tokio::test]
async fn models_feed_publishes_the_providers_own_window() {
    let up = upstream(|_, _| {
        Answer::json(
            r#"{"object":"list","data":[
            {"id":"qwen/qwen4-max","name":"Qwen4 Max","context_length":1000000,"top_provider":{"max_completion_tokens":131072}},
            {"id":"qwen/qwen3.8-flash","name":"Qwen3.8 Flash","context_length":1000000,"top_provider":{"max_completion_tokens":131072}}
        ]}"#,
        )
    })
    .await;
    let fixture = fixture_with(Default::default());
    let data = serde_json::json!({"apiKey": "sk-nous", "baseUrl": format!("{}/v1/chat/completions", up.url)});
    let row = conn("conn-nous-live", "nous", &data.to_string());

    let got = resolve(&fixture.state, &row, "nous")
        .await
        .expect("the feed's two models");
    let seen = up.last();
    assert_eq!(seen.path, "/v1/models");
    assert_eq!(seen.header("authorization"), "Bearer sk-nous");
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].id, "qwen/qwen4-max");
    assert_eq!(
        (got[0].context_length, got[0].max_output, got[0].limits_authoritative),
        (1_000_000, 131_072, true),
        "the provider's own declaration"
    );
}

// go: internal/handlers/chat/live_catalog_modelsfeed_test.go::TestFetchModelsFeedLiveCatalog_LargeEnvelope
#[tokio::test]
async fn models_feed_over_four_mebibytes_is_not_truncated() {
    // A gateway-shaped feed carries the same array twice, so ~2.3 MB of models is a ~4.6 MB body.
    let list = format!("[{}]", vec![r#"{"id":"model-","context_length":128000}"#; 60_000].join(","));
    let body = format!(r#"{{"object":"list","data":{list},"models":{list}}}"#);
    assert!(body.len() > 4 << 20, "the fixture must exceed 4 MiB, got {} bytes", body.len());
    let up = upstream(move |_, _| Answer::json(&body)).await;
    let fixture = fixture_with(Default::default());
    let data = serde_json::json!({"apiKey": "sk-nous", "baseUrl": format!("{}/v1/chat/completions", up.url)});
    let row = conn("conn-large-feed", "nous", &data.to_string());

    let got = resolve(&fixture.state, &row, "nous")
        .await
        .expect("the large feed was truncated");
    assert_eq!(got[0].id, "model-");
    assert_eq!(got[0].context_length, 128_000, "the feed's declared window");
}
