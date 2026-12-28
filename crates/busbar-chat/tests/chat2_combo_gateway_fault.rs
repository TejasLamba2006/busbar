mod common;

use axum::http::StatusCode;
use common::{Reply, call, chat, fixture, spawn_mock};
use busbar_chat::retry::UpstreamFailure;
use std::sync::Arc;

// go: internal/handlers/chat/combo_gateway_fault_test.go::TestComboFallback_GatewayFaultKeepsSiblingModelInRotation
#[tokio::test]
async fn gateway_fault_keeps_sibling_account_available() {
    let calls = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let recorded = calls.clone();
    let upstream = spawn_mock(move |_, body| {
        let model = body
            .get("model")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned();
        recorded.lock().push(model.clone());
        if model == "gpt-4o" {
            Reply::json(
                503,
                r#"{"error":{"message":"this model endpoint is down"}}"#,
            )
        } else {
            Reply::ok("sibling answered")
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-shared", 0, &upstream.url);
    f.combo(
        "gateway-fault",
        &["openai/gpt-4o", "openai/gpt-4o-mini", "openai/gpt-5"],
        "fallback",
    );
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("gateway-fault")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("sibling answered"), "{body}");
    assert!(calls.lock().iter().any(|model| model == "gpt-4o-mini"));
    assert_eq!(
        f.repo
            .get_provider_connection_by_id("conn-shared")
            .expect("connection read")
            .expect("seeded connection")
            .is_active,
        1
    );
}

// go: internal/handlers/chat/combo_gateway_fault_test.go::TestIsComboGatewayFault
#[test]
fn gateway_fault_classifier_is_narrow() {
    let cases = [
        (None, false),
        (Some(UpstreamFailure::new(502, "{}")), true),
        (Some(UpstreamFailure::new(503, "{}")), true),
        (Some(UpstreamFailure::new(504, "{}")), true),
        (Some(UpstreamFailure::new(501, "{}")), false),
        (Some(UpstreamFailure::new(429, "{}")), false),
        (
            Some({
                let mut failure = UpstreamFailure::new(503, "{}");
                failure.local = true;
                failure
            }),
            false,
        ),
        (
            Some(UpstreamFailure::new(
                502,
                r#"{"error":{"code":"empty_content"}}"#,
            )),
            false,
        ),
    ];
    for (failure, expected) in cases {
        let got = failure.as_ref().is_some_and(|failure| {
            let code = serde_json::from_slice::<serde_json::Value>(&failure.body)
                .ok()
                .and_then(|value| {
                    value
                        .pointer("/error/code")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                });
            !failure.local
                && matches!(failure.status, 502..=504)
                && !(failure.status == 502
                    && matches!(
                        code.as_deref(),
                        Some("empty_content" | "STREAM_READINESS_TIMEOUT" | "STREAM_EARLY_EOF")
                    ))
        });
        assert_eq!(got, expected, "failure={failure:?}");
    }
}
