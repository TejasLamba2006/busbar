use std::time::Duration;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use axum::{Router, body::Body, http::Request, routing::any};
use busbar_chat::lanes::antigravity;
use busbar_chat::lanes::antigravity_project::{
    Endpoints, ProbeResult, fetch_project_id_with_endpoints,
};
use reqwest::Client;
use serde_json::{Value, json};

async fn mock_server(
    handler: impl Fn(
        Request<Body>,
    ) -> Pin<Box<dyn Future<Output = axum::response::Response<Body>> + Send>>
    + Send
    + Sync
    + 'static,
) -> String {
    let handler = Arc::new(handler);
    let app = Router::new().fallback(any(move |request| {
        let handler = handler.clone();
        async move { handler(request).await }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    format!("http://{address}")
}

fn endpoints(base: &str) -> Endpoints {
    Endpoints {
        load_code_assist: format!("{base}/loadCodeAssist"),
        onboard_user: format!("{base}/onboardUser"),
    }
}

// go: internal/handlers/chat/antigravity_project_test.go::TestFetchAntigravityProjectID_outcomes
#[tokio::test]
async fn fetch_project_id_classifies_outcomes_and_onboarding() {
    let cases = [
        (
            "project found",
            200,
            r#"{"cloudaicompanionProject":{"id":"proj-123"}}"#,
            200,
            "",
            "proj-123",
            false,
            false,
        ),
        ("token rejected", 401, "{}", 401, "{}", "", true, false),
        (
            "empty confirmed",
            200,
            r#"{"allowedTiers":[{"id":"standard-tier","isDefault":true}]}"#,
            200,
            r#"{"done":true,"response":{"cloudaicompanionProject":{}}}"#,
            "",
            false,
            true,
        ),
        ("load transient", 503, "", 503, "{}", "", false, false),
    ];
    for (
        name,
        load_status,
        load_body,
        onboard_status,
        onboard_body,
        project,
        auth_failed,
        no_project,
    ) in cases
    {
        let base = mock_server(move |request| {
            let load = request_path_is_load(&request);
            Box::pin(async move {
                let (status, body) = if load {
                    (load_status, load_body.to_owned())
                } else {
                    (onboard_status, onboard_body.to_owned())
                };
                axum::response::Response::builder()
                    .status(status)
                    .body(Body::from(body))
                    .expect("response")
            })
        })
        .await;
        let client = Client::new();
        let result =
            fetch_project_id_with_endpoints(&client, "token", None, endpoints(&base)).await;
        assert_eq!(
            result,
            ProbeResult {
                project_id: (!project.is_empty()).then(|| project.to_owned()),
                auth_failed,
                no_project
            },
            "{name}"
        );
    }
}

fn request_path_is_load(request: &Request<Body>) -> bool {
    request.uri().path().contains("loadCodeAssist")
}

// go: internal/handlers/chat/antigravity_project_test.go::TestProjectNoCache
#[tokio::test]
async fn project_no_cache_expires_and_ignores_empty_connection() {
    let connection_id = "project-no-cache-test";
    assert!(!busbar_chat::lanes::antigravity_project::project_probe_cached(connection_id).await);
    busbar_chat::lanes::antigravity_project::cache_project_missing(connection_id).await;
    assert!(busbar_chat::lanes::antigravity_project::project_probe_cached(connection_id).await);
    assert!(!busbar_chat::lanes::antigravity_project::project_probe_cached("").await);
}

// go: internal/handlers/chat/antigravity_project_test.go::TestAntigravityProbe_HeadersAndMetadata
#[tokio::test]
async fn project_probe_sends_antigravity_headers_and_metadata() {
    let seen = Arc::new(Mutex::new(None));
    let capture = seen.clone();
    let base = mock_server(move |request| {
        let capture = capture.clone();
        Box::pin(async move {
            let headers = request.headers().clone();
            let body = axum::body::to_bytes(request.into_body(), usize::MAX)
                .await
                .expect("body");
            *capture.lock().expect("capture") = Some((
                headers,
                serde_json::from_slice::<Value>(&body).expect("json"),
            ));
            axum::response::Response::builder()
                .status(200)
                .body(Body::from(
                    r#"{"cloudaicompanionProject":{"id":"test-proj"}}"#,
                ))
                .expect("response")
        })
    })
    .await;
    let client = Client::new();
    let result =
        fetch_project_id_with_endpoints(&client, "test-token", None, endpoints(&base)).await;
    assert_eq!(result.project_id.as_deref(), Some("test-proj"));
    let seen = seen.lock().expect("capture");
    let (headers, body) = seen.as_ref().expect("request");
    assert_eq!(headers["user-agent"], antigravity::project_user_agent(None));
    assert_eq!(headers["authorization"], "Bearer test-token");
    assert_eq!(body["metadata"]["ideType"], 9);
    assert_eq!(
        body["metadata"]["platform"],
        antigravity::platform_enum(std::env::consts::OS, std::env::consts::ARCH)
    );
    assert_eq!(body["metadata"]["pluginType"], 2);
}

// go: internal/handlers/chat/antigravity_project_test.go::TestExtractProjectID
#[test]
fn extract_project_id_trims_supported_shapes() {
    for (value, expected) in [
        (json!(null), None),
        (json!(""), None),
        (json!("  proj-trimmed  "), Some("proj-trimmed")),
        (json!({"id": "proj-from-id"}), Some("proj-from-id")),
        (
            json!({"projectId": "proj-from-projectId"}),
            Some("proj-from-projectId"),
        ),
        (
            json!({"project_id": "proj-from-project_id"}),
            Some("proj-from-project_id"),
        ),
        (
            json!({"id": "", "projectId": "fallback-pid"}),
            Some("fallback-pid"),
        ),
        (json!({}), None),
        (json!(123), None),
    ] {
        assert_eq!(
            busbar_chat::lanes::antigravity_project::extract_project_id(Some(&value)).as_deref(),
            expected,
            "input: {value}"
        );
    }
}
// go: internal/handlers/chat/antigravity_onboard_test.go::TestAntigravityOnboards_WhenLoadCodeAssistRefused
#[tokio::test]
async fn refused_load_code_assist_falls_back_to_onboarding() {
    let _guard = ENV.lock().await;
    set_onboard_env("ONBOARD_MAX_ATTEMPTS", "1");
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let onboard_hits = hits.clone();
    let base = mock_server(move |request| {
        let hits = onboard_hits.clone();
        Box::pin(async move {
            let load = request_path_is_load(&request);
            if load {
                axum::response::Response::builder().status(403).body(Body::from(r#"{"error":{"status":"PERMISSION_DENIED"}}"#)).expect("response")
            } else {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                axum::response::Response::builder().status(200).body(Body::from(r#"{"done":true,"response":{"cloudaicompanionProject":{"id":"proj-auto"}}}"#)).expect("response")
            }
        })
    }).await;
    let result = fetch_project_id_with_endpoints(&Client::new(), "test-token", None, endpoints(&base)).await;
    assert_eq!(result.project_id.as_deref(), Some("proj-auto"));
    assert!(!result.auth_failed && !result.no_project);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

// go: internal/handlers/chat/antigravity_onboard_test.go::TestAntigravityOnboards_WhenLoadCodeAssistTransportFails
#[tokio::test]
async fn load_code_assist_transport_failure_still_onboards() {
    let _guard = ENV.lock().await;
    set_onboard_env("ONBOARD_MAX_ATTEMPTS", "1");
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let onboard_hits = hits.clone();
    let base = mock_server(move |_| {
        let hits = onboard_hits.clone();
        Box::pin(async move {
            hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            axum::response::Response::builder().status(200).body(Body::from(r#"{"done":true,"response":{"cloudaicompanionProject":{"id":"proj-transport"}}}"#)).expect("response")
        })
    }).await;
    let result = busbar_chat::lanes::antigravity_project::fetch_project_id_with_endpoints(
        &Client::new(), "test-token", None,
        Endpoints { load_code_assist: "http://127.0.0.1:1/loadCodeAssist".into(), onboard_user: format!("{base}/onboardUser") },
    ).await;
    assert_eq!(result.project_id.as_deref(), Some("proj-transport"));
    assert!(!result.auth_failed && !result.no_project);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

// go: internal/handlers/chat/antigravity_onboard_test.go::TestAntigravityOnboardUser_SendsTierIDKey
#[tokio::test]
async fn onboarding_uses_snake_case_tier_id() {
    let _guard = ENV.lock().await;
    set_onboard_env("ONBOARD_MAX_ATTEMPTS", "1");
    let seen = Arc::new(Mutex::new(None));
    let capture = seen.clone();
    let base = mock_server(move |request| {
        let capture = capture.clone();
        Box::pin(async move {
            let load = request_path_is_load(&request);
            if load {
                axum::response::Response::builder().status(200).body(Body::from(r#"{"allowedTiers":[{"id":"standard-tier","isDefault":true}]}"#)).expect("response")
            } else {
                let body = axum::body::to_bytes(request.into_body(), usize::MAX).await.expect("body");
                *capture.lock().expect("capture") = Some(serde_json::from_slice::<Value>(&body).expect("json"));
                axum::response::Response::builder().status(200).body(Body::from(r#"{"done":true,"response":{"cloudaicompanionProject":{"id":"proj-tier"}}}"#)).expect("response")
            }
        })
    }).await;
    let result = fetch_project_id_with_endpoints(&Client::new(), "test-token", None, endpoints(&base)).await;
    assert_eq!(result.project_id.as_deref(), Some("proj-tier"));
    let body = seen.lock().expect("capture");
    let body = body.as_ref().expect("onboard request");
    assert_eq!(body["tier_id"], "standard-tier");
    assert!(body.get("tierId").is_none());
}

// go: internal/handlers/chat/antigravity_onboard_test.go::TestAntigravityOnboardUser_AttemptTimeout
#[tokio::test]
async fn onboarding_attempt_timeout_retries_within_budget() {
    let _guard = ENV.lock().await;
    set_onboard_env("ONBOARD_MAX_ATTEMPTS", "2");
    set_onboard_env("ONBOARD_TIMEOUT_MS", "20");
    set_onboard_env("ONBOARD_RETRY_DELAY_MS", "1");
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let onboard_hits = hits.clone();
    let base = mock_server(move |request| {
        let hits = onboard_hits.clone();
        Box::pin(async move {
            if request_path_is_load(&request) {
                axum::response::Response::builder().status(200).body(Body::from(r#"{"allowedTiers":[{"id":"standard-tier","isDefault":true}]}"#)).expect("response")
            } else {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(100)).await;
                axum::response::Response::builder().status(200).body(Body::from(r#"{"done":true,"response":{"cloudaicompanionProject":{"id":"late"}}}"#)).expect("response")
            }
        })
    }).await;
    let start = tokio::time::Instant::now();
    let result = fetch_project_id_with_endpoints(&Client::new(), "token", None, endpoints(&base)).await;
    assert_eq!(result.project_id, None);
    assert!(!result.auth_failed && result.no_project);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(start.elapsed() < Duration::from_secs(1));
}

// go: internal/handlers/chat/antigravity_onboard_test.go::TestAntigravityOnboardUser_RefusalIsTerminal
#[tokio::test]
async fn terminal_onboarding_refusal_is_not_retried() {
    let _guard = ENV.lock().await;
    set_onboard_env("ONBOARD_MAX_ATTEMPTS", "3");
    set_onboard_env("ONBOARD_RETRY_DELAY_MS", "1");
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let onboard_hits = hits.clone();
    let base = mock_server(move |request| {
        let hits = onboard_hits.clone();
        Box::pin(async move {
            if request_path_is_load(&request) {
                axum::response::Response::builder().status(200).body(Body::from(r#"{"allowedTiers":[{"id":"standard-tier","isDefault":true}]}"#)).expect("response")
            } else {
                hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                axum::response::Response::builder().status(400).body(Body::from(r#"{"error":{"status":"FAILED_PRECONDITION"}}"#)).expect("response")
            }
        })
    }).await;
    let result = fetch_project_id_with_endpoints(&Client::new(), "token", None, endpoints(&base)).await;
    assert_eq!(result.project_id, None);
    assert!(!result.auth_failed && result.no_project);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

// go: internal/handlers/chat/antigravity_onboard_test.go::TestAntigravityOnboardUser_FailuresAreTypedAndBounded
#[tokio::test]
async fn onboarding_failures_are_typed_and_retry_bounded() {
    let _guard = ENV.lock().await;
    set_onboard_env("ONBOARD_MAX_ATTEMPTS", "2");
    set_onboard_env("ONBOARD_RETRY_DELAY_MS", "1");
    for (status, expected_auth, attempts) in [(401, true, 1), (429, false, 2), (500, false, 2)] {
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let onboard_hits = hits.clone();
        let base = mock_server(move |request| {
            let hits = onboard_hits.clone();
            Box::pin(async move {
                if request_path_is_load(&request) {
                    axum::response::Response::builder().status(200).body(Body::from(r#"{"allowedTiers":[{"id":"standard-tier","isDefault":true}]}"#)).expect("response")
                } else {
                    hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    axum::response::Response::builder().status(status).body(Body::empty()).expect("response")
                }
            })
        }).await;
        let result = fetch_project_id_with_endpoints(&Client::new(), "token", None, endpoints(&base)).await;
        assert_eq!(result.project_id, None);
        assert_eq!(result.auth_failed, expected_auth, "status {status}");
        assert!(result.no_project, "status {status}");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), attempts, "status {status}");
    }
}

static ENV: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn set_onboard_env(name: &str, value: &str) {
    unsafe { std::env::set_var(name, value) }
}
// go: internal/handlers/chat/antigravity_project_test.go::TestAntigravityProjectDiscovery_UsesConnectionProfile
#[tokio::test]
async fn project_probe_uses_connection_profile_identity_on_wire() {
    let seen = Arc::new(Mutex::new(String::new()));
    let capture = seen.clone();
    let base = mock_server(move |request| {
        let capture = capture.clone();
        Box::pin(async move {
            if request.uri().path().contains("loadCodeAssist") {
                *capture.lock().expect("capture") = request.headers()["user-agent"]
                    .to_str()
                    .expect("user agent")
                    .to_owned();
            }
            axum::response::Response::builder()
                .status(200)
                .body(Body::from(
                    r#"{"cloudaicompanionProject":{"id":"proj-from-ide"}}"#,
                ))
                .expect("response")
        })
    })
    .await;
    let client = Client::new();
    let profile = json!({"providerSpecificData":{"clientProfile":"ide"}});
    let result =
        fetch_project_id_with_endpoints(&client, "test-token", Some(&profile), endpoints(&base))
            .await;
    assert_eq!(result.project_id.as_deref(), Some("proj-from-ide"));
    assert_eq!(
        *seen.lock().expect("capture"),
        antigravity::project_user_agent(Some("ide"))
    );
}
