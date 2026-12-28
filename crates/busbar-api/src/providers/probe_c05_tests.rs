use std::sync::{Arc, Mutex};
use axum::{body::Body, http::{Request, StatusCode}};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

use super::{
    probe::{precheck_test, probe_client, resolve_probe_route},
    tests::test_state,
    validate_probe::stub::static_probe_stub,
};
use crate::{ApiState, providers};

// go: internal/handlers/dashboard/connection_probe_test.go::TestProbeHTTPClient_Socks5Proxy
#[tokio::test]
async fn probe_client_dials_through_socks5h_proxy() {
    let (_file, state) = test_state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let requested_host = Arc::new(Mutex::new(None));
    let host = requested_host.clone();
    let proxy = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut greeting = [0; 3];
        stream.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, [5, 1, 0]);
        stream.write_all(&[5, 0]).await.unwrap();
        let mut header = [0; 4];
        stream.read_exact(&mut header).await.unwrap();
        assert_eq!(header, [5, 1, 0, 3], "SOCKS5 domain-name CONNECT");
        let mut len = [0; 1];
        stream.read_exact(&mut len).await.unwrap();
        let mut domain = vec![0; usize::from(len[0])];
        stream.read_exact(&mut domain).await.unwrap();
        *host.lock().unwrap() = Some(String::from_utf8(domain).unwrap());
        let mut port = [0; 2];
        stream.read_exact(&mut port).await.unwrap();
        assert_eq!(u16::from_be_bytes(port), 443);
        stream.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
        let mut tls = [0; 1];
        let _ = stream.read(&mut tls).await;
    });

    let psd = json!({
        "connectionProxyEnabled": true,
        "connectionProxyUrl": format!("socks5h://{proxy_addr}"),
    });
    let route = resolve_probe_route(&state, "openai", psd.as_object().unwrap());
    assert_eq!(route.proxy.as_deref(), Some(format!("socks5h://{proxy_addr}").as_str()));
    assert!(!route.borrowed, "a connection's own proxy is not a borrowed one");
    let client = probe_client(&state, route.proxy.as_deref());
    assert!(client.get("https://api.openai.com").send().await.is_err());
    assert_eq!(*requested_host.lock().unwrap(), Some("api.openai.com".into()));
    proxy.await.unwrap();
}

fn create_connection(state: &ApiState, id: &str, data: Value) {
    state.repo.create_provider_connection(
        id,
        "agy",
        "oauth",
        "agy",
        None,
        &busbar_db::repo::Obj::from_iter([
            ("accessToken".into(), json!("tok")),
            ("expiresAt".into(), json!("2099-01-01T00:00:00Z")),
            ("providerSpecificData".into(), data),
        ]),
    ).unwrap();
}

async fn post_test(state: &ApiState, id: &str) -> (StatusCode, Value) {
    let response = providers::dashboard_routes()
        .with_state(state.clone())
        .oneshot(Request::builder()
            .method("POST")
            .uri(format!("/api/providers/{id}/test"))
            .body(Body::empty()).unwrap())
        .await.unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

// go: internal/handlers/dashboard/connection_probe_tos_test.go::TestTestConnection_AgyTOSBanCapturesAppealURL
#[tokio::test]
async fn agy_tos_probe_persists_and_redacts_appeal_url() {
    let (_file, state) = test_state();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().fallback(|request: Request<Body>| async move {
            assert_eq!(request.uri().path(), "/loadCodeAssist");
            (StatusCode::FORBIDDEN, r#"{
              "error": {
                "code": 403,
                "message": "This service has been disabled in this account for violation of Terms of Service. Please submit an appeal to continue using this product.",
                "status": "PERMISSION_DENIED",
                "details": [{
                  "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                  "reason": "TOS_VIOLATION",
                  "domain": "cloudcode-pa.googleapis.com",
                  "metadata": {"uiMessage":"true", "appeal_url":"https://forms.gle/hGzM9MEUv2azZsrb9", "appeal_url_link_text":"Submit Appeal"}
                }]
              }
            }"#)
        })).await.unwrap();
    });
    let id = "pool-c05-agy-tos";
    create_connection(&state, id, json!({"projectId":"project-1", "probeUrl":format!("http://{address}/loadCodeAssist")}));
    let (status, body) = post_test(&state, id).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["valid"], false);
    let message = body["error"].as_str().unwrap();
    assert!(message.contains("[verification-url]") || message.contains("disabled in this account"));
    assert!(!message.contains("forms.gle"));
    server.abort();
    let connection = state.repo.get_provider_connection_by_id(id).unwrap().unwrap();
    let stored: Value = serde_json::from_str(&connection.data).unwrap();
    assert_eq!(stored["testStatus"], "error");
    assert_eq!(stored["providerSpecificData"]["verificationUrl"], "https://forms.gle/hGzM9MEUv2azZsrb9");
    assert!(!stored["lastError"].as_str().unwrap().contains("forms.gle"));
}

fn seed_pool(state: &ApiState, proxy_url: &str) {
    let pool = json!({"name": proxy_url, "proxyUrl": proxy_url});
    state.repo.insert_proxy_pool(pool.as_object().unwrap()).unwrap();
}

fn create_openai_connection(state: &ApiState, id: &str, data: Value) {
    state.repo.create_provider_connection(id, "openai", "apikey", "openai", None, data.as_object().unwrap()).unwrap();
}

/// A loopback server that answers every request 204, standing in for a proxy that passes its pre-check.
async fn stand_in_proxy() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().fallback(|| async { StatusCode::NO_CONTENT })).await.unwrap();
    });
    (url, server)
}

// go: internal/handlers/dashboard/connection_probe_autoproxy_test.go::TestTestConnection_BorrowsActiveProxyPoolWhenConnectionHasNone
#[tokio::test]
async fn test_connection_borrows_active_proxy_pool_when_connection_has_none() {
    let (_file, state) = test_state();
    let (stand_in, server) = stand_in_proxy().await;
    let _target = precheck_test::force(&format!("{stand_in}/generate_204"));
    seed_pool(&state, &stand_in);
    create_openai_connection(&state, "conn-borrow", json!({"apiKey":"sk-test"}));
    let _guard = static_probe_stub(&[200]);

    let (status, body) = post_test(&state, "conn-borrow").await;
    assert!(status == StatusCode::OK && body["valid"] == true, "{status} {body}");
    assert!(body["error"].is_null(), "unexpected error on a clean borrow: {body}");
    let route = resolve_probe_route(&state, "openai", &serde_json::Map::new());
    assert_eq!(route.proxy.as_deref(), Some(stand_in.as_str()), "probe must dial the borrowed pool proxy");
    assert!(route.borrowed);
    server.abort();
}

// go: internal/handlers/dashboard/connection_probe_autoproxy_test.go::TestTestConnection_BorrowedProxyPrecheckFailureFallsBackToDirect
#[tokio::test]
async fn test_connection_borrowed_proxy_precheck_failure_falls_back_to_direct() {
    let (_file, state) = test_state();
    seed_pool(&state, "http://127.0.0.1:1");
    create_openai_connection(&state, "conn-borrow-dead", json!({"apiKey":"sk-test"}));
    let guard = static_probe_stub(&[200]);

    let (status, body) = post_test(&state, "conn-borrow-dead").await;
    assert!(status == StatusCode::OK && body["valid"] == true, "a dead borrowed pool must not fail the connection: {status} {body}");
    assert_eq!(guard.calls().len(), 1, "the provider is still probed, directly");
    let message = body["error"].as_str().unwrap_or_default();
    assert!(message.contains("tested directly without a proxy"), "want the direct-fallback warning: {body}");
}

// go: internal/handlers/dashboard/connection_probe_autoproxy_test.go::TestTestConnection_ExplicitProxyKeepsHardFail
#[tokio::test]
async fn test_connection_explicit_proxy_keeps_hard_fail() {
    let (_file, state) = test_state();
    let (stand_in, server) = stand_in_proxy().await;
    let _target = precheck_test::force(&format!("{stand_in}/generate_204"));
    // An active pool exists, so the explicit dead proxy must win over the borrow.
    seed_pool(&state, &stand_in);
    create_openai_connection(
        &state,
        "conn-explicit",
        json!({"apiKey":"sk-test","connectionProxyEnabled":true,"connectionProxyUrl":"http://127.0.0.1:1"}),
    );
    let guard = static_probe_stub(&[200]);

    let (status, body) = post_test(&state, "conn-explicit").await;
    assert!(status == StatusCode::OK && body["valid"] == false, "want the hard fail: {status} {body}");
    assert!(body["error"].as_str().unwrap_or_default().contains("Proxy test failed"), "{body}");
    assert!(guard.calls().is_empty(), "the probe ran despite the explicit proxy failing its pre-check");
    server.abort();
}

// go: internal/handlers/dashboard/probe_user_agent_test.go::TestProbePathsSendNonDefaultUserAgent
#[tokio::test]
async fn connection_test_path_sends_the_default_user_agent() {
    // The connection test (the OAuth probe) must not go out with an anonymous client identity:
    // Cloudflare-fronted providers refuse it with a 403 challenge.
    let (_file, state) = test_state();
    let seen = Arc::new(Mutex::new(String::new()));
    let captured = seen.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let app = axum::Router::new().fallback(move |request: Request<Body>| {
            let captured = captured.clone();
            async move {
                *captured.lock().unwrap() = request.headers().get("user-agent").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                StatusCode::OK
            }
        });
        axum::serve(listener, app).await.unwrap();
    });
    state.repo.create_provider_connection(
        "c05-ua",
        "grok-cli",
        "oauth",
        "grok",
        None,
        &busbar_db::repo::Obj::from_iter([
            ("accessToken".into(), json!("tok")),
            ("providerSpecificData".into(), json!({"probeUrl": format!("http://{address}/user")})),
        ]),
    ).unwrap();
    let (status, body) = post_test(&state, "c05-ua").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["valid"], true, "{body}");
    assert_eq!(*seen.lock().unwrap(), busbar_policy::constants::DEFAULT_CLIENT_USER_AGENT);
    server.abort();
}
