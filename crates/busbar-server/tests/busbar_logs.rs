//! Busbar's observability settings and log pages, through the production router.

#[path = "it/common.rs"]
mod common;

use axum::http::Method;
use common::{Env, Reply, chat_body, chat_completion};
use serde_json::{Value, json};

const CHAT: &str = "/v1/chat/completions";
const MODEL: &str = "deepseek/deepseek-chat";

fn open_dashboard(env: &Env) {
    let updates = json!({"requireLogin": false});
    busbar_db::settings::patch_settings(&env.db, updates.as_object().unwrap()).unwrap();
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

#[tokio::test]
async fn a_client_api_key_never_reads_the_logs() {
    let env = Env::new();
    for page in ["activity", "errors", "history", "logs", "request-logs", "request-log", "request-log/x", "request-timeline", "proxy-logs"] {
        env.req(axum::http::Method::GET, &format!("/api/usage/{page}")).api_key(&env.api_key).send().await.assert_status(401);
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
    env.keep_request_details();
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
    open_dashboard(&env);
    assert_eq!(chat(&env).await, 200);
    assert_eq!(env.request_details().await.len(), 0);
    assert_eq!(env.usage_rows().await.len(), 1, "usage itself is still counted");

    // The Settings page has a mode of its own, which must not keep them off.
    let off = json!({"enableObservability": false, "observabilityMode": "off"});
    env.state.repo.update_settings_raw(off.as_object().unwrap()).unwrap();
    let on = env.post("/api/usage/request-log", &json!({"enabled": true})).await;
    assert_eq!(on.json()["enabled"], true, "{}", on.text());
    assert_eq!(on.json()["maxRecords"], 1000);
    assert_eq!(on.json()["maxJsonKB"], 5);
    assert_eq!(chat(&env).await, 200);
    assert_eq!(env.request_details().await.len(), 1);

    let cap = json!({"observabilityMaxRecords": 2});
    busbar_db::settings::patch_settings(&env.db, cap.as_object().unwrap()).unwrap();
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

async fn say(env: &Env, key: &str, model: &str, text: &str) -> u16 {
    let body = json!({"model": model, "messages": [{"role": "user", "content": text}]});
    let res = env.req(Method::POST, CHAT).api_key(key).json(&body).send().await;
    env.flush_usage().await;
    res.status
}

fn total(log: &Value) -> i64 {
    log["pagination"]["totalItems"].as_i64().unwrap_or_else(|| panic!("{log}"))
}

#[tokio::test]
async fn the_request_log_filters_by_key_duration_and_words() {
    let env = Env::new();
    let up = env
        .upstream(|request| {
            if String::from_utf8_lossy(&request.body).contains("turtle") {
                std::thread::sleep(std::time::Duration::from_millis(400));
            }
            chat_completion()
        })
        .await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Integration", &up, "sk-upstream").await;
    open_dashboard(&env);
    env.keep_request_details();
    let (id, key) = env.create_key("laptop").await;
    assert_eq!(say(&env, &key, MODEL, "a turtle crosses 100% of the road").await, 200);
    for text in ["under_score", "plain", "plain again"] {
        assert_eq!(say(&env, &env.api_key, MODEL, text).await, 200);
    }
    // Stored before the caller was: unknown, so neither a key nor "no key".
    env.repo
        .insert_request_detail("old-row", "openai", "gpt-5", "", "success", r#"{"apiKey":"sk-upstr***ream"}"#)
        .unwrap();

    let all = get(&env, "/api/usage/request-log").await;
    assert_eq!(total(&all), 5);
    assert_eq!(all["providers"], json!(["deepseek", "openai"]), "{all}");
    assert!(all["apiKeys"].as_array().unwrap().iter().any(|k| k["id"] == id.as_str() && k["name"] == "laptop"));
    let old = all["items"].as_array().unwrap().iter().find(|i| i["id"] == "old-row").unwrap();
    assert_eq!(old["keyName"], Value::Null);
    assert!(!all.to_string().contains(&key) && !all.to_string().contains(&env.api_key), "{all}");

    let mine = get(&env, &format!("/api/usage/request-log?apiKey={id}&pageSize=1")).await;
    assert_eq!((total(&mine), mine["items"][0]["keyName"].as_str()), (1, Some("laptop")), "{mine}");
    let none = get(&env, "/api/usage/request-log?apiKey=none").await;
    assert_eq!(total(&none), 0, "every new request had a key: {none}");

    let slow = get(&env, "/api/usage/request-log?minMs=300").await;
    assert_eq!((total(&slow), slow["items"][0]["keyName"].as_str()), (1, Some("laptop")), "{slow}");
    let slowest = get(&env, "/api/usage/request-log?sort=slowest").await;
    assert_eq!(slowest["items"][0]["keyName"], "laptop", "{slowest}");

    let text = get(&env, "/api/usage/request-log?q=ROAD+turtle").await;
    assert_eq!(total(&text), 1, "{text}");
    assert!(text["items"][0]["snippet"].as_str().unwrap().contains("turtle"), "{text}");
    for (query, hits) in [
        ("deepsek", 4),
        ("dpsk", 4),
        ("lapto+turtle", 1),
        ("turtel", 0),
        ("deepsek+zebra", 0),
        ("gpt4", 0),
        ("%25", 1),
        ("_", 1),
    ] {
        let found = get(&env, &format!("/api/usage/request-log?q={query}")).await;
        assert_eq!(total(&found), hits, "{query}: {found}");
    }
    let second = get(&env, "/api/usage/request-log?q=plain&pageSize=1&page=2").await;
    assert_eq!((total(&second), second["items"].as_array().unwrap().len()), (2, 1), "{second}");

    let timeline = get(&env, &format!("/api/usage/request-timeline?apiKey={id}")).await;
    assert_eq!(timeline["rows"].as_array().unwrap().len(), 1, "{timeline}");
    assert_eq!(timeline["rows"][0]["keyName"], "laptop");
    let timeline = get(&env, "/api/usage/request-timeline?minMs=300").await;
    assert_eq!(timeline["rows"].as_array().unwrap().len(), 1, "{timeline}");
    assert!(!timeline.to_string().contains(&key), "{timeline}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_request_becomes_one_finished_row_on_the_timeline() {
    let env = Env::new();
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    let up = env
        .upstream(move |_| {
            // `block_in_place`: the tasks queued behind this worker must move on while it waits.
            tokio::task::block_in_place(|| {
                let _ = gate.lock().unwrap().recv_timeout(std::time::Duration::from_secs(10));
            });
            chat_completion()
        })
        .await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Integration", &up, "sk-upstream").await;
    open_dashboard(&env);

    let watch = async {
        let mut seen = Value::Null;
        for _ in 0..200 {
            seen = get(&env, "/api/usage/request-timeline").await;
            if !seen["running"].as_array().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        release.send(()).unwrap();
        seen
    };
    let (status, during) = tokio::join!(chat(&env), watch);
    assert_eq!(status, 200);
    assert_eq!(during["running"][0]["status"], "running", "{during}");
    assert_eq!(during["running"][0]["model"], "deepseek-chat", "{during}");
    assert_eq!(during["rows"], json!([]), "{during}");

    let after = get(&env, "/api/usage/request-timeline").await;
    assert_eq!(after["running"], json!([]), "{after}");
    assert_eq!(after["rows"].as_array().unwrap().len(), 1, "{after}");
}
