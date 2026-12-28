mod common;

use axum::http::StatusCode;
use common::{Reply, call, chat, fixture, spawn_mock};
use serde_json::json;

async fn two_member_errors(
    name: &str,
    first_status: u16,
    first_body: &'static str,
    second_status: u16,
    second_body: &'static str,
) -> (common::Fixture, common::Mock, common::Mock) {
    let first = spawn_mock(move |_, _| Reply::json(first_status, first_body)).await;
    let second = spawn_mock(move |_, _| Reply::json(second_status, second_body)).await;
    let f = fixture();
    f.upstream_conn("openai-compatible-fba", &format!("{name}-a"), 0, &first.url);
    f.upstream_conn(
        "openai-compatible-fbb",
        &format!("{name}-b"),
        1,
        &second.url,
    );
    f.combo(
        name,
        &["openai-compatible-fba/m-a", "openai-compatible-fbb/m-b"],
        "fallback",
    );
    (f, first, second)
}

// go: internal/handlers/chat/combo_request_scoped_test.go::TestComboAllRefusedReturnsFirstRequestScopedError
#[tokio::test]
async fn all_refused_combo_returns_first_request_scoped_error() {
    for (endpoint, second_status, second_body) in [
        (
            "/chat/completions",
            500,
            r#"{"error":{"message":"internal error","type":"server_error"}}"#,
        ),
        (
            "/messages",
            404,
            r#"{"error":{"message":"model not found","type":"invalid_request_error"}}"#,
        ),
    ] {
        let (f, first, second) = two_member_errors("refused", 400, r#"{"error":{"message":"custom param rejected","type":"invalid_request_error","code":"bad_param"}}"#, second_status, second_body).await;
        let (status, _, body) = if endpoint == "/messages" {
            call(&f.app(), endpoint, &json!({"model":"refused","max_tokens":64,"messages":[{"role":"user","content":"hi"}]})).await
        } else {
            call(&f.app(), endpoint, &chat("refused")).await
        };
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("custom param rejected"), "{body}");
        assert_eq!(first.hits(), 1);
        assert_eq!(second.hits(), 1);
        assert!(
            !body.contains("internal error") && !body.contains("model not found"),
            "{body}"
        );
    }
}

// go: internal/handlers/chat/combo_request_scoped_test.go::TestComboSingleRequestScopedRefusalPassesThrough
#[tokio::test]
async fn single_request_scoped_refusal_passes_through() {
    let (f, _, _) = two_member_errors(
        "single-422",
        422,
        r#"{"error":{"message":"tools are not supported","type":"invalid_request_error"}}"#,
        500,
        r#"{"error":{"message":"internal error"}}"#,
    )
    .await;
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("single-422")).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("tools are not supported"), "{body}");
}

// go: internal/handlers/chat/combo_request_scoped_test.go::TestComboAccountScoped403KeepsRotatingConnections
#[tokio::test]
async fn account_scoped_403_does_not_outrank_later_failure() {
    let (f, _, second) = two_member_errors(
        "account-403",
        403,
        r#"{"error":{"message":"quota exceeded for this key","type":"permission_error"}}"#,
        500,
        r#"{"error":{"message":"internal error","type":"server_error"}}"#,
    )
    .await;
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("account-403")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(second.hits(), 1);
}

// go: internal/handlers/chat/combo_request_scoped_test.go::TestFreePiConcurrentSessionIsNotRequestScoped
#[test]
fn freepi_concurrent_session_is_account_scoped() {
    let response = busbar_core::Error::Upstream {
        status: 409,
        body: r#"{"code":"concurrent_session","message":"You've already got 4 free-pi CLI sessions running."}"#.into(),
    };
    assert!(busbar_chat::combo::errors::response_scoped(
        &response,
        &[400, 401, 402, 403, 429, 502, 503, 504]
    ));
    let unrelated = busbar_core::Error::Upstream {
        status: 409,
        body: r#"{"code":"some_other_conflict"}"#.into(),
    };
    assert!(busbar_chat::combo::errors::response_scoped(
        &unrelated,
        &[400, 401, 402, 403, 429, 502, 503, 504]
    ));
}
