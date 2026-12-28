//! The shipped binary, not a test-built `AppState`: first boot, dashboard session, live key and
//! connection creation, chat, failover, OAuth refresh, budgets and graceful shutdown.

#[path = "server4_real/harness.rs"]
mod harness;

use std::time::Duration;

use harness::{Boot, DASHBOARD_PASSWORD, Reply, Upstream, common, seed};
use serde_json::{Value, json};

fn bearer(request: &harness::UpReq) -> String {
    request.header("authorization")
}

// First boot on an empty directory through to a streamed, billed request, with no restart between
// the dashboard writes and the engine reads.
#[tokio::test]
async fn first_boot_dashboard_setup_then_chat_without_restart() {
    let dir = tempfile::tempdir().expect("data dir");
    let upstream = Upstream::start(|request| {
        if request.json()["stream"] == true {
            common::stream_reply()
        } else {
            common::chat_completion()
        }
    })
    .await;
    let mut proc = Boot::new(dir.path()).start().await;

    assert!(dir.path().join("db/data.sqlite").exists(), "first boot must create the database");

    // Dashboard shell and a hashed asset are served by the binary itself.
    let page = proc.client.get(proc.url("/")).send().await.expect("GET /");
    assert_eq!(page.status(), 200);
    let html = page.text().await.expect("page body");
    assert!(html.contains("<div id=") || html.contains("<html"), "no dashboard HTML: {html:.200}");
    let asset = html
        .split(['"', '\''])
        .find(|part| part.starts_with("/assets/") && part.ends_with(".js"))
        .unwrap_or_else(|| panic!("index.html names no /assets/*.js: {html:.400}"))
        .to_owned();
    let asset = proc.client.get(proc.url(&asset)).send().await.expect("GET asset");
    assert_eq!(asset.status(), 200, "dashboard asset");
    assert!(
        asset.headers()["content-type"].to_str().unwrap_or_default().contains("javascript"),
        "asset content type {:?}",
        asset.headers().get("content-type")
    );
    let login_page = proc.client.get(proc.url("/login")).send().await.expect("GET /login");
    assert_eq!(login_page.status(), 200);

    // Auth boundary: dashboard API refuses an anonymous caller, the wrong password and the engine key route.
    let (status, _) = proc.get_json("/api/keys").await;
    assert_eq!(status, 401, "dashboard API must require a session");
    let (status, _) = proc
        .post_json("/api/auth/login", &json!({"password": "not-the-password"}))
        .await;
    assert_eq!(status, 401);
    proc.login().await;
    let (status, keys) = proc.get_json("/api/keys").await;
    assert_eq!(status, 200, "keys after login: {keys}");
    assert_eq!(keys.as_array().map(Vec::len), Some(0), "fresh install has no keys");

    // Create the key and the connection through the dashboard and use both at once.
    let (key_id, key) = proc.create_key("live key").await;
    let connection_id = proc
        .create_connection("deepseek", "Live DeepSeek", "sk-live-upstream", &upstream.chat_url(), 1)
        .await;
    assert!(!connection_id.is_empty());

    let response = proc.chat(&key, "deepseek/deepseek-chat", false).await;
    let status = response.status();
    let body = response.text().await.expect("chat body");
    assert_eq!(status, 200, "chat right after dashboard setup: {body}; {}", proc.diagnostics());
    assert!(body.contains("upstream reply"), "{body}");
    let seen = upstream.last();
    assert_eq!(bearer(&seen), "Bearer sk-live-upstream", "upstream must receive the connection credential");
    assert_eq!(seen.model(), "deepseek-chat");

    let response = proc.chat(&key, "deepseek/deepseek-chat", true).await;
    assert_eq!(response.status(), 200);
    assert!(
        response.headers()["content-type"].to_str().unwrap_or_default().contains("text/event-stream"),
        "stream content type"
    );
    let streamed = response.text().await.expect("stream body");
    assert!(streamed.contains("streamed "), "{streamed}");
    assert!(streamed.trim_end().ends_with("data: [DONE]"), "stream must end with [DONE]: {streamed}");

    // Usage and cost reach the dashboard API after the streamed request.
    let stats = proc
        .eventually("two requests in /api/usage/stats", Duration::from_secs(10), async || {
            let (status, stats) = proc.get_json("/api/usage/stats?period=all").await;
            (status == 200 && stats["totalRequests"].as_i64().unwrap_or(0) >= 2).then_some(stats)
        })
        .await;
    assert!(stats["totalPromptTokens"].as_i64().unwrap_or(0) > 0, "{stats}");
    assert!(stats["totalCost"].as_f64().unwrap_or(0.0) > 0.0, "cost not priced for deepseek-chat: {stats}");
    let used = proc
        .eventually("key usage in /api/keys", Duration::from_secs(10), async || {
            let (_, keys) = proc.get_json("/api/keys").await;
            let row = keys.as_array()?.iter().find(|row| row["id"] == key_id.as_str())?.clone();
            (row["usedTokens"].as_i64().unwrap_or(0) > 0).then_some(row)
        })
        .await;
    assert!(used["usedTokens"].as_i64().unwrap_or(0) >= 18, "{used}");

    proc.stop().await;
    let _ = DASHBOARD_PASSWORD;
}

// A 429 account is skipped for a healthy one, and the cooldown shows in the dashboard API.
#[tokio::test]
async fn rate_limited_account_fails_over_and_cooldown_is_visible() {
    let dir = tempfile::tempdir().expect("data dir");
    let upstream = Upstream::start(|request| {
        if bearer(request) == "Bearer sk-limited" {
            Reply::json(429, r#"{"error":{"message":"rate limit exceeded","type":"rate_limit_error"}}"#)
                .header("retry-after", "120")
        } else {
            common::chat_completion()
        }
    })
    .await;
    let mut proc = Boot::new(dir.path()).start().await;
    proc.login().await;
    let (_, key) = proc.create_key("failover").await;
    let limited = proc
        .create_connection("deepseek", "Limited", "sk-limited", &upstream.chat_url(), 1)
        .await;
    proc.create_connection("deepseek", "Healthy", "sk-healthy", &upstream.chat_url(), 2)
        .await;

    let response = proc.chat(&key, "deepseek/deepseek-chat", false).await;
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_eq!(status, 200, "failover must serve from the healthy account: {body}");
    assert!(body.contains("upstream reply"));
    let tried: Vec<String> = upstream.requests().iter().map(bearer).collect();
    assert_eq!(tried, ["Bearer sk-limited", "Bearer sk-healthy"], "limited account first, then healthy");

    let (status, list) = proc.get_json("/api/connections").await;
    assert_eq!(status, 200);
    let row = list["connections"]
        .as_array()
        .or_else(|| list.as_array())
        .and_then(|rows| rows.iter().find(|row| row["id"] == limited.as_str()))
        .unwrap_or_else(|| panic!("limited connection missing from {list}"));
    let until = row["rateLimitedUntil"].as_str().unwrap_or_default();
    assert!(!until.is_empty(), "cooldown not exposed by the API: {row}");
    assert!(row["backoffLevel"].as_i64().unwrap_or(0) >= 1, "{row}");

    // The cooldown is honoured on the next request: the limited account is not retried.
    let before = upstream.count();
    let response = proc.chat(&key, "deepseek/deepseek-chat", false).await;
    assert_eq!(response.status(), 200);
    let after: Vec<String> = upstream.requests()[before..].iter().map(bearer).collect();
    assert_eq!(after, ["Bearer sk-healthy"], "cooling account must be skipped");
    proc.stop().await;
}

// An OAuth connection past its expiry is refreshed against the token endpoint before the upstream
// call, and the rotated credentials are saved.
#[tokio::test]
async fn expired_oauth_connection_is_refreshed_in_the_running_process() {
    let dir = tempfile::tempdir().expect("data dir");
    let token_endpoint = Upstream::start(|_| {
        Reply::json(200, r#"{"access_token":"fresh-access","refresh_token":"fresh-refresh","expires_in":3600,"scope":"chat"}"#)
    })
    .await;
    // google-ai-plan speaks the Interactions event stream, not a chat completion.
    let upstream = Upstream::start(|_| {
        Reply::sse(concat!(
            "data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"model_output\",\"content\":[{\"text\":\"upstream reply\"}]}}\n\n",
            "data: {\"event_type\":\"step.stop\",\"index\":0}\n\n",
            "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"status\":\"completed\",\"usage\":{\"total_input_tokens\":11,\"total_output_tokens\":7,\"total_tokens\":18}}}\n\n",
        ))
    })
    .await;
    // The RFC 7515 appendix A.3 P-256 test key: a valid DPoP key the refresher accepts.
    let dpop = json!({
        "kty": "EC", "crv": "P-256",
        "x": "f83OJ3D2xF1Bg8vub9tLe1gHMzV76e8Tus9uPHvRVEU",
        "y": "x_FEzRu9m36HLN_tue659LNpXW6pCyStikYjKIWI5a0",
        "d": "jpsQnnGQmL-YBIffH1136cspYG6-0iY7X1fCE9-E9LI",
    })
    .to_string();
    let base_url = format!("{}/v1beta", upstream.url);
    seed(dir.path(), |repo| {
        let data = json!({
            "accessToken": "stale-access",
            "refreshToken": "stale-refresh",
            "expiresAt": "2020-01-01T00:00:00Z",
            "baseUrl": base_url,
            "providerSpecificData": {"dpopJwk": dpop},
        });
        repo.create_provider_connection(
            "oauth-expired",
            "google-ai-plan",
            "oauth",
            "Expired Plan",
            Some(1),
            data.as_object().expect("object"),
        )
        .expect("seed oauth connection");
        repo.create_api_key(busbar_db::repo::CreateApiKeyParams {
            id: "k1".into(),
            key: "sk-oauth-client".into(),
            name: Some("oauth client".into()),
            machine_id: Some("m".into()),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("seed key");
    });
    let mut proc = Boot::new(dir.path())
        .env("GOOGLE_AI_PLAN_TOKEN_URL", format!("{}/token", token_endpoint.url))
        .start()
        .await;

    let response = proc.chat("sk-oauth-client", "google-ai-plan/gemini-3-pro", false).await;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let refreshes = token_endpoint.requests();
    assert_eq!(refreshes.len(), 1, "expected exactly one token refresh (status {status}, body {body}); {}", proc.diagnostics());
    let form = refreshes[0].text();
    assert!(form.contains("grant_type=refresh_token") && form.contains("refresh_token=stale-refresh"), "{form}");
    assert!(!refreshes[0].header("dpop").is_empty(), "DPoP proof missing");
    assert_eq!(upstream.count(), 1, "upstream not reached (status {status}, body {body})");
    assert_eq!(bearer(&upstream.last()), "Bearer fresh-access", "upstream must see the refreshed token");

    let db = harness::open_db(dir.path());
    let repo = busbar_db::repo::Repo::new(db);
    let saved = repo.get_provider_connection_by_id("oauth-expired").expect("read").expect("row");
    let data: Value = serde_json::from_str(&saved.data).expect("data json");
    assert_eq!(data["accessToken"], "fresh-access", "rotated token not persisted: {data}");
    assert_eq!(data["refreshToken"], "fresh-refresh");
    assert_ne!(data["expiresAt"], "2020-01-01T00:00:00Z", "expiry not advanced");
    proc.stop().await;
}

// A key whose spend ceiling is used up is refused on its next request.
#[tokio::test]
async fn exhausted_key_budget_refuses_the_next_request() {
    let dir = tempfile::tempdir().expect("data dir");
    let upstream = Upstream::start(|_| common::chat_completion()).await;
    let mut proc = Boot::new(dir.path()).start().await;
    proc.login().await;
    let (id, key) = proc.create_key("budgeted").await;
    proc.create_connection("deepseek", "DS", "sk-up", &upstream.chat_url(), 1).await;
    let (status, body) = proc
        .send_json(
            reqwest::Method::PUT,
            &format!("/api/keys/{id}"),
            &json!({"limitMicros": 1, "budgetPeriod": "total", "hardCutoff": true}),
        )
        .await;
    assert_eq!(status, 200, "set budget: {body}");

    let first = proc.chat(&key, "deepseek/deepseek-chat", false).await;
    assert_eq!(first.status(), 200, "first request is under the ceiling");
    let refused = proc
        .eventually("budget refusal", Duration::from_secs(10), async || {
            let response = proc.chat(&key, "deepseek/deepseek-chat", false).await;
            let status = response.status().as_u16();
            (status != 200).then_some((status, response.text().await.unwrap_or_default()))
        })
        .await;
    assert!(matches!(refused.0, 402 | 429), "budget refusal was {refused:?}");
    proc.stop().await;
}

// SIGTERM lets an open stream finish, then the process exits cleanly and releases the port.
#[tokio::test]
async fn sigterm_drains_an_open_stream_before_exit() {
    let dir = tempfile::tempdir().expect("data dir");
    let chunks: Vec<(Duration, Vec<u8>)> = common::SSE_STREAM_BODY
        .split_inclusive("\n\n")
        .enumerate()
        .map(|(i, chunk)| (Duration::from_millis(if i == 0 { 0 } else { 400 }), chunk.as_bytes().to_vec()))
        .collect();
    let upstream = Upstream::start(move |_| common::stream_reply().paced(chunks.clone())).await;
    let mut proc = Boot::new(dir.path()).start().await;
    proc.login().await;
    let (_, key) = proc.create_key("drain").await;
    proc.create_connection("deepseek", "DS", "sk-up", &upstream.chat_url(), 1).await;

    let mut response = proc.chat(&key, "deepseek/deepseek-chat", true).await;
    assert_eq!(response.status(), 200);
    let mut body = String::new();
    let first = response.chunk().await.expect("first chunk").expect("first chunk data");
    body.push_str(&String::from_utf8_lossy(&first));
    proc.sigterm();
    while let Some(chunk) = response.chunk().await.expect("stream interrupted by shutdown") {
        body.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(body.contains("streamed ") && body.contains("reply"), "stream cut short: {body}");
    assert!(body.trim_end().ends_with("data: [DONE]"), "stream must finish with [DONE]: {body}");
    let status = proc.wait_exit(Duration::from_secs(15)).await;
    assert!(status.success(), "exit status {status:?}");

    // The usage row of the drained stream is on disk after exit.
    let repo = busbar_db::repo::Repo::new(harness::open_db(dir.path()));
    let rows = repo.get_recent_usage_history(10).expect("usage history");
    assert_eq!(rows.len(), 1, "usage of the drained stream was lost on shutdown");
}
