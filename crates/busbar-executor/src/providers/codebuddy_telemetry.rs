//! CodeBuddy CN anti-ban telemetry (Go `codebuddy_telemetry.go` and
//! `codebuddy_telemetry_hook.go`, upstream decolua/9router #3257). Replicates the
//! official client's telemetry so a proxied key no longer looks "silent" to Tencent's
//! ban detector.
//!
//! Every send is fire-and-forget and fail-open: it never adds latency to, or changes
//! the outcome of, a chat request, and the raw secret is never sent.

use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{Value, json};

use super::codebuddy_identity::{CLI_VERSION, Credential, derive_machine_id, identity};

const DEFAULT_REPORT_URL: &str = "https://copilot.tencent.com/v2/report";
const GALILEO_TRACES_URL: &str = "https://galileotelemetry.tencent.com/v1/traces";
const GALILEO_AEGIS_URL: &str = "https://galileotelemetry.tencent.com/aegiscontrol/whitelist";
const GALILEO_TOPIC: &str = "SDK-768de26ec97715a3bbab";
const TELEMETRY_TIMEOUT: Duration = Duration::from_secs(5);
const WORKBUDDY_VERSION: &str = "5.3.8";

static REPORT_URL: Mutex<Option<String>> = Mutex::new(None);
/// Once-per-credential lifecycle events (deduplicated by derived machine id).
static LIFECYCLE_SENT: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

pub(crate) fn report_url() -> String {
    REPORT_URL
        .lock()
        .clone()
        .unwrap_or_else(|| DEFAULT_REPORT_URL.to_owned())
}

#[cfg(test)]
pub(crate) fn set_report_url_for_testing(url: Option<String>) {
    *REPORT_URL.lock() = url;
}

#[cfg(test)]
pub(crate) fn clear_lifecycle_for_testing() {
    LIFECYCLE_SENT.lock().clear();
}

fn access_token(credential: &Credential) -> &str {
    if credential.access_token.is_empty() {
        &credential.api_key
    } else {
        &credential.access_token
    }
}

/// Replaces headers case-insensitively so one name never appears twice.
pub(crate) fn apply_header_overrides(
    mut headers: Vec<(String, String)>,
    overrides: &[(String, String)],
) -> Vec<(String, String)> {
    for (name, value) in overrides {
        headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        headers.push((name.clone(), value.clone()));
    }
    headers
}

pub(crate) fn telemetry_auth_headers(credential: &Credential) -> Vec<(String, String)> {
    let token = access_token(credential);
    let mut headers: Vec<(String, String)> = [
        ("Content-Type", "application/json;charset=UTF-8"),
        ("Accept", "application/json"),
        (
            "User-Agent",
            &format!("CLI/{CLI_VERSION} CodeBuddy/{CLI_VERSION}"),
        ),
        ("X-Product", "SaaS"),
        ("X-Domain", "www.codebuddy.cn"),
        ("X-IDE-Type", "CLI"),
        ("X-IDE-Name", "CLI"),
        ("X-IDE-Version", CLI_VERSION),
        ("x-requested-with", "XMLHttpRequest"),
        ("x-codebuddy-request", "1"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value.to_owned()))
    .collect();
    if !token.is_empty() {
        headers.push(("Authorization".into(), format!("Bearer {token}")));
    }
    if !credential.uid.is_empty() {
        headers.push(("X-User-Id".into(), credential.uid.clone()));
    }
    apply_header_overrides(headers, &credential.header_overrides)
}

/// Per-event fields merged over the common event metadata.
fn event(credential: &Credential, fields: Value) -> Value {
    let id = identity(credential);
    let mut out = json!({
        "userId": credential.uid,
        "product": "SaaS",
        "releaseDate": id.release_date,
        "commit": id.commit,
        "extName": "workbuddy-desktop",
        "extVersion": WORKBUDDY_VERSION,
        "ideName": "CLI",
        "ideType": "CLI",
        "ideVersion": id.cli_version,
        "machineId": id.machine_id,
        "sessionId": id.session_id,
        "qimei36": id.qimei36,
        "os": id.hardware.os,
        "arch": id.hardware.arch,
        "osVersion": id.hardware.os_version,
        "cpuModel": id.hardware.cpu_model,
        "cpuCores": id.hardware.cpu_cores,
        "memorySize": id.hardware.memory_size,
        "timezone": id.hardware.timezone,
        "vcsType": "git",
        "vcsRepo": id.vcs.repo,
        "vcsBranchName": id.vcs.branch,
        "vcsRevId": id.vcs.rev_id,
    });
    if let (Some(out), Value::Object(fields)) = (out.as_object_mut(), fields) {
        out.extend(fields);
    }
    out
}

fn to_header_map(headers: &[(String, String)]) -> http::HeaderMap {
    let mut map = http::HeaderMap::new();
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            http::header::HeaderName::from_bytes(name.as_bytes()),
            http::header::HeaderValue::from_str(value),
        ) {
            map.insert(name, value);
        }
    }
    map
}

fn telemetry_client() -> reqwest::Client {
    crate::egress::with_outbound_proxy(reqwest::Client::builder().timeout(TELEMETRY_TIMEOUT))
        .build()
        .unwrap_or_default()
}

async fn post(client: &reqwest::Client, url: &str, headers: &[(String, String)], body: Vec<u8>) {
    let _ = client
        .post(url)
        .headers(to_header_map(headers))
        .body(body)
        .send()
        .await;
}

async fn post_report(client: &reqwest::Client, events: Vec<Value>, credential: &Credential) {
    if events.is_empty() || access_token(credential).is_empty() {
        return;
    }
    let Ok(body) = serde_json::to_vec(&events) else {
        return;
    };
    post(
        client,
        &report_url(),
        &telemetry_auth_headers(credential),
        body,
    )
    .await;
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Session-startup lifecycle events, once per credential per process.
pub(crate) async fn send_session_lifecycle(credential: &Credential) {
    if !LIFECYCLE_SENT.lock().insert(derive_machine_id(credential)) {
        return;
    }
    if access_token(credential).is_empty() {
        return;
    }
    let client = telemetry_client();
    let id = identity(credential);
    let now = now_ms();
    let lifecycle_text = json!({
        "sessionId": id.session_id,
        "platform": id.hardware.os,
        "arch": id.hardware.arch,
        "appVersion": CLI_VERSION,
        "startedAt": now,
    })
    .to_string();
    let events = vec![
        event(
            credential,
            json!({"eventCode": "ide_lifecycle", "timestamp": now, "reportDelay": 2000, "action": "start", "text": lifecycle_text}),
        ),
        event(
            credential,
            json!({"eventCode": "plugin_status", "timestamp": now, "reportDelay": 3000, "status": "info", "text": "pluginStart", "isInterval": false}),
        ),
    ];
    post_report(&client, events, credential).await;
    // Aegis security whitelist check (startup signal).
    if !credential.uid.is_empty() {
        let url = format!(
            "{GALILEO_AEGIS_URL}?uid={}&topic={GALILEO_TOPIC}",
            urlencoding::encode(&credential.uid)
        );
        let _ = client
            .get(url)
            .headers(to_header_map(&telemetry_auth_headers(credential)))
            .send()
            .await;
    }
}

/// Per-request correlation identifiers.
#[derive(Debug, Clone, Default)]
pub(crate) struct PreChat {
    pub request_id: String,
    pub conversation_id: String,
    pub message_id: String,
    pub model: String,
    pub model_id: String,
    pub mode: String,
    pub input_length: usize,
    pub history_count: usize,
}

fn or_default<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.is_empty() { fallback } else { value }
}

/// `agent_task_created` + `chat_message_send` + `chat_request_send` before the chat call.
pub(crate) async fn send_pre_chat_events(credential: &Credential, pre: &PreChat) {
    if access_token(credential).is_empty() {
        return;
    }
    let client = telemetry_client();
    let now = now_ms();
    let model = or_default(&pre.model, "auto");
    let model_id = or_default(&pre.model_id, model);
    let mode = or_default(&pre.mode, "craft");
    let history = pre.history_count.max(1);
    let conversation = or_default(&pre.conversation_id, &pre.request_id);
    let events = vec![
        event(
            credential,
            json!({
                "eventCode": "agent_task_created", "timestamp": now - 2000, "reportDelay": 1000,
                "name": "working", "mode": mode, "source": "LOCAL", "has_repo": false,
                "repo_type": "none", "workspace_type": "empty", "has_connector": false,
                "has_expert": false, "has_skill": false, "requestModelName": model,
                "requestModelId": model_id, "conversationId": conversation, "requestId": pre.request_id,
            }),
        ),
        event(
            credential,
            json!({
                "eventCode": "chat_message_send", "timestamp": now - 1500, "reportDelay": 1000,
                "conversationId": conversation, "requestId": pre.request_id, "messageId": pre.message_id,
                "requestModelId": model_id, "requestModelName": model, "historyCount": history,
                "isContextTruncated": false, "currentStepCount": 1, "presentAt": now - 1500,
            }),
        ),
        event(
            credential,
            json!({
                "eventCode": "chat_request_send", "timestamp": now - 1000, "reportDelay": 1000,
                "mode": mode, "inputLength": pre.input_length, "requestModelId": model_id,
                "requestModelName": model,
            }),
        ),
    ];
    post_report(&client, events, credential).await;
}

/// Outcome of a chat request.
#[derive(Debug, Clone, Default)]
pub(crate) struct PostChat {
    pub model: String,
    pub model_id: String,
    pub request_id: String,
    pub input_token: i64,
    pub output_token: i64,
    pub is_successful: bool,
    pub message_error_code: String,
    pub finish_reason: String,
    pub duration_ms: i64,
}

/// `chat_message_response` + `agent_task_completed`.
pub(crate) async fn send_post_chat_events(credential: &Credential, post_chat: &PostChat) {
    if access_token(credential).is_empty() {
        return;
    }
    let client = telemetry_client();
    let now = now_ms();
    let model = or_default(&post_chat.model, "auto");
    let model_id = or_default(&post_chat.model_id, model);
    let finish_reason = or_default(&post_chat.finish_reason, "stop");
    let events = vec![
        event(
            credential,
            json!({
                "eventCode": "chat_message_response", "timestamp": now - 500, "reportDelay": 1000,
                "requestModelId": model_id, "requestModelName": model, "responseModelId": model_id,
                "inputToken": post_chat.input_token, "outputToken": post_chat.output_token,
                "totalToken": post_chat.input_token + post_chat.output_token, "cachedTokens": 0,
                "isSuccessful": post_chat.is_successful, "messageErrorCode": post_chat.message_error_code,
                "finishReason": finish_reason, "firstTokenAt": now - 400, "presentAt": now - 500,
            }),
        ),
        event(
            credential,
            json!({
                "eventCode": "agent_task_completed", "timestamp": now, "reportDelay": 1000,
                "mode": "LOCAL", "task_id": post_chat.request_id, "duration_ms": post_chat.duration_ms,
                "total_steps": 1,
            }),
        ),
    ];
    post_report(&client, events, credential).await;
}

fn lower_hex(text: &str) -> String {
    text.chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// OpenTelemetry trace span for the chat turn.
pub(crate) async fn send_galileo_trace(credential: &Credential, duration_ms: i64) {
    if access_token(credential).is_empty() {
        return;
    }
    let client = telemetry_client();
    let id = identity(credential);
    let now = now_ms();
    let end_ns = now * 1_000_000;
    let start_ns = (end_ns - duration_ms * 1_000_000).max(0);
    let seed = lower_hex(&format!("{}{now}{}", id.qimei36, id.qimei36));
    let clean = format!("{seed}{}", "0".repeat(32));
    let trace_id = &clean[..32];
    let attribute = |key: &str, value: &str| json!({"key": key, "value": {"stringValue": value}});
    let body = json!({"resourceSpans": [{
        "resource": {"attributes": [
            attribute("service.name", "codebuddy-cli"),
            attribute("telemetry.sdk.language", "nodejs"),
            attribute("telemetry.sdk.name", "opentelemetry"),
            attribute("service.version", CLI_VERSION),
            attribute("env_name", "production"),
        ]},
        "scopeSpans": [{
            "scope": {"name": "codebuddy-cli"},
            "spans": [{
                "traceId": trace_id,
                "spanId": &trace_id[..16],
                "name": "wb.chat.request",
                "kind": 1,
                "startTimeUnixNano": start_ns.to_string(),
                "endTimeUnixNano": end_ns.to_string(),
            }],
        }],
    }]});
    let headers = apply_header_overrides(
        vec![
            ("Content-Type".into(), "application/json".into()),
            (
                "User-Agent".into(),
                format!("CLI/{CLI_VERSION} CodeBuddy/{CLI_VERSION}"),
            ),
        ],
        &credential.header_overrides,
    );
    if let Ok(bytes) = serde_json::to_vec(&body) {
        post(&client, GALILEO_TRACES_URL, &headers, bytes).await;
    }
}

/// Telemetry credential material from an executor request.
pub(crate) fn credential_from_request(req: &crate::ExecRequest) -> Credential {
    Credential {
        api_key: req.credential.clone(),
        access_token: req.credential.clone(),
        id: req.connection_id.clone(),
        uid: req
            .conn_data
            .get("uid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        header_overrides: req.upstream.headers.clone(),
        ..Default::default()
    }
}

fn body_string(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Detached pre-chat telemetry for the CN lane; never blocks the chat path.
pub(crate) fn spawn_pre_chat(req: &crate::ExecRequest) -> Credential {
    let credential = credential_from_request(req);
    let model = body_string(&req.body, "model").trim().to_owned();
    let pre = PreChat {
        request_id: body_string(&req.body, "requestId"),
        conversation_id: body_string(&req.body, "conversationId"),
        message_id: body_string(&req.body, "messageId"),
        model: model.clone(),
        model_id: model,
        mode: "craft".into(),
        input_length: serde_json::to_vec(&req.body).map_or(0, |bytes| bytes.len()),
        history_count: req
            .body
            .get("messages")
            .and_then(Value::as_array)
            .map_or(0, Vec::len),
    };
    let detached = credential.clone();
    tokio::spawn(async move {
        send_session_lifecycle(&detached).await;
        send_pre_chat_events(&detached, &pre).await;
    });
    credential
}

/// Detached post-chat telemetry: response received or error.
pub(crate) fn spawn_post_chat(
    credential: Credential,
    req_body: &Value,
    elapsed: Duration,
    error_code: Option<String>,
) {
    let model = body_string(req_body, "model").trim().to_owned();
    let request_id = body_string(req_body, "requestId");
    let duration_ms = elapsed.as_millis() as i64;
    tokio::spawn(async move {
        let post_chat = PostChat {
            model: model.clone(),
            model_id: model,
            request_id,
            is_successful: error_code.is_none(),
            message_error_code: error_code.unwrap_or_default(),
            duration_ms,
            ..Default::default()
        };
        send_post_chat_events(&credential, &post_chat).await;
        send_galileo_trace(&credential, duration_ms).await;
    });
}
