//! Go `internal/integration/body_limit_test.go`. Process env is mutated, so these live in their own
//! binary and run one at a time.
#[path = "it/common.rs"]
mod common;

use tokio::sync::Mutex;

use axum::{
    body::{Body, Bytes},
    http::{Method, Request},
};
use common::*;
use busbar_auth::middleware::max_body::{
    DEFAULT_MAX_BODY_SIZE, MAX_JSON_BODY_SIZE_ENV, MEDIA_MAX_BODY_SIZE, body_limit_for_path,
    human_bytes, media_body_limit_rules,
};

static ENV_LOCK: Mutex<()> = Mutex::const_new(());

fn set_limit_env(value: Option<&str>) {
    // SAFETY: ENV_LOCK serialises every test in this binary, the only readers of the variable.
    unsafe {
        match value {
            Some(value) => std::env::set_var(MAX_JSON_BODY_SIZE_ENV, value),
            None => std::env::remove_var(MAX_JSON_BODY_SIZE_ENV),
        }
    }
}

/// A JSON payload of exactly `n` bytes, padded through the prompt field.
fn body_of(n: i64) -> Vec<u8> {
    let n = usize::try_from(n).expect("body size");
    let wrapper = r#"{"model":"probe-model","prompt":""}"#.len();
    let body = format!(
        r#"{{"model":"probe-model","prompt":"{}"}}"#,
        "a".repeat(n - wrapper)
    );
    assert_eq!(body.len(), n);
    body.into_bytes()
}

async fn post_raw(env: &Env, path: &str, body: Vec<u8>) -> Res {
    env.req(Method::POST, path).raw(body).send().await
}

// go: internal/integration/body_limit_test.go::TestBodyLimitIsPathAwareThroughTheRealRouter
#[tokio::test]
async fn body_limit_is_path_aware_through_the_real_router() {
    let _guard = ENV_LOCK.lock().await;
    set_limit_env(None);
    let env = Env::new();
    let video_len = 25 * 1024 * 1024;

    let res = post_raw(
        &env,
        "/v1/chat/completions",
        body_of(DEFAULT_MAX_BODY_SIZE + 1),
    )
    .await;
    res.assert_status(413);
    assert!(res.text().contains("payload_too_large"), "{}", res.trunc());
    assert!(
        res.text().contains(&human_bytes(DEFAULT_MAX_BODY_SIZE)),
        "{}",
        res.trunc()
    );

    let res = post_raw(&env, "/v1/chat/completions", body_of(DEFAULT_MAX_BODY_SIZE)).await;
    assert_ne!(
        res.status,
        413,
        "a body exactly at the default: {}",
        res.trunc()
    );

    let res = post_raw(&env, "/v1/videos/generations", body_of(video_len)).await;
    assert_ne!(
        res.status,
        413,
        "the media lane never saw the body: {}",
        res.trunc()
    );
    assert!(!res.text().contains("too large"), "{}", res.trunc());

    let res = post_raw(&env, "/v1/audio/transcriptions", body_of(video_len)).await;
    assert_ne!(
        res.status,
        413,
        "the media lane never saw the body: {}",
        res.trunc()
    );

    assert_eq!(
        body_limit_for_path(
            "/v1/videos/generations",
            DEFAULT_MAX_BODY_SIZE,
            &media_body_limit_rules()
        ),
        MEDIA_MAX_BODY_SIZE
    );
}

// go: internal/integration/body_limit_test.go::TestJSONBodyLimitIsConfigurableThroughTheRealRouter
#[tokio::test]
async fn json_body_limit_is_configurable_through_the_real_router() {
    let _guard = ENV_LOCK.lock().await;
    set_limit_env(Some("32"));
    let env = Env::new();
    set_limit_env(None);
    let json_limit: i64 = 32 << 20;

    let res = post_raw(&env, "/v1/responses", body_of(DEFAULT_MAX_BODY_SIZE + 1)).await;
    assert_ne!(
        res.status,
        413,
        "10MB+1 with a 32MB ceiling: {}",
        res.trunc()
    );

    let res = post_raw(&env, "/v1/responses", body_of(json_limit + 1)).await;
    res.assert_status(413);
    assert!(res.text().contains("32MB"), "{}", res.trunc());

    // A streamed body carries no Content-Length.
    let request = Request::builder()
        .method(Method::POST)
        .uri("/v1/responses")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {}", env.api_key))
        .body(Body::from_stream(async_stream::stream! {
            yield Ok::<_, std::io::Error>(Bytes::from(body_of(json_limit + 1)));
        }))
        .expect("request");
    let res = env.send(request).await;
    res.assert_status(413);
    assert!(res.text().contains("32MB"), "{}", res.trunc());

    let res = post_raw(&env, "/v1/videos/generations", body_of(json_limit + 1)).await;
    assert_ne!(
        res.status,
        413,
        "media lane cut at the JSON ceiling: {}",
        res.trunc()
    );
}

// go: internal/integration/body_limit_test.go::TestInvalidJSONBodyLimitFailsTheRouter
#[tokio::test]
async fn invalid_json_body_limit_fails_the_router() {
    let _guard = ENV_LOCK.lock().await;
    set_limit_env(None);
    let env = Env::new();
    for value in ["0", "-5", "abc", "999999"] {
        set_limit_env(Some(value));
        let built = busbar_server::try_build_router(env.state.clone());
        set_limit_env(None);
        assert!(
            built.is_err(),
            "try_build_router accepted {MAX_JSON_BODY_SIZE_ENV}={value:?}"
        );
    }
}
