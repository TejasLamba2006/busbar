//! Agentastic (Busbar `open-sse/executors/agentastic.js`): `POST /v1/responses` with the CLI's
//! identity headers. The request is shaped here; `OpenAiExecutor` sends it and translates the
//! answer back. Free-tier models refuse a request without a conversation and turn identifier.

use std::{borrow::Cow, sync::LazyLock, time::Duration};

use async_trait::async_trait;
use busbar_core::{ClientFormat, Result};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor, RetryPolicyOverride};

/// Fields `/v1/responses` accepts; every other one is dropped.
const ALLOWED: [&str; 17] = [
    "model", "input", "instructions", "tools", "tool_choice", "stream", "store", "reasoning",
    "include", "temperature", "top_p", "max_output_tokens", "parallel_tool_calls", "text",
    "metadata", "prompt_cache_key", "client_metadata",
];
const OWN_HEADERS: [&str; 10] = [
    "session-id", "thread-id", "x-client-request-id", "x-codex-window-id", "x-codex-turn-metadata",
    "x-codex-installation-id", "x-codex-exclude", "x-codex-exclude-stream-fields",
    "x-codex-beta-features", "originator",
];
const THROTTLE_RETRIES: u32 = 2;
const THROTTLE_DELAY: Duration = Duration::from_secs(2);

static INSTALLATION_ID: LazyLock<String> = LazyLock::new(|| uuid::Uuid::new_v4().to_string());

pub struct AgentasticExecutor;

#[async_trait]
impl Executor for AgentasticExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        let client_format = req.client_format;
        let session = session_uuid(&req);
        let turn = uuid::Uuid::new_v4().to_string();
        let chat = if client_format == ClientFormat::Claude {
            Cow::Owned(busbar_translator::claude::translate_claude_to_openai_request_for(
                &req.body,
                &req.provider,
                &req.model,
            ))
        } else {
            Cow::Borrowed(&req.body)
        };
        let effort = [chat.pointer("/reasoning/effort"), chat.get("reasoning_effort")]
            .into_iter()
            .filter_map(|value| value.and_then(Value::as_str))
            .map(str::trim)
            .find(|value| !value.is_empty())
            .map(str::to_owned);
        let mut body = crate::chat_request_to_responses(
            &crate::openai_response::normalize_responses_tool_history(&chat),
        );
        drop(chat);
        let metadata = turn_metadata(&session, &turn, &req.model, effort.as_deref()).to_string();
        shape_body(&mut body, &req.model, &session, &turn, &metadata, effort.as_deref());
        req.body = body;
        set_headers(&mut req, &session, &metadata);
        let own_tools = busbar_translator::shared::sanitize::own_schema_tools(&req.body);

        // A non-streaming client gets the upstream's stream folded into one answer.
        let fold = !req.stream;
        let timeout = crate::executors::provider_stall_timeout(&req)
            .min(crate::stall::responses_json_idle_timeout());
        if fold {
            req.client_format = ClientFormat::Responses;
            req.stream = true;
        }
        let response = send(req).await?;
        if fold {
            crate::providers::codex::fold_nonstream_response(response, client_format, &own_tools, timeout).await
        } else {
            Ok(response)
        }
    }
}

/// Busbar's retry table: 429 twice after 2 s, 502 and 503 twice after 1.5 s. An operator's own
/// retry policy replaces the 502/503 one.
async fn send(req: ExecRequest) -> Result<ExecResponse> {
    let configured = crate::retry::resolve_retry_policy();
    let policy = if configured == RetryPolicyOverride::default() {
        RetryPolicyOverride {
            attempts: 2,
            delay: Duration::from_millis(1500),
            ..configured
        }
    } else {
        configured
    };
    let mut retries = 0;
    loop {
        let response =
            crate::with_retry_policy(policy, OpenAiExecutor.execute(req.clone())).await?;
        if response.status != 429 || retries == THROTTLE_RETRIES {
            return Ok(response);
        }
        retries += 1;
        tokio::time::sleep(THROTTLE_DELAY).await;
    }
}

/// The API refuses a non-UUID conversation id: a client's session seed (else the connection) is
/// kept when it is one and hashed into one otherwise, so later turns share the prompt cache.
fn session_uuid(req: &ExecRequest) -> String {
    let from_body = ["prompt_cache_key", "session_id", "conversation_id"]
        .into_iter()
        .filter_map(|key| req.body.get(key).and_then(Value::as_str))
        .chain(req.body.pointer("/metadata/session_id").and_then(Value::as_str));
    let seed = std::iter::once(req.session_id.as_str())
        .chain(from_body)
        .chain([req.connection_id.as_str()])
        .find(|value| !value.is_empty());
    let Some(seed) = seed else {
        return uuid::Uuid::new_v4().to_string();
    };
    if seed.len() == 36
        && let Ok(id) = uuid::Uuid::parse_str(seed)
    {
        return id.to_string();
    }
    let hex = hex::encode(Sha256::digest(seed.as_bytes()));
    format!(
        "{}-{}-4{}-a{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

fn turn_metadata(session: &str, turn: &str, model: &str, effort: Option<&str>) -> Value {
    let mut metadata = json!({
        "installation_id": *INSTALLATION_ID,
        "session_id": session,
        "thread_id": session,
        "agent_name": "/root",
        "turn_id": turn,
        "window_id": format!("{session}:0"),
        "window_number": 0,
        "request_kind": "turn",
        "history_initialization": "new",
        "root_turn_id": turn,
        "thread_source": "user",
        "turn_trigger": "user",
        "turn_started_at_unix_ms": chrono::Utc::now().timestamp_millis(),
        "analytics_enabled": true,
        "model": model,
    });
    if let Some(effort) = effort {
        metadata["reasoning_effort"] = json!(effort);
    }
    metadata
}

fn shape_body(
    body: &mut Value,
    model: &str,
    session: &str,
    turn: &str,
    metadata: &str,
    effort: Option<&str>,
) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    object.retain(|key, _| ALLOWED.contains(&key.as_str()));
    object.insert("model".into(), json!(model));
    object.insert("stream".into(), json!(true));
    object.insert("store".into(), json!(false));
    // The Chat conversion renames "max" to "xhigh"; Agentastic takes the client's own level.
    if let Some(effort) = effort {
        let reasoning = object.entry("reasoning").or_insert_with(|| json!({}));
        if !reasoning.is_object() {
            *reasoning = json!({});
        }
        reasoning["effort"] = json!(effort);
    }
    if object
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        object.insert("prompt_cache_key".into(), json!(session));
    }
    let mut client_metadata = match object.remove("client_metadata") {
        Some(Value::Object(map)) => map,
        _ => Map::new(),
    };
    for (key, value) in [
        ("thread_id", session),
        ("session_id", session),
        ("turn_id", turn),
        ("root_turn_id", turn),
        ("x-codex-turn-metadata", metadata),
        ("x-codex-installation-id", INSTALLATION_ID.as_str()),
        ("originator", busbar_providers::agentastic::ORIGINATOR),
    ] {
        client_metadata.insert(key.into(), json!(value));
    }
    client_metadata.insert("x-codex-window-id".into(), json!(format!("{session}:0")));
    object.insert("client_metadata".into(), Value::Object(client_metadata));
}

/// `originator` and `User-Agent` come from the registry's static headers; the rest is per request.
fn set_headers(req: &mut ExecRequest, session: &str, metadata: &str) {
    let headers = &mut req.upstream.headers;
    headers.retain(|(name, _)| {
        !OWN_HEADERS.iter().any(|own| name.eq_ignore_ascii_case(own))
            && !name.eq_ignore_ascii_case("user-agent")
    });
    headers.extend(
        [
            ("originator", busbar_providers::agentastic::ORIGINATOR),
            ("User-Agent", busbar_providers::agentastic::USER_AGENT),
            ("session-id", session),
            ("thread-id", session),
            ("x-client-request-id", session),
            ("x-codex-turn-metadata", metadata),
            ("x-codex-installation-id", INSTALLATION_ID.as_str()),
            ("x-codex-exclude", "tools,usage.attribution"),
            (
                "x-codex-exclude-stream-fields",
                "delta.sequence_number,reasoning.added.encrypted_content",
            ),
            ("x-codex-beta-features", "remote_compaction_v2"),
        ]
        .map(|(name, value)| (name.to_owned(), value.to_owned())),
    );
    headers.push(("x-codex-window-id".to_owned(), format!("{session}:0")));
}
