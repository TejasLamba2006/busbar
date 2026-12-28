//! `GET|POST|DELETE /api/cli-tools/{tool}-settings`: the HTTP surface onto the
//! clientconfig adapters (claude, codex, opencode, droid, crush, kilo, cline,
//! omp; pi has its own handler). The tool id is resolved out of the path, so the
//! adapter table stays the only description of a client.

use std::collections::BTreeMap;

use axum::{
    Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::Response,
    routing::get as get_method,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ApiState;
use crate::media::{
    clientconfig::{self, ModelLimits, Options, Tool, ToolError},
    error_json::json_error,
};

const MAX_COMPACT_MODEL_LEN: usize = 512;
const PLACEHOLDER_KEY: &str = "sk_busbar";

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Query_ {
    home: Option<String>,
    base_url: Option<String>,
    api_key: Option<String>,
    model: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Apply {
    #[serde(default)]
    base_url: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    model: String,
    #[serde(default)]
    tiers: BTreeMap<String, String>,
    #[serde(default)]
    auto_compact_window: String,
    compact_model: Option<String>,
}

fn json_ok(value: Value) -> Response {
    axum::response::IntoResponse::into_response((StatusCode::OK, axum::Json(value)))
}

/// Pulls the client id out of `/api/cli-tools/<tool>-settings`.
fn tool_from_path(path: &str) -> String {
    const PREFIX: &str = "/api/cli-tools/";
    let Some(index) = path.find(PREFIX) else {
        return String::new();
    };
    let rest = &path[index + PREFIX.len()..];
    let rest = rest.strip_suffix("-settings").unwrap_or(rest);
    rest.strip_suffix('/').unwrap_or(rest).to_owned()
}

fn resolve_tool(uri: &Uri) -> Result<Tool, Response> {
    let name = tool_from_path(uri.path());
    if name.is_empty() {
        return Err(json_error(StatusCode::NOT_FOUND, "unknown tool"));
    }
    clientconfig::resolve(&name)
        .map_err(|error| json_error(StatusCode::NOT_FOUND, error.to_string()))
}

/// Installed: the binary is on `PATH` or the config file already exists.
fn installed(tool: Tool, opts: &Options) -> bool {
    if clientconfig::on_path(tool.id()) {
        return true;
    }
    tool.paths(opts)
        .is_ok_and(|files| files.iter().any(|target| target.path.exists()))
}

fn options_from_query(query: &Query_) -> Options {
    let trim = |value: &Option<String>| value.as_deref().unwrap_or_default().trim().to_owned();
    Options {
        home: trim(&query.home),
        base_url: trim(&query.base_url),
        api_key: trim(&query.api_key),
        model: trim(&query.model),
        ..Options::default()
    }
}

fn trim_level_suffix(model: &str) -> &str {
    match model.rfind('(') {
        Some(open) if open > 0 && model.ends_with(')') => &model[..open],
        _ => model,
    }
}

/// Resolves the token capacity the gateway publishes for each named model, from
/// the catalog `/v1/models` serves: exact id, then the id without its `(level)`
/// suffix, then the bare name after the last `/`.
fn attach_model_limits(state: &ApiState, opts: &mut Options, models: &[&str]) {
    let mut wanted: Vec<&str> = Vec::new();
    for model in models.iter().map(|model| model.trim()) {
        if !model.is_empty() && !wanted.contains(&model) {
            wanted.push(model);
        }
    }
    if wanted.is_empty() {
        return;
    }
    let Ok((entries, _)) =
        busbar_chat::model_list::build_models(&state.chat, busbar_chat::model_list::ModelListMode::Catalog, None)
    else {
        return;
    };
    let mut exact: BTreeMap<&str, ModelLimits> = BTreeMap::new();
    let mut bare: BTreeMap<&str, ModelLimits> = BTreeMap::new();
    for entry in &entries {
        let limits = ModelLimits {
            context_window: i64::from(entry.context_length.unwrap_or(0)),
            max_output: i64::from(entry.max_completion_tokens.unwrap_or(0)),
        };
        if limits.context_window == 0 && limits.max_output == 0 {
            continue;
        }
        exact.insert(entry.id.as_str(), limits);
        if let Some((_, name)) = entry.id.rsplit_once('/') {
            bare.entry(name).or_insert(limits);
        }
    }
    for model in wanted {
        let base = trim_level_suffix(model);
        let found = exact
            .get(model)
            .or_else(|| (base != model).then(|| exact.get(base)).flatten())
            .or_else(|| bare.get(model))
            .or_else(|| (base != model).then(|| bare.get(base)).flatten());
        if let Some(limits) = found {
            opts.model_limits.insert(model.to_owned(), *limits);
        }
    }
}

fn plan_files(plans: &[clientconfig::FilePlan]) -> Vec<Value> {
    plans
        .iter()
        .map(|plan| {
            json!({
                "path": plan.file.path,
                "purpose": plan.file.purpose,
                "removeFile": plan.remove_file,
                "edits": plan.edits.iter().map(|edit| json!({"keyPath": edit.path})).collect::<Vec<_>>(),
            })
        })
        .collect()
}

async fn get(State(state): State<ApiState>, uri: Uri, Query(query): Query<Query_>) -> Response {
    let tool = match resolve_tool(&uri) {
        Ok(tool) => tool,
        Err(response) => return response,
    };
    let mut opts = options_from_query(&query);
    let model = opts.model.clone();
    attach_model_limits(&state, &mut opts, &[&model]);
    let files = match tool.paths(&opts) {
        Ok(files) => files,
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    let file_values: Vec<Value> = files
        .iter()
        .map(|target| {
            json!({
                "path": target.path,
                "format": target.format.as_str(),
                "purpose": target.purpose,
            })
        })
        .collect();
    let plan = match tool.plan(&opts) {
        Ok(plan) => plan,
        // A client that has never run on this machine has no config directory:
        // "not installed", not a server fault.
        Err(ToolError::BaseMissing(_)) => {
            return json_ok(json!({
                "tool": tool.id(),
                "installed": false,
                "files": file_values,
                "plan": [],
                "message": "Config directory does not exist yet; applying settings will create it.",
            }));
        }
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    let mut response = json!({
        "tool": tool.id(),
        "installed": installed(tool, &opts),
        "hasBusbar": super::tools_status::has_busbar(tool.id()),
        "files": file_values,
        "plan": plan_files(&plan),
    });
    if let Some(current) = tool
        .current(&opts)
        .filter(|current| current.as_object().is_some_and(|object| !object.is_empty()))
    {
        response["currentConfig"] = current;
    }
    json_ok(response)
}

/// The caller's key, then the first active dashboard key, then none. The
/// placeholder old clients sent is never a credential.
fn resolve_key(state: &ApiState, caller: Option<&str>) -> String {
    let caller = caller.unwrap_or_default().trim();
    if !caller.is_empty() && caller != PLACEHOLDER_KEY && caller != "sk_9router" {
        return caller.to_owned();
    }
    state
        .repo
        .get_api_keys()
        .ok()
        .and_then(|keys| {
            keys.into_iter()
                .filter(|key| key.is_active == 1)
                .map(|key| key.key.trim().to_owned())
                .find(|key| !key.is_empty())
        })
        .unwrap_or_default()
}

fn valid_compact_model(model: &str) -> bool {
    if model.is_empty()
        || model.len() > MAX_COMPACT_MODEL_LEN
        || model.contains(',')
        || model.chars().any(|c| !(' '..='~').contains(&c))
    {
        return false;
    }
    !model.trim().trim_end_matches("[1m]").trim().is_empty()
}

async fn apply(State(state): State<ApiState>, uri: Uri, body: axum::body::Bytes) -> Response {
    let tool = match resolve_tool(&uri) {
        Ok(tool) => tool,
        Err(response) => return response,
    };
    let Ok(request) = serde_json::from_slice::<Apply>(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "Invalid JSON body");
    };
    let base_url = request.base_url.trim().to_owned();
    if base_url.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "baseUrl is required");
    }
    // Refuse an unusable compact model rather than writing a header the router
    // would silently ignore.
    if let Some(model) = request.compact_model.as_deref().map(str::trim)
        && !model.is_empty()
        && !valid_compact_model(model)
    {
        return json_error(StatusCode::BAD_REQUEST, "Invalid compact model");
    }
    let mut opts = Options {
        base_url,
        api_key: resolve_key(&state, request.api_key.as_deref()),
        model: request.model.trim().to_owned(),
        tiers: request.tiers.clone(),
        auto_compact_window: request.auto_compact_window.trim().to_owned(),
        compact_model: request
            .compact_model
            .as_deref()
            .map(|model| model.trim().to_owned()),
        ..Options::default()
    };
    let tier = |name: &str| request.tiers.get(name).cloned().unwrap_or_default();
    let (model, fable, opus, sonnet, haiku) = (
        opts.model.clone(),
        tier("fable"),
        tier("opus"),
        tier("sonnet"),
        tier("haiku"),
    );
    attach_model_limits(&state, &mut opts, &[&model, &fable, &opus, &sonnet, &haiku]);
    match tool.apply(&opts) {
        Ok(result) => json_ok(json!({
            "success": true,
            "tool": tool.id(),
            "changed": result.changed,
            "backups": result.backups,
            "message": "Settings applied",
        })),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

async fn reset(uri: Uri, headers: HeaderMap, Query(query): Query<Query_>) -> Response {
    let tool = match resolve_tool(&uri) {
        Ok(tool) => tool,
        Err(response) => return response,
    };
    let mut opts = options_from_query(&query);
    if opts.base_url.is_empty() {
        let forwarded_https = headers
            .get("x-forwarded-proto")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|proto| proto.eq_ignore_ascii_case("https"));
        let scheme = if forwarded_https { "https" } else { "http" };
        let host = headers
            .get("x-forwarded-host")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(',').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                headers
                    .get(header::HOST)
                    .and_then(|value| value.to_str().ok())
            })
            .unwrap_or_default();
        if !host.is_empty() {
            opts.base_url = format!("{scheme}://{host}");
        }
    }
    match tool.reset(&opts) {
        Ok(result) => json_ok(json!({
            "success": true,
            "tool": tool.id(),
            "changed": result.changed,
            "backups": result.backups,
            "message": "Settings reset",
        })),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

pub(super) fn routes() -> Router<ApiState> {
    clientconfig::ALL
        .iter()
        .filter(|tool| **tool != Tool::Pi)
        .fold(Router::new(), |router, tool| {
            router.route(
                &format!("/api/cli-tools/{}-settings", tool.id()),
                get_method(get).post(apply).delete(reset),
            )
        })
}
#[cfg(test)]
#[path = "tools_cli_ports.rs"]
mod ports;
