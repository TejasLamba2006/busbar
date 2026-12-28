//! Helpers shared by the ports: the Go suite's per-file helpers that more than one file uses.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, Ordering};

use crate::common::*;
use busbar_server::try_build_router;
use serde_json::{Value, json};

/// A process-unique suffix for provider/model ids registered in process-wide registries.
pub fn unique(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!("{prefix}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Go `addAnthropicConnection`: a `claude` account whose edge relay is the fake upstream.
pub fn anthropic_connection(env: &Env, id: &str, up: &Upstream) {
    env.add_connection_data(
        id,
        "claude",
        "Anthropic Relay",
        json!({
            "apiKey": "sk-upstream",
            "baseUrl": "https://api.anthropic.com/v1/messages",
            "allowPrivateNetworking": true,
            "providerSpecificData": {"vercelRelayUrl": up.url},
        }),
    );
}

pub const CLAUDE_MESSAGES_JSON: &str = r#"{
  "id": "msg_integration",
  "type": "message",
  "role": "assistant",
  "model": "claude-sonnet-4-5",
  "content": [{"type": "text", "text": "upstream reply"}],
  "stop_reason": "end_turn",
  "stop_sequence": null,
  "usage": {"input_tokens": 11, "output_tokens": 7}
}"#;

pub fn claude_messages_reply() -> Reply {
    Reply::json(200, CLAUDE_MESSAGES_JSON)
}

/// `content` of every `role:"tool"` message of an OpenAI-shaped body.
pub fn tool_contents(body: &[u8]) -> Vec<String> {
    let decoded: Value = serde_json::from_slice(body).expect("upstream body is JSON");
    decoded["messages"]
        .as_array()
        .map(|messages| {
            messages
                .iter()
                .filter(|m| m["role"] == "tool")
                .map(|m| m["content"].as_str().unwrap_or_default().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The production router on a real loopback listener, for tests that need a client to hang up.
pub async fn serve_live(env: &Env) -> (String, tokio::task::JoinHandle<()>) {
    let app = try_build_router(env.state.clone()).expect("router");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind gateway");
    let url = format!("http://{}", listener.local_addr().expect("gateway addr"));
    let task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            axum::ServiceExt::<axum::extract::Request>::into_make_service_with_connect_info::<
                std::net::SocketAddr,
            >(app),
        )
        .await;
    });
    (url, task)
}

/// Runs one raw SQL statement against the environment's database.
pub fn sql_exec(env: &Env, sql: &str, params: &[&dyn rusqlite::ToSql]) {
    env.db
        .with(|connection| {
            connection
                .execute(sql, params)
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("raw sql");
}

/// First column of the first row of `sql`.
pub fn sql_scalar<T: rusqlite::types::FromSql>(env: &Env, sql: &str) -> T {
    env.db
        .with(|connection| {
            connection
                .query_row(sql, [], |row| row.get::<_, T>(0))
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("raw query")
}

/// A custom provider node plus one API-key connection carrying its prefix (Go `seed*Node`).
pub fn prefixed_node(env: &Env, up: &Upstream, node: &str, conn: &str, prefix: &str, label: &str) {
    env.add_node(
        node,
        "openai-compatible",
        label,
        json!({"prefix": prefix, "apiType": "openai-compatible"}),
    );
    env.add_connection_data(
        conn,
        node,
        label,
        json!({
            "apiKey": format!("sk-{prefix}"),
            "baseUrl": up.chat_url(),
            "providerSpecificData": {"prefix": prefix},
        }),
    );
}

/// Declares one custom model, the `customModels` row the dashboard writes.
pub fn custom_model(env: &Env, node: &str, id: &str, extra: Value) {
    let mut row = json!({"providerAlias": node, "id": id, "type": "llm"});
    row.as_object_mut()
        .expect("row")
        .extend(extra.as_object().cloned().unwrap_or_default());
    env.repo
        .set_kv("customModels", &format!("{node}|{id}|llm"), &row.to_string())
        .expect("declare custom model");
}

/// A one-tool OpenAI request body.
pub fn probe_tool() -> Value {
    json!({
        "type": "function",
        "function": {"name": "probe", "parameters": {"type": "object"}},
    })
}

/// Installs the dashboard console-log layer as this process's tracing subscriber, once.
pub fn console_log() -> busbar_api::system::ConsoleLog {
    use tracing_subscriber::prelude::*;
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    let log = busbar_api::system::install_console_log();
    INSTALLED.call_once(|| {
        let _ = tracing_subscriber::registry().with(log.layer()).try_init();
    });
    log
}
