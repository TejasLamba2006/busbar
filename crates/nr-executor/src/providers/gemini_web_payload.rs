//! Pure wire logic for Gemini Web: credential rendering, the StreamGenerate request array,
//! the model registry, thinking policy, tool choice, prompt sanitising and token estimates.

use regex::Regex;
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::sync::LazyLock;

pub const ORIGIN: &str = "https://gemini.google.com";
pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/150.0.0.0 Safari/537.36";
pub const STREAM_PATH: &str =
    "/_/BardChatUi/data/assistant.lamda.BardFrontendService/StreamGenerate";
pub const BATCH_PATH: &str = "/_/BardChatUi/data/batchexecute";

const INNER_SLOTS: usize = 81;
const SLOT_REQUEST_UUID: usize = 59;
const SLOT_MODEL_NUMBER: usize = 79;
const SLOT_THINKING_LEVEL: usize = 80;

// ---- credential ------------------------------------------------------------------------

/// Renders a pasted credential as a Cookie header. The router's `NoAuth` placeholder values
/// are not credentials.
pub fn cookie_header(raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty() || matches!(raw, "anonymous" | "public") {
        return String::new();
    }
    if (raw.starts_with('[') || raw.starts_with('{'))
        && let Ok(items) = serde_json::from_str::<Vec<Value>>(raw)
    {
        let parts: Vec<String> = items
            .iter()
            .filter_map(|item| {
                let name = item.get("name").and_then(Value::as_str)?;
                if name.is_empty() {
                    return None;
                }
                Some(format!(
                    "{name}={}",
                    item.get("value")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                ))
            })
            .collect();
        if !parts.is_empty() {
            return parts.join("; ");
        }
    }
    if raw.contains('=') {
        raw.to_owned()
    } else {
        format!("__Secure-1PSID={raw}")
    }
}

/// Reads one cookie out of a Cookie header, matching the whole (case-insensitive) name.
pub fn cookie_value(header: &str, name: &str) -> String {
    for part in header.split(';') {
        if let Some((key, value)) = part.split_once('=')
            && key.trim().eq_ignore_ascii_case(name)
        {
            return value.trim().to_owned();
        }
    }
    String::new()
}

pub fn has_session_timestamp(cookie: &str) -> bool {
    !cookie_value(cookie, "__Secure-1PSIDTS").is_empty()
}

/// `SAPISIDHASH <seconds>_<sha1("<seconds> <SAPISID> <origin>")>`, or empty without a SAPISID.
pub fn sapisid_hash(cookie: &str, origin: &str) -> String {
    let sapisid = cookie_value(cookie, "SAPISID");
    if sapisid.is_empty() {
        return String::new();
    }
    let origin = if origin.is_empty() { ORIGIN } else { origin };
    let seconds = chrono::Utc::now().timestamp();
    let digest = Sha1::digest(format!("{seconds} {sapisid} {origin}").as_bytes());
    format!("SAPISIDHASH {seconds}_{}", hex::encode(digest))
}

pub fn authorization(cookie: &str, origin: &str) -> Option<String> {
    Some(sapisid_hash(cookie, origin)).filter(|value| !value.is_empty())
}

// ---- headers ---------------------------------------------------------------------------

const SEC_CH_UA: &str = r#""Not;A=Brand";v="8", "Chromium";v="150", "Google Chrome";v="150""#;

pub const NAVIGATION_ORDER: &[&str] = &[
    "sec-ch-ua",
    "sec-ch-ua-mobile",
    "sec-ch-ua-platform",
    "upgrade-insecure-requests",
    "user-agent",
    "accept",
    "sec-fetch-site",
    "sec-fetch-mode",
    "sec-fetch-user",
    "sec-fetch-dest",
    "referer",
    "accept-encoding",
    "accept-language",
    "cookie",
    "priority",
];

pub const CORS_ORDER: &[&str] = &[
    "sec-ch-ua",
    "x-same-domain",
    "sec-ch-ua-mobile",
    "user-agent",
    "content-type",
    "x-goog-authuser",
    "x-goog-ext-525001261-jspb",
    "x-goog-ext-525005358-jspb",
    "x-goog-ext-73010989-jspb",
    "x-goog-ext-73010990-jspb",
    "x-tenant-id",
    "push-id",
    "x-client-pctx",
    "x-goog-upload-command",
    "x-goog-upload-protocol",
    "x-goog-upload-header-content-length",
    "x-goog-upload-offset",
    "authorization",
    "sec-ch-ua-platform",
    "accept",
    "origin",
    "sec-fetch-site",
    "sec-fetch-mode",
    "sec-fetch-dest",
    "referer",
    "accept-encoding",
    "accept-language",
    "cookie",
    "priority",
];

#[expect(dead_code, reason = "Go Gemini Web stealth sends captured HTTP/2 pseudo-header order")]
pub const PSEUDO_HEADER_ORDER: &[&str] = &[":method", ":authority", ":scheme", ":path"];

pub type HeaderValues = HashMap<String, String>;

fn values(pairs: &[(&str, &str)]) -> HeaderValues {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

pub fn navigation_values(origin: &str) -> HeaderValues {
    let mut headers = values(&[
        ("user-agent", USER_AGENT),
        (
            "accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
        ),
        ("accept-language", "en-US,en;q=0.9"),
        ("sec-ch-ua", SEC_CH_UA),
        ("sec-ch-ua-mobile", "?0"),
        ("sec-ch-ua-platform", "\"Linux\""),
        ("upgrade-insecure-requests", "1"),
        ("sec-fetch-site", "none"),
        ("sec-fetch-mode", "navigate"),
        ("sec-fetch-user", "?1"),
        ("sec-fetch-dest", "document"),
        ("priority", "u=0, i"),
    ]);
    headers.insert("referer".into(), format!("{origin}/"));
    headers
}

pub fn cors_values(origin: &str, referer: &str) -> HeaderValues {
    let mut headers = values(&[
        ("user-agent", USER_AGENT),
        ("sec-ch-ua", SEC_CH_UA),
        ("sec-ch-ua-mobile", "?0"),
        ("sec-ch-ua-platform", "\"Linux\""),
        ("x-same-domain", "1"),
        ("accept", "*/*"),
        ("sec-fetch-site", "same-origin"),
        ("sec-fetch-mode", "cors"),
        ("sec-fetch-dest", "empty"),
        ("accept-language", "en-US,en;q=0.9"),
        ("priority", "u=1, i"),
    ]);
    headers.insert("origin".into(), origin.to_owned());
    headers.insert("referer".into(), referer.to_owned());
    headers
}

/// Orders header values the way Chrome writes them. A blank value means "not carried";
/// names the known order does not mention are appended (sorted) rather than dropped.
pub fn set_ordered(order: &[&str], values: &HeaderValues) -> Vec<(String, String)> {
    let mut out = Vec::with_capacity(values.len());
    for name in order {
        if let Some(value) = values.get(*name)
            && !value.trim().is_empty()
        {
            out.push(((*name).to_owned(), value.clone()));
        }
    }
    let mut extra: Vec<&String> = values
        .keys()
        .filter(|name| !order.contains(&name.as_str()))
        .collect();
    extra.sort();
    for name in extra {
        if !values[name].trim().is_empty() {
            out.push((name.clone(), values[name].clone()));
        }
    }
    out
}

// ---- request array ---------------------------------------------------------------------

pub const THINKING_LOW: i64 = 1;
pub const THINKING_MEDIUM: i64 = 4;
pub const THINKING_HIGH: i64 = 2;

fn level_enum(name: &str) -> Option<i64> {
    match name {
        "low" => Some(THINKING_LOW),
        "medium" => Some(THINKING_MEDIUM),
        "high" => Some(THINKING_HIGH),
        _ => None,
    }
}

fn level_name(value: i64) -> Option<&'static str> {
    match value {
        THINKING_LOW => Some("low"),
        THINKING_MEDIUM => Some("medium"),
        THINKING_HIGH => Some("high"),
        _ => None,
    }
}

/// The subset of the inbound body this executor reads.
#[derive(Debug, Default, Clone)]
pub struct Envelope {
    pub model: String,
    pub messages: Vec<Value>,
    pub tools: Vec<Value>,
    pub tool_choice: Value,
    pub reasoning_effort: String,
    pub thinking: Option<bool>,
    pub thinking_budget: Option<i64>,
}

impl Envelope {
    pub fn parse(body: &Value) -> Self {
        let list = |key: &str| {
            body.get(key)
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        };
        Self {
            model: body
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            messages: list("messages"),
            tools: list("tools"),
            tool_choice: body.get("tool_choice").cloned().unwrap_or(Value::Null),
            reasoning_effort: body
                .get("reasoning_effort")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            thinking: body.get("thinking").and_then(Value::as_bool),
            thinking_budget: body.get("thinking_budget").and_then(Value::as_i64),
        }
    }

    /// The model id this turn is addressed to, without any provider prefix.
    pub fn requested_model(&self) -> String {
        let model = self.model.trim();
        model.rsplit('/').next().unwrap_or(model).to_owned()
    }
}

pub fn thinking_level(envelope: &Envelope, model: Option<&Model>) -> i64 {
    if let Some(level) = level_enum(&envelope.reasoning_effort.trim().to_lowercase()) {
        return level;
    }
    if let Some(thinking) = envelope.thinking {
        return if thinking {
            THINKING_HIGH
        } else {
            THINKING_LOW
        };
    }
    if let Some(budget) = envelope.thinking_budget {
        return match budget {
            ..=4096 => THINKING_LOW,
            4097..=16384 => THINKING_MEDIUM,
            _ => THINKING_HIGH,
        };
    }
    default_thinking_level(model)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attachment {
    pub path: String,
    pub name: String,
}

impl Attachment {
    fn slot(&self) -> Value {
        json!([[self.path], self.name])
    }
}

pub fn build_inner(
    prompt: &str,
    thinking_level: i64,
    model_number: i64,
    attachments: &[Attachment],
) -> Vec<Value> {
    let thinking_level = if thinking_level <= 0 {
        THINKING_LOW
    } else {
        thinking_level
    };
    let model_number = if model_number <= 0 { 1 } else { model_number };
    let mut inner = vec![Value::Null; INNER_SLOTS];
    let attachment_slot = if attachments.is_empty() {
        Value::Null
    } else {
        Value::Array(attachments.iter().map(Attachment::slot).collect())
    };
    inner[0] = json!([prompt, 0, null, attachment_slot, null, null, 0]);
    inner[1] = json!(["en"]);
    inner[2] = json!(["", "", "", null, null, null, null, null, null, ""]);
    inner[6] = json!([1]);
    inner[7] = json!(1);
    inner[10] = json!(1);
    inner[11] = json!(1);
    inner[17] = json!([[0]]);
    inner[18] = json!(0);
    inner[27] = json!(1);
    inner[30] = json!([4]);
    inner[41] = json!([1]);
    inner[53] = json!(0);
    inner[61] = json!([]);
    inner[67] = json!(1);
    inner[68] = json!(1);
    inner[SLOT_MODEL_NUMBER] = json!(model_number);
    inner[SLOT_THINKING_LEVEL] = json!(thinking_level);
    inner
}

pub fn set_request_uuid(inner: &mut [Value], uuid: &str) {
    inner[SLOT_REQUEST_UUID] = json!(uuid);
}

/// The `x-goog-ext-525001261-jspb` header naming the model that answers.
pub fn build_model_header(model: &Model, thinking_level: i64, f_sid: &str) -> String {
    let thinking_level = if thinking_level <= 0 {
        THINKING_LOW
    } else {
        thinking_level
    };
    let mut trailer = vec![
        json!(1),
        Value::Null,
        Value::Null,
        Value::Null,
        json!(model.id),
        Value::Null,
        Value::Null,
        json!(0),
        json!([4, 5, 6, 8]),
        Value::Null,
        Value::Null,
    ];
    if model.capacity_field == 13 {
        trailer.extend([
            Value::Null,
            json!(model.capacity),
            Value::Null,
            Value::Null,
            json!(model.number),
            json!(thinking_level),
            json!(f_sid),
        ]);
    } else {
        let capacity = if model.capacity <= 0 {
            1
        } else {
            model.capacity
        };
        let number = if model.number <= 0 { 1 } else { model.number };
        trailer.extend([
            json!(capacity),
            Value::Null,
            Value::Null,
            json!(number),
            json!(thinking_level),
            json!(f_sid),
        ]);
    }
    Value::Array(trailer).to_string()
}

/// The urlencoded body both RPCs post; `at` only when the page issued one.
pub fn form_body(at: &str, freq: &str) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    if !at.is_empty() {
        serializer.append_pair("at", at);
    }
    serializer.append_pair("f.req", freq);
    serializer.finish()
}

// ---- model registry --------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub category: String,
    pub display_name: String,
    pub description: String,
    pub number: i64,
    pub capacity: i64,
    pub capacity_field: i64,
    pub thinking_levels: Vec<String>,
    pub thinking_policy_known: bool,
}

fn number_at(arr: &[Value], index: usize) -> Option<i64> {
    arr.get(index)?.as_f64().map(|value| value as i64)
}

fn string_at(arr: &[Value], index: usize) -> String {
    arr.get(index)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn int_list(value: Option<&Value>) -> Vec<i64> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_f64().map(|number| number as i64))
                .collect()
        })
        .unwrap_or_default()
}

/// Derives the tier capacity and the model-header field carrying it from the registry's flags.
pub fn compute_capacity(tier_flags: &[i64], cap_flags: &[i64]) -> (i64, i64) {
    let has = |flags: &[i64], want: i64| flags.contains(&want);
    if has(tier_flags, 21) {
        (1, 13)
    } else if has(tier_flags, 22) {
        (2, 13)
    } else if has(cap_flags, 115) {
        (4, 12)
    } else if has(tier_flags, 16) || has(cap_flags, 106) {
        (3, 12)
    } else if has(tier_flags, 8) || has(cap_flags, 19) {
        (2, 12)
    } else {
        (1, 12)
    }
}

/// Reads the registry's thinking policy: which levels each model number offers.
pub fn parse_thinking_policy(payload: Option<&Value>) -> (HashMap<i64, Vec<String>>, bool) {
    let mut policy = HashMap::new();
    let Some(rows) = payload
        .and_then(Value::as_array)
        .filter(|rows| rows.len() >= 2)
    else {
        return (policy, false);
    };
    let Some(entries) = rows[1].as_array() else {
        return (policy, false);
    };
    for entry in entries {
        let Some(entry) = entry.as_array().filter(|entry| entry.len() >= 2) else {
            continue;
        };
        let Some(descriptor) = entry[0].as_array() else {
            continue;
        };
        let Some(number) = number_at(descriptor, 1).filter(|number| *number > 0) else {
            continue;
        };
        let Some(level_rows) = entry[1].as_array() else {
            continue;
        };
        let levels: Vec<String> = level_rows
            .iter()
            .filter_map(|row| {
                let enum_value = number_at(row.as_array()?, 0)?;
                level_name(enum_value).map(str::to_owned)
            })
            .collect();
        if !levels.is_empty() {
            policy.insert(number, levels);
        }
    }
    let known = !policy.is_empty();
    (policy, known)
}

pub fn parse_registry(payload: &Value) -> Option<(Vec<Model>, Vec<i64>, Vec<i64>)> {
    let arr = payload.as_array().filter(|arr| arr.len() > 15)?;
    let raw_models = arr[15].as_array().filter(|models| !models.is_empty())?;
    let tier_flags = int_list(arr.get(16));
    let cap_flags = int_list(arr.get(17));
    let (capacity, capacity_field) = compute_capacity(&tier_flags, &cap_flags);
    let (policy, policy_known) = parse_thinking_policy(arr.get(24));
    let mut models = Vec::with_capacity(raw_models.len());
    for entry in raw_models {
        let Some(entry) = entry.as_array().filter(|entry| !entry.is_empty()) else {
            continue;
        };
        let id = string_at(entry, 0);
        if id.is_empty() {
            continue;
        }
        let mut display_name = string_at(entry, 11);
        if display_name.is_empty() {
            display_name = string_at(entry, 19);
        }
        let mut description = string_at(entry, 12);
        if description.is_empty() {
            description = string_at(entry, 2);
        }
        let number = number_at(entry, 17)
            .or_else(|| number_at(entry, 9))
            .unwrap_or(0);
        models.push(Model {
            id,
            category: string_at(entry, 1),
            display_name,
            description,
            number,
            capacity,
            capacity_field,
            thinking_levels: policy.get(&number).cloned().unwrap_or_default(),
            thinking_policy_known: policy_known,
        });
    }
    Some((models, tier_flags, cap_flags))
}

/// "gemini-3.1-flash-lite" -> "flash-lite": the part of a catalog id the registry spells too.
pub fn catalog_alias(model: &str) -> String {
    let lowered = model.trim().to_lowercase();
    let trimmed = lowered.strip_prefix("gemini-").unwrap_or(&lowered);
    let mut tokens: Vec<&str> = trimmed.split('-').collect();
    while tokens.len() > 1 && tokens[0].chars().next().is_some_and(|c| c.is_ascii_digit()) {
        tokens.remove(0);
    }
    if tokens.is_empty() {
        return String::new();
    }
    tokens.join("-")
}

fn model_matches(model: &Model, alias: &str) -> bool {
    if alias.is_empty() {
        return false;
    }
    [&model.category, &model.display_name]
        .iter()
        .any(|candidate| {
            let lowered = candidate.to_lowercase();
            let slug: Vec<&str> = lowered
                .split(|c: char| !c.is_ascii_lowercase() && !c.is_ascii_digit())
                .filter(|part| !part.is_empty())
                .collect();
            (0..slug.len()).any(|start| alias.ends_with(&slug[start..].join("-")))
        })
}

pub fn resolve_model<'a>(models: &'a [Model], requested: &str) -> Option<&'a Model> {
    let alias = catalog_alias(requested);
    models.iter().find(|model| model_matches(model, &alias))
}

pub fn available_models(models: &[Model]) -> String {
    let names: Vec<&str> = models
        .iter()
        .map(|model| {
            if model.category.is_empty() {
                model.display_name.as_str()
            } else {
                model.category.as_str()
            }
        })
        .filter(|name| !name.is_empty())
        .collect();
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

/// Decodes the payload of the first `wrb.fr` line of a batchexecute answer.
pub fn decode_batch_payload(body: &str) -> Option<Value> {
    for line in body.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('[') {
            continue;
        }
        let Ok(Value::Array(outer)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        for entry in outer {
            let Some(part) = entry.as_array().filter(|part| part.len() >= 3) else {
                continue;
            };
            if part[0].as_str() != Some("wrb.fr") {
                continue;
            }
            let Some(payload) = part[2].as_str().filter(|payload| !payload.is_empty()) else {
                continue;
            };
            if let Ok(value) = serde_json::from_str::<Value>(payload) {
                return Some(value);
            }
        }
    }
    None
}

// ---- thinking policy -------------------------------------------------------------------

pub fn supports_thinking_level(model: Option<&Model>, level: &str) -> bool {
    match model {
        Some(model) if !model.thinking_levels.is_empty() => {
            model.thinking_levels.iter().any(|offered| offered == level)
        }
        _ => true,
    }
}

pub fn default_thinking_level(model: Option<&Model>) -> i64 {
    let Some(model) = model else {
        return THINKING_LOW;
    };
    if model.thinking_levels.is_empty() {
        return THINKING_LOW;
    }
    let pick = model
        .thinking_levels
        .iter()
        .find(|level| level.as_str() == "medium")
        .unwrap_or(&model.thinking_levels[0]);
    level_enum(pick).unwrap_or(THINKING_LOW)
}

/// Keeps a requested level inside what the model offers; otherwise the model's own default.
pub fn clamp_thinking_level(model: Option<&Model>, level: i64) -> i64 {
    if level <= 0 {
        return default_thinking_level(model);
    }
    let Some(model) = model.filter(|model| !model.thinking_levels.is_empty()) else {
        return level;
    };
    match level_name(level) {
        Some(name) if supports_thinking_level(Some(model), name) => level,
        _ => default_thinking_level(Some(model)),
    }
}

// ---- tools -----------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolChoice {
    Auto,
    None,
    Required,
    Named,
}

pub fn tool_choice(choice: &Value) -> ToolChoice {
    match choice {
        Value::String(text) => match text.trim().to_lowercase().as_str() {
            "none" => ToolChoice::None,
            "required" | "any" => ToolChoice::Required,
            _ => ToolChoice::Auto,
        },
        Value::Object(object) => {
            let is_function = object
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(|kind| kind.eq_ignore_ascii_case("function"));
            if !is_function {
                return ToolChoice::Auto;
            }
            if tool_choice_name(choice).is_empty() {
                ToolChoice::Required
            } else {
                ToolChoice::Named
            }
        }
        _ => ToolChoice::Auto,
    }
}

pub fn tool_choice_name(choice: &Value) -> String {
    choice
        .pointer("/function/name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .or_else(|| choice.get("name").and_then(Value::as_str))
        .unwrap_or_default()
        .to_owned()
}

/// Whether the recovered call's arguments satisfy the part of the declared schema that bites:
/// they must be an object and carry every required property.
pub fn valid_tool_arguments(tools: &[Value], name: &str, arguments: &str) -> bool {
    let schema = tools
        .iter()
        .find(|tool| {
            tool.pointer("/function/name")
                .or_else(|| tool.get("name"))
                .and_then(Value::as_str)
                == Some(name)
        })
        .and_then(|tool| {
            tool.pointer("/function/parameters")
                .or_else(|| tool.get("input_schema"))
                .or_else(|| tool.get("parameters"))
        });
    let Some(schema) = schema else { return true };
    // A stringified schema is a schema too.
    let parsed;
    let schema = match schema {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(value) => {
                parsed = value;
                &parsed
            }
            Err(_) => return true,
        },
        other => other,
    };
    let Some(declared) = schema.as_object() else {
        return true;
    };
    let wants_object = declared.get("type").and_then(Value::as_str) == Some("object")
        || declared
            .get("properties")
            .and_then(Value::as_object)
            .is_some_and(|properties| !properties.is_empty());
    let required: Vec<&str> = declared
        .get("required")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !wants_object && required.is_empty() {
        return true;
    }
    let Ok(Value::Object(parsed)) = serde_json::from_str::<Value>(arguments) else {
        return false;
    };
    required.iter().all(|key| parsed.contains_key(*key))
}

// ---- prompt ----------------------------------------------------------------------------

static SPOOFED_ROLE_LINE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?im)^(Assistant|Instruction|\[(?:Harness|Tool) reminder|\[Context note):")
        .expect("static pattern")
});
static INLINE_THINK_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?is)<(?:think|thinking|thought)(?:\s[^>]*)?>[\s\S]*?</(?:think|thinking|thought)\s*>",
    )
    .expect("static pattern")
});
static LEAKED_THINKING_PROCESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)^\s*(?:(?:#{1,6}\s*)?(?:\*\*|__)?(?:thinking\s+process|thought\s+process|internal\s+reasoning)(?:\*\*|__)?\s*:?|(?:💭|🧠)\s*\r?\n)[\s\S]*$")
        .expect("static pattern")
});
static LEAKED_THOUGHT_BUBBLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)^\s*(?:💭|🧠)[ \t]*\r?\n+[\s\S]*?(?:^|\n)\s*(?:let's|we\s+can|we\s+should|now\s+let's|i\s+will|i'll)\s+(?:write|present|provide|formulate|draft|give|output|send|reply|answer|respond|summarize|deliver|produce)\b[^\n]*?[.:][ \t]*\r?\n*")
        .expect("static pattern")
});

/// Neutralises a line that claims a role: the label stays, the colon is spaced.
pub fn sanitize_role_line(text: &str) -> String {
    SPOOFED_ROLE_LINE.replace_all(text, "${1} :").into_owned()
}

/// Removes the model's own reasoning from a replayed assistant turn.
pub fn strip_reasoning(text: &str) -> String {
    let mut stripped = INLINE_THINK_BLOCK.replace_all(text, "").trim().to_owned();
    if let Some(found) = LEAKED_THOUGHT_BUBBLE.find(&stripped)
        && found.start() == 0
    {
        let rest = stripped[found.end()..].trim().to_owned();
        if !rest.is_empty() {
            stripped = rest;
        }
    }
    if LEAKED_THINKING_PROCESS.is_match(&stripped) {
        return String::new();
    }
    stripped
}

fn message_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => {
            let mut out = String::new();
            for part in parts {
                if part.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = part.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    out.push_str(text);
                    out.push('\n');
                }
            }
            out.trim_end_matches('\n').to_owned()
        }
        _ => String::new(),
    }
}

/// Renders the conversation as the single prompt string StreamGenerate accepts, with role
/// lines and replayed reasoning neutralised. `None` when nothing in it carries text.
pub fn messages_to_prompt(messages: &[Value]) -> Option<String> {
    let sanitized: Vec<Value> = messages
        .iter()
        .map(|message| {
            let text = message_text(message.get("content"));
            let text = match message.get("role").and_then(Value::as_str) {
                Some("user" | "tool") => sanitize_role_line(&text),
                Some("assistant") => strip_reasoning(&text),
                _ => text,
            };
            let mut message = message.clone();
            message["content"] = Value::String(text);
            message
        })
        .collect();
    let prompt = crate::providers::deepseek_web::prompt::messages_to_prompt(&sanitized, 0, false);
    let prompt = prompt.trim().to_owned();
    (!prompt.is_empty()).then_some(prompt)
}

// ---- usage -----------------------------------------------------------------------------

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x1100..=0x11FF | 0x2E80..=0x2EFF | 0x3000..=0x303F | 0x3040..=0x309F | 0x30A0..=0x30FF
        | 0x3130..=0x318F | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xA960..=0xA97F | 0xAC00..=0xD7AF
        | 0xF900..=0xFAFF | 0xFF00..=0xFFEF | 0x20000..=0x2A6DF)
}

/// Four bytes per token, with a CJK character costing one and a half bytes' worth of token.
pub fn estimate_tokens(text: &str) -> i64 {
    if text.is_empty() {
        return 0;
    }
    let mut cjk = 0_i64;
    let mut other_bytes = 0_i64;
    for c in text.chars() {
        if is_cjk(c) {
            cjk += 1;
        } else {
            other_bytes += c.len_utf8() as i64;
        }
    }
    let mut tokens = 0;
    if cjk > 0 {
        tokens += (cjk * 3 + 1) / 2;
    }
    if other_bytes > 0 {
        tokens += (other_bytes + 3) / 4;
    }
    tokens.max(1)
}

pub fn build_usage(prompt: &str, answer: &str, reasoning: &str) -> Value {
    let prompt_tokens = estimate_tokens(prompt);
    let reasoning_tokens = estimate_tokens(reasoning);
    let completion_tokens = estimate_tokens(answer) + reasoning_tokens;
    let mut usage = json!({
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "total_tokens": prompt_tokens + completion_tokens,
        "prompt_tokens_details": {"cached_tokens": 0},
    });
    if reasoning_tokens > 0 {
        usage["completion_tokens_details"] = json!({"reasoning_tokens": reasoning_tokens});
    }
    usage
}
