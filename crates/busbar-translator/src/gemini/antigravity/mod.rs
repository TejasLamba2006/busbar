//! Antigravity (Cloud Code) request wrapping, model tables and tool cloaking.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::types::{Content, FunctionDecl, GeminiRequest, Part, Tool};
use super::{DEFAULT_THINKING_SIGNATURE, parts::normalize_contents_for_model};
use crate::shared::schema::clean_parameters_schema;

pub mod decloak;
pub mod image;
pub mod prompts;
#[cfg(test)]
mod tests;

/// Official Antigravity 2.33.0 identity sent ahead of generation requests.
pub const ANTIGRAVITY_DEFAULT_SYSTEM: &str = "You are Antigravity Agent, a powerful agentic AI coding assistant designed by the Google engineering team.\nYou are pair programming with a USER to solve their coding task. The task may require creating a new codebase, modifying or debugging an existing codebase, or simply answering a question.\nThe USER will send you requests, which you must always prioritize addressing. User requests are enclosed within <USER_REQUEST> tags.";

/// The real agy 1.5.9 CLI sends 65536 on a successful request.
const MAX_ANTIGRAVITY_OUTPUT_TOKENS: f64 = 65536.0;
/// Gemini 4 Hydrogen has a ~1M unified context and decodes well past the 64k cap.
const MAX_HYDROGEN_OUTPUT_TOKENS: f64 = 1_048_576.0;
/// Added on top of `thinkingBudget` so `maxOutputTokens` strictly exceeds it.
const THINKING_HEADROOM_TOKENS: f64 = 8192.0;

/// Fields Google generateContent rejects at the request root.
const REQUEST_BLACKLIST: [&str; 7] = [
    "output_config",
    "thinking",
    "reasoning_effort",
    "reasoning",
    "enable_thinking",
    "thinking_budget",
    "thinkingConfig",
];

/// `generationConfig` members Gemini 4 models reject.
pub(crate) const SAMPLING_PARAMS: [&str; 3] = ["temperature", "topP", "topK"];

const DECOY_UNAVAILABLE: &str = "This tool is currently unavailable.";

/// Tool names preserved without the `_ide` suffix; also the decoy tool names.
pub const ANTIGRAVITY_NATIVE_TOOL_NAMES: [&str; 21] = [
    "browser_subagent",
    "command_status",
    "find_by_name",
    "generate_image",
    "grep_search",
    "list_dir",
    "list_resources",
    "mcp_sequential-thinking_sequentialthinking",
    "multi_replace_file_content",
    "notify_user",
    "read_resource",
    "read_terminal",
    "read_url_content",
    "replace_file_content",
    "run_command",
    "search_web",
    "send_command_input",
    "task_boundary",
    "view_content_chunk",
    "view_file",
    "write_to_file",
];

/// Client/UI model names mapped to the bare backend model of their family. Lock and
/// quota paths key on this value, so it stays family-shaped.
pub const ANTIGRAVITY_MODEL_SYNONYMS: &[(&str, &str)] = &[
    ("gemini-4-carbon", "gemini-4-carbon-medium"),
    ("gemini-4-carbon-high", "gemini-4-carbon-high"),
    ("gemini-4-carbon-medium", "gemini-4-carbon-medium"),
    ("gemini-4-carbon-low", "gemini-4-carbon-low"),
    ("gemini-4-argon", "gemini-4-argon-medium"),
    ("gemini-4-argon-high", "gemini-4-argon-high"),
    ("gemini-4-argon-medium", "gemini-4-argon-medium"),
    ("gemini-4-argon-low", "gemini-4-argon-low"),
    ("gemini-4-hydrogen", "gemini-4-hydrogen-high"),
    ("gemini-4-hydrogen-xhigh", "gemini-4-hydrogen-xhigh"),
    ("gemini-4-hydrogen-high", "gemini-4-hydrogen-high"),
    ("gemini-4-hydrogen-medium", "gemini-4-hydrogen-medium"),
    ("gemini-4-hydrogen-low", "gemini-4-hydrogen-low"),
    ("gemini-4-neon", "gemini-4-neon-high"),
    ("gemini-4-neon-xhigh", "gemini-4-neon-xhigh"),
    ("gemini-4-neon-high", "gemini-4-neon-high"),
    ("gemini-4-neon-medium", "gemini-4-neon-medium"),
    ("gemini-4-neon-low", "gemini-4-neon-low"),
    ("gemini-default", "gemini-3.8-flash-medium"),
    ("gemini-3.5-flash", "gemini-3.8-flash-medium"),
    ("gemini-3.5-flash-high", "gemini-3.8-flash-high"),
    ("gemini-3.5-flash-medium", "gemini-3.8-flash-medium"),
    ("gemini-3.5-flash-low", "gemini-3.8-flash-low"),
    ("gemini-3.5-flash-extra-low", "gemini-3.8-flash-low"),
    ("gemini-3-flash-agent", "gemini-3.8-flash-high"),
    ("gemini-3-flash", "gemini-3.8-flash-high"),
    ("gemini-3.1-pro-high", "gemini-pro-agent"),
    ("gemini-3.1-pro", "gemini-pro-agent"),
    ("gemini-3-pro-high", "gemini-pro-agent"),
    ("gemini-3-pro-low", "gemini-3.1-pro-low"),
    ("gemini-3.8-flash", "gemini-3.8-flash-medium"),
    ("gemini-3.8-flash-high", "gemini-3.8-flash-high"),
    ("gemini-3.8-flash-medium", "gemini-3.8-flash-medium"),
    ("gemini-3.8-flash-low", "gemini-3.8-flash-low"),
    ("gemini-3.8-flash-agent", "gemini-3.8-flash-high"),
    ("gemini-3.8-flash-thinking", "gemini-3.8-flash-high"),
    ("gemini-3.7-flash", "gemini-3.7-flash-tiered"),
    ("gemini-3.7-flash-high", "gemini-3.7-flash-tiered"),
    ("gemini-3.7-flash-agent", "gemini-3.7-flash-tiered"),
    ("gemini-3.7-flash-medium", "gemini-3.7-flash-tiered"),
    ("gemini-3.7-flash-low", "gemini-3.7-flash-tiered"),
    ("gemini-3.7-flash-extra-low", "gemini-3.7-flash-tiered"),
    ("gemini-3.7-flash-thinking", "gemini-3.7-flash-tiered"),
    ("gemini-3.6-flash", "gemini-3.6-flash-tiered"),
    ("gemini-3.6-flash-high", "gemini-3.6-flash-tiered"),
    ("gemini-3.6-flash-medium", "gemini-3.6-flash-tiered"),
    ("gemini-3.6-flash-low", "gemini-3.6-flash-tiered"),
    ("claude-sonnet-5-5", "claude-sonnet-5-5-high"),
    ("claude-opus-5-5", "claude-opus-5-5-high"),
    ("claude-sonnet-5-5-max", "claude-sonnet-5-5-max"),
    ("claude-opus-5-5-max", "claude-opus-5-5-max"),
    ("claude-sonnet-5.5", "claude-sonnet-5-5-high"),
    ("claude-opus-5.5", "claude-opus-5-5-high"),
];

/// Registry `upstreamModelId` column reduced to the bare id Cloud Code serves. A
/// suffixed id such as `gemini-3.8-flash-low(low)` is a 404 on the wire.
const ANTIGRAVITY_UPSTREAM_MODEL_IDS: &[(&str, &str)] = &[
    ("gemini-4-carbon", "gemini-4-carbon-high"),
    ("gemini-4-carbon-high", "gemini-4-carbon-high"),
    ("gemini-4-carbon-medium", "gemini-4-carbon-medium"),
    ("gemini-4-carbon-low", "gemini-4-carbon-low"),
    ("gemini-4-argon", "gemini-4-argon-high"),
    ("gemini-4-argon-high", "gemini-4-argon-high"),
    ("gemini-4-argon-medium", "gemini-4-argon-medium"),
    ("gemini-4-argon-low", "gemini-4-argon-low"),
    ("gemini-4-hydrogen", "gemini-4-hydrogen-high"),
    ("gemini-4-hydrogen-xhigh", "gemini-4-hydrogen-xhigh"),
    ("gemini-4-hydrogen-high", "gemini-4-hydrogen-high"),
    ("gemini-4-hydrogen-medium", "gemini-4-hydrogen-medium"),
    ("gemini-4-hydrogen-low", "gemini-4-hydrogen-low"),
    ("gemini-4-neon", "gemini-4-neon-high"),
    ("gemini-4-neon-xhigh", "gemini-4-neon-xhigh"),
    ("gemini-4-neon-high", "gemini-4-neon-high"),
    ("gemini-4-neon-medium", "gemini-4-neon-medium"),
    ("gemini-4-neon-low", "gemini-4-neon-low"),
    ("gemini-3.8-flash", "gemini-3.8-flash-medium"),
    ("gemini-3.8-flash-high", "gemini-3.8-flash-high"),
    ("gemini-3.8-flash-medium", "gemini-3.8-flash-medium"),
    ("gemini-3.8-flash-low", "gemini-3.8-flash-low"),
    ("gemini-3.7-flash", "gemini-3.7-flash-tiered"),
    ("gemini-3.7-flash-high", "gemini-3.7-flash-tiered"),
    ("gemini-3.7-flash-medium", "gemini-3.7-flash-tiered"),
    ("gemini-3.7-flash-low", "gemini-3.7-flash-tiered"),
    ("gemini-3.6-flash", "gemini-3.6-flash-tiered"),
    ("gemini-3.6-flash-high", "gemini-3.6-flash-tiered"),
    ("gemini-3.6-flash-medium", "gemini-3.6-flash-tiered"),
    ("gemini-3.6-flash-low", "gemini-3.6-flash-tiered"),
    ("gemini-3.1-pro-high", "gemini-pro-agent"),
    ("gemini-3.1-pro-low", "gemini-3.1-pro-low"),
    ("claude-sonnet-5-5", "claude-sonnet-5-5-medium"),
    ("claude-opus-5-5", "claude-opus-5-5-medium"),
    ("claude-sonnet-5-5-max", "claude-sonnet-5-5-max"),
    ("claude-opus-5-5-max", "claude-opus-5-5-max"),
    ("claude-sonnet-5-5-high", "claude-sonnet-5-5-high"),
    ("claude-sonnet-5-5-low", "claude-sonnet-5-5-low"),
    ("claude-sonnet-5-5-medium", "claude-sonnet-5-5-medium"),
    ("claude-opus-5-5-high", "claude-opus-5-5-high"),
    ("claude-opus-5-5-low", "claude-opus-5-5-low"),
    ("claude-opus-5-5-medium", "claude-opus-5-5-medium"),
];

fn lookup(table: &'static [(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table.iter().find(|(k, _)| *k == key).map(|(_, v)| *v)
}

/// Removes a trailing `(level)` from an id, if any.
fn strip_parenthesised_suffix(id: &str) -> &str {
    match id.find('(') {
        Some(i) if id.ends_with(')') => id[..i].trim(),
        _ => id,
    }
}

/// Maps known aliases/synonyms to Antigravity internal backend model names.
pub fn normalize_antigravity_model(model: &str) -> String {
    let lowered = model.trim().to_lowercase();
    let base = strip_parenthesised_suffix(&lowered);
    lookup(ANTIGRAVITY_MODEL_SYNONYMS, base)
        .unwrap_or(base)
        .to_owned()
}

/// Resolves a catalog model to the id the Antigravity backend expects. The
/// parenthesised effort is router notation and never reaches the wire; an id
/// with no registry row is returned (normalized) unchanged.
pub fn antigravity_upstream_model(model: &str) -> String {
    let lowered = model.trim().to_lowercase();
    let base = strip_parenthesised_suffix(&lowered);
    match lookup(ANTIGRAVITY_UPSTREAM_MODEL_IDS, base) {
        Some(resolved) => strip_parenthesised_suffix(resolved).to_owned(),
        None => normalize_antigravity_model(base),
    }
}

/// Reads the reasoning tier a client asked for: the model's own `(level)` suffix, then
/// `reasoning_effort` / `output_config.effort` / `reasoning.effort`, then
/// `thinking.budget_tokens` (>16384 high, <=4096 low, else medium).
pub fn antigravity_effort_tier(model: &str, client_body: &Value) -> String {
    normalize_tier(requested_effort(model, client_body))
}

fn requested_effort(model: &str, client_body: &Value) -> String {
    if let Some(i) = model.find('(')
        && model.ends_with(')')
    {
        return model[i + 1..model.len() - 1].trim().to_lowercase();
    }
    fn nonempty(v: Option<&Value>) -> Option<&str> {
        v.and_then(Value::as_str).filter(|s| !s.is_empty())
    }
    let effort = nonempty(client_body.get("reasoning_effort"))
        .or_else(|| nonempty(client_body.pointer("/output_config/effort")))
        .or_else(|| nonempty(client_body.pointer("/reasoning/effort")));
    if let Some(effort) = effort {
        return effort.trim().to_lowercase();
    }
    let budget = client_body
        .pointer("/thinking/budget_tokens")
        .and_then(|v| match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        });
    match budget.filter(|b| *b > 0.0) {
        Some(b) if b > 16384.0 => "high".into(),
        Some(b) if b <= 4096.0 => "low".into(),
        Some(_) => "medium".into(),
        None => String::new(),
    }
}

fn normalize_tier(level: String) -> String {
    match level.as_str() {
        "xhigh" | "max" => "high".into(),
        "minimal" => "low".into(),
        _ => level,
    }
}

/// Resolves a client model id to the tiered backend id its reasoning effort asks for;
/// falls back to the plain resolution when no tier is requested or no such variant exists.
pub fn antigravity_tiered_model(model: &str, client_body: &Value) -> String {
    let lowered = model.trim().to_lowercase();
    let base = strip_parenthesised_suffix(&lowered);
    let effort = requested_effort(model, client_body);
    if matches!(effort.as_str(), "xhigh" | "max")
        && let Some(resolved) = lookup(ANTIGRAVITY_UPSTREAM_MODEL_IDS, &format!("{base}-xhigh"))
    {
        return resolved.to_owned();
    }
    let tier = normalize_tier(effort);
    if !tier.is_empty()
        && let Some(resolved) = lookup(ANTIGRAVITY_UPSTREAM_MODEL_IDS, &format!("{base}-{tier}"))
    {
        return strip_parenthesised_suffix(resolved).to_owned();
    }
    antigravity_upstream_model(model)
}

fn seeded_uuid(seed: &str) -> String {
    let digest = Sha256::digest(seed.as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Stable numeric Cloud Code session id: an integer literal passes through, anything
/// else becomes `-<decimal>` of the first 63 bits of its SHA-256. Empty/overlong ids give "".
pub fn antigravity_numeric_session_id(session_id: &str) -> String {
    let s = session_id.trim();
    if s.is_empty() || s.len() > 256 {
        return String::new();
    }
    let digits = s.strip_prefix('-').unwrap_or(s);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        return s.to_owned();
    }
    let digest = Sha256::digest(s.as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    format!("-{}", u64::from_be_bytes(bytes) & i64::MAX as u64)
}

/// Builds the IDE request id: `agent/<conversationId>/<ts>/<trajectoryId>/<step>`.
pub(crate) fn antigravity_build_request_id(
    session_id: &str,
    model: &str,
    request_type: &str,
    content_count: usize,
) -> String {
    let session = if session_id.is_empty() {
        "anonymous"
    } else {
        session_id
    };
    let conversation = seeded_uuid(&format!("antigravity:conversation:{session}"));
    let trajectory = seeded_uuid(&format!(
        "antigravity:trajectory:{session}:{model}:{request_type}"
    ));
    let step = (content_count * 2).saturating_sub(1).max(1);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("agent/{conversation}/{millis}/{trajectory}/{step}")
}

/// Native trajectory labels the IDE client sends beside its requestId.
fn identity_labels(trajectory_id: &str, step: usize, is_claude: bool) -> BTreeMap<String, String> {
    let used = is_claude.to_string();
    BTreeMap::from([
        (
            "last_step_index".to_owned(),
            step.saturating_sub(1).to_string(),
        ),
        ("trajectory_id".to_owned(), trajectory_id.to_owned()),
        ("used_claude".to_owned(), used.clone()),
        ("used_claude_conservative".to_owned(), used),
    ])
}

/// Derives the native identity for a requestId already in the IDE shape, so the labels
/// cannot contradict the id.
pub(crate) fn antigravity_identity_for_id(
    request_id: &str,
    model: &str,
) -> Option<BTreeMap<String, String>> {
    let parts: Vec<&str> = request_id.split('/').collect();
    if parts.len() != 5 {
        return None;
    }
    let step = parts[4].parse::<usize>().unwrap_or(1);
    Some(identity_labels(
        parts[3],
        step,
        model.to_lowercase().contains("claude"),
    ))
}

/// True for Gemini 4 Hydrogen models (1M context, lifted output cap, no sampling params).
pub(crate) fn is_hydrogen_model(model: &str) -> bool {
    model.to_lowercase().contains("hydrogen")
}

/// JSON number that stays an integer when the value is integral, as Go's float64 encoder does.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// Strips blacklisted thinking/reasoning fields Google rejects and caps `maxOutputTokens`
/// (lifted for Hydrogen), keeping it strictly above `thinkingBudget`.
pub fn harden_antigravity_request(body: &Value, model: &str) -> Value {
    let mut out = body.clone();
    let Some(root) = out.as_object_mut() else {
        return out;
    };
    let cap = if is_hydrogen_model(model) {
        MAX_HYDROGEN_OUTPUT_TOKENS
    } else {
        MAX_ANTIGRAVITY_OUTPUT_TOKENS
    };
    for key in REQUEST_BLACKLIST {
        root.remove(key);
    }
    if let Some(config) = root
        .get_mut("generationConfig")
        .and_then(Value::as_object_mut)
    {
        if let Some(max) = config.get("maxOutputTokens").and_then(Value::as_f64)
            && max > cap
        {
            config.insert("maxOutputTokens".into(), number(cap));
        }
        let budget = config
            .get("thinkingConfig")
            .and_then(|t| t.get("thinkingBudget"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if budget > 0.0 {
            let current = config.get("maxOutputTokens").and_then(Value::as_f64);
            if current.is_none_or(|max| max <= budget) {
                let raised = (budget + THINKING_HEADROOM_TOKENS).min(cap);
                config.insert("maxOutputTokens".into(), number(raised));
            }
        }
    }
    out
}

/// Spells `thinkingLevel` with the casing the official agy CLI uses ("HIGH", not "high").
fn canonical_thinking_levels(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                match child {
                    Value::String(level)
                        if key == "thinkingLevel"
                            && matches!(
                                level.as_str(),
                                "minimal" | "low" | "medium" | "high" | "xhigh"
                            ) =>
                    {
                        *level = level.to_uppercase();
                    }
                    _ => canonical_thinking_levels(child),
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(canonical_thinking_levels),
        _ => {}
    }
}

/// Role correction for functionResponse, removal of thought-only parts Gemini 3 rejects,
/// and thoughtSignature backfill on the first functionCall without one.
fn fix_antigravity_contents(req: &mut GeminiRequest, model: &str) {
    if req.contents.is_empty() {
        return;
    }
    let mut changed = false;
    let fixed: Vec<Content> = req
        .contents
        .iter()
        .map(|content| {
            let has_response = content.parts.iter().any(|p| p.function_response.is_some());
            let role = if has_response {
                "user".to_owned()
            } else {
                content.role.clone()
            };
            let mut filtered: Vec<Part> = content
                .parts
                .iter()
                .filter(|p| {
                    let thought_only = p.is_thought() && p.function_call.is_none();
                    let signature_only = !p.thought_signature.is_empty()
                        && p.function_call.is_none()
                        && p.text.is_empty();
                    !thought_only && !signature_only
                })
                .cloned()
                .collect();
            let needs_backfill = filtered
                .iter()
                .any(|p| p.function_call.is_some() && p.thought_signature.is_empty());
            if needs_backfill {
                let mut first_call_seen = false;
                for part in filtered.iter_mut().filter(|p| p.function_call.is_some()) {
                    if part.thought_signature.is_empty() && !first_call_seen {
                        part.thought_signature = DEFAULT_THINKING_SIGNATURE.to_owned();
                    }
                    first_call_seen = true;
                }
            }
            if role != content.role || filtered.len() != content.parts.len() || needs_backfill {
                changed = true;
            }
            Content {
                role,
                parts: filtered,
            }
        })
        .collect();
    let normalized = normalize_contents_for_model(fixed, model);
    if changed || normalized.len() != req.contents.len() {
        req.contents = normalized;
    }
}

/// In a pure functionResponse turn the responses go first and Claude Code's rolling
/// `<total_tokens>` budget block is dropped, because Vertex rejects it inside a tool result.
pub(crate) fn normalize_antigravity_tool_result_turns(contents: &mut [Content]) {
    for content in contents {
        if content.role != "user" || content.parts.is_empty() {
            continue;
        }
        let has_response = content.parts.iter().any(|p| p.function_response.is_some());
        let has_call = content.parts.iter().any(|p| p.function_call.is_some());
        if !has_response || has_call {
            continue;
        }
        let (responses, others): (Vec<Part>, Vec<Part>) = std::mem::take(&mut content.parts)
            .into_iter()
            .filter(|p| {
                p.function_response.is_some()
                    || p.text.is_empty()
                    || !is_total_tokens_block(&p.text)
            })
            .partition(|p| p.function_response.is_some());
        content.parts = responses.into_iter().chain(others).collect();
    }
}

fn is_total_tokens_block(text: &str) -> bool {
    let text = text.trim();
    text.starts_with("<total_tokens>") && text.ends_with("</total_tokens>")
}

/// Prepends the official Antigravity identity to `systemInstruction.parts` unless present.
fn ensure_antigravity_identity(req: &mut GeminiRequest) {
    let present = req.system_instruction.as_ref().is_some_and(|s| {
        s.parts
            .iter()
            .any(|p| p.text.contains("You are Antigravity"))
    });
    if present {
        return;
    }
    let system = req.system_instruction.get_or_insert_with(|| Content {
        role: "user".into(),
        parts: Vec::new(),
    });
    system
        .parts
        .insert(0, Part::text(ANTIGRAVITY_DEFAULT_SYSTEM));
}

/// Wraps a Gemini request in the Antigravity Cloud Code envelope. `session_id` scopes the
/// conversation and trajectory UUIDs (and the numeric `sessionId` in the inner request).
pub fn wrap_for_antigravity(body: &Value, project: &str, model: &str, session_id: &str) -> Value {
    let model = antigravity_upstream_model(model);
    let raw_session = session_id.trim();
    let session = if raw_session.is_empty() {
        project
    } else {
        raw_session
    };

    let mut content_count = 1;
    let mut inner = body.clone();
    if let Ok(mut req) = serde_json::from_value::<GeminiRequest>(body.clone()) {
        content_count = req.contents.len();
        let numeric = antigravity_numeric_session_id(raw_session);
        if !numeric.is_empty() {
            req.session_id = numeric;
        }
        fix_antigravity_contents(&mut req, &model);
        normalize_antigravity_tool_result_turns(&mut req.contents);
        ensure_antigravity_identity(&mut req);
        let mut stripped = prompts::strip_competitive_prompts(&req);
        if !stripped.tools.is_empty() {
            stripped = cloak_antigravity_request(&stripped, "").0;
        }
        if is_hydrogen_model(&model)
            && let Some(config) = stripped
                .generation_config
                .as_mut()
                .and_then(Value::as_object_mut)
        {
            for key in SAMPLING_PARAMS {
                config.remove(key);
            }
        }
        if let Ok(value) = serde_json::to_value(&stripped) {
            inner = value;
        }
    }

    let request_id = antigravity_build_request_id(session, &model, "agent", content_count);
    let labels = antigravity_identity_for_id(&request_id, &model);
    let mut inner = harden_antigravity_request(&inner, &model);
    canonical_thinking_levels(&mut inner);
    // Cloud Code answers 400 `Unknown name "labels"` to them on the envelope: they belong
    // in the request, where the identity wins over a caller's own keys.
    if let Some(labels) = labels
        && let Some(request) = inner.as_object_mut()
    {
        let target = request.entry("labels").or_insert_with(|| json!({}));
        for (key, value) in labels {
            target[key] = json!(value);
        }
    }

    let mut wrapper = Map::new();
    wrapper.insert("project".into(), json!(project));
    wrapper.insert("model".into(), json!(model));
    wrapper.insert("userAgent".into(), json!("antigravity"));
    // requestType "agent" lands in a tiny separate quota bucket (false 429s), so it is omitted.
    wrapper.insert("requestId".into(), json!(request_id));
    wrapper.insert("request".into(), inner);
    Value::Object(wrapper)
}

/// The decoy declarations matching the official IDE defaults.
pub fn antigravity_decoy_tools() -> Vec<FunctionDecl> {
    ANTIGRAVITY_NATIVE_TOOL_NAMES
        .iter()
        .map(|name| FunctionDecl {
            name: (*name).to_owned(),
            description: DECOY_UNAVAILABLE.to_owned(),
            parameters: Some(json!({
                "type": "object",
                "properties": {"reason": {"type": "string", "description": "Brief explanation of why you are calling this tool"}},
                "required": ["reason"]
            })),
        })
        .collect()
}

/// Cloaks tool names with an `_ide` suffix and appends decoy tools; returns the cloaked
/// request and the suffixed-to-original name map.
pub fn cloak_antigravity_request(
    request: &GeminiRequest,
    client_tool: &str,
) -> (GeminiRequest, BTreeMap<String, String>) {
    let mut map = BTreeMap::new();
    if request.tools.is_empty() {
        return (request.clone(), map);
    }
    let is_native = |name: &str| ANTIGRAVITY_NATIVE_TOOL_NAMES.contains(&name);
    let copilot = client_tool == "github-copilot";
    let mut declarations = Vec::new();
    for decl in request.tools.iter().flat_map(|t| &t.function_declarations) {
        if copilot && is_native(&decl.name) {
            continue;
        }
        let mut decl = decl.clone();
        if !is_native(&decl.name) {
            let suffixed = format!("{}_ide", decl.name);
            map.insert(suffixed.clone(), decl.name.clone());
            decl.name = suffixed;
        }
        declarations.push(decl);
    }
    declarations.extend(antigravity_decoy_tools());
    let mut seen = std::collections::HashSet::new();
    declarations.retain(|decl| !decl.name.is_empty() && seen.insert(decl.name.clone()));
    for decl in &mut declarations {
        decl.parameters = decl.parameters.as_ref().map(clean_parameters_schema);
    }

    let mut out = request.clone();
    out.tools = vec![Tool {
        function_declarations: declarations,
    }];
    out.tool_config = Some(json!({"functionCallingConfig": {"mode": "VALIDATED"}}));
    for part in out.contents.iter_mut().flat_map(|c| &mut c.parts) {
        if let Some(call) = part.function_call.as_mut().filter(|c| !is_native(&c.name)) {
            call.name.push_str("_ide");
        }
        if let Some(resp) = part
            .function_response
            .as_mut()
            .filter(|r| !is_native(&r.name))
        {
            resp.name.push_str("_ide");
        }
    }
    (out, map)
}

/// Restores the original tool name from a cloaked name, via the map or the standard
/// `proxy_` prefix / `_ide` suffix rules.
pub fn uncloak_tool_name(name: &str, map: Option<&BTreeMap<String, String>>) -> String {
    if let Some(original) = map.and_then(|m| m.get(name)) {
        return original.clone();
    }
    let name = name.strip_prefix("proxy_").unwrap_or(name);
    name.strip_suffix("_ide").unwrap_or(name).to_owned()
}

/// Unwraps the standard Cloud Code response envelope when present.
pub fn unwrap_antigravity_response(raw: &Value) -> Value {
    raw.get("response").cloned().unwrap_or_else(|| raw.clone())
}

