//! With `ALLOW_PRIVATE_NETWORKING=false`, a request to a user-supplied upstream URL is checked
//! against private and metadata addresses before any connection is made. Its own test binary:
//! the switch is process-wide.

mod common;

use std::time::{Duration, Instant};

use axum::http::StatusCode;
use common::{Fixture, Mock, Reply, call, chat, fixture, spawn_mock};
use busbar_db::repo::Obj;
use serde_json::{Value, json};

fn forbid_private_networking() {
    // Set once to the same value by every test in this binary.
    unsafe { std::env::set_var("ALLOW_PRIVATE_NETWORKING", "false") };
}

fn obj(value: Value) -> Obj {
    serde_json::from_value(value).expect("object")
}

/// An openai-compatible node reached by prefix `nx`, with one apikey connection.
fn node_conn(f: &Fixture, base_url: &str, opt_in: bool) {
    f.repo
        .create_provider_node(
            "openai-compatible-nx",
            Some("openai-compatible"),
            Some("nx"),
            &obj(json!({"prefix":"nx","apiType":"openai-compatible","baseUrl":base_url})),
        )
        .expect("node");
    let mut data = json!({"apiKey": "sk-nx", "baseUrl": base_url});
    if opt_in {
        data["allowPrivateNetworking"] = json!(true);
    }
    f.insert_conn("openai-compatible-nx", "conn-nx", 1, &data.to_string());
}

fn deepseek_conn(f: &Fixture, base_url: &str, opt_in: bool) {
    let mut data = json!({"apiKey": "sk-ds", "baseUrl": base_url});
    if opt_in {
        data["allowPrivateNetworking"] = json!(true);
    }
    f.insert_conn("deepseek", "conn-ds", 1, &data.to_string());
}

async fn send(f: &Fixture, model: &str) -> (StatusCode, String, Duration) {
    let started = Instant::now();
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat(model)).await;
    (status, body, started.elapsed())
}

#[tokio::test]
// go: internal/handlers/chat/ssrf_private_gateway_test.go::TestLocalGatewayConnectionRefusedWithoutOptIn
// go: internal/handlers/chat/ssrf_private_gateway_test.go::TestLocalGatewayConnectionPermittedWithOptIn
async fn a_private_upstream_is_refused_before_any_connection_unless_the_connection_opts_in() {
    forbid_private_networking();
    for (name, model) in [("registry provider", "deepseek/deepseek-chat"), ("custom node", "nx/some-model")] {
        let upstream: Mock = spawn_mock(|_, _| Reply::ok("hi")).await;
        let f = fixture();
        f.exec("DELETE FROM providerConnections", vec![]);
        let seed = |opt_in| {
            f.exec("DELETE FROM providerConnections", vec![]);
            if model.starts_with("nx/") {
                if f.repo.get_provider_node_by_id("openai-compatible-nx").ok().flatten().is_none() {
                    node_conn(&f, &upstream.url, opt_in);
                } else {
                    let data = json!({"apiKey":"sk-nx","baseUrl":upstream.url,"allowPrivateNetworking":opt_in});
                    f.insert_conn("openai-compatible-nx", "conn-nx", 1, &data.to_string());
                }
            } else {
                deepseek_conn(&f, &upstream.url, opt_in);
            }
        };

        seed(false);
        let (status, body, _) = send(&f, model).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "{name}: {body}");
        assert!(body.contains("private/reserved IP blocked"), "{name}: expected the SSRF block message: {body}");
        assert_eq!(upstream.hits(), 0, "{name}: a loopback upstream must not be dialled");

        seed(true);
        let (status, body, _) = send(&f, model).await;
        assert_eq!(status, StatusCode::OK, "{name} with the connection's opt-in: {body}");
        assert_eq!(upstream.hits(), 1, "{name}");
    }
}

#[tokio::test]
async fn the_cloud_metadata_address_is_refused_without_dialling() {
    forbid_private_networking();
    for (name, model, base_url) in [
        ("registry provider", "deepseek/deepseek-chat", "http://169.254.169.254/latest/meta-data"),
        ("registry provider, ipv6 loopback", "deepseek/deepseek-chat", "http://[::1]:9/v1"),
        ("custom node", "nx/some-model", "http://169.254.169.254/latest/meta-data"),
    ] {
        let f = fixture();
        f.exec("DELETE FROM providerConnections", vec![]);
        if model.starts_with("nx/") {
            node_conn(&f, base_url, false);
        } else {
            deepseek_conn(&f, base_url, false);
        }
        let (status, body, took) = send(&f, model).await;
        assert_ne!(status, StatusCode::OK, "{name}: {body}");
        assert!(took < Duration::from_secs(3), "{name}: refused after {took:?}, so a connect was attempted");
        assert!(body.to_lowercase().contains("private"), "{name}: {body}");
    }
}
