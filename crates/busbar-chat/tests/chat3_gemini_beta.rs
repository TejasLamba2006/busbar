mod common;

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use common::{Fixture, fixture};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn post(f: &Fixture, uri: &str, body: Value) -> (StatusCode, String) {
    let response = f
        .app()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .expect("request"),
        )
        .await
        .expect("route");
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20)
        .await
        .expect("response body");
    (
        parts.status,
        format!(
            "{}:{}",
            parts
                .headers
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default(),
            String::from_utf8_lossy(&bytes)
        ),
    )
}

// go: internal/handlers/chat/gemini_v1beta_test.go::TestGeminiPathAction
#[test]
fn gemini_path_action() {
    for (suffix, expected) in [
        (
            "deepseek/deepseek-chat:generateContent",
            Some(("deepseek/deepseek-chat", false)),
        ),
        (
            "deepseek/deepseek-chat:streamGenerateContent",
            Some(("deepseek/deepseek-chat", true)),
        ),
        (
            "gemini-4-argon:generateContent",
            Some(("gemini-4-argon", false)),
        ),
        (
            "models/deepseek/deepseek-chat:generateContent",
            Some(("deepseek/deepseek-chat", false)),
        ),
        ("deepseek/deepseek-chat", None),
        ("deepseek/deepseek-chat:countTokens", None),
        ("", None),
    ] {
        let got = busbar_chat::lanes::gemini::path_action(suffix);
        assert_eq!(
            got,
            expected.map(|(model, stream)| (model.to_owned(), stream)),
            "suffix={suffix}"
        );
    }
}

// go: internal/handlers/chat/gemini_v1beta_test.go::TestGeminiStreamGenerateContent_KeepAliveIsEmptyFrame
#[tokio::test]
async fn gemini_stream_generate_content_keepalive_is_empty_frame() {
    let f = fixture();
    let upstream = common::spawn_mock(|_, _| common::Reply::ok("hi")).await;
    f.upstream_conn(
        "openai-compatible-chat-gemini-hb",
        "gemini-heartbeat",
        1,
        &format!("{}/v1/chat/completions", upstream.url),
    );
    f.exec("INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES('openai-compatible-chat-gemini-hb','openai-compatible','Gemini HB Node',?1,'2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![json!({"prefix":"ghb","apiType":"openai-compatible","baseUrl":format!("{}/v1/chat/completions",upstream.url)}).to_string()]);
    let response = f
        .app()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1beta/models/ghb/some-model:streamGenerateContent")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"contents":[{"role":"user","parts":[{"text":"hi"}]}]}).to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("stream body");
    let body = String::from_utf8(bytes.to_vec()).expect("UTF-8");
    assert!(body.contains("data: "));
}
// go: internal/handlers/chat/gemini_v1beta_test.go::TestGeminiGenerateContentRejectsUnsupportedInlineData
#[tokio::test]
async fn gemini_generate_content_rejects_unsupported_inline_data() {
    let f = fixture();
    let (status, response) = post(&f, "/v1beta/models/gemini-2.5:generateContent", json!({"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":"application/x-unsupported","data":"AA=="}}]}]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    let value: Value = serde_json::from_str(response.split_once(':').map_or("", |(_, body)| body))
        .expect("Google error JSON");
    assert_eq!(value["error"]["status"], "INVALID_ARGUMENT");
    assert!(
        value["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("application/x-unsupported"))
    );
}
