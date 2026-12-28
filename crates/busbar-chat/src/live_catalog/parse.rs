//! Pure readers of each provider's catalogue payload (Go `parse*LiveModels`, `expandKiroVariants`,
//! `declaredModelFormats`). They never touch the network, so every shape is testable alone.

use busbar_providers::models::{ModelFormats, WireFormat};
use serde_json::{Map, Value};

use super::{LiveCapabilities, LiveModel};

pub const KIRO_DEFAULT_REGION: &str = "us-east-1";
pub const KIRO_DEFAULT_CONTEXT: i64 = 200_000;
/// Regions the CodeWhisperer `q.*` host serves (Go `KiroQServiceRegions`): any other region in a
/// hostname makes the request NXDOMAIN.
const KIRO_Q_REGIONS: [&str; 2] = ["us-east-1", "eu-central-1"];
const GROK_DEFAULT_MODEL: &str = "grok-build";
const GROK_DEFAULT_CONTEXT: i64 = 500_000;
const GROK_DEFAULT_MAX_OUTPUT: i64 = 64_000;
const CODEX_REVIEW_SUFFIX: &str = "-review";

/// The first of `keys` holding a non-blank string, trimmed; empty when none does.
pub fn first_non_empty_string(item: &Value, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| item.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .find(|text| !text.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// The first of `keys` holding a positive number; 0 when none does.
pub fn first_positive_int(item: &Value, keys: &[&str]) -> i64 {
    keys.iter()
        .filter_map(|key| item.get(*key).and_then(Value::as_f64))
        .find(|number| *number > 0.0)
        .map_or(0, |number| number as i64)
}

fn json_array<'a>(payload: &'a Value, key: &str) -> &'a [Value] {
    payload
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

// ---- Kiro ----

/// Go `kiroRegion`: the ARN's region only when the `q.*` host serves it.
pub fn kiro_region(profile_arn: &str) -> &str {
    match profile_arn.split(':').nth(3) {
        Some(region) if KIRO_Q_REGIONS.contains(&region) => region,
        _ => KIRO_DEFAULT_REGION,
    }
}

/// Go `kiroDisplayName`.
pub fn kiro_display_name(model_name: &str, model_id: &str, rate_multiplier: f64) -> String {
    let base = [model_name, model_id]
        .into_iter()
        .map(str::trim)
        .find(|text| !text.is_empty())
        .unwrap_or("Kiro");
    if rate_multiplier <= 0.0 || rate_multiplier == 1.0 {
        format!("Kiro {base}")
    } else {
        format!("Kiro {base} ({rate_multiplier:.1}x credit)")
    }
}

/// Go `expandKiroVariants`: the base model, `-thinking`, and (except `auto`) `-agentic` and
/// `-thinking-agentic`. The suffixes do not exist upstream; the Kiro translator strips them.
pub fn expand_kiro_variants(upstream_id: &str, display: &str, context: i64) -> Vec<LiveModel> {
    let base = upstream_id.strip_suffix("-agentic").unwrap_or(upstream_id);
    let base = base.strip_suffix("-thinking").unwrap_or(base);
    let variant = |suffix: &str, name: &str, thinking: bool, agentic: bool| LiveModel {
        id: format!("{base}{suffix}"),
        name: format!("{display}{name}"),
        context_length: context,
        capabilities: Some(LiveCapabilities {
            thinking,
            agentic,
            ..LiveCapabilities::default()
        }),
        ..LiveModel::default()
    };
    let mut variants = vec![
        variant("", "", false, false),
        variant("-thinking", " (Thinking)", true, false),
    ];
    if base != "auto" {
        variants.push(variant("-agentic", " (Agentic)", false, true));
        variants.push(variant(
            "-thinking-agentic",
            " (Thinking + Agentic)",
            true,
            true,
        ));
    }
    variants
}

/// The `models` of Kiro's `ListAvailableModels`, each expanded into its variants.
pub fn parse_kiro_live_models(body: &[u8]) -> Option<Vec<LiveModel>> {
    let payload: Value = serde_json::from_slice(body).ok()?;
    let mut out = Vec::new();
    for raw in json_array(&payload, "models") {
        let id = raw.get("modelId").and_then(Value::as_str).unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let name = raw
            .get("modelName")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let rate = raw
            .get("rateMultiplier")
            .and_then(Value::as_f64)
            .unwrap_or_default();
        let context = raw
            .pointer("/tokenLimits/maxInputTokens")
            .and_then(Value::as_f64)
            .map_or(0, |tokens| tokens as i64);
        let context = if context > 0 {
            context
        } else {
            KIRO_DEFAULT_CONTEXT
        };
        out.extend(expand_kiro_variants(
            id,
            &kiro_display_name(name, id, rate),
            context,
        ));
    }
    Some(out)
}

// ---- Grok CLI ----

fn object_entries(map: &Map<String, Value>) -> (Vec<&Value>, String) {
    let only_key = map.keys().next_back().cloned().unwrap_or_default();
    (map.values().collect(), only_key)
}

/// Go `parseGrokCLILiveModels`: the catalogue may arrive as an array, `{data|models|results:
/// [...]}`, or an id -> entry object.
pub fn parse_grok_cli_live_models(body: &[u8]) -> Vec<LiveModel> {
    let Ok(payload) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let mut entries: Option<Vec<&Value>> = None;
    let mut keyed = String::new();
    match &payload {
        Value::Array(items) => entries = Some(items.iter().collect()),
        Value::Object(map) => {
            if let Some(nested) = ["data", "models", "results"]
                .into_iter()
                .find_map(|key| map.get(key))
            {
                match nested {
                    Value::Array(items) => entries = Some(items.iter().collect()),
                    Value::Object(inner) => {
                        let (found, key) = object_entries(inner);
                        entries = Some(found);
                        keyed = key;
                    }
                    _ => {}
                }
            }
            if entries.is_none() {
                let (found, key) = object_entries(map);
                entries = Some(found);
                keyed = key;
            }
        }
        _ => {}
    }

    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for item in entries.unwrap_or_default() {
        if !item.is_object() {
            continue;
        }
        let mut id = first_non_empty_string(item, &["id", "model_id", "modelId", "model", "slug"]);
        if id.is_empty() {
            id = first_non_empty_string(item, &["name"]);
        }
        if id.is_empty() {
            id.clone_from(&keyed);
        }
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let mut model = LiveModel {
            context_length: first_positive_int(
                item,
                &["context_length", "contextLength", "context_window", "contextWindow"],
            ),
            max_output: first_positive_int(item, &["max_output_tokens", "maxOutputTokens"]),
            ..LiveModel::default()
        };
        if id == GROK_DEFAULT_MODEL {
            if model.context_length == 0 {
                model.context_length = GROK_DEFAULT_CONTEXT;
            }
            if model.max_output == 0 {
                model.max_output = GROK_DEFAULT_MAX_OUTPUT;
            }
        }
        model.id = id;
        out.push(model);
    }
    out
}

// ---- Codex ----

/// Go `parseCodexLiveModels`. Two variants are synthesized around each entry: `<id>[1m]` when
/// `max_context_window` exceeds `context_window`, and `<id>-review` for every chat model. Both
/// route to the base id upstream.
pub fn parse_codex_live_models(body: &[u8]) -> Vec<LiveModel> {
    let Ok(payload) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut append = |id: String,
                      name: String,
                      context: i64,
                      thinking: bool,
                      vision: bool,
                      levels: &[String],
                      default_level: &str| {
        if id.is_empty() || !seen.insert(id.clone()) {
            return;
        }
        out.push(LiveModel {
            id,
            name,
            context_length: context,
            capabilities: Some(LiveCapabilities {
                thinking,
                agentic: true,
                vision,
                context_window: context,
                thinking_levels: levels.to_vec(),
                thinking_default: default_level.to_owned(),
                ..LiveCapabilities::default()
            }),
            // max_output_tokens is null in the feed, so only the window is the backend's number.
            limits_authoritative: context > 0,
            ..LiveModel::default()
        });
    };
    for entry in json_array(&payload, "models") {
        let id = first_non_empty_string(entry, &["slug"]);
        if id.is_empty() {
            continue;
        }
        let levels = json_array(entry, "supported_reasoning_levels")
            .iter()
            .filter_map(|level| level.get("effort").and_then(Value::as_str))
            .map(str::trim)
            .filter(|effort| !effort.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let vision = json_array(entry, "input_modalities")
            .iter()
            .filter_map(Value::as_str)
            .any(|modality| modality.eq_ignore_ascii_case("image"));
        let name = entry
            .get("display_name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or(&id)
            .to_owned();
        let default_level = entry
            .get("default_reasoning_level")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let window = first_positive_int(entry, &["context_window"]);
        let max_window = first_positive_int(entry, &["max_context_window"]);
        let thinking = !levels.is_empty();

        append(id.clone(), name.clone(), window, thinking, vision, &levels, default_level);
        if max_window > window {
            append(
                format!("{id}[1m]"),
                format!("{name} (extended context)"),
                max_window,
                thinking,
                vision,
                &levels,
                default_level,
            );
        }
        // The review lane exists for chat models only; a review entry gets no second suffix.
        let image = entry.get("type").and_then(Value::as_str) == Some("image");
        if !image && !id.contains("embed") && !id.ends_with(CODEX_REVIEW_SUFFIX) {
            append(
                format!("{id}{CODEX_REVIEW_SUFFIX}"),
                format!("{name} Review"),
                window,
                thinking,
                vision,
                &levels,
                default_level,
            );
        }
    }
    out
}

// ---- Anthropic ----

/// Go `parseAnthropicLiveModels`: ids under `data`.
pub fn parse_anthropic_live_models(body: &[u8]) -> Vec<LiveModel> {
    let Ok(payload) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    json_array(&payload, "data")
        .iter()
        .map(|entry| first_non_empty_string(entry, &["id", "name"]))
        .filter(|id| !id.is_empty() && seen.insert(id.clone()))
        .map(|id| LiveModel {
            id,
            ..LiveModel::default()
        })
        .collect()
}

// ---- Command Code ----

/// Go `parseCommandcodeLiveModels`: the models the provider still offers, in feed order. The
/// feed's own `context_length` is authoritative; `max_output` stays unset because the chat lane
/// caps `max_tokens` regardless of what the feed advertises per model.
pub fn parse_commandcode_live_models(body: &[u8]) -> Vec<LiveModel> {
    let Ok(payload) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for entry in json_array(&payload, "data") {
        let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
        let hidden = entry.get("hidden").and_then(Value::as_bool).unwrap_or(false);
        if hidden || id.is_empty() || !seen.insert(id.to_owned()) {
            continue;
        }
        let label = entry
            .pointer("/display/label")
            .and_then(Value::as_str)
            .filter(|label| !label.is_empty());
        let name = label
            .or_else(|| entry.get("name").and_then(Value::as_str))
            .unwrap_or_default();
        let context = entry
            .get("context_length")
            .and_then(Value::as_f64)
            .map_or(0, |tokens| tokens as i64);
        out.push(LiveModel {
            id: id.to_owned(),
            name: name.to_owned(),
            context_length: context,
            limits_authoritative: context > 0,
            ..LiveModel::default()
        });
    }
    out
}

// ---- OpenCode ----

fn is_opencode_free_model(id: &str) -> bool {
    match id {
        "big-pickle" => true,
        "deepseek-v4-flash-free" => false,
        _ => id.ends_with("-free"),
    }
}

/// Go `parseOpenCodeLiveModels`: the free models of the zen feed, with their declared limits,
/// reasoning flag and lane contract.
pub fn parse_opencode_live_models(body: &[u8]) -> Vec<LiveModel> {
    let Ok(payload) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let models = json_array(&payload, "models");
    let list = if models.is_empty() {
        json_array(&payload, "data")
    } else {
        models
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for entry in list {
        let id = first_non_empty_string(entry, &["id", "name"]);
        if id.is_empty() || !is_opencode_free_model(&id) || !seen.insert(id.clone()) {
            continue;
        }
        let limit = entry.get("limit").unwrap_or(&Value::Null);
        let context = first_positive_int(limit, &["context", "context_length"]);
        let max_output = first_positive_int(limit, &["output", "max_output"]);
        let thinking = entry
            .pointer("/capabilities/reasoning/supported")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        out.push(LiveModel {
            name: first_non_empty_string(entry, &["name", "id"]),
            id,
            context_length: context,
            max_output,
            capabilities: Some(LiveCapabilities {
                thinking,
                ..LiveCapabilities::default()
            }),
            limits_authoritative: context > 0 || max_output > 0,
            formats: declared_model_formats(entry),
            ..LiveModel::default()
        });
    }
    out
}

// ---- generic models feed ----

fn lane_format(name: &str) -> Option<WireFormat> {
    match name.trim().to_ascii_lowercase().as_str() {
        "chat-completions" | "chat_completions" | "openai" => Some(WireFormat::OpenAi),
        "responses" | "openai-responses" => Some(WireFormat::OpenAiResponses),
        "messages" => Some(WireFormat::Claude),
        _ => None,
    }
}

/// The spelling Go sorts the supported lanes by.
fn lane_name(format: WireFormat) -> &'static str {
    match format {
        WireFormat::Claude => "claude",
        WireFormat::OpenAi => "openai",
        WireFormat::OpenAiResponses => "openai-responses",
        WireFormat::Gemini => "gemini",
    }
}

/// Go `declaredModelFormats`: a feed entry's lane declaration (`api` keyed by lane name plus
/// `recommended_api`). A single declared lane wins the target; a multi-lane model keeps the
/// recommended lane as target and every translated lane as supported.
pub fn declared_model_formats(entry: &Value) -> Option<ModelFormats> {
    let recommended = entry
        .get("recommended_api")
        .and_then(Value::as_str)
        .and_then(lane_format);
    let mut supported = entry
        .get("api")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(Map::keys)
        .filter_map(|name| lane_format(name))
        .chain(recommended)
        .collect::<Vec<_>>();
    supported.sort_by_key(|format| lane_name(*format));
    supported.dedup();
    let target = recommended.or_else(|| supported.first().copied())?;
    Some(ModelFormats {
        target_format: target,
        supported_formats: supported,
    })
}

/// A feed's declared window and output cap: top level, then `top_provider`, then `limit`
/// (the models.dev shape OpenCode's feeds use).
fn declared_limits(entry: &Value, output_keys: &[&str]) -> (i64, i64) {
    let mut context = first_positive_int(
        entry,
        &["context_length", "contextLength", "context_window", "contextWindow"],
    );
    let mut output = first_positive_int(entry, output_keys);
    if let Some(top) = entry.get("top_provider") {
        if context == 0 {
            context = first_positive_int(top, &["context_length", "contextLength"]);
        }
        if output == 0 {
            output = first_positive_int(top, &["max_completion_tokens", "maxOutputTokens"]);
        }
    }
    if let Some(limit) = entry.get("limit") {
        if context == 0 {
            context = first_positive_int(limit, &["context", "context_length", "contextLength"]);
        }
        if output == 0 {
            output = first_positive_int(limit, &["output", "max_output_tokens", "maxOutputTokens"]);
        }
    }
    (context, output)
}

const OUTPUT_KEYS: [&str; 4] = [
    "max_completion_tokens",
    "max_output_tokens",
    "maxOutputTokens",
    "maxOutput",
];

/// Go `parseModelsFeedLiveModels`: the `data` (else `models`) array, each entry keeping its
/// declared limits. An entry that states a limit marks it authoritative so it outranks the static
/// tables; one that states none keeps the static resolution.
pub fn parse_models_feed_live_models(body: &[u8]) -> Vec<LiveModel> {
    let Ok(payload) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let data = json_array(&payload, "data");
    let entries = if data.is_empty() {
        json_array(&payload, "models")
    } else {
        data
    };
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let id = first_non_empty_string(entry, &["id", "name", "model"]);
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let completion_chat = entry
            .pointer("/capabilities/completion_chat")
            .and_then(Value::as_bool);
        let (context, output) = declared_limits(entry, &OUTPUT_KEYS);
        out.push(LiveModel {
            id,
            name: first_non_empty_string(entry, &["name"]),
            context_length: context,
            max_output: output,
            completion_chat,
            limits_authoritative: context > 0 || output > 0,
            formats: declared_model_formats(entry),
            capabilities: None,
        });
    }
    out
}

// ---- MiniMax ----

/// Go `parseMiniMaxModelsFeed`: one feed's `data` array. Any failure or an empty catalogue yields
/// `None` so the caller keeps the other feed's (or the previous) list.
pub fn parse_minimax_models_feed(body: &[u8]) -> Option<Vec<LiveModel>> {
    let payload: Value = serde_json::from_slice(body).ok()?;
    let out = json_array(&payload, "data")
        .iter()
        .filter_map(|entry| {
            let id = first_non_empty_string(entry, &["id"]);
            if id.is_empty() {
                return None;
            }
            let (context, output) = declared_limits(entry, &OUTPUT_KEYS);
            Some(LiveModel {
                id,
                name: first_non_empty_string(entry, &["display_name", "name"]),
                context_length: context,
                max_output: output,
                limits_authoritative: context > 0 || output > 0,
                ..LiveModel::default()
            })
        })
        .collect::<Vec<_>>();
    (!out.is_empty()).then_some(out)
}
