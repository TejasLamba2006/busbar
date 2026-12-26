//! Nous Research portal: live-catalogue normalisation, the `reasoning` wire dialect and the
//! attribution tags (Go `internal/providers/nous.go`).

use crate::caps::get_capabilities_for_model;
use serde::Serialize;
use serde_json::{Map, Value, json};

pub const NOUS_INFERENCE_BASE_URL: &str = "https://inference-api.nousresearch.com/v1";
pub const NOUS_CHAT_COMPLETIONS_URL: &str =
    "https://inference-api.nousresearch.com/v1/chat/completions";
pub const NOUS_MODELS_URL: &str = "https://inference-api.nousresearch.com/v1/models";
pub const NOUS_PORTAL_BASE_URL: &str = "https://portal.nousresearch.com";
pub const NOUS_DEVICE_CODE_URL: &str = "https://portal.nousresearch.com/api/oauth/device/code";
pub const NOUS_TOKEN_URL: &str = "https://portal.nousresearch.com/api/oauth/token";
pub const NOUS_AGENT_KEY_URL: &str = "https://portal.nousresearch.com/api/oauth/agent-key";
pub const NOUS_OAUTH_CLIENT_ID: &str = "hermes-cli";
pub const NOUS_OAUTH_SCOPE: &str = "inference:invoke inference:mint_agent_key";
pub const NOUS_VALIDATION_MODEL: &str = "poolside/laguna-xs-2.1:free";
pub const NOUS_ATTRIBUTION_HOSTNAME: &str = "inference-api.nousresearch.com";
pub const NOUS_ATTRIBUTION_CHAT_COMPLETIONS_PATH: &str = "/v1/chat/completions";

pub const NOUS_ATTRIBUTION_TAGS: [&str; 3] = ["product=9router", "client=9router", "user=9router"];

/// The normalised catalogue shape 9router's dashboard expects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NousCatalogModel {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_length: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub upstream_model_id: String,
}

/// Go `asPositiveInt64`: a JSON number or numeric string above zero. A fraction below one
/// truncates to zero and is kept, as Go does.
fn as_positive_i64(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| *v > 0.0).map(|v| v as i64),
        Value::String(s) => s.trim().parse::<i64>().ok().filter(|n| *n > 0),
        _ => None,
    }
}

/// Go `isTextCapable`: a model that declares output modalities must list `text`.
fn is_text_capable(model: &Map<String, Value>) -> bool {
    let mods = model
        .get("architecture")
        .and_then(Value::as_object)
        .and_then(|arch| arch.get("output_modalities"))
        .and_then(Value::as_array);
    match mods {
        Some(mods) if !mods.is_empty() => mods.iter().any(|m| m.as_str() == Some("text")),
        _ => true,
    }
}

/// Go `getRawModelList`: a bare array, or the first of `data` / `models` / `results` that is one.
fn raw_model_list(payload: &Value) -> Vec<&Map<String, Value>> {
    let items = match payload {
        Value::Array(items) => items,
        Value::Object(map) => match ["data", "models", "results"]
            .iter()
            .find_map(|key| map.get(*key).and_then(Value::as_array))
        {
            Some(items) => items,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    items.iter().filter_map(Value::as_object).collect()
}

fn is_zero_price(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Number(n)) => n.as_f64() == Some(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().is_ok_and(|f| f == 0.0),
        _ => false,
    }
}

/// `context_length`, else the one under `top_provider`.
fn context_value<'a>(
    model: &'a Map<String, Value>,
    top: Option<&'a Map<String, Value>>,
) -> Option<&'a Value> {
    model
        .get("context_length")
        .filter(|v| !v.is_null())
        .or_else(|| top.and_then(|top| top.get("context_length")))
}

fn normalize(raw: &[&Map<String, Value>]) -> Vec<NousCatalogModel> {
    let mut out = Vec::new();
    for model in raw {
        if !is_text_capable(model) {
            continue;
        }
        let id = model
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let name = model
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or(id);
        let top = model.get("top_provider").and_then(Value::as_object);
        out.push(NousCatalogModel {
            id: id.to_owned(),
            name: name.to_owned(),
            context_length: as_positive_i64(context_value(model, top)),
            max_output_tokens: as_positive_i64(top.and_then(|t| t.get("max_completion_tokens"))),
            description: model
                .get("description")
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
                .map(str::to_owned),
            upstream_model_id: String::new(),
        });
    }
    // First-party models lead; the sort is stable, so upstream order holds inside each group.
    out.sort_by_key(|m| !m.id.starts_with("nousresearch/"));
    out
}

/// Go `NormalizeNousModels`: text-capable live `/v1/models` entries, first-party first.
pub fn normalize_nous_models(payload: &Value) -> Vec<NousCatalogModel> {
    normalize(&raw_model_list(payload))
}

/// Go `NormalizeRoutedNousModels`: ids prefixed `nous/` for routed model selectors.
pub fn normalize_routed_nous_models(payload: &Value) -> Vec<NousCatalogModel> {
    let mut models = normalize_nous_models(payload);
    for model in &mut models {
        model.upstream_model_id = std::mem::take(&mut model.id);
        model.id = format!("nous/{}", model.upstream_model_id);
    }
    models
}

/// Go `NormalizeNousFreeModels`: zero-priced models with at least 200k context, largest first.
pub fn normalize_nous_free_models(payload: &Value) -> Vec<NousCatalogModel> {
    let free: Vec<&Map<String, Value>> = raw_model_list(payload)
        .into_iter()
        .filter(|model| {
            let top = model.get("top_provider").and_then(Value::as_object);
            let long = as_positive_i64(context_value(model, top)).is_some_and(|n| n >= 200_000);
            let pricing = model.get("pricing").and_then(Value::as_object);
            is_text_capable(model)
                && long
                && pricing.is_some_and(|p| {
                    is_zero_price(p.get("prompt")) && is_zero_price(p.get("completion"))
                })
        })
        .collect();
    let mut models = normalize(&free);
    models.sort_by_key(|m| std::cmp::Reverse(m.context_length.unwrap_or(0)));
    models
}

/// Go `ShouldApplyNousAttribution`: `https` to Nous's inference host, on the chat-completions
/// route or the `/v1` base that completes to it.
// shortcut: the host compares lowercased (the url crate normalises it); Go compares it verbatim.
pub fn should_apply_nous_attribution(raw_url: &str) -> bool {
    let Ok(url) = url::Url::parse(raw_url) else {
        return false;
    };
    if url.scheme() != "https" || url.host_str() != Some(NOUS_ATTRIBUTION_HOSTNAME) {
        return false;
    }
    let path = url.path().trim_end_matches('/');
    let path = if path == "/v1" {
        NOUS_ATTRIBUTION_CHAT_COMPLETIONS_PATH
    } else {
        path
    };
    path == NOUS_ATTRIBUTION_CHAT_COMPLETIONS_PATH
}

/// Go `splitThinkingSuffix`: a trailing `(level)` is a 9router modifier, never a wire id.
fn split_thinking_suffix(model: &str) -> (&str, &str) {
    match model.rfind('(') {
        Some(open) if model.ends_with(')') => (model[..open].trim(), &model[open..]),
        _ => (model, ""),
    }
}

/// The effort a request asks for, in Go's precedence; empty when it asks for none.
fn thinking_intent(body: &Map<String, Value>, suffix: &str) -> String {
    if !suffix.is_empty() {
        return suffix.trim_matches(['(', ')']).to_owned();
    }
    let text = |value: Option<&Value>| value.and_then(Value::as_str).unwrap_or_default().to_owned();
    if let Some(config) = body.get("output_config").and_then(Value::as_object)
        && config.get("effort").is_some_and(|e| !e.is_null())
    {
        return text(config.get("effort"));
    }
    if let Some(effort) = body
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
    {
        return effort.to_owned();
    }
    if let Some(reasoning) = body.get("reasoning").and_then(Value::as_object) {
        if let Some(effort) = reasoning
            .get("effort")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty())
        {
            return effort.to_owned();
        }
        return match reasoning.get("enabled").and_then(Value::as_bool) {
            Some(false) => "none",
            Some(true) => "enabled",
            None => "",
        }
        .to_owned();
    }
    if let Some(thinking) = body.get("thinking").and_then(Value::as_object) {
        let kind = thinking.get("type").and_then(Value::as_str).unwrap_or_default();
        return if kind.eq_ignore_ascii_case("disabled") {
            "none"
        } else if kind.eq_ignore_ascii_case("adaptive") || kind.eq_ignore_ascii_case("enabled") {
            "auto"
        } else {
            ""
        }
        .to_owned();
    }
    match body.get("enable_thinking").and_then(Value::as_bool) {
        Some(false) => "none".to_owned(),
        Some(true) => "auto".to_owned(),
        None => String::new(),
    }
}

/// Go `ApplyNousThinking`: rewrites every thinking dialect into Nous's nested
/// `reasoning: {enabled, effort}` for models declaring `thinkingFormat: "nous"`. `model` is the
/// wire model the request goes out under (Go reads it from the body). Only the `nous` provider
/// and its `ns` alias are touched; a body that asks for no reasoning is left as it is.
pub fn apply_nous_thinking(body: &mut Value, provider: &str, model: &str) {
    if provider != "nous" && provider != "ns" {
        return;
    }
    let (clean_model, suffix) = split_thinking_suffix(model);
    let caps = get_capabilities_for_model(provider, clean_model.trim_start_matches("nous/"));
    if caps.thinking_format != "nous" {
        return;
    }
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let intent = thinking_intent(object, suffix);
    if intent.is_empty() {
        return;
    }
    if !suffix.is_empty() && object.contains_key("model") {
        object.insert("model".into(), json!(clean_model));
    }
    for key in [
        "reasoning_effort",
        "thinking",
        "output_config",
        "enable_thinking",
        "thinking_budget",
        "reasoning",
    ] {
        object.remove(key);
    }
    let intent = intent.trim().to_lowercase();
    let none = intent == "none" || intent == "off";
    let can_disable = caps.thinking_can_disable.unwrap_or(true);
    if none && can_disable {
        return;
    }
    let level = if intent == "auto" {
        "medium"
    } else if none {
        "minimal"
    } else if intent != "enabled" {
        intent.as_str()
    } else {
        ""
    };
    let mut reasoning = json!({"enabled": true});
    if !level.is_empty() {
        reasoning["effort"] = json!(level);
    }
    object.insert("reasoning".into(), reasoning);
}

/// Go `ApplyNousAttribution`: tags the request with 9router's `product=`, `client=` and `user=`
/// values, keeping a caller's non-empty ones and custom tags. A `tags` field that is not an
/// array is the caller's to get rejected upstream and stays as sent.
pub fn apply_nous_attribution(body: &mut Value) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let existing: Vec<&str> = match object.get("tags") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(tags)) => tags.iter().filter_map(Value::as_str).collect(),
        Some(_) => return,
    };
    let prefix_of = |fallback: &str| fallback[..=fallback.find('=').unwrap_or(0)].to_owned();
    let mut cleaned: Vec<&str> = Vec::new();
    for fallback in NOUS_ATTRIBUTION_TAGS {
        let prefix = prefix_of(fallback);
        for tag in &existing {
            if tag
                .strip_prefix(prefix.as_str())
                .is_some_and(|value| !value.trim().is_empty())
                && !cleaned.contains(tag)
            {
                cleaned.push(tag);
            }
        }
        if !cleaned.iter().any(|tag| tag.starts_with(prefix.as_str())) {
            cleaned.push(fallback);
        }
    }
    for tag in &existing {
        let attribution = NOUS_ATTRIBUTION_TAGS
            .iter()
            .any(|fallback| tag.starts_with(prefix_of(fallback).as_str()));
        if !attribution && !cleaned.contains(tag) {
            cleaned.push(tag);
        }
    }
    let tags = json!(cleaned);
    object.insert("tags".into(), tags);
}

/// Go `IsNousApiKeyAccepted`.
pub fn is_nous_api_key_accepted(status: u16) -> bool {
    (200..300).contains(&status)
}

/// Go `GetNousApiKeyValidationError`.
pub fn nous_api_key_validation_error(status: u16) -> String {
    match status {
        401 | 403 => "Invalid or inactive API key".to_owned(),
        _ => format!("Unable to verify API key (Nous returned {status})"),
    }
}
