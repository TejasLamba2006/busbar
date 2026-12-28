use super::jailbreak_sync::{self, SyncSource};
use crate::ApiState;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use busbar_db::repo::{
    JailbreakDoc, JailbreakKeyword, explain_jailbreak_doc, normalize_jailbreak_keywords,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/jailbreak", get(get_doc).put(save_doc))
        .route("/api/jailbreak/presets", get(presets).put(save_preset))
        .route("/api/jailbreak/presets/{id}", delete(delete_preset))
        .route(
            "/api/jailbreak/presets/{id}/duplicate",
            post(duplicate_preset),
        )
        .route(
            "/api/jailbreak/models",
            get(models).put(set_model).delete(delete_model),
        )
        .route("/api/jailbreak/models/catalog", get(model_catalog))
        .route(
            "/api/jailbreak/keys/model",
            put(set_key_model).delete(delete_key_model),
        )
        .route("/api/jailbreak/keys/bindings", get(bindings))
        .route("/api/jailbreak/excludes", get(excludes).put(save_excludes))
        .route("/api/jailbreak/import", post(import_doc))
        .route("/api/jailbreak/resolve", post(resolve))
        .route("/api/jailbreak/usage", get(usage))
        .route("/api/jailbreak/presets/order", put(reorder))
        .route("/api/jailbreak/preview", post(preview))
        .route("/api/jailbreak/presets/upload", post(upload_preset))
        .route(
            "/api/jailbreak/sync/sources",
            get(sync_sources).put(save_sync_sources),
        )
        .route("/api/jailbreak/sync/run", post(sync_run))
        .route("/api/jailbreak/github", get(github_status))
        .route("/api/jailbreak/github/token", put(save_github_token))
}

async fn sync_sources(State(state): State<ApiState>) -> Response {
    match jailbreak_sync::list_sources(&state.repo) {
        Ok(sources) => (StatusCode::OK, Json(json!({"sources":sources}))).into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}
#[derive(Deserialize)]
struct SourcesInput {
    #[serde(default)]
    sources: Vec<SyncSource>,
}
async fn save_sync_sources(
    State(state): State<ApiState>,
    request: axum::extract::Request,
) -> Response {
    let input = match parse::<SourcesInput>(request.into_body()).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    let mut input = input;
    for (index, source) in input.sources.iter_mut().enumerate() {
        source.target = source.target.trim().to_owned();
        source.branch = source.branch.trim().to_owned();
        if source.id.is_empty() {
            source.id = format!("src-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default());
        }
        if source.target.is_empty() {
            return error(
                StatusCode::BAD_REQUEST,
                format!("source {} has no target", index + 1),
            );
        }
        if let Err(reason) = jailbreak_sync::parse_target(&source.target) {
            return error(
                StatusCode::BAD_REQUEST,
                format!("source {:?}: {reason}", source.target),
            );
        }
    }
    match jailbreak_sync::save_sources(&state.repo, &input.sources) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"sources":input.sources,"ok":true})),
        )
            .into_response(),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}
/// Go `HandleRunJailbreakSync`: one pass now, reported per source. 503 until the worker is started,
/// 409 for a pass that is already running or could not read or write the source list.
async fn sync_run() -> Response {
    let Some(worker) = jailbreak_sync::worker() else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "preset sync is not configured");
    };
    match worker.run().await {
        Ok(outcomes) => (StatusCode::OK, Json(json!({"outcomes":outcomes,"ok":true}))).into_response(),
        Err(err) => error(StatusCode::CONFLICT, err.to_string()),
    }
}
async fn github_status(State(state): State<ApiState>) -> Response {
    let stored = match state.repo.get_kv(jailbreak_sync::SCOPE, jailbreak_sync::GITHUB_TOKEN_KEY) {
        Ok(value) => value.trim().to_owned(),
        Err(err) => return error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let env_set = |key: &str| std::env::var(key).is_ok_and(|value| !value.trim().is_empty());
    let env_token = env_set("GITHUB_TOKEN");
    let importer = &*jailbreak_sync::DEFAULT_IMPORTER;
    let (cached, cache_max) = importer.cache_stats();
    (StatusCode::OK,Json(json!({"tokenSet":!stored.is_empty()||env_token,"cached":cached,"cacheMax":cache_max,"source":if !stored.is_empty(){"dashboard"}else if env_token{"environment"}else{"none"},"apiBase":importer.api_base(),"rawBase":importer.raw_base(),"envToken":env_token,"envMirror":env_set("GITHUB_API_MIRROR")||env_set("GITHUB_RAW_MIRROR")}))).into_response()
}
#[derive(Deserialize)]
struct GithubToken {
    #[serde(default)]
    token: String,
}
async fn save_github_token(
    State(state): State<ApiState>,
    request: axum::extract::Request,
) -> Response {
    let input = match parse::<GithubToken>(request.into_body()).await {
        Ok(value) => value,
        Err(error) => return error,
    };
    let token = input.token.trim();
    match state.repo.set_kv(jailbreak_sync::SCOPE, jailbreak_sync::GITHUB_TOKEN_KEY, token) {
        Ok(()) => {
            // The importer in force picks it up on its next request; the env var still wins for a
            // process that has one.
            let env = std::env::var("GITHUB_TOKEN").unwrap_or_default();
            jailbreak_sync::DEFAULT_IMPORTER
                .set_github_token(if token.is_empty() { env.trim() } else { token });
            (
                StatusCode::OK,
                Json(json!({"ok":true,"tokenSet":!token.is_empty()})),
            )
                .into_response()
        }
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}
async fn upload_preset(
    State(state): State<ApiState>,
    mut multipart: axum::extract::Multipart,
) -> Response {
    let Ok(Some(field)) = multipart.next_field().await else {
        return error(StatusCode::BAD_REQUEST, "missing file field");
    };
    if field.name() != Some("file") {
        return error(StatusCode::BAD_REQUEST, "missing file field");
    }
    let filename = field.file_name().unwrap_or_default().to_owned();
    let bytes = match field.bytes().await {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read file"),
    };
    if bytes.len() > 512 * 1024 {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "file exceeds 524288 bytes");
    }
    let name = filename.rsplit(['/', '\\']).next().unwrap_or_default();
    if name.is_empty() || matches!(name, "." | "..") {
        return error(StatusCode::BAD_REQUEST, "file has no usable name");
    }
    let prompt = String::from_utf8_lossy(&bytes);
    match jailbreak_sync::save_imported_preset(&state.repo, name, &format!("upload:{name}"), &prompt, &std::collections::HashSet::new()) {
        Ok(preset) => (StatusCode::OK, Json(json!({"ok":true,"preset":preset}))).into_response(),
        Err(reason) if reason.starts_with("prompt is empty:") => error(StatusCode::BAD_REQUEST, reason),
        Err(reason) => error(StatusCode::INTERNAL_SERVER_ERROR, reason),
    }
}
async fn import_doc(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    import_doc_with_importer(state, request, jailbreak_sync::DEFAULT_IMPORTER.clone()).await
}

async fn import_doc_with_importer(
    state: ApiState,
    request: axum::extract::Request,
    importer: std::sync::Arc<jailbreak_sync::Importer>,
) -> Response {
    #[derive(Deserialize)]
    struct Input {
        target: String,
        #[serde(default)]
        name: String,
    }
    let bytes = match to_bytes(request.into_body(), 4 * 1024).await {
        Ok(bytes) => bytes,
        Err(err) => return error(StatusCode::BAD_REQUEST, err.to_string()),
    };
    let input = match serde_json::from_slice::<Input>(&bytes) {
        Ok(value) => value,
        Err(err) => return error(StatusCode::BAD_REQUEST, err.to_string()),
    };
    let target = input.target.trim().to_owned();
    if target.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "missing target: want owner/repo, a github.com URL, or any http(s) URL",
        );
    }
    if let Err(reason) = jailbreak_sync::parse_target(&target) {
        return error(StatusCode::BAD_REQUEST, reason.to_string());
    }
    match importer.import_presets(&state.repo, &target, &input.name).await {
        Ok(result) => (StatusCode::OK, Json(json!({"ok":true,"source":result.source,"imported":result.imported,"refused":result.refused}))).into_response(),
        Err(reason) => error(StatusCode::BAD_GATEWAY, reason),
    }
}
fn error(s: StatusCode, m: impl Into<String>) -> Response {
    crate::media::error_json::json_error(s, m)
}
/// Go `encoding/json/v2` `omitempty` on `db.JailbreakDoc`: null, "", [] and {} drop out; 0 and false stay.
fn doc_json(doc: &JailbreakDoc) -> Value {
    let mut value = serde_json::to_value(doc).unwrap_or(Value::Null);
    if let Value::Object(map) = &mut value {
        map.retain(|key, v| {
            key == "prompt"
                || !(v.is_null()
                || v.as_str() == Some("")
                || v.as_array().is_some_and(Vec::is_empty)
                || v.as_object().is_some_and(serde_json::Map::is_empty))
        });
    }
    value
}

/// Go `maxJailbreakBodyBytes`: an uploaded .md prompt is generous but bounded.
const MAX_BODY: usize = 512 * 1024;

/// Reads a `JailbreakDoc` body; every field is optional, as in Go's `json.Unmarshal`.
async fn parse_doc(b: Body) -> Result<JailbreakDoc, Response> {
    let bytes = to_bytes(b, MAX_BODY)
        .await
        .map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))?;
    let mut value: Value =
        serde_json::from_slice(&bytes).map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))?;
    if let Value::Object(map) = &mut value {
        map.entry("prompt").or_insert_with(|| json!(""));
    }
    serde_json::from_value(value).map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))
}

fn normalize_rules(list: &[Value]) -> Result<Vec<Value>, Response> {
    let rules = list
        .iter()
        .map(|v| serde_json::from_value::<JailbreakKeyword>(v.clone()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))?;
    normalize_jailbreak_keywords(&rules)
        .map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))?
        .into_iter()
        .map(serde_json::to_value)
        .collect::<Result<_, _>>()
        .map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))
}

/// Go `validateJailbreakRules`: normalizes both rule lists and rejects incoherent placement.
fn validate_rules(doc: &mut JailbreakDoc) -> Result<(), Response> {
    let bad = |m: String| error(StatusCode::BAD_REQUEST, m);
    doc.keywords = normalize_rules(&doc.keywords)?;
    doc.excludes = normalize_rules(&doc.excludes)?;
    match doc.position.as_str() {
        "" | "system" | "append" => {}
        other => {
            return Err(bad(format!(
                "unknown position {other:?}: want \"system\", \"append\" or empty for the legacy prepend"
            )));
        }
    }
    match doc.mode.as_str() {
        "" | "chat" => {}
        other => {
            return Err(bad(format!(
                "unknown mode {other:?}: want \"chat\" or empty for a system prompt"
            )));
        }
    }
    if doc.mode == "chat" && doc.position == "append" {
        return Err(bad("mode \"chat\" has no system prompt to append to; leave position empty or use \"system\"".into()));
    }
    Ok(())
}

/// Go `slugify`: file-name style ids from a preset name or upload name.
pub(super) fn slugify(raw: &str) -> String {
    let raw = [".md", ".markdown", ".txt"]
        .iter()
        .find_map(|ext| raw.strip_suffix(ext))
        .unwrap_or(raw);
    let mut out = String::new();
    for ch in raw.to_lowercase().chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_owned();
    if out.is_empty() {
        return format!("preset-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default());
    }
    out
}

fn text_field(doc: &JailbreakDoc, key: &str) -> String {
    doc.extra.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// Reads a small JSON body (Go `io.LimitReader(r.Body, 4*1024)` handlers).
async fn parse_small<T: for<'de> Deserialize<'de>>(r: axum::extract::Request) -> Result<T, Response> {
    let bytes = to_bytes(r.into_body(), 4 * 1024)
        .await
        .map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|e| error(StatusCode::BAD_REQUEST, e.to_string()))
}

async fn parse<T: for<'de> Deserialize<'de>>(b: Body) -> Result<T, Response> {
    let b = to_bytes(b, 2 * 1024 * 1024)
        .await
        .map_err(|_| error(StatusCode::BAD_REQUEST, "failed to read body"))?;
    serde_json::from_slice(&b).map_err(|_| error(StatusCode::BAD_REQUEST, "invalid JSON"))
}
async fn get_doc(State(s): State<ApiState>) -> Response {
    match s.repo.get_jailbreak_doc() {
        Ok(v) => (StatusCode::OK, Json(doc_json(&v))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn save_doc(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let mut v = match parse_doc(r.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if let Err(e) = validate_rules(&mut v) {
        return e;
    }
    v.id = "default".into();
    match s.repo.save_jailbreak_doc(&v) {
        Ok(()) => (StatusCode::OK, Json(json!({"ok":true,"doc":doc_json(&v)}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn presets(State(s): State<ApiState>) -> Response {
    match s.repo.list_jailbreak_presets() {
        Ok(v) => (StatusCode::OK, Json(v.iter().map(doc_json).collect::<Vec<_>>())).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn save_preset(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let mut v = match parse_doc(r.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if v.id.is_empty() {
        let base = if v.name.is_empty() { text_field(&v, "source") } else { v.name.clone() };
        v.id = slugify(&base);
    }
    if v.name.is_empty() {
        let source = text_field(&v, "source");
        v.name = if source.is_empty() { v.id.clone() } else { source };
    }
    if let Err(e) = validate_rules(&mut v) {
        return e;
    }
    match s.repo.save_jailbreak_preset(&v) {
        Ok(()) => (StatusCode::OK, Json(json!({"ok":true,"preset":doc_json(&v)}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn delete_preset(State(s): State<ApiState>, Path(id): Path<String>) -> Response {
    match s.repo.delete_jailbreak_preset(&id) {
        Ok(()) => (StatusCode::OK, Json(json!({"ok":true,"id":id}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn models(State(s): State<ApiState>) -> Response {
    match s.repo.list_jailbreak_model_configs() {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn model_catalog(State(s): State<ApiState>) -> Response {
    let connections = match s.repo.get_provider_connections("", true) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let mut models = std::collections::BTreeSet::new();
    for connection in connections {
        if let Some(ids) = busbar_providers::models::provider_models_for(&connection.provider) {
            let alias = busbar_providers::registry::provider_alias(&connection.provider);
            models.extend(ids.iter().map(|id| format!("{alias}/{id}")));
        }
    }
    for model in match s.repo.get_custom_models() {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    } {
        models.insert(format!("{}/{}", model.provider_alias, model.id));
    }
    (
        StatusCode::OK,
        Json(json!({"models":models.into_iter().collect::<Vec<_>>()})),
    )
        .into_response()
}

async fn usage(State(s): State<ApiState>) -> Response {
    match s.repo.jailbreak_usage() {
        Ok(v) => (StatusCode::OK, Json(json!({"usage":v}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct Reorder {
    order: Vec<String>,
}
async fn reorder(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let input = match parse::<Reorder>(r.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if input.order.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing order");
    }
    if input.order.len() > 200 {
        return error(StatusCode::BAD_REQUEST, "too many presets");
    }
    match s.repo.reorder_jailbreak_presets(&input.order) {
        Ok(()) => (StatusCode::OK, Json(json!({"ok":true}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Duplicate {
    id: Option<String>,
}
async fn duplicate_preset(
    State(s): State<ApiState>,
    Path(id): Path<String>,
    r: axum::extract::Request,
) -> Response {
    let source = match s.repo.get_jailbreak_preset(&id) {
        Ok(Some(v)) => v,
        Ok(None) => return error(StatusCode::NOT_FOUND, "preset not found"),
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    let bytes = match to_bytes(r.into_body(), 4096).await {
        Ok(v) => v,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let requested = if bytes.is_empty() {
        None
    } else {
        match serde_json::from_slice::<Duplicate>(&bytes) {
            Ok(v) => v.id,
            Err(_) => return error(StatusCode::BAD_REQUEST, "invalid JSON"),
        }
    };
    let new_id = match requested
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
    {
        Some(value) => value,
        None => {
            let base = if source.id.is_empty() {
                source.name.to_lowercase().replace(' ', "-")
            } else {
                source.id.clone()
            };
            let mut candidate = format!("{base}-copy");
            let mut index = 2;
            while s
                .repo
                .get_jailbreak_preset(&candidate)
                .ok()
                .flatten()
                .is_some_and(|doc| !doc.prompt.is_empty())
            {
                candidate = format!("{base}-copy-{index}");
                index += 1;
            }
            candidate
        }
    };
    if new_id == source.id {
        return error(
            StatusCode::BAD_REQUEST,
            "duplicate id must differ from the source",
        );
    }
    // Go copies the prompt, kind, safety switch, source and both rule lists; placement and sync identity stay behind.
    let extra = ["kind", "source"]
        .into_iter()
        .filter_map(|key| Some((key.to_owned(), source.extra.get(key)?.clone())))
        .collect();
    let clone = JailbreakDoc {
        id: new_id,
        name: format!("{} (copy)", source.name),
        prompt: source.prompt,
        gemini_safety: source.gemini_safety,
        keywords: source.keywords,
        excludes: source.excludes,
        extra,
        ..Default::default()
    };
    match s.repo.save_jailbreak_preset(&clone) {
        Ok(()) => (StatusCode::OK, Json(json!({"ok":true,"preset":doc_json(&clone)}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    id: String,
    api_key_id: Option<String>,
    messages: Option<Vec<Value>>,
}
async fn preview(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let input = match parse::<Preview>(r.into_body()).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let id = input.id.trim();
    if id.is_empty() || id.chars().count() > 300 {
        return error(StatusCode::BAD_REQUEST, "invalid model id");
    }
    let ids = [id];
    let matched =
        match explain_jailbreak_doc(&s.repo, input.api_key_id.as_deref().unwrap_or(""), &ids) {
            Ok(v) => v,
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        };
    let mut messages = input.messages.unwrap_or_default();
    let mut out = json!({"injected":matched.injected,"reason":matched.reason,"messages":messages});
    if matched.injected
        && let Some(preset_id) = matched.preset_id
        && let Ok(Some(doc)) = s.repo.get_jailbreak_preset(&preset_id)
        && !doc.prompt.is_empty()
    {
        messages.insert(0, json!({"role":"system","content":doc.prompt}));
        out = json!({"injected":true,"reason":matched.reason,"presetId":doc.id,"presetName":doc.name,"prompt":doc.prompt,"messages":messages});
    }
    (StatusCode::OK, Json(out)).into_response()
}
/// Go's `enabled`/`presetId` rule: an explicit switch wins; otherwise a preset other than off/none arms it.
fn binding_state(enabled: Option<bool>, preset_id: &str) -> (bool, String) {
    let enabled = enabled.unwrap_or(!preset_id.is_empty() && preset_id != "off" && preset_id != "none");
    let preset = if enabled && (preset_id.is_empty() || preset_id == "on") {
        "default".to_owned()
    } else {
        preset_id.to_owned()
    };
    (enabled, preset)
}

fn invalid_model_id(id: &str) -> Option<Response> {
    (id.is_empty() || id.len() > 300).then(|| error(StatusCode::BAD_REQUEST, "invalid model id"))
}

fn invalid_key_id(id: &str) -> Option<Response> {
    (id.is_empty() || id.len() > 100).then(|| error(StatusCode::BAD_REQUEST, "invalid api key id"))
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct ModelBinding {
    id: String,
    preset_id: String,
    enabled: Option<bool>,
}
async fn set_model(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let v = match parse_small::<ModelBinding>(r).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if let Some(bad) = invalid_model_id(&v.id) {
        return bad;
    }
    let (enabled, preset) = binding_state(v.enabled, &v.preset_id);
    match s.repo.set_jailbreak_model_preset(&v.id, &preset, enabled) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"ok":true,"id":v.id,"enabled":enabled,"presetId":preset})),
        )
            .into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct ModelId {
    id: String,
}
async fn delete_model(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let v = match parse_small::<ModelId>(r).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if v.id.trim().is_empty() || v.id.len() > 300 {
        return error(StatusCode::BAD_REQUEST, "invalid model id");
    }
    match s.repo.delete_jailbreak_model(&v.id) {
        Ok(()) => (StatusCode::OK, Json(json!({"ok":true,"id":v.id}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct KeyModel {
    key_id: String,
    id: String,
    preset_id: String,
    enabled: Option<bool>,
}
async fn set_key_model(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let v = match parse_small::<KeyModel>(r).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if let Some(bad) = invalid_key_id(&v.key_id).or_else(|| invalid_model_id(&v.id)) {
        return bad;
    }
    let (enabled, preset) = binding_state(v.enabled, &v.preset_id);
    match s.repo.set_jailbreak_key_model_preset(&v.key_id, &v.id, &preset, enabled) {
        Ok(()) => (
            StatusCode::OK,
            Json(json!({"ok":true,"keyId":v.key_id,"id":v.id,"enabled":enabled,"presetId":preset})),
        )
            .into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn delete_key_model(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let v = match parse_small::<KeyModel>(r).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    if let Some(bad) = invalid_key_id(&v.key_id) {
        return bad;
    }
    if v.id.trim().is_empty() || v.id.len() > 300 {
        return error(StatusCode::BAD_REQUEST, "invalid model id");
    }
    match s.repo.delete_jailbreak_key_model(&v.key_id, &v.id) {
        Ok(()) => (StatusCode::OK, Json(json!({"ok":true,"keyId":v.key_id,"id":v.id}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
/// One key's bindings, keyed by the bare model id.
async fn bindings(State(s): State<ApiState>, Query(q): Query<HashMap<String, String>>) -> Response {
    let key_id = q.get("keyId").map(String::as_str).unwrap_or_default();
    if let Some(bad) = invalid_key_id(key_id) {
        return bad;
    }
    match s.repo.list_jailbreak_model_configs() {
        Ok(configs) => {
            let prefix = format!("{key_id}:");
            let out = configs
                .into_iter()
                .filter(|(_, cfg)| cfg.api_key_id == key_id)
                .map(|(k, cfg)| (k.strip_prefix(&prefix).map_or(k.clone(), str::to_owned), cfg))
                .collect::<std::collections::BTreeMap<_, _>>();
            (StatusCode::OK, Json(out)).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn excludes(State(s): State<ApiState>) -> Response {
    match s.repo.get_jailbreak_excludes() {
        Ok(v) => (StatusCode::OK, Json(json!({"excludes":v}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct ExcludeList {
    excludes: Vec<Value>,
}
async fn save_excludes(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let bytes = match to_bytes(r.into_body(), MAX_BODY).await {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let v: ExcludeList = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, e.to_string()),
    };
    let excludes = match normalize_rules(&v.excludes) {
        Ok(v) => v,
        Err(e) => return e,
    };
    let rules = excludes
        .iter()
        .filter_map(|v| serde_json::from_value::<JailbreakKeyword>(v.clone()).ok())
        .collect::<Vec<_>>();
    match s.repo.save_jailbreak_excludes(&rules) {
        Ok(()) => (StatusCode::OK, Json(json!({"ok":true,"excludes":excludes}))).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Resolve {
    api_key_id: String,
    id: String,
}

/// Which preset wins for one model id, and why (Go `HandleExplainJailbreak`).
async fn resolve(State(s): State<ApiState>, r: axum::extract::Request) -> Response {
    let v = match parse_small::<Resolve>(r).await {
        Ok(v) => v,
        Err(e) => return e,
    };
    let id = v.id.trim();
    if id.is_empty() || id.len() > 300 {
        return error(StatusCode::BAD_REQUEST, "invalid model id");
    }
    if v.api_key_id.len() > 100 {
        return error(StatusCode::BAD_REQUEST, "invalid api key id");
    }
    match explain_jailbreak_doc(&s.repo, v.api_key_id.trim(), &[id]) {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod jailbreak_import_tests {
    use super::import_doc_with_importer;
    use crate::{ApiState, admin::jailbreak_sync::Importer};
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
        response::IntoResponse,
        routing::any,
    };
    use serde_json::Value;
    use std::sync::Arc;

    /// A loopback GitHub serving `files` (path -> body) as repository `owner/repo` on `main`, with
    /// the directory entries GitHub emits next to the blobs.
    async fn github_server(files: &'static [(&'static str, &'static str)]) -> String {
        let app = axum::Router::new().route(
            "/{*path}",
            any(move |request: Request<Body>| async move {
                let path = request.uri().path();
                if path == "/repos/owner/repo" {
                    return axum::Json(serde_json::json!({"default_branch":"main"})).into_response();
                }
                if path == "/repos/owner/repo/git/trees/main" {
                    let mut tree = files
                        .iter()
                        .map(|(path, body)| serde_json::json!({"path":path,"type":"blob","size":body.len()}))
                        .collect::<Vec<_>>();
                    let dirs = files
                        .iter()
                        .filter_map(|(path, _)| path.rsplit_once('/').map(|(dir, _)| dir))
                        .collect::<std::collections::BTreeSet<_>>();
                    tree.extend(dirs.into_iter().map(|dir| serde_json::json!({"path":dir,"type":"tree","size":0})));
                    return axum::Json(serde_json::json!({"truncated":false,"tree":tree})).into_response();
                }
                let name = path.strip_prefix("/owner/repo/main/").unwrap_or_default().replace("%20", " ");
                match files.iter().find(|(file, body)| *file == name && !body.is_empty()) {
                    Some((_, body)) => (*body).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });
        base
    }

    async fn invoke(state: &ApiState, importer: Arc<Importer>, body: &str) -> (StatusCode, Value) {
        let request = Request::builder()
            .method("POST")
            .uri("/api/jailbreak/import")
            .header("content-type", "application/json")
            .body(Body::from(body.to_owned()))
            .unwrap();
        let response = import_doc_with_importer(state.clone(), request, importer).await;
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    // go: internal/handlers/dashboard/jailbreak_import_test.go::TestHandleImportJailbreak
    #[tokio::test]
    async fn import_endpoint_rejects_bad_target_and_reports_success() {
        let (_file, state) = crate::admin::test_support::test_state();
        let base = github_server(&[("deepseek v4.md", "HANDLER RULE")]).await;
        let importer = Arc::new(Importer::with_bases(&base, &base, true));
        for (body, expected) in [
            ("{}", StatusCode::BAD_REQUEST),
            (r#"{"target":"ftp://example.com/o/r"}"#, StatusCode::BAD_REQUEST),
            (r#"{"target":"https://nonexistent.invalid/o/r"}"#, StatusCode::BAD_GATEWAY),
        ] {
            let (status, _) = invoke(&state, importer.clone(), body).await;
            assert_eq!(status, expected, "{body}");
        }
        let (status, result) = invoke(&state, importer, r#"{"target":"owner/repo"}"#).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(result["ok"], true);
        assert_eq!(result["source"], "owner/repo@main");
        assert_eq!(result["imported"][0]["id"], "deepseek-v4");
        assert!(result["refused"].is_array());
        assert_eq!(state.repo.get_jailbreak_preset("deepseek-v4").unwrap().unwrap().prompt, "HANDLER RULE");
    }

    // go: internal/handlers/dashboard/jailbreak_import_test.go::TestJailbreakImportSubfolderThroughEndpoint
    #[tokio::test]
    async fn import_endpoint_subfolder_target_imports_only_subfolder_file() {
        let (_file, state) = crate::admin::test_support::test_state();
        let base = github_server(&[("jailbreaks/beam.md", "BEAM RULE"), ("other.md", "OUTSIDE")]).await;
        let importer = Arc::new(Importer::with_bases(&base, &base, true));
        let (status, result) = invoke(
            &state,
            importer,
            r#"{"target":"https://github.com/owner/repo/tree/main/jailbreaks"}"#,
        ).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        let presets = state.repo.list_jailbreak_presets().unwrap();
        assert!(
            presets.len() == 1 && presets[0].prompt == "BEAM RULE",
            "want only the file under jailbreaks/, got {presets:?}"
        );
    }
}
