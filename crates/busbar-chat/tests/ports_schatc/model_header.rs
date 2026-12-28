//! Go `model_header_validation_test.go`: a model that cannot be a header value never reaches a provider.

use axum::http::StatusCode;
use serde_json::json;

use crate::common::{Reply, call, fixture, spawn_mock};

// go: internal/handlers/chat/model_header_validation_test.go::TestRejectInvalidModelHeaderValue_Endpoints
#[tokio::test]
async fn invalid_model_header_values_are_refused_on_every_endpoint() {
    let invalid = [
        ("carriage return", "deepseek-chat\r"),
        ("line feed", "deepseek-chat\n"),
        ("nul byte", "deepseek-chat\0"),
        ("vertical tab", "deepseek-chat\u{b}"),
        ("unit separator", "deepseek-chat\u{1f}"),
        ("delete", "deepseek-chat\u{7f}"),
    ];
    for path in ["/chat/completions", "/messages", "/responses"] {
        for (name, model) in invalid {
            let up = spawn_mock(|_, _| Reply::json(200, r#"{"id":"x","choices":[{"message":{"content":"hi"}}]}"#)).await;
            let f = fixture();
            f.upstream_conn("deepseek", "conn-invalid-model", 1, &up.url);
            let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}], "stream": false});
            let (status, _, text) = call(&f.app(), path, &body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{path}/{name}: {text}");
            assert!(
                text.contains("model name contains invalid characters"),
                "{path}/{name}: {text}"
            );
            assert_eq!(up.hits(), 0, "{path}/{name}: a rejected model must not reach a provider");
        }
    }
}

// go: internal/handlers/chat/model_header_validation_test.go::TestRejectInvalidModelHeaderValue_ValidModelsStillRoute
#[tokio::test]
async fn valid_models_still_route() {
    let valid = [
        ("provider/model", "deepseek/deepseek-chat"),
        ("free suffix", "deepseek/deepseek-chat:free"),
        ("cloudflare namespace", "@cf/meta/llama-3.1-8b-instruct"),
        ("embedded space", "deepseek chat v3"),
        ("horizontal tab", "deepseek-chat\tbudget"),
    ];
    for (name, model) in valid {
        let up = spawn_mock(|_, _| Reply::json(200, r#"{"id":"x","choices":[{"message":{"content":"hi"}}]}"#)).await;
        let f = fixture();
        f.upstream_conn("deepseek", "conn-valid-model", 1, &up.url);
        let body = json!({"model": model, "messages": [{"role": "user", "content": "hi"}], "stream": false});
        let (status, _, text) = call(&f.app(), "/chat/completions", &body).await;
        assert!(
            !text.contains("model name contains invalid characters"),
            "{name}: refused by the header-value gate: {text}"
        );
        if model == "deepseek/deepseek-chat" {
            assert_eq!(status, StatusCode::OK, "{name}: {text}");
            assert_eq!(up.hits(), 1, "{name}: a valid model must still dispatch");
        }
    }
}
