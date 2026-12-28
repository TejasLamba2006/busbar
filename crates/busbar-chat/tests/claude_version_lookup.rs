//! The CLI version is looked up in the background, cached, and no request waits for it. Its own
//! test binary: the fetcher and the cache are process-wide.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::Request;
use common::{Reply, fixture, spawn_mock};
use busbar_chat::lanes::claude_version::{self, VersionFetcher};
use serde_json::{Value, json};
use tower::ServiceExt;

static LOOKUPS: AtomicUsize = AtomicUsize::new(0);

struct SlowNpm;

#[async_trait::async_trait]
impl VersionFetcher for SlowNpm {
    async fn fetch(&self, _url: &str) -> Result<Vec<u8>, String> {
        LOOKUPS.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(600)).await;
        Ok(br#"{"version":"9.9.9"}"#.to_vec())
    }
}

#[tokio::test]
async fn twenty_requests_cause_one_lookup_and_none_waits_for_it() {
    unsafe { std::env::remove_var("CLAUDE_CODE_VERSION") };
    claude_version::reset_for_tests();
    claude_version::set_fetcher(Arc::new(SlowNpm));
    let mock = spawn_mock(|_, _| {
        Reply::json(
            200,
            r#"{"id":"m","type":"message","role":"assistant","model":"claude-opus-5-5","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
        )
    })
    .await;
    let f = fixture();
    f.insert_conn(
        "claude",
        "conn-version",
        1,
        &json!({"apiKey":"sk-ant-oat01-fake","baseUrl":mock.url,"allowPrivateNetworking":true}).to_string(),
    );
    let app = f.app();
    let send = || {
        let app = app.clone();
        async move {
            let request = Request::builder()
                .method("POST")
                .uri("/messages")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model":"claude/claude-opus-5-5","max_tokens":8,"messages":[{"role":"user","content":"hello"}]}).to_string(),
                ))
                .expect("request");
            let started = Instant::now();
            let status = app.oneshot(request).await.expect("route").status().as_u16();
            (status, started.elapsed())
        }
    };

    for index in 0..20 {
        let (status, took) = send().await;
        assert_eq!(status, 200);
        if index == 0 {
            assert!(took < Duration::from_millis(500), "the first request waited for npm: {took:?}");
        }
    }
    assert_eq!(LOOKUPS.load(Ordering::SeqCst), 1, "one shared lookup, however many requests");

    tokio::time::sleep(Duration::from_millis(900)).await;
    let (status, _) = send().await;
    assert_eq!(status, 200);
    assert_eq!(LOOKUPS.load(Ordering::SeqCst), 1, "a fresh answer is reused");

    let sent: Value = mock.bodies.lock().last().cloned().expect("body");
    let billing = sent["system"][0]["text"].as_str().unwrap();
    assert!(billing.contains("cc_version=9.9.9."), "{billing}");
    let agent = mock.headers.lock().last().and_then(|headers| headers.get("user-agent").cloned()).unwrap();
    assert!(agent.starts_with("claude-cli/9.9.9 "), "{agent}");
    let first: Value = mock.bodies.lock().first().cloned().expect("body");
    assert!(
        first["system"][0]["text"].as_str().unwrap().contains(&format!("cc_version={}.", claude_version::DEFAULT_CLI_VERSION)),
        "the first request used the bundled version"
    );

    // The env pin wins and disables the lookup.
    claude_version::reset_for_tests();
    let before = LOOKUPS.load(Ordering::SeqCst);
    unsafe { std::env::set_var("CLAUDE_CODE_VERSION", "3.0.1") };
    assert_eq!(claude_version::current(), "3.0.1");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(LOOKUPS.load(Ordering::SeqCst), before);
    unsafe { std::env::remove_var("CLAUDE_CODE_VERSION") };
}
