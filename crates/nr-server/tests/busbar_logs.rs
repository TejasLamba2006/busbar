//! Busbar's observability settings and log pages, through the production router.

#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use common::{Env, Reply, chat_body, chat_completion};
use nr_db::SqlExt;
use serde_json::{Value, json};

const CHAT: &str = "/v1/chat/completions";
const MODEL: &str = "deepseek/deepseek-chat";

fn open_dashboard(env: &Env) {
    let updates = json!({"requireLogin": false});
    nr_db::settings::patch_settings(&env.db, updates.as_object().unwrap()).unwrap();
}

async fn chat(env: &Env) -> u16 {
    let res = env.post(CHAT, &chat_body(MODEL, false)).await;
    env.flush_usage().await;
    res.status
}

async fn get(env: &Env, path: &str) -> Value {
    let res = env.get(path).await;
    res.assert_status(200);
    res.json()
}

fn stamp_busbar(env: &Env) {
    env.db
        .with(|c| {
            c.execute("INSERT INTO _meta(key,value) VALUES('backupSchemaVersion','5')", [])
                .db()
        })
        .unwrap();
}

#[tokio::test]
async fn a_client_api_key_never_reads_the_logs() {
    let env = Env::new();
    for page in ["activity", "errors", "history", "logs", "request-logs", "request-log", "request-log/x", "request-timeline", "proxy-logs"] {
        env.get(&format!("/api/usage/{page}")).await.assert_status(401);
    }
}

#[tokio::test]
async fn a_served_request_shows_on_the_log_pages() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            chat_completion()
        })
        .await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Integration", &up, "sk-upstream").await;
    open_dashboard(&env);
    assert_eq!(chat(&env).await, 200);

    let meta: Value = serde_json::from_str(&env.usage_rows().await[0].meta).unwrap();
    assert!(meta["ms"].as_i64().unwrap() >= 20, "{meta}");

    let log = get(&env, "/api/usage/request-log").await;
    assert_eq!(log["pagination"]["totalItems"], 1, "{log}");
    assert_eq!(log["items"][0]["provider"], "deepseek");
    assert_eq!(log["items"][0]["status"], "success");
    assert_eq!(log["items"][0]["hasPayload"], true);
    assert_eq!(log["observability"]["enabled"], true);
    let id = log["items"][0]["id"].as_str().unwrap().to_owned();
    let detail = get(&env, &format!("/api/usage/request-log/{id}")).await;
    assert_eq!(detail["detail"]["id"], id.as_str());

    let timeline = get(&env, "/api/usage/request-timeline").await;
    assert_eq!(timeline["rows"][0]["status"], "ok", "{timeline}");
    assert_eq!(timeline["rows"][0]["detailId"], id.as_str());

    let lines = get(&env, "/api/usage/logs").await;
    assert!(lines[0].as_str().unwrap().contains(" | DEEPSEEK | DeepSeek Integration | "), "{lines}");
    assert_eq!(get(&env, "/api/usage/history").await["totalRequests"], 1);

    let cleared = env.delete("/api/usage/request-log").await;
    assert_eq!(cleared.json()["deleted"], 1);
}

#[tokio::test]
async fn a_busbar_database_stores_no_prompts_until_told_to() {
    let (env, _up) = Env::provider().await;
    stamp_busbar(&env);
    open_dashboard(&env);
    assert_eq!(chat(&env).await, 200);
    assert_eq!(env.request_details().await.len(), 0);
    assert_eq!(env.usage_rows().await.len(), 1, "usage itself is still counted");

    let on = env.post("/api/usage/request-log", &json!({"enabled": true})).await;
    assert_eq!(on.json()["enabled"], true, "{}", on.text());
    assert_eq!(on.json()["maxRecords"], 1000);
    assert_eq!(on.json()["maxJsonKB"], 5);
    assert_eq!(chat(&env).await, 200);
    assert_eq!(env.request_details().await.len(), 1);

    let cap = json!({"observabilityMaxRecords": 2});
    nr_db::settings::patch_settings(&env.db, cap.as_object().unwrap()).unwrap();
    for _ in 0..3 {
        assert_eq!(chat(&env).await, 200);
    }
    assert_eq!(env.request_details().await.len(), 2);
}

#[tokio::test]
async fn a_failed_request_reaches_errors_activity_and_timeline() {
    let env = Env::new();
    let up = env
        .upstream(|_| Reply::json(402, r#"{"error":{"message":"boom-logs","type":"server_error"}}"#))
        .await;
    env.add_connection("conn-boom", "deepseek", "Boom", &up, "sk-upstream").await;
    open_dashboard(&env);
    assert_ne!(chat(&env).await, 200);

    let errors = get(&env, "/api/usage/errors?since=1").await;
    let mine = errors["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["message"].as_str().unwrap().contains("boom-logs"))
        .unwrap_or_else(|| panic!("{errors}"));
    assert_eq!(mine["provider"], "deepseek");

    let activity = get(&env, "/api/usage/activity").await;
    let kinds: Vec<&str> = activity["events"].as_array().unwrap().iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert!(kinds.contains(&"request.error") && kinds.contains(&"account.cooldown"), "{activity}");
    let only = get(&env, "/api/usage/activity?type=account").await;
    assert_eq!(only["events"].as_array().unwrap().len(), 1, "{only}");

    let timeline = get(&env, "/api/usage/request-timeline").await;
    assert_eq!(timeline["rows"][0]["status"], "error", "{timeline}");
}

#[tokio::test]
async fn dashboard_changes_and_logins_are_activity_rows() {
    let env = Env::new();
    open_dashboard(&env);
    let (id, _) = env.create_key("laptop").await;
    env.delete(&format!("/api/keys/{id}")).await.assert_status(200);
    env.req(Method::POST, "/api/auth/login")
        .json(&json!({"password": "wrong"}))
        .send()
        .await;
    env.flush_usage().await;

    let activity = get(&env, "/api/usage/activity").await;
    let summaries: Vec<&str> = activity["events"].as_array().unwrap().iter().map(|e| e["summary"].as_str().unwrap()).collect();
    assert_eq!(
        summaries,
        ["Failed dashboard login attempt", "Deleted API key \"laptop\"", "Created API key \"laptop\""]
    );
    env.delete("/api/usage/activity").await.assert_status(200);
    assert_eq!(get(&env, "/api/usage/activity").await["events"], json!([]));
}

#[tokio::test]
async fn a_proxied_attempt_is_in_the_proxy_log() {
    let env = Env::new();
    let proxy = env.upstream(|_| chat_completion()).await;
    env.add_connection_data(
        "conn-proxied",
        "deepseek",
        "Proxied",
        json!({
            "apiKey": "sk-upstream",
            "baseUrl": "http://upstream.invalid/chat/completions",
            "providerSpecificData": {"connectionProxyEnabled": true, "connectionProxyUrl": proxy.url},
        }),
    );
    open_dashboard(&env);
    assert_eq!(chat(&env).await, 200);
    let logs = get(&env, "/api/usage/proxy-logs").await;
    // The buffer is shared by every test in this binary: pick this connection's row.
    let entry = logs["logs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["connectionId"] == "conn-proxied")
        .unwrap_or_else(|| panic!("{logs}"));
    assert_eq!(entry["via"], "connection");
    assert_eq!(entry["host"], "upstream.invalid");
    assert_eq!(entry["status"], 200);
}

#[tokio::test]
async fn an_executor_with_its_own_client_is_in_the_proxy_log() {
    let env = Env::new();
    let proxy = env.upstream(|_| chat_completion()).await;
    env.add_connection_data(
        "conn-own-client",
        "grok-web",
        "Own client",
        json!({
            "apiKey": "sso=test",
            "providerSpecificData": {"connectionProxyEnabled": true, "connectionProxyUrl": proxy.url},
        }),
    );
    open_dashboard(&env);
    // Grok's URL is https, so the mock proxy refuses the tunnel: the attempt still counts.
    env.req(Method::POST, CHAT).json(&chat_body("grok-web/grok-4", false)).send().await;
    let logs = get(&env, "/api/usage/proxy-logs").await;
    let entry = logs["logs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["connectionId"] == "conn-own-client")
        .unwrap_or_else(|| panic!("{logs}"));
    assert_eq!(entry["via"], "connection");
    assert!(!entry["host"].as_str().unwrap().is_empty(), "{entry}");
}
