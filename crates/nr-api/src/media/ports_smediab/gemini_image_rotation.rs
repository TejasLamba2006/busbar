//! Go `gemini_image_test.go::TestHandleGeminiImage_ConnectionRotation`: account rotation, locks,
//! pinning and probe mode of the Gemini image lane.

use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

use super::{
    rotation::{body_text, post_media},
    support::{Caps, canned, capture_with},
};
use crate::media::{
    images::routes as image_routes,
    test_support::{connection_data, seed_connection, serve},
};

const SUCCESS: &str = r#"{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png","data":"Q09OTjI="}}]}}]}"#;
const BODY: &str = r#"{"model":"gemini/gemini-3.1-flash-image","prompt":"a sunset"}"#;
const MODEL: &str = "gemini-3.1-flash-image";

/// Upstream answering per `x-goog-api-key`: key-1 with `first`, key-2 with `second`.
async fn upstream(first: (u16, String), second: (u16, String)) -> (String, Caps) {
    let (router, caps) = capture_with(move |cap| {
        let (status, body) = match cap.header("x-goog-api-key").as_str() {
            "key-1" => first.clone(),
            "key-2" => second.clone(),
            _ => (401, String::new()),
        };
        canned(status, "application/json", body)
    });
    (format!("http://{}", serve(router).await), caps)
}

fn hits(caps: &Caps) -> (usize, usize) {
    let caps = caps.lock().unwrap();
    let count = |key: &str| caps.iter().filter(|cap| cap.header("x-goog-api-key") == key).count();
    (count("key-1"), count("key-2"))
}

fn seed_pair(state: &crate::ApiState, base: &str) {
    for (id, key, priority) in [("conn-gm-1", "key-1", 1), ("conn-gm-2", "key-2", 2)] {
        seed_connection(state, id, "gemini", "apikey", priority, json!({"apiKey": key, "baseUrl": base}));
    }
}

async fn post(state: &crate::ApiState, headers: &[(&str, &str)], probe: bool) -> (StatusCode, String) {
    let (status, _, body) = post_media(state, image_routes(), "/images/generations", BODY, headers, probe).await;
    (status, body_text(&body))
}

fn assert_conn2_image(response: &(StatusCode, String)) {
    assert_eq!(response.0, StatusCode::OK, "{}", response.1);
    let out: Value = serde_json::from_str(&response.1).unwrap();
    assert_eq!(out["data"].as_array().unwrap().len(), 1);
    assert_eq!(out["data"][0]["b64_json"], "Q09OTjI=");
}

// go: internal/handlers/media/gemini_image_test.go::TestHandleGeminiImage_ConnectionRotation
#[tokio::test]
async fn gemini_image_connection_rotation_matches_go_subtests() {
    let reset = (Utc::now() + Duration::seconds(120)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let quota = format!(r#"{{"error":{{"code":429,"message":"quota exhausted","details":[{{"metadata":{{"quotaResetTimeStamp":"{reset}"}}}}]}}}}"#);
    let ok = || (200, SUCCESS.to_owned());

    // rotates_on_quota_429_and_locks_with_reset_timestamp (the chat-surface base is normalised)
    let (base, caps) = upstream((429, quota.clone()), ok()).await;
    let (_dir, state) = crate::media::test_support::state();
    seed_pair(&state, &format!("{base}/v1beta/openai/chat/completions"));
    assert_conn2_image(&post(&state, &[], false).await);
    assert_eq!(hits(&caps), (1, 1));
    let locked_until: DateTime<Utc> = connection_data(&state, "conn-gm-1")[format!("modelLock_{MODEL}")]
        .as_str()
        .and_then(|until| DateTime::parse_from_rfc3339(until).ok())
        .expect("the failed account carries a model lock")
        .with_timezone(&Utc);
    let remaining = (locked_until - Utc::now()).num_seconds();
    assert!((100..=125).contains(&remaining), "lock follows Google's reset window, got {remaining}s");
    // The cooled first account is skipped on the follow-up request.
    assert_conn2_image(&post(&state, &[], false).await);
    assert_eq!(hits(&caps), (1, 2));

    // rotates_on_401_and_429_without_reset_timestamp
    for (name, status, message) in [
        ("401_unauthorized", 401, r#"{"error":{"code":401,"message":"API key invalid","status":"UNAUTHENTICATED"}}"#),
        ("429_no_reset_timestamp", 429, r#"{"error":{"code":429,"message":"Too Many Requests","status":"RESOURCE_EXHAUSTED"}}"#),
    ] {
        let (base, caps) = upstream((status, message.to_owned()), ok()).await;
        let (_dir, state) = crate::media::test_support::state();
        seed_pair(&state, &base);
        assert_conn2_image(&post(&state, &[], false).await);
        assert_eq!(hits(&caps), (1, 1), "{name}");
        assert_conn2_image(&post(&state, &[], false).await);
        assert_eq!(hits(&caps), (1, 2), "{name}");
    }

    // does_not_rotate_or_lock_on_non_retryable_400
    let (base, caps) = upstream(
        (400, r#"{"error":{"code":400,"message":"Invalid argument: prompt too long","status":"INVALID_ARGUMENT"}}"#.to_owned()),
        ok(),
    )
    .await;
    let (_dir, state) = crate::media::test_support::state();
    seed_pair(&state, &base);
    let (status, body) = post(&state, &[], false).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert!(body.contains("prompt too long"), "{body}");
    assert_eq!(hits(&caps), (1, 0));
    assert_eq!(post(&state, &[], false).await.0, StatusCode::BAD_GATEWAY);
    assert_eq!(hits(&caps), (2, 0));

    // respects_pinned_x_connection_id_header
    let (base, caps) = upstream((429, quota.clone()), ok()).await;
    let (_dir, state) = crate::media::test_support::state();
    seed_pair(&state, &base);
    let (status, body) = post(&state, &[("x-connection-id", "conn-gm-1")], false).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(hits(&caps), (1, 0));

    // returns_error_when_all_connections_exhausted
    let (base, caps) = upstream((429, quota.clone()), (429, quota.clone())).await;
    let (_dir, state) = crate::media::test_support::state();
    seed_pair(&state, &base);
    let (status, body) = post(&state, &[], false).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(hits(&caps), (1, 1));

    // probe_context_rotates_without_persisting_lock
    let (base, caps) = upstream((429, quota.clone()), ok()).await;
    let (_dir, state) = crate::media::test_support::state();
    seed_pair(&state, &base);
    assert_conn2_image(&post(&state, &[], true).await);
    assert_eq!(hits(&caps), (1, 1));
    // A follow-up request still tries the first account first: the probe wrote no lock.
    assert_conn2_image(&post(&state, &[], false).await);
    assert_eq!(hits(&caps), (2, 2));
}
