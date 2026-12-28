//! One image request pays for the connection list as the resolution walk read it (Go
//! `internal/handlers/chat/request_reads_test.go`).

#[path = "../ports_smediaa/support.rs"]
mod support;

use support::{call, engine, json_reply, mock, seed_key, state};

// go: internal/handlers/chat/request_reads_test.go::TestRequestReadsMediaDispatchSharesTheMemo
#[tokio::test]
async fn image_request_reads_the_connection_list_once_per_provider_probe() {
    let (_dir, state) = state();
    let (base, upstream) =
        mock(|_| json_reply(200, r#"{"created":1,"data":[{"b64_json":"aGk="}]}"#)).await;
    seed_key(&state, "conn-mock", "deepseek", 0, &base);

    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/images/generations")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(r#"{"model":"gpt-4o-mini"}"#))
        .unwrap();
    let before = state.db.reads(busbar_db::ReadKind::ProviderConnections);
    let out = call(engine(), &state, request).await;
    assert_eq!(out.0, 200, "{}", support::text(&out));
    assert_eq!(upstream.len(), 1, "the one upstream took the request");
    // A bare model walks the probes (openai, anthropic, then deepseek); dispatch reuses them.
    assert_eq!(
        state.db.reads(busbar_db::ReadKind::ProviderConnections) - before,
        3,
        "media request read the connection list more than the three probes (dispatch must reuse the memo)"
    );
}
