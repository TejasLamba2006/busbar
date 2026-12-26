mod common;

use axum::http::StatusCode;
use common::{Reply, call, chat, fixture, spawn_mock};
use serde_json::json;

async fn fallback_codes_fixture(
    name: &str,
    first_status: u16,
    second_status: u16,
    codes: Option<&str>,
) -> (common::Fixture, common::Mock, common::Mock) {
    let first = spawn_mock(move |_, _| {
        Reply::json(first_status, r#"{"error":{"message":"upstream refused"}}"#)
    })
    .await;
    let second = spawn_mock(move |_, _| {
        Reply::json(second_status, r#"{"error":{"message":"upstream refused"}}"#)
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai-compatible-fba", &format!("{name}-a"), 0, &first.url);
    f.upstream_conn(
        "openai-compatible-fbb",
        &format!("{name}-b"),
        0,
        &second.url,
    );
    f.combo(
        name,
        &["openai-compatible-fba/m-a", "openai-compatible-fbb/m-b"],
        "fallback",
    );
    if let Some(codes) = codes {
        let id = format!("combo-{name}");
        f.repo
            .set_combo_fallback_codes(&id, codes)
            .expect("combo fallback codes");
    }
    (f, first, second)
}

// go: internal/handlers/chat/combo_fallback_codes_test.go::TestComboFallbackWidenAdds400Trigger
#[tokio::test]
async fn fallback_override_can_widen_to_retry_400() {
    let (f, _, _) = fallback_codes_fixture("widen-default", 400, 500, None).await;
    let (status, _, _) = call(&f.app(), "/chat/completions", &chat("widen-default")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (f, _, _) = fallback_codes_fixture("widen-custom", 400, 500, Some("[400]")).await;
    let (status, _, _) = call(&f.app(), "/chat/completions", &chat("widen-custom")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
}

// go: internal/handlers/chat/combo_fallback_codes_test.go::TestComboFallbackNarrowDrops401Trigger
#[tokio::test]
async fn fallback_override_can_narrow_away_401_trigger() {
    let (f, _, _) = fallback_codes_fixture("narrow-custom", 401, 403, Some("[429]")).await;
    let (status, _, _) = call(&f.app(), "/chat/completions", &chat("narrow-custom")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (f, _, _) = fallback_codes_fixture("narrow-default", 401, 403, None).await;
    let (status, _, _) = call(&f.app(), "/chat/completions", &chat("narrow-default")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

// go: internal/handlers/chat/combo_fallback_codes_test.go::TestComboFallbackCodesMessagesLane
#[tokio::test]
async fn messages_lane_uses_combo_fallback_code_override() {
    let (f, _, second) = fallback_codes_fixture("messages-widen", 400, 500, Some("[400]")).await;
    let body = json!({"model":"messages-widen","max_tokens":50,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, _) = call(&f.app(), "/messages", &body).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(second.hits(), 1);
}
