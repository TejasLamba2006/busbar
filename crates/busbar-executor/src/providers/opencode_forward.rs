//! The OpenCode lane forwarders (Go `provider_opencode.go`, `provider_opencode_go.go`,
//! `opencode_zen.go`, `opencode_zen_forward.go`, `opencode_responses.go`).
//!
//! Each lane shapes the client's body for the gate it lands on, sends it through the rotating
//! forwarder, reads the first event before committing, and hands the settled upstream answer to
//! the executor's shared tail for translation into the client's format.

use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    sync::Arc,
};

use bytes::Bytes;
use futures::StreamExt;
use busbar_core::{ClientFormat, Error, Result, sse::SseParser};
use busbar_providers::{
    models::{WireFormat, get_model_formats},
    registry::{AuthScheme, ProviderFormat},
};
use busbar_translator::{
    StreamTranslator, claude,
    gemini::{self, opencode as wire},
    responses,
    shared::{fingerprint, sanitize::own_schema_tools},
};
use serde_json::{Map, Value, json};

use super::{
    opencode::identity,
    opencode_bridge as bridge, opencode_gate_shape as gate,
    opencode_hosted_web::{self as web, HostedReq, HostedWebPlan, Served},
    opencode_lane::{
        FIRST_EVENT_TIMEOUT, LaneCtx, LaneError, LaneResponse, RawStream, UPSTREAM_ERR_LIMIT,
        UpstreamError, await_first_event, forward_open_code, forward_rotating, read_capped,
    },
    opencode_send::{Egress, LaneCfg, SharedCfg, Via, lane_ctx, post},
    opencode_session::{self as session, Hook, SessionReq},
};
use crate::{
    ExecBody, ExecRequest, ExecResponse,
    executors::{ExecutorMode, respond_prepared},
    marshal_stable::{marshal_open_code_free_chat_body, marshal_stable},
    output_budget::{clamp_open_code_output_budget, clamp_output_budget, include_stream_usage},
    transform_reasoning::inject_reasoning_content,
};

const MAX_BODY: usize = 10 * 1024 * 1024;

// ---- model and URL helpers ----

/// Go `stripOpenCodePrefix`: drops the provider prefix a caller may have typed plus the
/// parenthesised request override, leaving the bare id upstream receives.
pub(crate) fn strip_prefix(model: &str, prefixes: &[&str]) -> String {
    let mut clean = model;
    for prefix in prefixes {
        if let Some(rest) = clean.strip_prefix(&format!("{prefix}/")) {
            clean = rest;
        }
    }
    for prefix in [
        "opencode-go/",
        "opencode-zen/",
        "opencode/",
        "ocg/",
        "ocz/",
        "oc/",
    ] {
        if let Some(rest) = clean.strip_prefix(prefix) {
            clean = rest;
        }
    }
    clean.split('(').next().unwrap_or(clean).trim().to_owned()
}

fn trim_lane(base: &str) -> &str {
    let mut base = base.trim_end_matches('/');
    for suffix in ["/chat/completions", "/messages", "/responses"] {
        if let Some(rest) = base.strip_suffix(suffix) {
            base = rest;
        }
    }
    base
}

fn swap_suffix(base: &str, from: &str, to: &str) -> Option<String> {
    base.strip_suffix(from).map(|root| format!("{root}{to}"))
}

/// Go `opencodeInferenceBase`.
pub(crate) fn inference_base(base: &str) -> String {
    let base = trim_lane(base);
    swap_suffix(base, "/zen/v1", "/inference/openai/v1")
        .or_else(|| {
            base.ends_with("/inference/openai/v1")
                .then(|| base.to_owned())
        })
        .or_else(|| swap_suffix(base, "/inference/v1", "/inference/openai/v1"))
        .unwrap_or_else(|| base.to_owned())
}

/// Go `opencodeMessagesInferenceBase`: the v2 gate's openai surface has no /messages route.
pub(crate) fn messages_inference_base(base: &str) -> String {
    let base = trim_lane(base);
    swap_suffix(base, "/zen/v1", "/inference/v1")
        .or_else(|| swap_suffix(base, "/inference/openai/v1", "/inference/v1"))
        .unwrap_or_else(|| base.to_owned())
}

/// Go `opencodeGoInferenceBase`.
pub(crate) fn go_inference_base(base: &str) -> String {
    let base = trim_lane(base);
    swap_suffix(base, "/zen/go/v1", "/inference/openai/v1")
        .or_else(|| swap_suffix(base, "/inference/go/openai/v1", "/inference/openai/v1"))
        .or_else(|| {
            base.ends_with("/inference/openai/v1")
                .then(|| base.to_owned())
        })
        .or_else(|| swap_suffix(base, "/inference/v1", "/inference/openai/v1"))
        .unwrap_or_else(|| base.to_owned())
}

/// Go `opencodeChatURL`.
pub(crate) fn chat_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    let Some(trimmed) = base.strip_suffix("/chat/completions") else {
        return base.to_owned();
    };
    for from in ["/zen/v1", "/inference/v1"] {
        if let Some(root) = trimmed.strip_suffix(from) {
            return format!("{root}/inference/openai/v1/chat/completions");
        }
    }
    base.to_owned()
}

/// Go `isOpencodeFreeModel`.
pub(crate) fn is_free_model(clean_model: &str) -> bool {
    let base = clean_model.split('(').next().unwrap_or(clean_model);
    ["opencode", "opencode-zen", "opencode-go"]
        .iter()
        .any(|provider| busbar_providers::models::is_opencode_free_tier_model(provider, base))
}

/// Go `isOpencodeResponsesModel`.
pub(crate) fn is_responses_model(model: &str) -> bool {
    let base = strip_prefix(model, &[]);
    if let Some(formats) = busbar_providers::models::dynamic_model_formats_for("opencode", &base)
        && !formats.supports_format(WireFormat::OpenAi)
    {
        return formats.target_format == WireFormat::OpenAiResponses;
    }
    if base == "muse-spark-1.2-contributor-free" || base == "muse-spark-1.3-contributor-free" {
        return true;
    }
    let lower = base.to_ascii_lowercase();
    [
        "muse-spark",
        "musespark",
        "muse_spark",
        "muse-ember",
        "museember",
        "muse_ember",
        "muse-wonder",
        "musewonder",
        "muse_wonder",
        "subq-savant",
        "subqsavant",
        "subq_savant",
    ]
    .iter()
    .any(|prefix| {
        lower.strip_prefix(prefix).is_some_and(|rest| {
            rest.chars()
                .next()
                .is_none_or(|next| "-_:.\u{a0} \t".contains(next))
        })
    })
}

fn wire_of(client: ClientFormat) -> WireFormat {
    if client == ClientFormat::Responses {
        WireFormat::OpenAiResponses
    } else {
        WireFormat::OpenAi
    }
}

/// Go `zenTargetFormat` / `goTargetFormat`: the lane a request must travel on.
fn target_format(provider: &str, model: &str, client: ClientFormat) -> WireFormat {
    let Some(formats) = get_model_formats(provider, model) else {
        return WireFormat::OpenAi;
    };
    if formats.supports_format(wire_of(client)) {
        return wire_of(client);
    }
    formats.target_format
}

/// Go `ServesMessagesEndpoint`.
pub(crate) fn serves_messages_endpoint(provider: &str, model: &str) -> bool {
    let Some(formats) = get_model_formats(provider, model) else {
        return false;
    };
    match provider {
        "commandcode-goat" | "cmc-goat" => formats.supports_format(WireFormat::Claude),
        _ => formats.target_format == WireFormat::Claude,
    }
}

// ---- body helpers ----

fn parse_object(body: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(body).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn stable(map: Map<String, Value>) -> Option<Vec<u8>> {
    marshal_stable(&Value::Object(map)).ok()
}

/// Go `withJSONFields`: merges top-level fields; empty strings are skipped.
pub(crate) fn with_json_fields(body: &[u8], fields: &[(&str, Value)]) -> Vec<u8> {
    let Some(mut map) = parse_object(body) else {
        return body.to_vec();
    };
    for (key, value) in fields {
        if value.as_str() == Some("") {
            continue;
        }
        map.insert((*key).to_owned(), value.clone());
    }
    stable(map).unwrap_or_else(|| body.to_vec())
}

fn requested_model(req: &ExecRequest) -> String {
    req.body
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(&req.model)
        .to_owned()
}

fn body_bytes(req: &ExecRequest) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&req.body)?)
}

/// A Chat body from whatever the client spoke (the free and go chat lanes are Chat Completions).
fn chat_body_of(req: &ExecRequest) -> Result<Vec<u8>> {
    match req.client_format {
        ClientFormat::Claude => Ok(serde_json::to_vec(
            &claude::translate_claude_to_openai_request_for(&req.body, &req.provider, &req.model),
        )?),
        ClientFormat::Responses => {
            Ok(responses::responses_to_chat_request(&body_bytes(req)?)?.body)
        }
        ClientFormat::Chat => body_bytes(req),
    }
}

/// Go `buildResponsesBody`: a Chat body converted, a Responses body normalized.
fn build_responses_body(body: &[u8]) -> Result<Vec<u8>> {
    let mut value: Value = serde_json::from_slice(body)?;
    if value.get("input").is_some_and(|input| !input.is_null()) {
        let object = value
            .as_object_mut()
            .ok_or_else(|| Error::bad_request("executor request body must be a JSON object"))?;
        let clean = object
            .get("model")
            .and_then(Value::as_str)
            .map(|model| strip_prefix(model, &[]))
            .unwrap_or_default();
        object.insert("model".into(), json!(clean));
        object.insert("stream".into(), json!(true));
        object.insert("store".into(), json!(false));
        if object.get("max_output_tokens").is_none_or(Value::is_null)
            && let Some(limit) = object
                .get("max_completion_tokens")
                .or_else(|| object.get("max_tokens"))
                .filter(|v| !v.is_null())
                .cloned()
        {
            object.insert("max_output_tokens".into(), limit);
        }
        if let Some(limit) = object
            .get("max_output_tokens")
            .and_then(Value::as_i64)
            .filter(|limit| *limit > 0 && *limit < 16)
        {
            let _ = limit;
            object.insert("max_output_tokens".into(), json!(16));
        }
        object.remove("max_tokens");
        object.remove("max_completion_tokens");
        let placeholder = || json!([{"type":"message","role":"user","content":[{"type":"input_text","text":"..."}]}]);
        match object.get("input") {
            Some(Value::String(text)) => {
                let text = text.trim();
                let text = if text.is_empty() { "..." } else { text };
                object.insert("input".into(), json!([{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}]));
            }
            Some(Value::Array(items)) if items.is_empty() => {
                object.insert("input".into(), placeholder());
            }
            _ => {}
        }
        return Ok(serde_json::to_vec(&value)?);
    }
    Ok(serde_json::to_vec(&crate::chat_request_to_responses(
        &value,
    ))?)
}

fn reasoning_none(effort: &str) -> bool {
    effort.trim().eq_ignore_ascii_case("none")
}

/// Go `applyZenResponsesReasoning`.
fn apply_zen_responses_reasoning(object: &mut Map<String, Value>) {
    let Some(effort) = object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::to_owned)
    else {
        if let Some(Value::Object(existing)) = object.get_mut("reasoning")
            && existing.get("summary").is_none_or(Value::is_null)
        {
            existing.insert("summary".into(), json!("auto"));
        }
        return;
    };
    object.remove("reasoning_effort");
    if reasoning_none(&effort) {
        object.remove("reasoning");
        return;
    }
    if effort.is_empty() {
        return;
    }
    let mut reasoning = match object.remove("reasoning") {
        Some(Value::Object(existing)) => existing,
        _ => Map::new(),
    };
    reasoning.insert("effort".into(), json!(effort));
    if reasoning.get("summary").is_none_or(Value::is_null) {
        reasoning.insert("summary".into(), json!("auto"));
    }
    object.insert("reasoning".into(), Value::Object(reasoning));
}

fn strip_reasoning_items(object: &mut Map<String, Value>) {
    if let Some(Value::Array(input)) = object.get_mut("input") {
        input.retain(|item| item.get("type").and_then(Value::as_str) != Some("reasoning"));
        for item in input {
            if let Some(item) = item.as_object_mut() {
                item.remove("encrypted_content");
                item.remove("reasoning_encrypted_content");
            }
        }
    }
}

fn force_auto_tool_choice(object: &mut Map<String, Value>, provider: &str, model: &str) {
    if busbar_providers::caps::get_capabilities_for_model(provider, model).can_force_tool_choice() {
        return;
    }
    if object
        .get("tool_choice")
        .is_some_and(|choice| !choice.is_null() && choice.as_str() != Some("auto"))
    {
        object.insert("tool_choice".into(), json!("auto"));
    }
}

/// Go `normalizeZenResponsesBody`.
pub(crate) fn normalize_zen_responses_body(body: &[u8], clean_model: &str) -> Vec<u8> {
    let Some(mut object) = parse_object(body) else {
        return body.to_vec();
    };
    if object.get("max_output_tokens").is_none_or(Value::is_null) {
        let moved = ["max_completion_tokens", "max_tokens"]
            .into_iter()
            .find_map(|key| object.get(key).filter(|v| !v.is_null()).cloned());
        if let Some(limit) = moved {
            object.insert("max_output_tokens".into(), limit);
        }
    }
    object.remove("max_tokens");
    object.remove("max_completion_tokens");
    apply_zen_responses_reasoning(&mut object);
    strip_reasoning_items(&mut object);
    force_auto_tool_choice(&mut object, "opencode-zen", clean_model);
    object.insert("stream".into(), json!(true));
    object.insert("store".into(), json!(false));
    stable(object).unwrap_or_else(|| body.to_vec())
}

/// Go `museSparkEffortSuffix`.
fn effort_suffix(raw_model: &str) -> Option<&'static str> {
    let open = raw_model.rfind('(')?;
    let inner = raw_model.strip_suffix(')')?.get(open + 1..)?;
    match inner.trim().to_ascii_lowercase().as_str() {
        "high" => Some("high"),
        "medium" => Some("medium"),
        "low" => Some("low"),
        _ => None,
    }
}

// go: internal/proxy/executor/musespark_min_output_test.go::TestMuseSparkEffortSuffix
#[cfg(test)]
#[test]
fn muse_spark_effort_suffix_matches_go_cases() {
    for (model, expected) in [
        ("muse-spark-1.3(high)", Some("high")),
        ("muse-spark-1.3(HIGH)", Some("high")),
        ("muse-spark-1.3 ( low )", Some("low")),
        ("muse-spark-1.3(medium)", Some("medium")),
        ("muse-spark-1.3(xhigh)", None),
        ("muse-spark-1.3(max)", None),
        ("muse-spark-1.3", None),
        ("muse-spark-1.3(high", None),
        ("grok-4.6(high)", Some("high")),
    ] {
        assert_eq!(effort_suffix(model), expected, "model={model}");
    }
}

pub(crate) fn muse_spark_clean_model(model: &str) -> String {
    let mut id = model;
    for prefix in ["oc/", "opencode-go/", "opencode/"] {
        if let Some(rest) = id.strip_prefix(prefix) {
            id = rest;
        }
    }
    id.split('(').next().unwrap_or(id).to_owned()
}

/// Go `opencodeGoDropsStop`.
fn go_drops_stop(model: &str) -> bool {
    let clean = strip_prefix(model, &[]);
    clean.eq_ignore_ascii_case("muse-ember-1.1-free")
        || clean
            .strip_prefix("ocg/")
            .is_some_and(|model| model.eq_ignore_ascii_case("muse-ember-1.1-free"))
}

// go: internal/proxy/executor/opencode_muse_ember_stop_test.go::TestForwardOpencodeGo_MuseEmberOmitsStop
#[cfg(test)]
#[test]
fn muse_ember_go_lane_omits_stop_sequence() {
    for model in ["muse-ember-1.1-free", "ocg/muse-ember-1.1-free(high)"] {
        assert!(go_drops_stop(model));
    }
    assert!(!go_drops_stop("muse-spark-1.3"));
}

// go: internal/proxy/executor/musespark_min_output_test.go::TestNormalizeMuseSparkResponsesBodyAppliesTheFloor
#[cfg(test)]
#[test]
fn muse_spark_responses_body_applies_budget_floor() {
    let cases = [
        ("muse-spark-1.3-contributor-free", r#"{"model":"muse-spark-1.3-contributor-free","max_output_tokens":100,"input":[]}"#, "max_output_tokens", 5120),
        ("oc/muse-spark-1.2-contributor-free", r#"{"model":"oc/muse-spark-1.2-contributor-free","max_tokens":64,"input":[]}"#, "max_tokens", 5120),
        ("muse-spark-1.3", r#"{"model":"muse-spark-1.3","max_output_tokens":128000,"input":[]}"#, "max_output_tokens", 128000),
    ];
    for (model, body, key, expected) in cases {
        let output = normalize_muse_spark_responses_body(body.as_bytes(), model);
        let output: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(output[key], expected, "model={model}");
    }
}

// go: internal/proxy/executor/musespark_min_output_test.go::TestNormalizeMuseSparkResponsesBodyHonoursTheEffortSuffix
#[cfg(test)]
#[test]
fn muse_spark_responses_body_honours_effort_suffix_precedence() {
    let cases = [
        ("muse-spark-1.3(high)", r#"{"max_tokens":512,"input":[]}"#, "high"),
        ("oc/muse-spark-1.3-contributor-free(medium)", r#"{"max_tokens":512,"input":[]}"#, "medium"),
        ("muse-spark-1.3(high)", r#"{"max_tokens":512,"reasoning_effort":"low","input":[]}"#, "low"),
        ("muse-spark-1.3(low)", r#"{"max_tokens":512,"reasoning":{"effort":"high"},"input":[]}"#, "high"),
        ("muse-spark-1.3", r#"{"max_tokens":512,"input":[]}"#, ""),
        ("muse-spark-1.3(turbo)", r#"{"max_tokens":512,"input":[]}"#, ""),
    ];
    for (model, body, expected) in cases {
        let output = normalize_muse_spark_responses_body(body.as_bytes(), model);
        let output: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(output.pointer("/reasoning/effort").and_then(Value::as_str).unwrap_or(""), expected, "model={model}");
        if !expected.is_empty() {
            assert_eq!(output["reasoning"]["summary"], "auto");
        }
    }
}

/// Go `normalizeMuseSparkResponsesBody`: `model` is the id exactly as the client sent it.
pub(crate) fn normalize_muse_spark_responses_body(body: &[u8], model: &str) -> Vec<u8> {
    let clean = muse_spark_clean_model(model);
    let Some(mut object) = parse_object(body) else {
        return body.to_vec();
    };
    let effort = object
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(effort) = effort {
        object.remove("reasoning_effort");
        if reasoning_none(&effort) {
            object.remove("reasoning");
        } else if !effort.is_empty() {
            let effort = if effort == "max" { "xhigh" } else { &effort };
            object.insert(
                "reasoning".into(),
                json!({"effort": effort, "summary": "auto"}),
            );
        }
    } else if let Some(Value::Object(reasoning)) = object.get_mut("reasoning") {
        let drop = match reasoning.get("effort").and_then(Value::as_str) {
            Some(effort) if reasoning_none(effort) => true,
            Some("max") => {
                reasoning.insert("effort".into(), json!("xhigh"));
                false
            }
            _ => false,
        };
        if drop {
            object.remove("reasoning");
        } else if reasoning.get("summary").is_none_or(Value::is_null) {
            reasoning.insert("summary".into(), json!("auto"));
        }
    } else if let Some(effort) = effort_suffix(model) {
        object.insert(
            "reasoning".into(),
            json!({"effort": effort, "summary": "auto"}),
        );
    }
    if is_responses_model(&clean) {
        let mut value = Value::Object(std::mem::take(&mut object));
        let caps = busbar_providers::caps::get_capabilities_for_model("opencode", &clean);
        clamp_output_budget(&mut value, true, caps.max_output);
        object = value.as_object().cloned().unwrap_or_default();
    }
    if !object.contains_key("include") {
        object.insert("include".into(), json!(["reasoning.encrypted_content"]));
    }
    strip_reasoning_items(&mut object);
    force_auto_tool_choice(&mut object, "opencode-go", &clean);
    if go_drops_stop(model) {
        object.remove("stop");
    }
    stable(object).unwrap_or_else(|| body.to_vec())
}

// ---- results ----

/// Reads a non-200 answer into the typed error the failover layer acts on.
async fn require_ok(mut response: LaneResponse) -> std::result::Result<LaneResponse, LaneError> {
    if response.status == 200 {
        return Ok(response);
    }
    let body = read_capped(&mut response.body, UPSTREAM_ERR_LIMIT).await;
    Err(LaneError::Upstream(UpstreamError {
        status: response.status,
        body: Bytes::from(body),
        headers: response.headers,
        local: false,
    }))
}

fn reqwest_response(
    status: u16,
    headers: http::HeaderMap,
    body: reqwest::Body,
) -> reqwest::Response {
    let mut response = http::Response::new(body);
    *response.status_mut() = http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::OK);
    *response.headers_mut() = headers;
    reqwest::Response::from(response)
}

fn stream_response(response: LaneResponse) -> reqwest::Response {
    let LaneResponse {
        status,
        headers,
        body,
    } = response;
    reqwest_response(status, headers, reqwest::Body::wrap_stream(body))
}

fn bytes_response(content_type: &'static str, body: Vec<u8>) -> reqwest::Response {
    let mut headers = http::HeaderMap::new();
    headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static(content_type),
    );
    reqwest_response(200, headers, reqwest::Body::from(body))
}

async fn tail(
    req: &ExecRequest,
    upstream: ProviderFormat,
    stream: bool,
    response: reqwest::Response,
) -> Result<ExecResponse> {
    let mut req = req.clone();
    req.upstream.format = upstream;
    req.stream = stream;
    let mode = match upstream {
        ProviderFormat::Claude => ExecutorMode::Claude,
        ProviderFormat::GeminiNative => ExecutorMode::Gemini,
        ProviderFormat::OpenAiResponses => ExecutorMode::Responses,
        _ => ExecutorMode::OpenAi,
    };
    respond_prepared(req, mode, response).await
}

async fn collect(response: ExecResponse) -> Result<Vec<u8>> {
    match response.body {
        ExecBody::Buffered(bytes) => Ok(bytes.to_vec()),
        ExecBody::Stream(mut stream) => {
            let mut out = Vec::new();
            while let Some(chunk) = stream.next().await {
                out.extend_from_slice(&chunk?);
                if out.len() > MAX_BODY {
                    return Err(Error::Transport("upstream response too large".into()));
                }
            }
            Ok(out)
        }
    }
}

async fn read_all(mut body: RawStream) -> std::result::Result<Vec<u8>, LaneError> {
    let mut out = Vec::new();
    while let Some(chunk) = body.next().await {
        out.extend_from_slice(&chunk.map_err(|error| {
            LaneError::Other(Error::Transport(format!("read opencode response: {error}")))
        })?);
        if out.len() > MAX_BODY {
            break;
        }
    }
    Ok(out)
}

/// What the lane post-processes on the way out.
#[derive(Clone, Default)]
struct Post {
    names: BTreeMap<String, String>,
    /// The execute/CALL_TOOL bridge applies (free lanes, Chat client, streaming).
    bridge: bool,
    /// The upstream streams thinking under vendor aliases.
    lift: bool,
}

/// Go `ssePayloadPatchReader` with `liftReasoningAliasesPayload`: the vendor reasoning aliases of
/// a Chat SSE stream gain the canonical `reasoning_content`, line by line.
pub(crate) fn lift_aligned(upstream: crate::ByteStream) -> crate::ByteStream {
    let mut aligned = line_aligned(upstream);
    Box::pin(async_stream::try_stream! {
        while let Some(chunk) = aligned.next().await {
            yield Bytes::from(bridge::lift_reasoning_aliases_sse(&chunk?));
        }
    })
}

/// Re-emits SSE chunks aligned to line boundaries, so per-chunk rewrites never see half a line.
fn line_aligned(upstream: crate::ByteStream) -> crate::ByteStream {
    Box::pin(async_stream::try_stream! {
        let mut upstream = upstream;
        let mut carry: Vec<u8> = Vec::new();
        while let Some(chunk) = upstream.next().await {
            carry.extend_from_slice(&chunk?);
            if let Some(end) = carry.iter().rposition(|byte| *byte == b'\n') {
                let ready: Vec<u8> = carry.drain(..=end).collect();
                yield Bytes::from(ready);
            }
        }
        if !carry.is_empty() {
            yield Bytes::from(carry);
        }
    })
}

fn restore_names(response: &mut ExecResponse, map: HashMap<String, String>) {
    match std::mem::replace(&mut response.body, ExecBody::Buffered(Bytes::new())) {
        ExecBody::Buffered(bytes) => {
            response.body = ExecBody::Buffered(Bytes::from(
                fingerprint::restore_tool_names_in_payload(&bytes, &map),
            ));
        }
        ExecBody::Stream(stream) => {
            let mut aligned = line_aligned(stream);
            response.body = ExecBody::Stream(Box::pin(async_stream::try_stream! {
                while let Some(chunk) = aligned.next().await {
                    yield Bytes::from(fingerprint::restore_tool_names_in_sse(&chunk?, &map));
                }
            }));
        }
    }
}

fn bridge_response(response: &mut ExecResponse) {
    if let ExecBody::Stream(stream) =
        std::mem::replace(&mut response.body, ExecBody::Buffered(Bytes::new()))
    {
        let raw: RawStream = Box::pin(stream.map(|chunk| chunk.map_err(|error| error.to_string())));
        let bridged = bridge::bridge_stream(raw);
        response.body = ExecBody::Stream(Box::pin(
            bridged.map(|chunk| chunk.map_err(Error::Transport)),
        ));
    }
}

/// Go `ssePayloadPatchReader`: patches whole lines only, so a `data:` payload split across two
/// reads is still lifted; the unterminated tail is patched when the stream ends.
pub(crate) fn lift_stream(body: RawStream) -> RawStream {
    Box::pin(async_stream::stream! {
        let mut body = body;
        let mut carry: Vec<u8> = Vec::new();
        while let Some(chunk) = body.next().await {
            match chunk {
                Ok(bytes) => {
                    carry.extend_from_slice(&bytes);
                    if let Some(end) = carry.iter().rposition(|byte| *byte == b'\n') {
                        let ready: Vec<u8> = carry.drain(..=end).collect();
                        yield Ok(Bytes::from(bridge::lift_reasoning_aliases_sse(&ready)));
                    }
                }
                Err(error) => {
                    yield Err(error);
                    return;
                }
            }
        }
        if !carry.is_empty() {
            yield Ok(Bytes::from(bridge::lift_reasoning_aliases_sse(&carry)));
        }
    })
}

fn finish(mut response: ExecResponse, post: &Post, req: &ExecRequest) -> ExecResponse {
    if post.bridge && req.client_format == ClientFormat::Chat {
        bridge_response(&mut response);
    }
    if !post.names.is_empty() {
        restore_names(&mut response, caller_names(req, post));
    }
    response
}

/// Sent name to caller name, plus the mark `restore_tool_names` reads for a tool with its own schema.
fn caller_names(req: &ExecRequest, post: &Post) -> HashMap<String, String> {
    let own_tools = own_schema_tools(&req.body);
    let marks = post
        .names
        .values()
        .filter(|caller| own_tools.contains(&caller.to_ascii_lowercase()))
        .map(|caller| (caller.clone(), caller.clone()));
    // A real restoration wins over a mark of the same name.
    marks
        .chain(post.names.iter().map(|(sent, caller)| (sent.clone(), caller.clone())))
        .collect()
}

/// The request a buffered answer is translated for while it still carries the sent names: each
/// renamed tool is declared under its sent name too, so its schema is found.
fn with_sent_names<'a>(req: &'a ExecRequest, post: &Post) -> std::borrow::Cow<'a, ExecRequest> {
    if req.stream || req.client_format != ClientFormat::Claude || post.names.is_empty() {
        return std::borrow::Cow::Borrowed(req);
    }
    let mut req = req.clone();
    if let Some(tools) = req.body.get_mut("tools").and_then(Value::as_array_mut) {
        let sent: Vec<Value> = post
            .names
            .iter()
            .filter_map(|(sent, caller)| {
                let mut tool = tools.iter().find(|tool| tool["name"] == caller.as_str())?.clone();
                tool["name"] = json!(sent);
                Some(tool)
            })
            .collect();
        tools.extend(sent);
    }
    std::borrow::Cow::Owned(req)
}

/// A Responses or Claude client's translator repairs arguments by tool name, so it must read
/// the caller's. A Chat client is restored after its bridge, which
/// reads the wire names.
fn names_before_translation(req: &ExecRequest, post: &Post) -> Option<HashMap<String, String>> {
    (req.client_format != ClientFormat::Chat && !post.names.is_empty()).then(|| caller_names(req, post))
}

fn restore_upstream(body: RawStream, names: HashMap<String, String>) -> RawStream {
    Box::pin(async_stream::stream! {
        let mut body = body;
        let mut carry: Vec<u8> = Vec::new();
        while let Some(chunk) = body.next().await {
            match chunk {
                Ok(bytes) => {
                    carry.extend_from_slice(&bytes);
                    if let Some(end) = carry.iter().rposition(|byte| *byte == b'\n') {
                        let ready: Vec<u8> = carry.drain(..=end).collect();
                        yield Ok(Bytes::from(fingerprint::restore_tool_names_in_sse(&ready, &names)));
                    }
                }
                Err(error) => {
                    yield Err(error);
                    return;
                }
            }
        }
        if !carry.is_empty() {
            yield Ok(Bytes::from(fingerprint::restore_tool_names_in_sse(&carry, &names)));
        }
    })
}

/// Serves an upstream Chat Completions answer: the SSE stream for a streaming client, or the
/// stream folded into one completion (the free gate forces `stream:true`).
async fn serve_chat(
    req: &ExecRequest,
    response: LaneResponse,
    post: &Post,
    free: bool,
) -> Result<ExecResponse> {
    let LaneResponse {
        status,
        headers,
        mut body,
    } = response;
    if post.lift {
        body = lift_stream(body);
    }
    if let Some(names) = names_before_translation(req, post) {
        body = restore_upstream(body, names);
    }
    if req.stream {
        let tailed = tail(
            req,
            ProviderFormat::OpenAi,
            true,
            stream_response(LaneResponse {
                status,
                headers,
                body,
            }),
        )
        .await?;
        return Ok(finish(tailed, post, req));
    }
    let raw = read_all(body).await?;
    serve_chat_bytes(req, raw, post, free).await
}

async fn serve_chat_bytes(
    req: &ExecRequest,
    raw: Vec<u8>,
    post: &Post,
    free: bool,
) -> Result<ExecResponse> {
    let raw = match names_before_translation(req, post) {
        Some(names) => fingerprint::restore_tool_names_in_payload(&raw, &names),
        None => raw,
    };
    if req.stream {
        let tailed = tail(
            req,
            ProviderFormat::OpenAi,
            true,
            bytes_response("text/event-stream", raw),
        )
        .await?;
        return Ok(finish(tailed, post, req));
    }
    let mut data = match super::codebuddy::sse_to_openai_json(&raw) {
        Some(folded) => serde_json::to_vec(&folded)?,
        None => raw,
    };
    if free {
        data = bridge::bridge_json(&data);
    }
    let tailed = tail(
        req,
        ProviderFormat::OpenAi,
        false,
        bytes_response("application/json", data),
    )
    .await?;
    Ok(finish(tailed, post, req))
}

/// The lane's hosted-web answer rendered through the ordinary tail.
async fn serve_hosted(
    req: &ExecRequest,
    served: Served,
    post: &Post,
    free: bool,
) -> Result<ExecResponse> {
    match served {
        Served::Sse(bytes) => serve_chat_bytes(req, bytes, post, free).await,
        Served::Json(bytes) => {
            let mut data = bridge::bridge_json(&bytes);
            if let Some(names) = names_before_translation(req, post) {
                data = fingerprint::restore_tool_names_in_payload(&data, &names);
            }
            let tailed = tail(
                req,
                ProviderFormat::OpenAi,
                false,
                bytes_response("application/json", data),
            )
            .await?;
            Ok(finish(tailed, post, req))
        }
    }
}

// ---- the free chat lane ----

struct Lane {
    req: ExecRequest,
    ctx: LaneCtx,
    egress: Egress,
}

impl Lane {
    fn new(req: ExecRequest) -> Self {
        Self {
            ctx: lane_ctx(&req),
            egress: Egress::from_req(&req),
            req,
        }
    }

    fn session_req(&self) -> SessionReq<'_> {
        SessionReq {
            session_id: &self.req.session_id,
            connection_id: &self.req.connection_id,
            proxy_url: self.req.proxy_url.as_deref(),
        }
    }

    /// One rotating send of `body` over `cfg`; `install` rebuilds the headers for a fresh session.
    #[allow(clippy::too_many_arguments)]
    async fn send<'a>(
        &'a self,
        cfg: &'a SharedCfg,
        api_key: &'a str,
        body: &'a [u8],
        stream: bool,
        via: Via,
        free: bool,
        hint: &'a str,
        install: impl Fn(String) + Send + Sync + 'a,
    ) -> std::result::Result<LaneResponse, LaneError> {
        let send = || async move {
            post(&self.egress, &cfg.get(), api_key, body, stream, via, false).await
        };
        let direct = || async move {
            post(&self.egress, &cfg.get(), api_key, body, stream, via, true).await
        };
        let session = self.session_req();
        let rotate: Option<Hook<'_>> = session::rotation(&session, free, hint, install);
        let forget: Option<Hook<'_>> = session::forget(&session, free, hint);
        forward_rotating(
            &self.ctx,
            &send,
            &direct,
            rotate.as_deref().map(|hook| hook as &(dyn Fn() + Sync)),
            forget.as_deref().map(|hook| hook as &(dyn Fn() + Sync)),
        )
        .await
    }

    fn web_req(&self) -> (HostedReq<'static>, Option<Arc<dyn web::WebTools>>) {
        (
            HostedReq {
                stream: self.req.stream,
                web: None,
            },
            web::web_tools(),
        )
    }
}

/// Shapes a Chat body for the keyless gate: the common core of the free, go-free and zen-free
/// chat lanes (Go `ForwardOpencode`, `forwardOpencodeGoFree`, `forwardZenChat`).
struct Shaped {
    body: Vec<u8>,
    plan: Option<HostedWebPlan>,
    names: BTreeMap<String, String>,
}

fn shape_chat(chat: &[u8], provider: &str, clean_model: &str, free: bool) -> Shaped {
    let (body, plan) = web::prepare_hosted_web_tools(chat);
    let body = inject_reasoning_content(&body, provider);
    if !free {
        let (body, names) = fingerprint::conceal_fingerprint_tools(&body);
        return Shaped {
            body,
            plan,
            names: names.into_iter().collect(),
        };
    }
    let (shaped, names) = gate::shape_free_body(&body, false, clean_model);
    let plan = web::injected_web_plan(plan, &gate::injected_web_tool_names(&body, &shaped));
    Shaped {
        body: wire::apply_fingerprint_system_prompt(&shaped),
        plan,
        names,
    }
}

/// The free-gate body finish shared by the keyless chat lanes.
fn free_chat_body(
    shaped: &[u8],
    provider: &str,
    clean_model: &str,
    drop_auto_effort: bool,
) -> Vec<u8> {
    let Some(mut object) = parse_object(shaped) else {
        return shaped.to_vec();
    };
    object.insert("stream".into(), json!(true));
    if !clean_model.is_empty() {
        object.insert("model".into(), json!(clean_model));
    }
    let mut value = Value::Object(object);
    clamp_open_code_output_budget(&mut value, provider, clean_model);
    include_stream_usage(&mut value);
    let Value::Object(mut object) = value else {
        return shaped.to_vec();
    };
    if drop_auto_effort && object.get("reasoning_effort").and_then(Value::as_str) == Some("auto") {
        object.remove("reasoning_effort");
    }
    marshal_open_code_free_chat_body(&object).unwrap_or_else(|_| shaped.to_vec())
}

fn headers_for(
    static_headers: &HashMap<String, String>,
    session: &str,
    stream: bool,
) -> HashMap<String, String> {
    identity::build_headers(static_headers, session, stream)
}

/// A gate answer settled and checked: status, then the first event. Returns the stream to serve.
async fn settle(
    lane: &Lane,
    response: LaneResponse,
) -> std::result::Result<LaneResponse, LaneError> {
    let LaneResponse {
        status,
        headers,
        body,
    } = require_ok(response).await?;
    let body = await_first_event(&lane.ctx, &headers, body, FIRST_EVENT_TIMEOUT).await?;
    Ok(LaneResponse {
        status,
        headers,
        body,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_keyless_chat(
    lane: &Lane,
    shaped: Shaped,
    cfg: LaneCfg,
    api_key: &str,
    provider: &str,
    free: bool,
    hint: String,
    via: Via,
    chat_body: Vec<u8>,
) -> Result<ExecResponse> {
    // The headers are already built for the spent session, which a rebuild would read back as a
    // hint and keep. Only a router-owned session ever rotates.
    let mut base_headers = cfg.headers.clone();
    base_headers.remove("x-opencode-session");
    let shared = SharedCfg::new(cfg);
    let stream = true;
    let post_ctx = Post {
        names: shaped.names.clone(),
        bridge: lane.req.stream && free,
        lift: free && provider == "opencode",
    };
    let install =
        |session: String| shared.set_headers(headers_for(&base_headers, &session, stream));
    if let Some(plan) = &shaped.plan {
        let (mut hosted, tools) = lane.web_req();
        hosted.web = tools.as_deref();
        let send = |candidate: Vec<u8>| {
            let (shared, hint, install) = (&shared, &hint, &install);
            async move {
                lane.send(
                    shared, api_key, &candidate, stream, via, free, hint, install,
                )
                .await
            }
        };
        let served = forward_hosted_web_turn_with(lane, &hosted, &send, &chat_body, plan).await?;
        return serve_hosted(&lane.req, served, &post_ctx, free).await;
    }
    let response = lane
        .send(
            &shared, api_key, &chat_body, stream, via, free, &hint, install,
        )
        .await?;
    let response = settle(lane, response).await?;
    serve_chat(&lane.req, response, &post_ctx, free).await
}

async fn forward_hosted_web_turn_with<S, SF>(
    lane: &Lane,
    hosted: &HostedReq<'_>,
    send: &S,
    body: &[u8],
    plan: &HostedWebPlan,
) -> std::result::Result<Served, LaneError>
where
    S: Fn(Vec<u8>) -> SF,
    SF: Future<Output = std::result::Result<LaneResponse, LaneError>>,
{
    web::forward_hosted_web_turn(&lane.ctx, hosted, send, body, plan).await
}

/// Go `ForwardOpencode`.
async fn forward_free(req: ExecRequest) -> Result<ExecResponse> {
    let lane = Lane::new(req);
    let api_key = if lane.req.credential.is_empty() {
        "public".to_owned()
    } else {
        lane.req.credential.clone()
    };
    let requested = requested_model(&lane.req);
    let clean = {
        let trimmed = requested.strip_prefix("oc/").unwrap_or(&requested);
        let trimmed = trimmed.strip_prefix("opencode/").unwrap_or(trimmed);
        trimmed.split('(').next().unwrap_or(trimmed).to_owned()
    };
    if is_responses_model(&clean) {
        let url = format!("{}/responses", inference_base(&lane.req.upstream.url));
        return forward_responses(&lane, &api_key, &requested, &clean, &url).await;
    }
    let chat = chat_body_of(&lane.req)?;
    let shaped = shape_chat(&chat, "opencode", &clean, true);
    let body = free_chat_body(&shaped.body, "opencode", &clean, true);
    let mut cfg = LaneCfg::from_req(&lane.req);
    cfg.url = chat_url(&cfg.url);
    let hint = session::hint(&lane.session_req(), true);
    cfg.headers = headers_for(&cfg.headers, &hint, true);
    run_keyless_chat(
        &lane,
        shaped,
        cfg,
        &api_key,
        "opencode",
        true,
        hint,
        Via::OpenCode,
        body,
    )
    .await
}

// ---- the responses lane ----

struct ResponsesBody {
    body: Vec<u8>,
    plan: Option<HostedWebPlan>,
    names: BTreeMap<String, String>,
}

/// Go `opencodeResponsesBody`.
fn responses_lane_body(
    req: &ExecRequest,
    requested: &str,
    clean: &str,
    hint: &str,
) -> Result<ResponsesBody> {
    let source = if req.client_format == ClientFormat::Responses {
        body_bytes(req)?
    } else {
        chat_body_of(req)?
    };
    let built = build_responses_body(&source)?;
    let normalized = normalize_muse_spark_responses_body(&built, requested);
    let pre = with_json_fields(&normalized, &[("model", json!(clean))]);
    let (shaped, names) = gate::shape_free_body(&pre, true, clean);
    let injected = gate::injected_web_tool_names(&pre, &shaped);
    let mut body = wire::apply_fingerprint_system_prompt(&shaped);
    if !hint.is_empty() {
        body = with_json_fields(&body, &[("prompt_cache_key", json!(hint))]);
    }
    let plan = web::injected_web_plan(None, &injected);
    Ok(ResponsesBody { body, plan, names })
}

/// Go `forwardOpencodeResponses`.
async fn forward_responses(
    lane: &Lane,
    api_key: &str,
    requested: &str,
    clean: &str,
    url: &str,
) -> Result<ExecResponse> {
    let hint = session::hint(&lane.session_req(), true);
    let prepared = responses_lane_body(&lane.req, requested, clean, &hint)?;
    let mut cfg = LaneCfg::from_req(&lane.req);
    cfg.url = url.to_owned();
    let base_headers = cfg.headers.clone();
    let stream = lane.req.stream;
    cfg.headers = headers_for(&cfg.headers, &hint, stream);
    let shared = SharedCfg::new(cfg);
    let install =
        |session: String| shared.set_headers(headers_for(&base_headers, &session, stream));
    let post_ctx = Post {
        names: prepared.names.clone(),
        ..Post::default()
    };
    let native = lane.req.client_format == ClientFormat::Responses;
    let send_one = |candidate: Vec<u8>| {
        let (shared, hint, install) = (&shared, &hint, &install);
        async move {
            lane.send(
                shared,
                api_key,
                &candidate,
                stream,
                Via::OpenCode,
                true,
                hint,
                install,
            )
            .await
        }
    };
    if native {
        let response = settle(lane, send_one(prepared.body).await?).await?;
        let tailed = tail(
            &lane.req,
            ProviderFormat::OpenAiResponses,
            stream,
            stream_response(response),
        )
        .await?;
        return Ok(finish(tailed, &post_ctx, &lane.req));
    }
    // The buffered Chat-client path: each round is fully read so gateway-owned web calls run.
    let mut current = prepared.body;
    let tools = web::web_tools();
    let plan = prepared.plan;
    for round in 0.. {
        let response = settle(lane, send_one(current.clone()).await?).await?;
        let raw = read_all(response.body).await?;
        let calls = plan
            .as_ref()
            .map_or_else(Vec::new, |plan| responses_web_calls(&raw, plan));
        if calls.is_empty() {
            return serve_responses_raw(lane, &raw, &post_ctx).await;
        }
        if round >= web::MAX_ROUNDS {
            let chat = chat_sse_from_responses(&lane.req, &raw).await?;
            let Some(aggregated) = super::codebuddy::sse_to_openai_json(&chat) else {
                return serve_responses_raw(lane, &raw, &post_ctx).await;
            };
            let stripped = web::strip_hosted_web_calls(&aggregated, plan.as_ref());
            let served =
                web::serve_hosted_web(&HostedReq { stream, web: None }, None, Some(stripped));
            return serve_hosted(&lane.req, served, &post_ctx, true).await;
        }
        let results = web::execute_hosted_web_calls(tools.as_deref(), &calls).await;
        match append_responses_web_results(&current, &calls, &results) {
            Some(next) => current = next,
            None => return serve_responses_raw(lane, &raw, &post_ctx).await,
        }
    }
    unreachable!("the round loop only exits by returning")
}

async fn chat_sse_from_responses(req: &ExecRequest, raw: &[u8]) -> Result<Vec<u8>> {
    let mut chat_req = req.clone();
    chat_req.client_format = ClientFormat::Chat;
    let tailed = tail(
        &chat_req,
        ProviderFormat::OpenAiResponses,
        true,
        bytes_response("text/event-stream", raw.to_vec()),
    )
    .await?;
    collect(tailed).await
}

async fn serve_responses_raw(lane: &Lane, raw: &[u8], post: &Post) -> Result<ExecResponse> {
    let chat = chat_sse_from_responses(&lane.req, raw).await?;
    serve_chat_bytes(&lane.req, chat, post, true).await
}

/// Go `responsesWebCalls`: gateway-owned web calls in a buffered Responses stream.
fn responses_web_calls(raw: &[u8], plan: &HostedWebPlan) -> Vec<web::HostedWebCall> {
    let mut calls = Vec::new();
    for line in String::from_utf8_lossy(raw).split('\n') {
        let Some(payload) = line.trim().strip_prefix("data:") else {
            continue;
        };
        let payload = payload.trim();
        if payload.is_empty() || payload == "[DONE]" {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Value>(payload) else {
            continue;
        };
        let item = match event.get("type").and_then(Value::as_str) {
            Some("response.output_item.done") => event.get("item"),
            _ => None,
        };
        let Some(item) = item else { continue };
        if item.get("type").and_then(Value::as_str) != Some("function_call") {
            continue;
        }
        let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
        if !web::allows(Some(plan), name) {
            continue;
        }
        let arguments = item
            .get("arguments")
            .and_then(Value::as_str)
            .unwrap_or_default();
        calls.push(web::HostedWebCall {
            id: item
                .get("call_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            name: name.to_owned(),
            arg: web::hosted_web_argument(arguments, name),
        });
    }
    calls
}

/// Go `appendResponsesWebResults`.
fn append_responses_web_results(
    body: &[u8],
    calls: &[web::HostedWebCall],
    results: &[String],
) -> Option<Vec<u8>> {
    let mut request = parse_object(body)?;
    let text = web::results_text(calls, results);
    let mut input = match request.remove("input") {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    input.push(
        json!({"type":"message","role":"user","content":[{"type":"input_text","text":text}]}),
    );
    request.insert("input".into(), Value::Array(input));
    stable(request)
}

/// Go `forwardOpencodeGoFree`.
async fn forward_go_free(lane: &Lane, clean: &str) -> Result<ExecResponse> {
    if is_responses_model(clean) {
        let url = format!("{}/responses", go_inference_base(&lane.req.upstream.url));
        return forward_responses(lane, "public", clean, clean, &url).await;
    }
    let chat = chat_body_of(&lane.req)?;
    let shaped = shape_chat(&chat, "opencode-go", clean, true);
    let body = free_chat_body(&shaped.body, "opencode-go", clean, false);
    let mut cfg = LaneCfg::from_req(&lane.req);
    cfg.url = format!("{}/chat/completions", go_inference_base(&cfg.url));
    let hint = session::hint(&lane.session_req(), true);
    cfg.headers = headers_for(&cfg.headers, &hint, true);
    run_keyless_chat(
        lane,
        shaped,
        cfg,
        "public",
        "opencode-go",
        true,
        hint,
        Via::OpenCode,
        body,
    )
    .await
}

/// Go `deriveOpencodeSession`.
fn derive_session(raw: &str, connection: &str) -> String {
    let raw = raw.trim();
    let raw = if raw.is_empty() {
        connection.trim()
    } else {
        raw
    };
    identity::translate_session_id(if raw.is_empty() { "default" } else { raw }, "")
}

fn go_headers(static_headers: &HashMap<String, String>, session: &str) -> HashMap<String, String> {
    let mut headers = static_headers.clone();
    let stale = headers
        .get("User-Agent")
        .is_none_or(|ua| ua.is_empty() || !identity::has_valid_v1_version(ua));
    if stale {
        headers.insert("User-Agent".into(), identity::DEFAULT_V1_UA.into());
    }
    if headers
        .get("x-opencode-client")
        .is_none_or(String::is_empty)
    {
        headers.insert("x-opencode-client".into(), "desktop".into());
    }
    if headers
        .get("x-opencode-request")
        .is_none_or(String::is_empty)
    {
        headers.insert("x-opencode-request".into(), identity::generate_request_id());
    }
    headers.insert("x-opencode-session".into(), session.to_owned());
    headers
}

const GO_MESSAGES_MODELS: [&str; 9] = [
    "claude-haiku-5-5",
    "minimax-m3",
    "minimax-m2.7",
    "minimax-m2.5",
    "qwen3.8-max",
    "qwen3.8-flash",
    "qwen3.7-max",
    "qwen3.7-plus",
    "qwen3.6-plus",
];

/// Go `ensureMessagesFor`: a Messages body with a positive `max_tokens`.
fn ensure_messages(body: &Value, provider: &str, model: &str) -> Value {
    let shaped = crate::claude_messages::ensure_claude_messages_for(
        &serde_json::to_vec(body).unwrap_or_default(),
        provider,
        model,
    );
    serde_json::from_slice(&shaped).unwrap_or_else(|_| body.clone())
}

/// Go `ForwardOpencodeGo`.
async fn forward_go(req: ExecRequest) -> Result<ExecResponse> {
    let lane = Lane::new(req);
    let chat = chat_body_of(&lane.req)?;
    let chat = inject_reasoning_content(&chat, "opencode-go");
    let requested = requested_model(&lane.req);
    let session_header = derive_session(&lane.req.session_id, &lane.req.connection_id);
    let clean = strip_prefix(&requested, &["opencode-go", "ocg"]);
    if is_free_model(&clean) {
        return forward_go_free(&lane, &clean).await;
    }
    let key = lane.req.credential.clone();
    let mut cfg = LaneCfg::from_req(&lane.req);
    let stream = lane.req.stream;
    let wire_target = target_format("opencode-go", &clean, lane.req.client_format);
    if wire_target == WireFormat::Gemini || clean.to_ascii_lowercase().starts_with("gemini-") {
        return forward_go_gemini(&lane, &chat, &clean, &key, &session_header).await;
    }
    if wire_target == WireFormat::OpenAiResponses {
        let built = build_responses_body(&chat)?;
        let normalized = normalize_muse_spark_responses_body(&built, &requested);
        cfg.url = cfg.url.replacen(
            "opencode.ai/zen/go/v1",
            "opencode.ai/inference/go/openai/v1",
            1,
        );
        if !cfg.url.ends_with("/responses") {
            cfg.url = format!(
                "{}/responses",
                cfg.url
                    .trim_end_matches('/')
                    .trim_end_matches("/chat/completions")
            );
        }
        cfg.headers = go_headers(&cfg.headers, &session_header);
        let response = go_send(&lane, &cfg, &key, &normalized, stream).await?;
        if !stream && lane.req.client_format != ClientFormat::Responses {
            // The Responses body always asks for a stream (Go `handleCodexStream` folds it).
            let raw = read_all(response.body).await?;
            return serve_responses_raw(&lane, &raw, &Post::default()).await;
        }
        let tailed = tail(
            &lane.req,
            ProviderFormat::OpenAiResponses,
            stream,
            stream_response(response),
        )
        .await?;
        return Ok(tailed);
    }
    if GO_MESSAGES_MODELS.contains(&requested.as_str())
        || GO_MESSAGES_MODELS.contains(&clean.as_str())
    {
        let url = if cfg.url.contains("opencode.ai") || cfg.url.is_empty() {
            "https://opencode.ai/inference/go/anthropic/v1/messages".to_owned()
        } else {
            format!(
                "{}/messages",
                cfg.url
                    .trim_end_matches('/')
                    .trim_end_matches("/chat/completions")
            )
        };
        let mut headers = HashMap::from([
            ("Content-Type".to_owned(), "application/json".to_owned()),
            ("x-api-key".to_owned(), key.clone()),
            ("anthropic-version".to_owned(), "2023-06-01".to_owned()),
            ("x-opencode-session".to_owned(), session_header),
        ]);
        if stream {
            headers.insert("Accept".into(), "text/event-stream".into());
        }
        let messages = ensure_messages(&serde_json::from_slice(&chat)?, "opencode-go", &clean);
        let messages_cfg = LaneCfg {
            url,
            headers,
            auth_header: None,
            auth_scheme: AuthScheme::Bearer,
            relay: false,
        };
        let response = post(
            &lane.egress,
            &messages_cfg,
            &key,
            &serde_json::to_vec(&messages)?,
            stream,
            Via::Plain,
            false,
        )
        .await?;
        let response = require_ok(response).await?;
        return tail(
            &lane.req,
            ProviderFormat::Claude,
            stream,
            stream_response(response),
        )
        .await;
    }
    let (concealed, names) = fingerprint::conceal_fingerprint_tools(&chat);
    let mut body = concealed;
    if let Some(mut object) = parse_object(&body) {
        if !clean.is_empty() {
            object.insert("model".into(), json!(clean));
        }
        if clean.to_ascii_lowercase().starts_with("deepseek") {
            object.remove("response_format");
        }
        body = stable(object).unwrap_or(body);
    }
    cfg.headers = go_headers(&cfg.headers, &session_header);
    let response = go_send(&lane, &cfg, &key, &body, stream).await?;
    let post_ctx = Post {
        names: names.into_iter().collect(),
        ..Post::default()
    };
    let tailed = tail(
        &with_sent_names(&lane.req, &post_ctx),
        ProviderFormat::OpenAi,
        stream,
        stream_response(response),
    )
    .await?;
    Ok(finish(tailed, &post_ctx, &lane.req))
}

/// Go `forwardOpencodeGoGemini`: a Gemini-wire model on the go lane is called natively with the
/// connection key in `x-goog-api-key`.
async fn forward_go_gemini(
    lane: &Lane,
    chat: &[u8],
    clean: &str,
    key: &str,
    session: &str,
) -> Result<ExecResponse> {
    let stream = lane.req.stream;
    let action = if stream {
        "streamGenerateContent?alt=sse"
    } else {
        "generateContent"
    };
    let base = lane.req.upstream.url.as_str();
    let url = if base.is_empty() || base.contains("opencode.ai") {
        format!("https://opencode.ai/inference/go/v1/models/{clean}:{action}")
    } else {
        format!(
            "{}/{clean}:{action}",
            base.trim_end_matches('/').trim_end_matches("/chat/completions")
        )
    };
    let context = gemini::GeminiContext {
        stores: &crate::gemini_stores::GEMINI_STORES,
        caps: &gemini::ProviderCaps,
        thinking: &gemini::ProviderThinkingPlanner,
        session_id: &lane.req.session_id,
        api_key_id: &lane.req.api_key_id,
    };
    let body = gemini::translate_openai_to_gemini(&serde_json::from_slice(chat)?, &context)?;
    let mut headers = HashMap::from([
        ("Content-Type".to_owned(), "application/json".to_owned()),
        ("x-goog-api-key".to_owned(), key.to_owned()),
        ("x-opencode-session".to_owned(), session.to_owned()),
    ]);
    if stream {
        headers.insert("Accept".into(), "text/event-stream".into());
    }
    let cfg = LaneCfg {
        url,
        headers,
        auth_header: None,
        auth_scheme: AuthScheme::Bearer,
        relay: false,
    };
    let response = post(
        &lane.egress,
        &cfg,
        key,
        &serde_json::to_vec(&body)?,
        stream,
        Via::Plain,
        false,
    )
    .await?;
    let response = require_ok(response).await?;
    tail(
        &lane.req,
        ProviderFormat::GeminiNative,
        stream,
        stream_response(response),
    )
    .await
}

/// The paid go lane's single replay: no session rotation, the keyed lane owns its key's quota.
async fn go_send(
    lane: &Lane,
    cfg: &LaneCfg,
    key: &str,
    body: &[u8],
    stream: bool,
) -> std::result::Result<LaneResponse, LaneError> {
    let send =
        || async move { post(&lane.egress, cfg, key, body, stream, Via::Plain, false).await };
    let direct =
        || async move { post(&lane.egress, cfg, key, body, stream, Via::OpenCode, true).await };
    let response = forward_open_code(&lane.ctx, &send, &direct).await?;
    require_ok(response).await
}

// ---- zen ----

fn zen_base(req: &ExecRequest, clean: &str, lane_path: &str) -> String {
    if is_free_model(clean) {
        return if lane_path == "/messages" {
            messages_inference_base(&req.upstream.url)
        } else {
            inference_base(&req.upstream.url)
        };
    }
    trim_lane(&req.upstream.url).to_owned()
}

/// Go `zenHeaders`.
pub(crate) fn zen_headers(
    static_headers: &HashMap<String, String>,
    session: &str,
    stream: bool,
    free: bool,
) -> HashMap<String, String> {
    let mut headers = identity::build_headers(&HashMap::new(), session, stream);
    if !free {
        headers.insert("x-opencode-client".into(), "desktop".into());
        headers.insert("User-Agent".into(), identity::DEFAULT_V1_UA.into());
        headers.remove("Authorization");
    }
    for (name, value) in static_headers {
        match name.to_ascii_lowercase().as_str() {
            "x-relay-target" | "x-relay-path" | "x-opencode-project" => {
                headers.insert(name.clone(), value.clone());
            }
            "x-opencode-client" if !free && !value.is_empty() => {
                headers.insert(name.clone(), value.clone());
            }
            _ => {}
        }
    }
    headers
}

/// Go `zenShapedBody`: the shaper follows the gate the request lands on, not the lane it arrived
/// from. A free id is forwarded to the keyless inference gate from every lane, and that gate
/// wants the genuine CLI 2.x read/shell definitions; the legacy quartet is the `/zen/v1`
/// fingerprint and is refused there.
pub(crate) fn zen_shaped_body(
    body: &[u8],
    clean_model: &str,
    free: bool,
) -> (Vec<u8>, BTreeMap<String, String>) {
    if free {
        return gate::shape_free_body(body, false, clean_model);
    }
    let (body, names) = fingerprint::conceal_fingerprint_tools(body);
    (body, names.into_iter().collect())
}

/// Go `forwardZenChat` body for a Responses client asking for a chat-lane model.
fn zen_chat_lane_body(req: &ExecRequest) -> Result<Vec<u8>> {
    if req.client_format != ClientFormat::Responses {
        return body_bytes(req);
    }
    responses::responses_to_chat_request(&body_bytes(req)?)
        .map(|converted| converted.body)
        .map_err(|error| {
            let message = error.to_string();
            if message.contains("invalid tool choice") || message.contains("role") {
                Error::Upstream {
                    status: 400,
                    body: message,
                }
            } else {
                error
            }
        })
}

/// Go `ForwardOpencodeZen`.
async fn forward_zen(req: ExecRequest) -> Result<ExecResponse> {
    let lane = Lane::new(req);
    let requested = requested_model(&lane.req);
    let clean = strip_prefix(&requested, &["opencode-zen", "ocz"]);
    let target = target_format("opencode-zen", &clean, lane.req.client_format);
    match target {
        WireFormat::Claude => zen_messages(&lane, &clean).await,
        WireFormat::OpenAiResponses => zen_responses(&lane, &clean).await,
        _ => zen_chat(&lane, &clean).await,
    }
}

async fn zen_chat(lane: &Lane, clean: &str) -> Result<ExecResponse> {
    let chat = if lane.req.client_format == ClientFormat::Claude {
        chat_body_of(&lane.req)?
    } else {
        zen_chat_lane_body(&lane.req)?
    };
    let free = is_free_model(clean);
    let shaped = shape_chat(&chat, "opencode-zen", clean, free);
    let body = with_json_fields(
        &shaped.body,
        &[("stream", json!(true)), ("model", json!(clean))],
    );
    let mut cfg = LaneCfg::from_req(&lane.req);
    cfg.url = format!(
        "{}/chat/completions",
        zen_base(&lane.req, clean, "/chat/completions")
    );
    let hint = session::hint(&lane.session_req(), free);
    let static_headers = cfg.headers.clone();
    cfg.headers = zen_headers(&static_headers, &hint, true, free);
    let shared = SharedCfg::new(cfg);
    let key = lane.req.credential.clone();
    let via = if free { Via::OpenCode } else { Via::Plain };
    let install =
        |session: String| shared.set_headers(zen_headers(&static_headers, &session, true, free));
    let post_ctx = Post {
        names: shaped.names.clone(),
        bridge: free && lane.req.stream,
        lift: false,
    };
    if let Some(plan) = &shaped.plan {
        let (mut hosted, tools) = lane.web_req();
        hosted.web = tools.as_deref();
        let send = |candidate: Vec<u8>| {
            let (shared, hint, install, key) = (&shared, &hint, &install, &key);
            async move {
                lane.send(shared, key, &candidate, true, via, free, hint, install)
                    .await
            }
        };
        let served = forward_hosted_web_turn_with(lane, &hosted, &send, &body, plan).await?;
        return serve_hosted(&lane.req, served, &post_ctx, free).await;
    }
    let response = lane
        .send(&shared, &key, &body, true, via, free, &hint, install)
        .await?;
    let mut response = require_ok(response).await?;
    if free {
        response = settle(lane, response).await?;
    }
    serve_chat(&lane.req, response, &post_ctx, free).await
}

async fn zen_responses(lane: &Lane, clean: &str) -> Result<ExecResponse> {
    let native = lane.req.client_format == ClientFormat::Responses;
    let source = if native {
        body_bytes(&lane.req)?
    } else {
        build_responses_body(&chat_body_of(&lane.req)?)?
    };
    let (source, plan) = web::prepare_hosted_web_tools(&source);
    let normalized = normalize_zen_responses_body(&source, clean);
    let free = is_free_model(clean);
    let hint = session::hint(&lane.session_req(), free);
    let (body, names, plan) = if free {
        let (shaped, names) = gate::shape_free_body(&normalized, true, clean);
        let plan =
            web::injected_web_plan(plan, &gate::injected_web_tool_names(&normalized, &shaped));
        let mut body = wire::apply_fingerprint_system_prompt(&shaped);
        let cache_key = session::hint(&lane.session_req(), true);
        if !cache_key.is_empty() {
            body = with_json_fields(&body, &[("prompt_cache_key", json!(cache_key))]);
        }
        (body, names, plan)
    } else {
        let (body, names) = fingerprint::conceal_fingerprint_tools(&normalized);
        (body, names.into_iter().collect(), plan)
    };
    let stream = lane.req.stream;
    let mut cfg = LaneCfg::from_req(&lane.req);
    cfg.url = format!("{}/responses", zen_base(&lane.req, clean, "/responses"));
    let static_headers = cfg.headers.clone();
    cfg.headers = zen_headers(&static_headers, &hint, stream, free);
    let shared = SharedCfg::new(cfg);
    let key = lane.req.credential.clone();
    let via = if free { Via::OpenCode } else { Via::Plain };
    let install =
        |session: String| shared.set_headers(zen_headers(&static_headers, &session, stream, free));
    let post_ctx = Post {
        names,
        bridge: free && stream && !native,
        lift: false,
    };
    let send_one = |candidate: Vec<u8>| {
        let (shared, hint, install, key) = (&shared, &hint, &install, &key);
        async move {
            lane.send(shared, key, &candidate, stream, via, free, hint, install)
                .await
        }
    };
    if plan.is_some() && !native {
        let tools = web::web_tools();
        let mut current = body.clone();
        let plan = plan.unwrap_or_default();
        for round in 0.. {
            let response = send_one(current.clone()).await?;
            let response = settle(lane, require_ok(response).await?).await?;
            let raw = read_all(response.body).await?;
            let calls = responses_web_calls(&raw, &plan);
            if calls.is_empty() {
                return serve_responses_raw(lane, &raw, &post_ctx).await;
            }
            if round >= web::MAX_ROUNDS {
                let chat = chat_sse_from_responses(&lane.req, &raw).await?;
                let Some(aggregated) = super::codebuddy::sse_to_openai_json(&chat) else {
                    return serve_responses_raw(lane, &raw, &post_ctx).await;
                };
                let stripped = web::strip_hosted_web_calls(&aggregated, Some(&plan));
                let served =
                    web::serve_hosted_web(&HostedReq { stream, web: None }, None, Some(stripped));
                return serve_hosted(&lane.req, served, &post_ctx, free).await;
            }
            let results = web::execute_hosted_web_calls(tools.as_deref(), &calls).await;
            match append_responses_web_results(&current, &calls, &results) {
                Some(next) => current = next,
                None => return serve_responses_raw(lane, &raw, &post_ctx).await,
            }
        }
    }
    let response = require_ok(send_one(body).await?).await?;
    let response = if free {
        settle(lane, response).await?
    } else {
        response
    };
    let tailed = tail(
        &with_sent_names(&lane.req, &post_ctx),
        ProviderFormat::OpenAiResponses,
        stream,
        stream_response(response),
    )
    .await?;
    Ok(finish(tailed, &post_ctx, &lane.req))
}

/// The shaping step adds tools and a tool choice in the Chat Completions shape, which the Messages
/// API refuses.
fn messages_tools(body: Vec<u8>) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(&body) else {
        return body;
    };
    let choice = value["tool_choice"].as_str().map(|choice| match choice {
        "required" => json!({"type": "any"}),
        other => json!({"type": other}),
    });
    let mut changed = choice.is_some();
    if let Some(choice) = choice {
        value["tool_choice"] = choice;
    }
    for tool in value.get_mut("tools").and_then(Value::as_array_mut).into_iter().flatten() {
        let declared = tool.get("function").unwrap_or(tool);
        if let Some(schema) = declared.get("parameters").cloned() {
            *tool = json!({"name": declared["name"], "description": declared["description"], "input_schema": schema});
            changed = true;
        }
    }
    if changed { value.to_string().into_bytes() } else { body }
}

async fn zen_messages(lane: &Lane, clean: &str) -> Result<ExecResponse> {
    let claude_native = lane.req.client_format == ClientFormat::Claude
        && target_format("opencode-zen", clean, ClientFormat::Chat) == WireFormat::Claude;
    let source = if claude_native {
        lane.req.body.clone()
    } else if lane.req.client_format == ClientFormat::Responses {
        ensure_messages(
            &serde_json::from_slice(&zen_chat_lane_body(&lane.req)?)?,
            "claude",
            clean,
        )
    } else {
        let chat: Value = if lane.req.client_format == ClientFormat::Claude {
            serde_json::from_slice(&chat_body_of(&lane.req)?)?
        } else {
            lane.req.body.clone()
        };
        ensure_messages(&chat, "claude", clean)
    };
    let (source, plan) = web::prepare_hosted_web_tools(&serde_json::to_vec(&source)?);
    let free = is_free_model(clean);
    let (body, names) = zen_shaped_body(&source, clean, free);
    let plan = if free {
        web::injected_web_plan(plan, &gate::injected_web_tool_names(&source, &body))
    } else {
        plan
    };
    let body = messages_tools(body);
    let stream = lane.req.stream;
    let hint = session::hint(&lane.session_req(), free);
    let static_headers: HashMap<String, String> =
        lane.req.upstream.headers.iter().cloned().collect();
    let mut headers = HashMap::new();
    if free {
        headers.insert("Authorization".into(), "Bearer public".to_owned());
    } else {
        headers.insert("x-api-key".into(), lane.req.credential.clone());
    }
    headers.insert("anthropic-version".into(), "2023-06-01".into());
    let merge = |headers: &mut HashMap<String, String>, session: &str| {
        for (name, value) in zen_headers(&static_headers, session, stream, free) {
            if !matches!(
                name.to_ascii_lowercase().as_str(),
                "authorization" | "x-api-key" | "content-type" | "accept"
            ) {
                headers.insert(name, value);
            }
        }
    };
    merge(&mut headers, &hint);
    let url = format!("{}/messages", zen_base(&lane.req, clean, "/messages"));
    let cfg = LaneCfg {
        url,
        headers: headers.clone(),
        auth_header: if free {
            Some("Authorization".into())
        } else {
            None
        },
        auth_scheme: AuthScheme::Bearer,
        relay: lane
            .req
            .conn_data
            .get("relayUrl")
            .and_then(Value::as_str)
            .is_some_and(|url| !url.is_empty()),
    };
    let shared = SharedCfg::new(cfg);
    let key = if free {
        "public".to_owned()
    } else {
        lane.req.credential.clone()
    };
    let install = |session: String| {
        let mut next = shared.get().headers;
        merge(&mut next, &session);
        shared.set_headers(next);
    };
    let post_ctx = Post {
        names,
        ..Post::default()
    };
    let via = if free { Via::OpenCode } else { Via::Plain };
    // The buffered loop reads each round's raw bytes itself and serves the final one through
    // the same Messages tail, so no round is sent twice; the free lane keeps its first-event gate.
    if let Some(plan) = &plan {
        let send_round = |candidate: Vec<u8>| {
            let (shared, hint, install, key) = (&shared, &hint, &install, &key);
            async move {
                let response = lane
                    .send(shared, key, &candidate, stream, via, free, hint, install)
                    .await?;
                if free {
                    settle(lane, response).await
                } else {
                    require_ok(response).await
                }
            }
        };
        return zen_claude_web_turn(lane, &send_round, &body, plan, &post_ctx).await;
    }
    let response = lane
        .send(&shared, &key, &body, stream, via, free, &hint, install)
        .await?;
    let mut response = require_ok(response).await?;
    if free {
        response = settle(lane, response).await?;
    }
    let tailed = tail(
        &lane.req,
        ProviderFormat::Claude,
        stream,
        stream_response(response),
    )
    .await?;
    Ok(finish(tailed, &post_ctx, &lane.req))
}

/// Go `appendClaudeWebResults`: the executed results ride as a user turn of the Messages body.
fn append_claude_web_results(
    body: &[u8],
    calls: &[web::HostedWebCall],
    results: &[String],
) -> std::result::Result<Vec<u8>, serde_json::Error> {
    let mut request: Value = serde_json::from_slice(body)?;
    let mut messages = request
        .get("messages")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    messages.push(json!({
        "role": "user",
        "content": [{"type": "text", "text": web::results_text(calls, results)}],
    }));
    request["messages"] = Value::Array(messages);
    serde_json::to_vec(&request)
}

/// Go `bufferedClaudeRound`'s aggregation: one buffered Messages answer (an event stream or a
/// single document) as the OpenAI completion the loop inspects. `None` when it does not fold.
fn aggregate_claude_round(raw: &[u8]) -> Option<Value> {
    let text = String::from_utf8_lossy(raw);
    let trimmed = text.trim();
    if !(trimmed.starts_with("data:") || trimmed.starts_with("event:")) {
        let document: Value = serde_json::from_str(trimmed).ok()?;
        return Some(claude::translate_claude_response_to_openai(&document));
    }
    // A Claude event stream starts with `event:` frames; folding it as OpenAI chunks would yield
    // an empty completion, so the Claude translation runs first.
    if trimmed.starts_with("event:") {
        let mut parser = SseParser::new();
        let mut translator = claude::ClaudeToOpenAiStream::new();
        let mut chat = Vec::new();
        let events = parser.push(raw).into_iter().chain(parser.finish());
        for event in events {
            for converted in translator.feed(event) {
                chat.extend_from_slice(&converted.encode());
            }
        }
        return super::codebuddy::sse_to_openai_json(&chat);
    }
    super::codebuddy::sse_to_openai_json(raw)
}

/// One buffered Messages round served through the lane's ordinary Messages tail.
async fn serve_claude_raw(lane: &Lane, raw: Vec<u8>, post: &Post) -> Result<ExecResponse> {
    let stream = lane.req.stream;
    let content_type = if stream {
        "text/event-stream"
    } else {
        "application/json"
    };
    let tailed = tail(
        &lane.req,
        ProviderFormat::Claude,
        stream,
        bytes_response(content_type, raw),
    )
    .await?;
    Ok(finish(tailed, post, &lane.req))
}

/// Go `forwardClaudeWebTurn`: runs the buffered Messages turn and, when the model asked for
/// gateway-owned web data, executed rounds before the final answer is served in the client's own
/// format. `send` is the lane's own transport.
async fn zen_claude_web_turn<S, SF>(
    lane: &Lane,
    send: &S,
    body: &[u8],
    plan: &HostedWebPlan,
    post: &Post,
) -> Result<ExecResponse>
where
    S: Fn(Vec<u8>) -> SF,
    SF: Future<Output = std::result::Result<LaneResponse, LaneError>>,
{
    let tools = web::web_tools();
    let mut current = body.to_vec();
    for round in 0.. {
        let response = send(current.clone()).await?;
        let raw = read_all(response.body).await?;
        let Some(aggregated) = aggregate_claude_round(&raw) else {
            // The exchange cannot be continued; the model's own round is still the best answer.
            return serve_claude_raw(lane, raw, post).await;
        };
        let message = web::first_chat_message(&aggregated);
        let calls = web::hosted_web_calls_from_message(&message, Some(plan));
        let all_calls = message
            .get("tool_calls")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        // A mixed answer (web call plus a call the client owns) is passed through whole:
        // executing only the web half would leave a tool call no result answers.
        if calls.is_empty() || all_calls != calls.len() {
            return serve_claude_raw(lane, raw, post).await;
        }
        if round >= web::MAX_ROUNDS {
            // The closing round still asks for a tool it cannot show: keep the model's own text
            // and drop the gateway-owned call.
            let stripped = web::strip_hosted_web_calls(&aggregated, Some(plan));
            let served = web::serve_hosted_web(
                &HostedReq {
                    stream: lane.req.stream,
                    web: None,
                },
                None,
                Some(stripped),
            );
            return serve_hosted(&lane.req, served, post, false).await;
        }
        let results = web::execute_hosted_web_calls(tools.as_deref(), &calls).await;
        match append_claude_web_results(&current, &calls, &results) {
            Ok(next) => current = next,
            Err(_) => return serve_claude_raw(lane, raw, post).await,
        }
    }
    unreachable!("the round loop only exits by return")
}

/// The OpenCode family's entry point (Go `ForwardOpencode`, `ForwardOpencodeGo`, `ForwardOpencodeZen`).
pub(crate) async fn execute(mut req: ExecRequest) -> Result<ExecResponse> {
    crate::openai_normalize::drop_rejected_temperature(&req.model, &mut req.body);
    match req.provider.as_str() {
        "opencode-go" => forward_go(req).await,
        "opencode-zen" => forward_zen(req).await,
        _ => forward_free(req).await,
    }
}

#[cfg(test)]
mod opencode_batch_tests {
    use super::*;

    // go: internal/proxy/executor/opencode_test.go::TestOpenCodeInferenceBase
    #[test]
    fn inference_base_matches_go_cases() {
        for (input, expected) in [
            ("https://opencode.ai/zen/v1/chat/completions", "https://opencode.ai/inference/openai/v1"),
            ("https://opencode.ai/zen/v1", "https://opencode.ai/inference/openai/v1"),
            ("http://127.0.0.1:9000/zen/v1/chat/completions", "http://127.0.0.1:9000/inference/openai/v1"),
            ("http://127.0.0.1:9000", "http://127.0.0.1:9000"),
            ("https://relay.example/api", "https://relay.example/api"),
            ("https://opencode.ai/inference/openai/v1", "https://opencode.ai/inference/openai/v1"),
            ("https://opencode.ai/inference/v1", "https://opencode.ai/inference/openai/v1"),
        ] {
            assert_eq!(inference_base(input), expected, "{input}");
        }
    }

    // go: internal/proxy/executor/opencode_test.go::TestOpenCodeMessagesInferenceBase
    #[test]
    fn messages_inference_base_matches_go_cases() {
        for (input, expected) in [
            ("https://opencode.ai/zen/v1/chat/completions", "https://opencode.ai/inference/v1"),
            ("https://opencode.ai/zen/v1/messages", "https://opencode.ai/inference/v1"),
            ("https://opencode.ai/inference/openai/v1", "https://opencode.ai/inference/v1"),
            ("https://opencode.ai/inference/v1", "https://opencode.ai/inference/v1"),
            ("http://127.0.0.1:9000", "http://127.0.0.1:9000"),
            ("https://relay.example/api", "https://relay.example/api"),
        ] {
            assert_eq!(messages_inference_base(input), expected, "{input}");
        }
    }

    // go: internal/proxy/executor/opencode_test.go::TestIsOpencodeResponsesModel
    #[test]
    fn responses_model_matches_go_cases() {
        for (model, expected) in [
            ("muse-spark-1.2-contributor-free", true),
            ("muse-spark-1.3-contributor-free", true),
            ("muse-spark-1.3-contributor-free(xhigh)", true),
            ("muse-spark-1.4-contributor-free", true),
            ("muse-spark-2.0-contributor-free", true),
            ("muse-ember-1.1-free", true),
            ("muse-ember-1.0", true),
            ("muse-ember-9.9-free", true),
            ("muse-wonder-1.0", true),
            ("jev-1.13-free", false),
            ("space-bunny-free", false),
            ("big-pickle", false),
            ("grok-4.6", false),
            ("gpt-5.6-luna", false),
            ("", false),
        ] {
            assert_eq!(is_responses_model(model), expected, "{model}");
        }
    }

    // go: internal/proxy/executor/opencode_test.go::TestGoTargetFormat
    #[test]
    fn go_target_format_matches_go_cases() {
        for (model, client, expected) in [
            ("muse-spark-1.3-contributor", ClientFormat::Chat, WireFormat::OpenAiResponses),
            ("grok-4.6", ClientFormat::Chat, WireFormat::OpenAiResponses),
            ("grok-4.5", ClientFormat::Chat, WireFormat::OpenAiResponses),
            ("grok-4.7", ClientFormat::Chat, WireFormat::OpenAiResponses),
            ("gpt-5.6-luna", ClientFormat::Chat, WireFormat::OpenAiResponses),
            ("gpt-6-luna", ClientFormat::Chat, WireFormat::OpenAiResponses),
            ("deepseek-v4.1-flash", ClientFormat::Chat, WireFormat::OpenAi),
            ("deepseek-v4.1-flash", ClientFormat::Responses, WireFormat::OpenAiResponses),
            ("deepseek-v4-pro", ClientFormat::Chat, WireFormat::OpenAi),
            ("deepseek-v4-pro", ClientFormat::Responses, WireFormat::OpenAiResponses),
            ("claude-haiku-5-5", ClientFormat::Chat, WireFormat::Claude),
            ("some-future-model", ClientFormat::Chat, WireFormat::OpenAi),
        ] {
            assert_eq!(target_format("opencode-go", model, client), expected, "{model}, {client:?}");
        }
    }

    // go: internal/proxy/executor/opencode_test.go::TestIsOpencodeFreeModel
    #[test]
    fn free_model_matches_go_cases() {
        for (model, expected) in [
            ("big-pickle", false),
            ("big-pickle(high)", false),
            ("longcat-2.5-preview-free", true),
            ("longcat-2.5-preview-free(thinking)", true),
            ("deepseek-v4-flash-free", true),
            ("muse-spark-1.3-contributor-free", true),
            ("space-bunny-free", true),
            ("jev-1.13-free", true),
            ("deepseek-v4-pro", false),
            ("grok-4.6", false),
            ("gpt-5.6-luna", false),
            ("", false),
        ] {
            assert_eq!(is_free_model(model), expected, "{model}");
        }
    }

    // go: internal/proxy/executor/opencode_test.go::TestNormalizeMuseSparkResponsesBody_ReasoningAndToolChoice
    #[test]
    fn muse_spark_responses_normalization_matches_go_contract() {
        let raw = br#"{
            "model":"muse-spark-1.3-contributor-free","reasoning_effort":"max",
            "tool_choice":{"type":"function","function":{"name":"shell"}},
            "input":[
                {"type":"message","role":"user","content":"hi"},
                {"type":"reasoning","encrypted_content":"ENCRYPTED_BLOB","text":"thinking"},
                {"type":"function_call","name":"read","encrypted_content":"BLOB_2"}
            ]
        }"#;
        let output: Value = serde_json::from_slice(&normalize_muse_spark_responses_body(raw, "muse-spark-1.3-contributor-free")).unwrap();
        assert_eq!(output["tool_choice"], "auto");
        assert_eq!(output["reasoning"]["effort"], "xhigh");
        assert_eq!(output["reasoning"]["summary"], "auto");
        let input = output["input"].as_array().expect("input array");
        assert_eq!(input.len(), 2);
        assert!(input[1].get("encrypted_content").is_none());
    }

    // go: internal/proxy/executor/opencode_test.go::TestNormalizeMuseSparkResponsesBody_ReasoningNesting
    #[test]
    fn muse_spark_reasoning_nesting_matches_go_cases() {
        struct Case {
            name: &'static str,
            model: &'static str,
            body: &'static str,
            effort: Option<&'static str>,
            summary: Option<&'static str>,
        }
        for case in [
            Case { name: "top-level high", model: "deepseek-v4.1-flash", body: r#"{"model":"deepseek-v4.1-flash","reasoning_effort":"high","input":[]}"#, effort: Some("high"), summary: Some("auto") },
            Case { name: "nested summary preserved", model: "deepseek-v4.1-flash", body: r#"{"model":"deepseek-v4.1-flash","reasoning":{"effort":"high","summary":"concise"},"input":[]}"#, effort: Some("high"), summary: Some("concise") },
            Case { name: "nested none", model: "deepseek-v4.1-flash", body: r#"{"model":"deepseek-v4.1-flash","reasoning":{"effort":"none"},"input":[]}"#, effort: None, summary: None },
            Case { name: "top-level none", model: "deepseek-v4.1-flash", body: r#"{"model":"deepseek-v4.1-flash","reasoning_effort":"none","input":[]}"#, effort: None, summary: None },
            Case { name: "Muse Spark high", model: "muse-spark-1.3", body: r#"{"model":"muse-spark-1.3","reasoning_effort":"high","input":[]}"#, effort: Some("high"), summary: Some("auto") },
        ] {
            let output: Value = serde_json::from_slice(&normalize_muse_spark_responses_body(case.body.as_bytes(), &format!("oc/{}", case.model))).unwrap();
            if case.effort.is_none() {
                assert!(output.get("reasoning").is_none(), "{}: reasoning must be omitted: {output}", case.name);
            }
            assert_eq!(output.pointer("/reasoning/effort").and_then(Value::as_str), case.effort, "{}", case.name);
            assert_eq!(output.pointer("/reasoning/summary").and_then(Value::as_str), case.summary, "{}", case.name);
            assert!(output.get("reasoning_effort").is_none(), "{}: {output}", case.name);
        }
    }

    // go: internal/proxy/executor/opencode_test.go::TestEnsureMessagesMaxTokens, with the default of
    // Busbar 1 in place of Go's 4096.
    #[test]
    fn ensure_messages_max_tokens_matches_go_cases() {
        for (name, input, expected) in [
            ("missing defaults", json!({"model":"oc/claude-sonnet-4-5","messages":[{"role":"user","content":"hi"}]}), 64_000),
            ("zero defaults", json!({"model":"claude-sonnet-4-5","max_tokens":0,"messages":[{"role":"user","content":"hi"}]}), 64_000),
            ("completion token fallback", json!({"model":"claude-sonnet-4-5","max_completion_tokens":2048,"messages":[{"role":"user","content":"hi"}]}), 2048),
            ("positive preserved", json!({"model":"claude-sonnet-4-5","max_tokens":1024,"messages":[{"role":"user","content":"hi"}]}), 1024),
        ] {
            let output = ensure_messages(&input, "claude", "claude-sonnet-4-5");
            assert_eq!(output["model"], "claude-sonnet-4-5", "{name}");
            assert_eq!(output["max_tokens"], expected, "{name}");
        }
    }

    // go: internal/proxy/executor/opencode_test.go::TestEnsureMessagesMaxTokens_ConvertsOpenAIToolsAndSystem
    #[test]
    fn ensure_messages_converts_openai_tools_and_system() {
        let input = json!({
            "model":"combo-wombo",
            "messages":[{"role":"system","content":"You are a helpful assistant."},{"role":"user","content":"What is the weather?"}],
            "tools":[{"type":"function","function":{"name":"read","description":"Read file","parameters":{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}}}],
            "tool_choice":"auto","max_completion_tokens":16384,"stream_options":{"include_usage":true},"store":false,"reasoning_effort":"xhigh"
        });
        let output = ensure_messages(&input, "claude", "claude-sonnet-4-5");
        assert_eq!(output["model"], "claude-sonnet-4-5");
        assert_eq!(output["max_tokens"], 33792);
        assert!(output.get("max_completion_tokens").is_none());
        assert_eq!(output["system"], "You are a helpful assistant.");
        let messages = output["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0]["role"], "user");
        let tools = output["tools"].as_array().expect("tools array");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "read");
        assert_eq!(tools[0]["description"], "Read file");
        assert!(tools[0].get("input_schema").is_some());
        assert!(tools[0].get("function").is_none());
        assert!(tools[0].get("type").is_none());
        assert_eq!(output["tool_choice"]["type"], "auto");
        for key in ["stream_options", "store", "reasoning_effort"] {
            assert!(output.get(key).is_none(), "{key} survived: {output}");
        }
    }

    // go: internal/proxy/executor/opencode_test.go::TestBuildResponsesBody_EmptyArrayInput
    #[test]
    fn responses_builder_replaces_empty_input_with_placeholder() {
        let raw = br#"{"model":"muse-spark-1.3","input":[],"max_output_tokens":100}"#;
        let output: Value = serde_json::from_slice(&build_responses_body(raw).unwrap()).unwrap();
        assert!(!output["input"].as_array().unwrap().is_empty(), "{}", output);
    }

    fn zen_responses_request(body: Value) -> ExecRequest {
        crate::go_tests::exec::exec(
            "opencode-zen", "deepseek-v4-pro", "http://127.0.0.1:1/chat/completions",
            ProviderFormat::OpenAi, ClientFormat::Responses, body, false,
        )
    }

    // go: internal/proxy/executor/opencode_zen_allowed_tools_test.go::TestZenChatLaneBodyAllowedToolsStatus
    #[test]
    fn zen_allowed_tools_empty_list_refuses_with_local_bad_request() {
        let request = zen_responses_request(json!({
            "input":"hi",
            "tools":[{"type":"function","name":"get_weather","parameters":{"type":"object"}}],
            "tool_choice":{"type":"allowed_tools","mode":"auto","tools":[]}
        }));
        let error = zen_chat_lane_body(&request).unwrap_err();
        let Error::Upstream { status, body } = error else { panic!("expected local 400 upstream error, got {error}") };
        assert_eq!(status, 400);
        assert!(body.contains("invalid tool choice"), "error should identify invalid allowed_tools: {body}");
    }

    #[test]
    fn tools_added_for_the_messages_lane_use_its_shape() {
        let added = json!({"messages": [], "tool_choice": "none", "tools": [
            {"name": "mine", "description": "d", "input_schema": {"type": "object"}},
            {"type": "function", "function": {"name": "read", "description": "x", "parameters": {"type": "object"}}},
            {"type": "function", "name": "glob", "description": "y", "parameters": {"type": "object"}},
        ]});
        let body: Value = serde_json::from_slice(&messages_tools(added.to_string().into_bytes())).unwrap();
        assert_eq!(body["tool_choice"], json!({"type": "none"}));
        for (tool, name) in body["tools"].as_array().unwrap().iter().zip(["mine", "read", "glob"]) {
            assert_eq!(tool["name"], name);
            assert!(tool["input_schema"].is_object() && tool.get("function").is_none() && tool.get("parameters").is_none(), "{tool}");
        }
    }

    // go: internal/proxy/executor/opencode_zen_missing_role_test.go::TestZenChatLaneBodyMissingRoleStatus
    #[test]
    fn zen_missing_role_refuses_with_client_error() {
        let request = zen_responses_request(json!({"input":[{"type":"message","content":"hi"}]}));
        let error = zen_chat_lane_body(&request).unwrap_err();
        let Error::Upstream { status, body } = &error else { panic!("expected local 400 upstream error, got {error}") };
        assert_eq!(*status, 400);
        assert!(body.contains("input[0].role"), "error should name missing role: {body}");
        assert!(error.to_string().contains("Missing required parameter: 'input[0].role'"));
    }

    // go: internal/proxy/executor/opencode_zen_missing_role_test.go::TestZenChatLaneBodyValidRolesConvert
    #[test]
    fn zen_valid_role_responses_body_converts_to_chat() {
        let request = zen_responses_request(json!({"input":[{"type":"message","role":"user","content":"hi"}]}));
        let converted = zen_chat_lane_body(&request).expect("valid role converts");
        let output: Value = serde_json::from_slice(&converted).unwrap();
        assert!(!converted.is_empty());
        assert_eq!(output["messages"][0]["role"], "user");
        assert_eq!(output["messages"][0]["content"], "hi");
    }
}
// go: internal/proxy/executor/opencode_gate_shape_test.go::TestOpencodeResponsesBodySetsPromptCacheKey
#[cfg(test)]
#[test]
fn responses_body_sets_prompt_cache_key() {
    // The CLI carries prompt_cache_key=<root session> on every Responses request (opencode v2.6.4);
    // the free lane must set the value its session headers travel on.
    let req = crate::go_tests::exec::exec(
        "opencode",
        "oc/muse-ember-1.1-free",
        "http://127.0.0.1:1/chat/completions",
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        json!({"model":"oc/muse-ember-1.1-free","messages":[{"role":"user","content":"hi"}],"max_tokens":16}),
        false,
    );
    let session = SessionReq {
        session_id: &req.session_id,
        connection_id: &req.connection_id,
        proxy_url: req.proxy_url.as_deref(),
    };
    let want = session::hint(&session, true);
    let shaped = responses_lane_body(&req, "oc/muse-ember-1.1-free", "muse-ember-1.1-free", &want)
        .expect("opencodeResponsesBody");
    let parsed: Value = serde_json::from_slice(&shaped.body).expect("decode shaped body");
    let key = parsed["prompt_cache_key"].as_str().unwrap_or_default();
    assert!(!key.is_empty(), "prompt_cache_key missing from shaped Responses body");
    assert_eq!(key, want, "prompt_cache_key must be the session hint");
    assert!(
        identity::is_canonical_session(key),
        "prompt_cache_key {key:?} is not a canonical OpenCode session id"
    );
}
