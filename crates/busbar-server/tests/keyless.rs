//! `requireApiKey: false`: programs on this machine need no API key, as in Busbar 1.x; everybody
//! else still does.

#[path = "server4_real/harness.rs"]
mod harness;

use std::net::SocketAddr;

use axum::{
    body::Body,
    extract::ConnectInfo,
    http::{Request, Version},
};
use harness::{
    Boot,
    common::{Env, Res, Upstream, chat_body},
};
use serde_json::json;

const LOCAL: &str = "127.0.0.1:30000";

struct Call {
    path: &'static str,
    peer: &'static str,
    version: Version,
    headers: Vec<(&'static str, String)>,
}

fn call(path: &'static str) -> Call {
    Call { path, peer: LOCAL, version: Version::HTTP_11, headers: vec![("host", "localhost:20128".into())] }
}

impl Call {
    fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.retain(|(known, _)| *known != name);
        self.headers.push((name, value.into()));
        self
    }

    fn key(self, key: &str) -> Self {
        self.header("authorization", &format!("Bearer {key}"))
    }

    async fn send(self, env: &Env) -> Res {
        let mut request = Request::builder().uri(self.path).version(self.version);
        for (name, value) in self.headers {
            request = request.header(name, value);
        }
        let chat = self.path.ends_with("/chat/completions");
        let body = chat.then(|| chat_body("deepseek/deepseek-chat", false).to_string());
        let mut request = request
            .method(if chat { "POST" } else { "GET" })
            .header("content-type", "application/json")
            .body(Body::from(body.unwrap_or_default()))
            .expect("request");
        let peer: SocketAddr = self.peer.parse().expect("peer");
        request.extensions_mut().insert(ConnectInfo(peer));
        env.send(request).await
    }
}

const CHAT: &str = "/v1/chat/completions";

async fn rule_off() -> (Env, Upstream) {
    let (env, upstream) = Env::provider().await;
    env.patch_settings(json!({"requireApiKey": false}));
    (env, upstream)
}

#[tokio::test]
async fn only_a_stored_false_serves_without_a_key() {
    let (env, upstream) = Env::provider().await;
    call(CHAT).send(&env).await.assert_status(401);
    for value in [json!(true), json!(null), json!("false"), json!(0)] {
        env.patch_settings(json!({"requireApiKey": value}));
        call(CHAT).send(&env).await.assert_status(401);
    }
    assert_eq!(upstream.count(), 0);

    env.patch_settings(json!({"requireApiKey": false}));
    call(CHAT).send(&env).await.assert_status(200);
    call("/v1/models").send(&env).await.assert_status(200);
    assert_eq!(upstream.count(), 1);
}

#[tokio::test]
async fn a_request_from_elsewhere_still_needs_a_valid_key() {
    let (env, upstream) = rule_off().await;
    let forwarded = |name, value| call(CHAT).header(name, value);
    for (what, call) in [
        ("another machine", Call { peer: "192.168.1.20:30000", ..call(CHAT) }),
        ("a reverse proxy", forwarded("x-forwarded-for", "203.0.113.9")),
        ("a reverse proxy that claims this machine", forwarded("x-forwarded-for", "127.0.0.1")),
        ("nginx with X-Real-IP", forwarded("x-real-ip", "203.0.113.9")),
        ("nginx without any header", Call { version: Version::HTTP_10, ..call(CHAT) }),
        ("the Cloudflare tunnel", forwarded("cf-connecting-ip", "203.0.113.9")),
        ("a tunnel that keeps the host name", forwarded("host", "abc.trycloudflare.com")),
        ("a page of another site", forwarded("origin", "https://example.com")),
        ("a wrong key from elsewhere", forwarded("x-forwarded-for", "203.0.113.9").key("sk-nope")),
    ] {
        let answer = call.send(&env).await;
        assert_eq!(answer.status, 401, "{what}: {}", answer.text());
    }
    assert_eq!(upstream.count(), 0);
    forwarded("x-forwarded-for", "203.0.113.9").key(&env.api_key).send(&env).await.assert_status(200);
}

#[tokio::test]
async fn a_sent_key_keeps_its_limits_and_one_that_is_no_good_counts_as_none() {
    let (env, _upstream) = rule_off().await;
    call(CHAT).key("sk-placeholder").send(&env).await.assert_status(200);

    let (id, key) = env.create_key("limited").await;
    env.put(&format!("/api/keys/{id}"), &json!({"limits": {"maxRequestsPerMinute": 1}})).await.assert_status(200);
    call(CHAT).key(&key).send(&env).await.assert_status(200);
    call(CHAT).key(&key).send(&env).await.assert_status(429);

    let (id, key) = env.create_key("off").await;
    env.put(&format!("/api/keys/{id}"), &json!({"isActive": false})).await.assert_status(200);
    call(CHAT).key(&key).send(&env).await.assert_status(200);
    env.patch_settings(json!({"requireApiKey": true}));
    call(CHAT).key(&key).send(&env).await.assert_status(401);
}

#[tokio::test]
async fn what_belongs_to_the_owner_stays_closed() {
    let (env, _upstream) = rule_off().await;
    for path in [
        "/api/keys",
        "/api/settings",
        "/api/connections",
        "/api/usage/stats",
        "/v1/usage/stats",
        "/usage/stats",
        "/v1/files",
        "/files",
        "/mcp",
        "/headroom/status",
        "/cli-tools/all-statuses",
        "/api/models/catalog-sync",
        "/api/modality-bridge/video/extract",
        "/api/tags",
    ] {
        let answer = call(path).send(&env).await;
        assert!(matches!(answer.status, 401 | 403 | 404 | 405), "{path}: {} {}", answer.status, answer.text());
        assert_ne!(answer.status, 404, "{path} is not a route");
    }
}

#[tokio::test]
async fn the_log_warns_at_start_while_the_rule_is_off() {
    let dir = tempfile::tempdir().expect("data dir");
    let warning = "requireApiKey is off";
    let models = async |server: &harness::Proc| {
        reqwest::get(server.url("/v1/models")).await.expect("answer").status().as_u16()
    };
    let mut first = Boot::new(dir.path()).start().await;
    first.login().await;
    assert_eq!(models(&first).await, 401);
    let (status, body) = first.send_json(reqwest::Method::PUT, "/api/settings", &json!({"requireApiKey": false})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(models(&first).await, 200);
    first.stop().await;
    assert!(!first.stderr().contains(warning));

    let mut second = Boot::new(dir.path()).start().await;
    assert_eq!(models(&second).await, 200);
    second.stop().await;
    let log = second.stderr();
    assert_eq!(log.matches(warning).count(), 1, "{log}");
}
