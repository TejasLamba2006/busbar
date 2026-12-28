mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::json;

// go: internal/handlers/chat/extra_body_test.go::TestApplyCustomExtraBody
#[tokio::test]
async fn openrouter_custom_model_extra_body_reaches_upstream() {
    let mock = spawn_mock(|_, body| {
        Reply::ok(if body["top_k"] == 37 && body["temperature"] == 0.2 {
            "merged knobs reached upstream"
        } else {
            "custom knobs missing"
        })
    })
    .await;
    let f = fixture();
    f.upstream_conn("openrouter", "openrouter-extra", 1, &mock.url);
    f.exec(
        "INSERT INTO kv(scope,key,value) VALUES('customModels',?1,?2)",
        vec![
            "openrouter|vendor/model:free|llm".into(),
            json!({
                "providerAlias":"openrouter",
                "id":"vendor/model:free",
                "type":"llm",
                "extraBody":{"top_k":37,"temperature":0.2}
            })
            .to_string(),
        ],
    );

    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({
            "model":"openrouter/vendor/model:free",
            "messages":[{"role":"user","content":"hello"}]
        }),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(mock.bodies.lock()[0]["top_k"], 37);
    assert_eq!(mock.bodies.lock()[0]["temperature"], 0.2);
    assert!(body.contains("merged knobs reached upstream"), "{body}");
}
