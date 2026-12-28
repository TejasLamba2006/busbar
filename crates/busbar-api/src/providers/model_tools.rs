//! Busbar's model tooling routes: the NDJSON batch model test (`models/test-batch`), capability
//! evidence (`models/capabilities`), the connection group test (`providers/test-batch`) and
//! `models/availability`.

use std::{
    collections::{BTreeSet, HashSet},
    convert::Infallible,
    sync::{LazyLock, Mutex, PoisonError},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{Query, State, rejection::JsonRejection},
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use busbar_db::repo::{CapabilityEvidence, ProviderConnection};
use busbar_providers::registry::{Category, get_metadata, provider_alias, resolve_alias};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tower::ServiceExt;

use super::capability_probe::{self as capability, CAPABILITIES, Evidence, PROBE_VERSION};
use crate::ApiState;

const AUTO_HIDE: [&str; 9] = [
    "hard_model_failure",
    "rate_limited",
    "timeout",
    "quota",
    "auth_or_account",
    "transient_provider",
    "content_filtered",
    "skipped",
    "inconclusive",
];
const PROBE_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/models/test-batch", post(test_batch))
        .route("/api/models/capabilities", get(capabilities))
        .route("/api/models/availability", get(availability))
        .route("/api/providers/test-batch", post(test_connections))
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

fn internal(err: impl std::fmt::Display) -> Response {
    error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
}

/// Every key a provider's model visibility and custom rows may be filed under.
fn provider_keys(state: &ApiState, provider: &str) -> Result<BTreeSet<String>, busbar_db::Error> {
    let canonical = resolve_alias(provider);
    let mut keys: BTreeSet<String> = [provider, canonical, provider_alias(canonical)]
        .map(str::to_owned)
        .into();
    for (node, prefix) in state.repo.get_provider_node_prefix_map()? {
        if keys.contains(&node) || keys.contains(&prefix) {
            keys.insert(node);
            keys.insert(prefix);
        }
    }
    Ok(keys)
}

/// The key the dashboard's model list files a hidden model under: the node id, else the alias.
fn hide_key(state: &ApiState, provider: &str) -> String {
    let node = state.repo.get_provider_node_prefix_map().ok().and_then(|map| {
        map.into_iter()
            .find(|(node, prefix)| node == provider || prefix == provider)
            .map(|(node, _)| node)
    });
    node.unwrap_or_else(|| provider_alias(resolve_alias(provider)).to_owned())
}

fn disabled_list(state: &ApiState, key: &str) -> Vec<String> {
    state
        .repo
        .get_kv("disabledModels", key)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// Appends `model` to the provider's hidden list, with the side effects of the dashboard's toggle.
fn hide(state: &ApiState, key: &str, model: &str) -> bool {
    let previous = disabled_list(state, key);
    if previous.iter().any(|seen| seen == model) {
        return true;
    }
    let mut next = previous.clone();
    next.push(model.to_owned());
    if state
        .repo
        .set_kv("disabledModels", key, &json!(next).to_string())
        .is_err()
    {
        return false;
    }
    crate::admin::model_health::record_disabled_models(
        &state.repo,
        key,
        &previous,
        &next.into_iter().collect(),
    );
    crate::admin::combos_extra::reconcile_best_effort(state, "models disabled");
    true
}

/// The connection a run names: `None` for a no-auth provider's public lane.
fn run_connection(
    state: &ApiState,
    provider: &str,
    connection_id: &str,
) -> Result<Option<ProviderConnection>, Response> {
    if connection_id == "noauth" && busbar_providers::aliases::is_no_auth_provider(provider) {
        return Ok(None);
    }
    match state.repo.get_provider_connection_by_id(connection_id) {
        Ok(Some(connection))
            if connection.is_active == 1
                && resolve_alias(&connection.provider) == resolve_alias(provider) =>
        {
            Ok(Some(connection))
        }
        Ok(_) => Err(error(
            StatusCode::BAD_REQUEST,
            "Selected connection does not match provider",
        )),
        Err(err) => Err(internal(err)),
    }
}

// ---- one probe ----

struct Probe {
    classification: &'static str,
    ok: bool,
    status: Option<u16>,
    latency_ms: u64,
    retry_after_ms: u64,
    message: String,
    evidence: Option<Evidence>,
}

static MODEL_FAILURE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)(?:model|deployment).{0,80}(?:not found|does not exist|unknown|unsupported|invalid)|(?:not found|unknown|unsupported|invalid).{0,80}(?:model|deployment)").expect("regex")
});
static RATE_LIMIT: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)rate.?limit|too many requests").expect("regex"));
static QUOTA: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)quota|credits?|balance|billing|spending|payment required")
        .expect("regex")
});
static AUTH: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)invalid|expired|revoked|unauthorized|authentication|account (?:disabled|suspended|blocked)").expect("regex")
});
static CONTENT: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)content.?filter|safety policy|blocked by policy|moderation")
        .expect("regex")
});
static BOT_BLOCK: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)cloudflare|captcha|bot detection|access denied").expect("regex")
});
static BEARER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)Bearer\s+[^\s,;]+").expect("regex"));

/// Busbar `classifyProbeResult` for a failure.
fn classify(status: u16, message: &str) -> &'static str {
    if CONTENT.is_match(message) {
        "content_filtered"
    } else if status == 429 || RATE_LIMIT.is_match(message) {
        "rate_limited"
    } else if status == 402 || QUOTA.is_match(message) {
        "quota"
    } else if matches!(status, 400 | 404 | 406) && MODEL_FAILURE.is_match(message) {
        "hard_model_failure"
    } else if matches!(status, 401 | 403) || AUTH.is_match(message) {
        "auth_or_account"
    } else if BOT_BLOCK.is_match(message) {
        "inconclusive"
    } else if matches!(status, 408 | 425) || status >= 500 {
        "transient_provider"
    } else {
        "inconclusive"
    }
}

fn sanitize(message: &str, secrets: &[String]) -> String {
    let mut safe = BEARER.replace_all(message, "Bearer [REDACTED]").into_owned();
    for secret in secrets {
        safe = safe.replace(secret, "[REDACTED]");
    }
    safe.replace(['\r', '\n'], " ").chars().take(500).collect()
}

fn secrets_of(connection: Option<&ProviderConnection>) -> Vec<String> {
    let data: Map<String, Value> = connection
        .and_then(|c| serde_json::from_str(&c.data).ok())
        .unwrap_or_default();
    ["apiKey", "accessToken", "refreshToken"]
        .iter()
        .filter_map(|key| data.get(*key).and_then(Value::as_str))
        .filter(|secret| secret.len() >= 4)
        .map(str::to_owned)
        .collect()
}

/// One chat request through the gateway, pinned to `connection_id`, run as a probe.
async fn probe(
    state: &ApiState,
    model: &str,
    connection_id: &str,
    mut body: Value,
    secrets: &[String],
) -> Probe {
    let started = Instant::now();
    body["model"] = json!(model);
    let mut result = Probe {
        classification: "inconclusive",
        ok: false,
        status: None,
        latency_ms: 0,
        retry_after_ms: 0,
        message: String::new(),
        evidence: None,
    };
    let request = Request::builder()
        .method("POST")
        .uri("/chat/completions")
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-connection-id", connection_id)
        .body(Body::from(body.to_string()));
    let Ok(request) = request else {
        result.message = "failed to build probe".into();
        return result;
    };
    let app = busbar_chat::routes().with_state(state.chat.clone());
    let response = tokio::time::timeout(PROBE_TIMEOUT, async {
        let response = busbar_chat::probe::scope(app.oneshot(request)).await.ok()?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok());
        let bytes = to_bytes(response.into_body(), 8 << 20).await.ok()?;
        Some((status, retry_after, bytes))
    })
    .await;
    result.latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (status, retry_after, bytes) = match response {
        Ok(Some(response)) => response,
        Ok(None) => {
            result.classification = "transient_provider";
            result.message = "probe response could not be read".into();
            return result;
        }
        Err(_) => {
            result.classification = "timeout";
            result.message = "probe timed out".into();
            return result;
        }
    };
    result.status = Some(status);
    result.retry_after_ms = retry_after.unwrap_or(0).saturating_mul(1000);
    let raw = busbar_translator::shared::response_content::unwrap_cline_envelope(&bytes);
    let payload: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
    let upstream_error = payload.get("error").filter(|e| !e.is_null()).map(|e| {
        e.get("message")
            .and_then(Value::as_str)
            .or_else(|| e.as_str())
            .map_or_else(|| e.to_string(), str::to_owned)
    });
    if status != 200 || upstream_error.is_some() {
        let message = upstream_error
            .unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned());
        result.message = sanitize(&message, secrets);
        result.classification = classify(status, &result.message);
        return result;
    }
    let evidence = Evidence::read(&payload);
    // Length-capped with hidden reasoning tokens still means the model answered.
    let hidden_reasoning = evidence.finish_reason == "length"
        && evidence.usage["completion_tokens"].as_i64().unwrap_or(0) > 0;
    let answered = !evidence.text.trim().is_empty()
        || !evidence.tool_calls.is_empty()
        || !evidence.reasoning.is_empty()
        || hidden_reasoning;
    result.classification = if evidence.finish_reason == "content_filter" {
        "content_filtered"
    } else if answered {
        "healthy"
    } else {
        result.message = "Provider returned no completion evidence".into();
        "inconclusive"
    };
    result.ok = result.classification == "healthy";
    result.evidence = Some(evidence);
    result
}

/// Probes each capability; a transient failure ends the group without spending more requests.
async fn probe_capabilities(
    state: &ApiState,
    provider: &str,
    model: &str,
    connection_id: &str,
    secrets: &[String],
) -> Vec<CapabilityEvidence> {
    let nonce = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let checked_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let full = format!("{provider}/{model}");
    let mut rows = Vec::with_capacity(CAPABILITIES.len());
    let mut stopped = false;
    for name in CAPABILITIES {
        let mut row = CapabilityEvidence {
            provider: provider.to_owned(),
            model: model.to_owned(),
            connection_id: connection_id.to_owned(),
            capability: name.to_owned(),
            outcome: "transient_failure".into(),
            checked_at: checked_at.clone(),
            latency_ms: None,
            status: None,
            evidence: json!({"summary": "Not attempted after transient failure"}),
            probe_version: PROBE_VERSION,
        };
        if !stopped {
            let result = probe(
                state,
                &full,
                connection_id,
                capability::probe_body(name, &nonce),
                secrets,
            )
            .await;
            let proven = result.ok
                && result
                    .evidence
                    .as_ref()
                    .is_some_and(|e| capability::verified(name, e, &nonce));
            let outcome =
                capability::outcome(result.classification, result.status, &result.message, proven);
            row.outcome = outcome.into();
            row.latency_ms = i64::try_from(result.latency_ms).ok();
            row.status = result.status.map(i64::from);
            row.evidence = if proven {
                json!({"summary": format!("verified {name}")})
            } else if result.message.is_empty() {
                json!({})
            } else {
                json!({"summary": result.message.chars().take(300).collect::<String>()})
            };
            stopped = outcome == "transient_failure";
        }
        rows.push(row);
    }
    rows
}

// ---- POST /api/models/test-batch ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BatchRequest {
    provider_id: String,
    connection_id: String,
    model_ids: Vec<String>,
    cooldown_ms: Option<i64>,
    #[serde(default)]
    verify_capabilities: bool,
    #[serde(default)]
    auto_hide_hard_failures: bool,
    auto_hide_classifications: Option<Vec<String>>,
}

/// One run per `provider:connection`; the slot frees when the response stream is dropped.
static RUNNING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

struct RunSlot(String);

impl RunSlot {
    fn claim(key: String) -> Option<Self> {
        let claimed = RUNNING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone());
        claimed.then_some(Self(key))
    }
}

impl Drop for RunSlot {
    fn drop(&mut self) {
        RUNNING
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.0);
    }
}

fn check(request: &BatchRequest) -> Result<(), &'static str> {
    if request.provider_id.trim().is_empty() || request.provider_id.len() > 256 {
        return Err("Invalid providerId");
    }
    if request.connection_id.trim().is_empty() || request.connection_id.len() > 128 {
        return Err("Invalid connectionId");
    }
    if request.model_ids.is_empty()
        || request.model_ids.len() > 1000
        || request.model_ids.iter().any(|id| id.trim().is_empty() || id.len() > 512)
    {
        return Err("Invalid modelIds");
    }
    if !(0..=60_000).contains(&request.cooldown_ms.unwrap_or(5000)) {
        return Err("Invalid cooldownMs");
    }
    if request
        .auto_hide_classifications
        .iter()
        .flatten()
        .any(|c| !AUTO_HIDE.contains(&c.as_str()))
    {
        return Err("Invalid autoHideClassifications");
    }
    Ok(())
}

/// The requested ids that are visible chat models, in request order, once each.
fn testable_models(
    state: &ApiState,
    provider: &str,
    requested: &[String],
) -> Result<Vec<String>, busbar_db::Error> {
    let keys = provider_keys(state, provider)?;
    let hidden: HashSet<String> = keys.iter().flat_map(|key| disabled_list(state, key)).collect();
    let non_chat: HashSet<String> = state
        .repo
        .get_custom_models()?
        .into_iter()
        .filter(|m| keys.contains(&m.provider_alias) && !is_chat_type(&m.model_type))
        .map(|m| m.id)
        .collect();
    let canonical = resolve_alias(provider);
    let mut seen = HashSet::new();
    Ok(requested
        .iter()
        .map(|id| id.trim())
        .filter(|id| {
            !hidden.contains(*id)
                && !non_chat.contains(*id)
                && busbar_providers::models::provider_model_kind(canonical, id)
                    .is_none_or(|kind| kind == "llm")
                && seen.insert(*id)
        })
        .map(str::to_owned)
        .collect())
}

fn is_chat_type(kind: &str) -> bool {
    matches!(kind, "" | "llm" | "chat" | "completion")
}

fn ndjson(value: &Value) -> Result<Bytes, Infallible> {
    let mut line = value.to_string();
    line.push('\n');
    Ok(Bytes::from(line))
}

async fn test_batch(
    State(state): State<ApiState>,
    body: Result<Json<BatchRequest>, JsonRejection>,
) -> Response {
    // Requiring a JSON content type keeps a cross-site form from starting a run.
    let Ok(Json(request)) = body else {
        return error(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    if let Err(message) = check(&request) {
        return error(StatusCode::BAD_REQUEST, message);
    }
    let provider = request.provider_id.trim().to_owned();
    let connection_id = request.connection_id.trim().to_owned();
    let connection = match run_connection(&state, &provider, &connection_id) {
        Ok(connection) => connection,
        Err(response) => return response,
    };
    let Some(slot) = RunSlot::claim(format!("{provider}:{connection_id}")) else {
        return error(
            StatusCode::CONFLICT,
            "A model test is already active for this connection",
        );
    };
    let models = match testable_models(&state, &provider, &request.model_ids) {
        Ok(models) => models,
        Err(err) => return internal(err),
    };
    if models.is_empty() {
        return error(StatusCode::BAD_REQUEST, "No visible models to test");
    }
    let auto_hide = request.auto_hide_classifications.clone().unwrap_or_else(|| {
        if request.auto_hide_hard_failures {
            vec!["hard_model_failure".into()]
        } else {
            Vec::new()
        }
    });
    let cooldown = u64::try_from(request.cooldown_ms.unwrap_or(5000)).unwrap_or(5000);
    let skipped = request.model_ids.len() - models.len();
    let verify = request.verify_capabilities && connection.is_some();
    let secrets = secrets_of(connection.as_ref());

    // Everything runs inside the stream, so a client that goes away drops the in-flight probe.
    let stream = async_stream::stream! {
        let slot = slot;
        let total = models.len();
        let key = hide_key(&state, &provider);
        yield ndjson(&json!({"type":"start","total":total,"skippedHidden":skipped}));
        let mut rate_limits = 0;
        let mut done = 0;
        let mut stop_reason = Value::Null;
        for (index, model) in models.iter().enumerate() {
            let mut body = json!({"max_tokens":1024,"stream":false});
            body["messages"] = json!([{"role":"user","content":"Reply with exactly OK."}]);
            let result = probe(&state, &format!("{provider}/{model}"), &connection_id, body, &secrets).await;
            let mut line = json!({
                "modelId": model,
                "kind": "llm",
                "classification": result.classification,
                "ok": result.ok,
                "status": result.status,
                "latencyMs": result.latency_ms,
                "retryAfterMs": result.retry_after_ms,
                "message": result.message,
            });
            if verify && result.ok {
                let rows = probe_capabilities(&state, &provider, model, &connection_id, &secrets).await;
                if let Err(err) = state.repo.upsert_capability_evidence(&rows) {
                    yield ndjson(&json!({"type":"error","error":err.to_string()}));
                    return;
                }
                line["capabilities"] = json!(rows);
            }
            let attempted = auto_hide.iter().any(|c| c == result.classification);
            let hidden = attempted && hide(&state, &key, model);
            done = index + 1;
            yield ndjson(&json!({
                "type":"result","index":index,"done":done,"total":total,"result":line,
                "hideAttempted":attempted,"hidden":hidden,"hideFailed":attempted && !hidden,
            }));
            rate_limits = if result.classification == "rate_limited" { rate_limits + 1 } else { 0 };
            if rate_limits >= 3 {
                stop_reason = json!("rate_limited");
                break;
            }
            if done < total {
                let delay = cooldown.max(result.retry_after_ms);
                yield ndjson(&json!({"type":"wait","delayMs":delay,"model":model,"done":done,"total":total}));
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
        drop(slot);
        yield ndjson(&json!({"type":"done","stopReason":stop_reason,"done":done,"total":total}));
    };
    (
        [
            (header::CONTENT_TYPE, "application/x-ndjson"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Body::from_stream(stream),
    )
        .into_response()
}

// ---- GET /api/models/capabilities ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CapabilityQuery {
    #[serde(default)]
    provider: String,
    #[serde(default)]
    connection_id: String,
}

async fn capabilities(
    State(state): State<ApiState>,
    Query(query): Query<CapabilityQuery>,
) -> Response {
    let provider = query.provider.trim();
    let connection_id = query.connection_id.trim();
    if provider.is_empty() || connection_id.is_empty() || provider.len() > 256 || connection_id.len() > 512
    {
        return error(StatusCode::BAD_REQUEST, "Invalid provider or connectionId");
    }
    if let Err(response) = run_connection(&state, provider, connection_id) {
        return response;
    }
    let (evidence, keys, custom) = match (
        state.repo.capability_evidence(provider, connection_id),
        provider_keys(&state, provider),
        state.repo.get_custom_models(),
    ) {
        (Ok(evidence), Ok(keys), Ok(custom)) => (evidence, keys, custom),
        (Err(err), ..) | (_, Err(err), _) | (.., Err(err)) => return internal(err),
    };
    let canonical = resolve_alias(provider);
    let custom: Vec<_> = custom
        .into_iter()
        .filter(|m| keys.contains(&m.provider_alias) && is_chat_type(&m.model_type))
        .collect();
    let ids: BTreeSet<&str> = busbar_providers::models::provider_models_for(canonical)
        .unwrap_or_default()
        .iter()
        .map(String::as_str)
        .chain(evidence.iter().map(|row| row.model.as_str()))
        .chain(custom.iter().map(|m| m.id.as_str()))
        .collect();
    let models: Map<String, Value> = ids
        .into_iter()
        .map(|id| {
            let builtin = busbar_providers::caps::get_capabilities_for_model(canonical, id);
            let reported = busbar_providers::catalog::get_catalog_modalities(canonical, id);
            let user = custom.iter().find(|m| m.id == id).and_then(|m| m.caps.as_ref());
            let provenance: Map<String, Value> = CAPABILITIES
                .iter()
                .map(|&name| {
                    let row = evidence.iter().find(|r| r.model == id && r.capability == name);
                    let verified = row.map(|r| {
                        json!({
                            "outcome": r.outcome,
                            "checkedAt": r.checked_at,
                            "connectionId": r.connection_id,
                            "probeVersion": r.probe_version,
                            "stale": r.probe_version != PROBE_VERSION,
                        })
                    });
                    let builtin = match name {
                        "vision" => Some(builtin.vision),
                        "tools" => Some(builtin.tools),
                        "reasoning" => Some(builtin.reasoning),
                        _ => None,
                    };
                    let reported = reported.filter(|_| name == "vision").map(|m| m.vision);
                    let user = user.and_then(|caps| caps.get(name)).copied();
                    (
                        name.to_owned(),
                        json!({"verified": verified, "reported": reported, "builtin": builtin, "user": user}),
                    )
                })
                .collect();
            (id.to_owned(), Value::Object(provenance))
        })
        .collect();
    Json(json!({
        "provider": provider,
        "connectionId": connection_id,
        "probeVersion": PROBE_VERSION,
        "models": models,
    }))
    .into_response()
}

// ---- GET /api/models/availability ----

async fn availability(State(state): State<ApiState>) -> Response {
    let connections = match state.repo.get_provider_connections("", false) {
        Ok(connections) => connections,
        Err(err) => return internal(err),
    };
    let now = chrono::Utc::now();
    let mut models = Vec::new();
    for connection in connections {
        let data: Map<String, Value> = serde_json::from_str(&connection.data).unwrap_or_default();
        let name = connection
            .name
            .as_deref()
            .or(connection.email.as_deref())
            .unwrap_or(&connection.id);
        let entry = |model: &str, status: &str, until: Value| {
            json!({
                "provider": connection.provider,
                "model": model,
                "status": status,
                "until": until,
                "connectionId": connection.id,
                "connectionName": name,
                "lastError": data.get("lastError").cloned().unwrap_or(Value::Null),
            })
        };
        let before = models.len();
        for (key, until) in &data {
            if let Some(model) = key.strip_prefix("modelLock_")
                && until
                    .as_str()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .is_some_and(|t| t > now)
            {
                let model = if model.is_empty() { "__all" } else { model };
                models.push(entry(model, "cooldown", until.clone()));
            }
        }
        if models.len() == before
            && data.get("testStatus").and_then(Value::as_str) == Some("unavailable")
        {
            models.push(entry("__all", "unavailable", Value::Null));
        }
    }
    let count = models.len();
    Json(json!({"models": models, "unavailableCount": count})).into_response()
}

// ---- POST /api/providers/test-batch ----

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionBatchRequest {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    provider_id: Option<String>,
}

/// The dashboard group a connection is listed in.
fn in_group(connection: &ProviderConnection, mode: &str, nodes: &BTreeSet<String>) -> bool {
    let free = get_metadata(&connection.provider)
        .is_some_and(|meta| matches!(meta.category, Category::Free | Category::FreeTier));
    let compatible = nodes.contains(&connection.provider)
        || connection.provider.starts_with("openai-compatible")
        || connection.provider.starts_with("anthropic-compatible");
    match mode {
        "free" => free,
        "compatible" => compatible,
        "oauth" => !free && !compatible && connection.auth_type == "oauth",
        "apikey" => {
            !free && !compatible && matches!(connection.auth_type.as_str(), "apikey" | "api_key")
        }
        _ => true,
    }
}

async fn test_connections(
    State(state): State<ApiState>,
    body: Result<Json<ConnectionBatchRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = body else {
        return error(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let mode = request.mode.as_str();
    let provider = request.provider_id.as_deref().filter(|p| !p.is_empty());
    match mode {
        "" => return error(StatusCode::BAD_REQUEST, "mode is required"),
        "oauth" | "free" | "apikey" | "compatible" | "all" => {}
        "provider" if provider.is_some() => {}
        _ => {
            return error(
                StatusCode::BAD_REQUEST,
                "Invalid mode. Use: provider, oauth, free, apikey, compatible, all",
            );
        }
    }
    let (connections, nodes) = match (
        state.repo.get_provider_connections("", true),
        state.repo.get_provider_nodes(),
    ) {
        (Ok(connections), Ok(nodes)) => (
            connections,
            nodes.into_iter().map(|n| n.id).collect::<BTreeSet<_>>(),
        ),
        (Err(err), _) | (_, Err(err)) => return internal(err),
    };
    let mut results = Vec::new();
    for connection in connections.iter().filter(|c| match mode {
        "provider" => provider == Some(c.provider.as_str()),
        _ => in_group(c, mode, &nodes),
    }) {
        let started = Instant::now();
        let outcome = test_one(&state, &connection.id).await;
        let valid = outcome["valid"].as_bool().unwrap_or(false);
        results.push(json!({
            "provider": connection.provider,
            "connectionId": connection.id,
            "connectionName": connection.name.as_deref().or(connection.email.as_deref()).unwrap_or(&connection.provider),
            "authType": connection.auth_type,
            "valid": valid,
            "latencyMs": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "error": outcome["error"],
            "testedAt": chrono::Utc::now().to_rfc3339(),
        }));
    }
    let passed = results.iter().filter(|r| r["valid"] == true).count();
    let total = results.len();
    Json(json!({
        "mode": mode,
        "providerId": provider,
        "results": results,
        "testedAt": chrono::Utc::now().to_rfc3339(),
        "summary": {"total": total, "passed": passed, "failed": total - passed},
    }))
    .into_response()
}

/// The per-connection Test button's route, so a batch stores the same status on the row.
async fn test_one(state: &ApiState, id: &str) -> Value {
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/providers/{id}/test"))
        .body(Body::empty());
    let Ok(request) = request else {
        return json!({"valid": false, "error": "Invalid connection id"});
    };
    let app = super::probe::routes().with_state(state.clone());
    let response = match app.oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap_or_default();
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({"valid": false, "error": "Test failed"}))
}

#[cfg(test)]
#[path = "model_tools_tests.rs"]
mod tests;
