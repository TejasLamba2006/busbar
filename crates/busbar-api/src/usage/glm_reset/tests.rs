use std::time::Duration;

use axum::{http::StatusCode, response::IntoResponse};
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};

use super::*;
use crate::usage::{
    live::{
        Endpoints,
        testutil::{Mock, Reply, serve},
    },
    test_support::{body_json, runtime, seed, state},
};

const LIST: &str = "/api/biz/customer-package-reset/list";
const USE: &str = "/api/biz/customer-package-reset/use";

fn wrap_zai(data: Value) -> String {
    json!({"success": true, "code": 200, "data": data}).to_string()
}

fn glm_runtime(base: &str) -> UsageRuntime {
    let mut endpoints = Endpoints::default();
    endpoints.glm.reset_list = format!("{base}{LIST}");
    endpoints.glm.reset_use = format!("{base}{USE}");
    runtime(endpoints, Duration::ZERO)
}

fn seed_glm(state: &ApiState, id: &str) {
    seed(
        state,
        id,
        "glm",
        "api_key",
        &json!({"apiKey": "test-glm-key"}),
    );
}

fn in_hours(hours: i64) -> String {
    (Utc::now() + chrono::Duration::hours(hours)).to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Serves a one-card inventory expiring at `expire` and answers `/use` with `use_reply`.
async fn glm_upstream(
    expire: String,
    use_reply: impl Fn() -> Reply + Send + Sync + 'static,
) -> Mock {
    serve(move |seen| match seen.path.as_str() {
        LIST if seen.query == "targetType=PERSONAL" => {
            Reply::json(&wrap_zai(json!({"fiveHourResets": [{"recordId": "card-1", "available": true, "expireTime": expire}]})))
        }
        USE => use_reply(),
        _ => Reply::status(404),
    })
    .await
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestHandleGetGLMResetCards_Success
#[tokio::test]
async fn get_glm_reset_cards_success() {
    let (_dir, state) = state();
    seed_glm(&state, "test-glm-conn-1");
    let mock = serve(|seen| {
        if seen.path == LIST && seen.query == "targetType=PERSONAL" {
            Reply::json(&wrap_zai(json!({
                "fiveHourResets": [{"recordId": "card-1", "available": true, "expireTime": "2099-12-31 23:59:59"}],
                "weekResets": [{"recordId": "card-2", "available": true, "expireTime": "2099-12-31T23:59:59Z"}],
            })))
        } else {
            Reply::status(404)
        }
    })
    .await;
    let (status, body) =
        body_json(list_cards(&state, &glm_runtime(&mock.url), "test-glm-conn-1").await).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["availableCount"], 2);
    let cards = body["cards"].as_array().expect("cards");
    assert_eq!(cards.len(), 2);
    assert_eq!(
        (&cards[0]["recordId"], &cards[1]["recordId"]),
        (&json!("card-1"), &json!("card-2")),
        "cards sorted by expiry: {cards:?}"
    );
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestHandleGetGLMResetCards_NotGLM
#[tokio::test]
async fn get_glm_reset_cards_not_glm() {
    let (_dir, state) = state();
    seed(
        &state,
        "test-claude-conn-1",
        "claude",
        "oauth",
        &json!({"accessToken": "test-claude-token"}),
    );
    let (status, body) =
        body_json(list_cards(&state, &UsageRuntime::default(), "test-claude-conn-1").await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("GLM"), "{body}");
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestHandleGetGLMResetCards_Unauthorized
#[tokio::test]
async fn get_glm_reset_cards_unauthorized() {
    let (_dir, state) = state();
    seed_glm(&state, "test-glm-conn-2");
    let mock = serve(|_| Reply::status(401)).await;
    let (status, body) =
        body_json(list_cards(&state, &glm_runtime(&mock.url), "test-glm-conn-2").await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(body.to_string().contains("expired"), "{body}");
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestHandleRedeemGLMResetCard_Validation
#[tokio::test]
async fn redeem_glm_reset_card_validation() {
    for (body, want) in [
        (r#"{"type":"FIVE_HOUR"}"#, "recordId is required"),
        (r#"{"recordId":"card-1"}"#, "type is required"),
        (
            r#"{"recordId":"card-1","type":"INVALID"}"#,
            "type must be FIVE_HOUR or WEEK",
        ),
        ("{}", "recordId is required"),
    ] {
        let (_dir, state) = state();
        seed_glm(&state, "test-glm-conn-3");
        let (status, resp) = body_json(
            redeem_card(
                &state,
                &UsageRuntime::default(),
                "test-glm-conn-3",
                Some(body.as_bytes()),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {resp}");
        assert!(
            resp.to_string().contains(want),
            "expected {want:?}, got {resp}"
        );
    }
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestWritePlainError
#[tokio::test]
async fn write_plain_error() {
    let (status, body) =
        body_json(plain_error(StatusCode::BAD_REQUEST, "test error message")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body, json!({"error": "test error message"}));
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestHandlerUtilWriteJSON
#[tokio::test]
async fn handler_util_write_json() {
    let response = (StatusCode::OK, Json(json!({"status": "ok", "count": 42}))).into_response();
    assert_eq!(response.headers()["content-type"], "application/json");
    let (status, body) = body_json(response).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"status": "ok", "count": 42}));
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestHandleRedeemGLMResetCard_InFlightLock
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn redeem_glm_reset_card_in_flight_lock() {
    let (_dir, state) = state();
    seed_glm(&state, "test-glm-conn-inflight");
    // The first redemption is answered only after the second request got its answer.
    let (started, mut redeeming) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let released = std::sync::Mutex::new(released);
    let mock = glm_upstream(in_hours(24 * 365), move || {
        let _ = started.send(());
        let _ = released.lock().unwrap().recv_timeout(Duration::from_secs(10));
        Reply::json(&wrap_zai(json!({})))
    })
    .await;
    let rt = glm_runtime(&mock.url);
    let body = br#"{"recordId":"card-1","type":"FIVE_HOUR"}"#;
    let (first, second) = tokio::join!(
        redeem_card(&state, &rt, "test-glm-conn-inflight", Some(body)),
        async {
            redeeming.recv().await.expect("the first redemption reaches the provider");
            let second = redeem_card(&state, &rt, "test-glm-conn-inflight", Some(body)).await;
            let _ = release.send(());
            second
        }
    );
    let codes = [first.status(), second.status()];
    assert_eq!(
        codes.iter().filter(|c| **c == StatusCode::OK).count(),
        1,
        "{codes:?}"
    );
    assert_eq!(
        codes.iter().filter(|c| **c == StatusCode::CONFLICT).count(),
        1,
        "{codes:?}"
    );
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestHandleRedeemGLMResetCard_ExpiredCard
#[tokio::test]
async fn redeem_glm_reset_card_expired_card() {
    let (_dir, state) = state();
    seed_glm(&state, "test-glm-conn-expired");
    let mock = serve(|seen| {
        if seen.path == LIST {
            Reply::json(&wrap_zai(json!({"fiveHourResets": [{"recordId": "card-expired", "available": true, "expireTime": in_hours(-24)}]})))
        } else {
            Reply::status(404)
        }
    })
    .await;
    let body = br#"{"recordId":"card-expired","type":"FIVE_HOUR"}"#;
    let (status, resp) = body_json(
        redeem_card(
            &state,
            &glm_runtime(&mock.url),
            "test-glm-conn-expired",
            Some(body),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{resp}");
    let text = resp.to_string();
    assert!(
        text.contains("no longer available") || text.contains("expired"),
        "{text}"
    );
}

// go: internal/handlers/dashboard/usage_glm_reset_test.go::TestHandleRedeemGLMResetCard_UncertainFailures
#[tokio::test]
async fn redeem_glm_reset_card_uncertain_failures() {
    let (_dir, state) = state();
    seed_glm(&state, "test-glm-conn-uncertain");
    for (zai_status, payload, want_already) in [
        (
            401_u16,
            json!({"success": false, "code": 401, "message": "token invalid"}),
            false,
        ),
        (
            400,
            json!({"success": false, "code": 400, "message": "card already used"}),
            false,
        ),
        (
            200,
            json!({"success": true, "code": 0, "alreadyUsed": true, "message": "already consumed"}),
            true,
        ),
    ] {
        let payload = payload.to_string();
        let mock = glm_upstream(in_hours(24), move || Reply::with_body(zai_status, &payload)).await;
        let body = br#"{"recordId":"card-1","type":"FIVE_HOUR"}"#;
        let (status, resp) = body_json(
            redeem_card(
                &state,
                &glm_runtime(&mock.url),
                "test-glm-conn-uncertain",
                Some(body),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::FAILED_DEPENDENCY, "{resp}");
        assert_eq!(resp["reset"], false);
        assert_eq!(resp["uncertain"], true);
        assert_eq!(resp["code"], "uncertain");
        assert_eq!(resp["alreadyUsed"], want_already, "{resp}");
    }
}
