//! Claude Code request detection, per-request `Anthropic-Beta` assembly and fingerprint headers
//! (Go `claude_fingerprint.go`: `detectClaudeCodeRequest`, `selectClaudeBeta`,
//! `applyClaudeFingerprintHeaders`).

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::claude::{canonical_claude_model, find_billing_text};

const BETA_CLAUDE_CODE: &str = "claude-code-20250219";
const BETA_OAUTH: &str = "oauth-2025-04-20";
const BETA_CONTEXT_1M: &str = "context-1m-2025-08-07";
const BETA_INTERLEAVED_THINKING: &str = "interleaved-thinking-2025-05-14";
const BETA_REDACT_THINKING: &str = "redact-thinking-2026-02-12";
const BETA_THINKING_TOKEN_COUNT: &str = "thinking-token-count-2026-05-13";
const BETA_CONTEXT_MANAGEMENT: &str = "context-management-2025-06-27";
const BETA_MID_CONVERSATION_SYSTEM: &str = "mid-conversation-system-2026-04-07";
const BETA_MID_CONVERSATION_OUTPUT_CONFIG: &str = "mid-conversation-output-config-2026-07-01";
const BETA_PER_TURN_CONTROL: &str = "per-turn-control-2026-07-01";
const BETA_TIMING: &str = "timing-2026-09-09";
const BETA_MID_CONVERSATION_TOOLS: &str = "mid-conversation-tool-changes-2026-07-01";
const BETA_INLINE_TOOLS: &str = "inline-tools-2026-09-15";
const BETA_MID_CONVERSATION_CLEAR_AT: &str = "mid-conversation-system-clear-at-2026-08-21";
const BETA_DANGEROUS_TOOL_USE: &str = "dangerous-tool-use-2026-09-03";
const BETA_ADVISOR_TOOL: &str = "advisor-tool-2026-03-01";
const BETA_ADVANCED_TOOL_USE: &str = "advanced-tool-use-2025-11-20";
const BETA_EFFORT: &str = "effort-2025-11-24";
const BETA_SERVER_SIDE_FALLBACK: &str = "server-side-fallback-2026-06-01";
const BETA_FALLBACK_CREDIT: &str = "fallback-credit-2026-06-01";
const BETA_STRUCTURED_OUTPUTS: &str = "structured-outputs-2025-12-15";
const BETA_THINKING_DISPLAY_UPDATES: &str = "thinking-display-updates-2026-08-18";
const BETA_THINKING_BINDING: &str = "thinking-binding-controls-2026-08-01";
const BETA_THINKING_RESUMPTION: &str = "thinking-resumption-2026-07-17";
const BETA_EXTENDED_CACHE_TTL: &str = "extended-cache-ttl-2025-04-11";
const BETA_PROMPT_CACHING_EVICT: &str = "prompt-caching-evict-2026-05-12";
const BETA_CACHE_DIAGNOSIS: &str = "cache-diagnosis-2026-04-07";
const BETA_FAST_MODE: &str = "fast-mode-2026-02-01";
const BETA_AFK_MODE: &str = "afk-mode-2026-01-31";

/// The per-request ids a native Claude Code client attaches (Go `claudeRequestForwardHeaders`).
/// Device identity (UA, Stainless versions) is never forwarded.
const FORWARD_HEADERS: [&str; 3] = [
    "x-client-request-id",
    "x-claude-code-agent-id",
    "x-claude-code-parent-agent-id",
];

const NATIVE_ENTRYPOINTS: [&str; 4] = ["cli", "sdk-cli", "sdk-ts", "claude-vscode"];

static USER_AGENT_ENTRYPOINT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)claude-cli/\d+\.\d+\.\d+\s+\(external,\s*([^,)]+)").expect("entrypoint regex")
});

/// The caller headers the Claude fingerprint reads (Go `claudeClientFingerprintHeaders`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientFingerprint {
    pub user_agent: String,
    pub x_app: String,
    pub anthropic_beta: String,
    /// `(name, value)` of the forwardable per-request ids the caller sent.
    pub forwarded: Vec<(&'static str, String)>,
    /// The caller asked for Codex's Lite wire shape by header.
    pub codex_lite: bool,
}

impl ClientFingerprint {
    pub fn from_headers(headers: &http::HeaderMap) -> Self {
        let get = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
        };
        Self {
            user_agent: get("user-agent").to_owned(),
            x_app: get("x-app").to_owned(),
            anthropic_beta: get("anthropic-beta").to_owned(),
            forwarded: FORWARD_HEADERS
                .iter()
                .filter_map(|name| {
                    let value = get(name);
                    (!value.is_empty()).then(|| (*name, value.to_owned()))
                })
                .collect(),
            codex_lite: get("x-openai-internal-codex-responses-lite").trim().eq_ignore_ascii_case("true"),
        }
    }
}

/// Go `claudeCodeDetection`.
#[derive(Clone, Debug, Default)]
pub struct Detection {
    pub confirmed: bool,
    pub strong: bool,
    pub native: bool,
    pub entrypoint: String,
    pub has_claude_code_beta: bool,
    pub billing: bool,
    pub user_id: bool,
}

/// Go `detectClaudeCodeRequest`: `X-App: cli` plus a real `claude-cli/<v> (external, <entrypoint>)`
/// UA, a claude-code beta or a billing header, `metadata.user_id`, and a native entrypoint.
pub fn detect_claude_code_request(client: &ClientFingerprint, request: &Value) -> Detection {
    let entrypoint = USER_AGENT_ENTRYPOINT
        .captures(&client.user_agent)
        .map(|captures| captures[1].trim().to_owned())
        .unwrap_or_default();
    let has_beta = split_flags(&client.anthropic_beta).contains(&BETA_CLAUDE_CODE);
    let billing = find_billing_text(request).is_some();
    let user_id = has_claude_user_id(request);
    let native = NATIVE_ENTRYPOINTS.contains(&entrypoint.as_str());
    let strong = client.x_app.trim().eq_ignore_ascii_case("cli")
        && !entrypoint.is_empty()
        && (has_beta || billing);
    Detection {
        confirmed: strong && native && (user_id || billing),
        strong,
        native,
        entrypoint,
        has_claude_code_beta: has_beta,
        billing,
        user_id,
    }
}

fn has_claude_user_id(request: &Value) -> bool {
    let user_id = request
        .pointer("/metadata/user_id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if user_id.is_empty() {
        return false;
    }
    if user_id.starts_with('{') {
        return serde_json::from_str::<Value>(user_id)
            .ok()
            .and_then(|parsed| {
                parsed
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(|session| !session.trim().is_empty())
            })
            .unwrap_or(false);
    }
    user_id
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("claude:"))
}

fn split_flags(value: &str) -> Vec<&str> {
    value
        .split(',')
        .map(str::trim)
        .filter(|flag| !flag.is_empty())
        .collect()
}

/// Per-request profile options for Anthropic beta selection.
#[derive(Clone, Copy, Debug, Default)]
pub struct BetaOptions<'a> {
    pub oauth: bool,
    pub first_party: bool,
    pub client_beta: Option<&'a str>,
    /// The caller's own headers; a confirmed Claude Code client owns its beta list.
    pub client: Option<&'a ClientFingerprint>,
}

fn present(request: &Value, key: &str) -> bool {
    request.get(key).is_some_and(|value| !value.is_null())
}

fn thinking_field<'a>(request: &'a Value, field: &str) -> Option<&'a Value> {
    request
        .get("thinking")
        .and_then(|thinking| thinking.get(field))
        .filter(|value| !value.is_null())
}

fn thinking_display(request: &Value) -> &str {
    thinking_field(request, "display")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// Go `shouldDropRedactThinking`: a body that asks for thinking summaries must not also carry the
/// redact-thinking beta, which would blank exactly what it asked for.
fn should_drop_redact_thinking(request: &Value) -> bool {
    matches!(thinking_display(request), "summarized" | "updates")
}

/// Go `truthy`.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => matches!(
            text.as_str(),
            "1" | "t" | "T" | "TRUE" | "true" | "True"
        ),
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

fn messages(request: &Value) -> impl Iterator<Item = &Value> {
    request
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn has_mid_conversation_system(request: &Value) -> bool {
    let mut saw_user = false;
    messages(request).any(|message| match message.get("role").and_then(Value::as_str) {
        Some("user") => {
            saw_user = true;
            false
        }
        Some("system") => saw_user,
        _ => false,
    })
}

fn has_message_output_config(request: &Value) -> bool {
    messages(request).any(|message| message.get("output_config").is_some())
}

fn has_clear_at(request: &Value) -> bool {
    messages(request).any(|message| {
        present(message, "clear_at")
            || message
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|blocks| blocks.iter().any(|block| present(block, "clear_at")))
    })
}

fn has_structured_output(request: &Value) -> bool {
    request
        .pointer("/output_config/format/type")
        .is_some_and(|kind| kind == "json_schema")
        || request.get("response_format").is_some_and(Value::is_object)
}

fn has_tool_type(request: &Value, predicate: impl Fn(&str, &str) -> bool) -> bool {
    request
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|tools| {
            tools.iter().filter(|tool| tool.is_object()).any(|tool| {
                let text = |key: &str| {
                    tool.get(key)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase()
                };
                predicate(&text("type"), &text("name"))
            })
        })
}

fn has_one_hour_ttl(request: &Value) -> bool {
    let has_ttl = |block: &Value| {
        block
            .pointer("/cache_control/ttl")
            .is_some_and(|ttl| ttl == "1h")
    };
    let array = |key: &str| {
        request
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|blocks| blocks.iter().any(has_ttl))
    };
    array("system")
        || array("tools")
        || messages(request).any(|message| {
            message
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|blocks| blocks.iter().any(has_ttl))
        })
}

/// Go `selectClaudeBeta`: the `Anthropic-Beta` header assembled per request from the model and the
/// final body, matching the current Claude Code wire shape. A confirmed native client owns its own
/// list; body-derived flags it cannot know about are still added.
pub fn select_betas(model: &str, request: &Value, options: BetaOptions<'_>) -> String {
    let confirmed = options
        .client
        .is_some_and(|client| detect_claude_code_request(client, request).confirmed);
    let requested = split_flags(options.client_beta.unwrap_or_default());
    let mut flags: Vec<&str> = Vec::new();
    if confirmed {
        flags.extend(
            requested
                .iter()
                .filter(|flag| **flag != BETA_REDACT_THINKING || !should_drop_redact_thinking(request)),
        );
        if options.oauth && !flags.contains(&BETA_OAUTH) {
            match flags.iter().position(|flag| *flag == BETA_CLAUDE_CODE) {
                Some(at) => flags.insert(at + 1, BETA_OAUTH),
                None => flags.insert(0, BETA_OAUTH),
            }
        }
    }

    let canonical = canonical_claude_model(model);
    let heavy = canonical.starts_with("claude-opus") || canonical.starts_with("claude-sonnet");
    let thinking_disabled = request
        .pointer("/thinking/type")
        .is_some_and(|kind| kind == "disabled");
    let asked = |flag: &str| requested.contains(&flag);
    let mid_conversation = has_mid_conversation_system(request) || asked(BETA_MID_CONVERSATION_SYSTEM);
    let sonnet5 = canonical == "claude-sonnet-5" || canonical.starts_with("claude-sonnet-5-");
    let first_party_heavy = options.first_party && heavy;

    let mut add = |flag: &'static str| {
        if !flags.contains(&flag) {
            flags.push(flag);
        }
    };
    // Flags are `'static` constants; the caller's own list is merged by the loop at the end.
    add(BETA_CLAUDE_CODE);
    if options.oauth {
        add(BETA_OAUTH);
    }
    if asked(BETA_CONTEXT_1M) || model.to_lowercase().contains("[1m]") {
        add(BETA_CONTEXT_1M);
    }
    add(BETA_INTERLEAVED_THINKING);
    add(BETA_THINKING_TOKEN_COUNT);
    add(BETA_CONTEXT_MANAGEMENT);
    if mid_conversation {
        add(BETA_MID_CONVERSATION_SYSTEM);
    }
    if !sonnet5 && (first_party_heavy || mid_conversation) {
        add(BETA_MID_CONVERSATION_TOOLS);
    }
    if asked(BETA_MID_CONVERSATION_OUTPUT_CONFIG) || has_message_output_config(request) {
        add(BETA_MID_CONVERSATION_OUTPUT_CONFIG);
    }
    if canonical == "claude-opus-5-5"
        || canonical.contains("fable-5-1")
        || asked(BETA_PER_TURN_CONTROL)
    {
        add(BETA_PER_TURN_CONTROL);
    }
    if asked(BETA_TIMING) {
        add(BETA_TIMING);
    }
    if asked(BETA_INLINE_TOOLS) || first_party_heavy {
        add(BETA_INLINE_TOOLS);
    }
    if asked(BETA_ADVISOR_TOOL)
        || first_party_heavy
        || has_tool_type(request, |kind, name| {
            kind.starts_with("advisor_") || name.starts_with("advisor_")
        })
    {
        add(BETA_ADVISOR_TOOL);
    }
    if asked(BETA_ADVANCED_TOOL_USE)
        || has_tool_type(request, |kind, name| {
            kind.contains("tool_search") || name.contains("tool_search")
        })
        || heavy
    {
        add(BETA_ADVANCED_TOOL_USE);
    }
    if asked(BETA_MID_CONVERSATION_CLEAR_AT) || has_clear_at(request) {
        add(BETA_MID_CONVERSATION_CLEAR_AT);
    }
    if asked(BETA_DANGEROUS_TOOL_USE) || present(request, "safeguards") {
        add(BETA_DANGEROUS_TOOL_USE);
    }
    if heavy {
        add(BETA_EFFORT);
    }
    if asked(BETA_SERVER_SIDE_FALLBACK) || present(request, "fallbacks") {
        add(BETA_SERVER_SIDE_FALLBACK);
    }
    if asked(BETA_FALLBACK_CREDIT)
        || present(request, "fallback_credit_token")
        || (options.oauth && present(request, "fallbacks"))
    {
        add(BETA_FALLBACK_CREDIT);
    }
    if asked(BETA_STRUCTURED_OUTPUTS) || has_structured_output(request) {
        add(BETA_STRUCTURED_OUTPUTS);
    }
    if asked(BETA_THINKING_BINDING) || thinking_field(request, "block_binding").is_some() {
        add(BETA_THINKING_BINDING);
    }
    if !thinking_disabled && (asked(BETA_THINKING_DISPLAY_UPDATES) || thinking_display(request) == "updates")
    {
        add(BETA_THINKING_DISPLAY_UPDATES);
    }
    if asked(BETA_THINKING_RESUMPTION) {
        add(BETA_THINKING_RESUMPTION);
    }
    if asked(BETA_FAST_MODE) || request.get("speed").is_some_and(|speed| speed == "fast") {
        add(BETA_FAST_MODE);
    }
    if asked(BETA_AFK_MODE) {
        add(BETA_AFK_MODE);
    }
    if options.oauth || asked(BETA_EXTENDED_CACHE_TTL) || has_one_hour_ttl(request) {
        add(BETA_EXTENDED_CACHE_TTL);
    }
    if asked(BETA_PROMPT_CACHING_EVICT) || truthy(request.get("evict_on_complete")) {
        add(BETA_PROMPT_CACHING_EVICT);
    }
    if asked(BETA_CACHE_DIAGNOSIS) || present(request, "diagnostics") {
        add(BETA_CACHE_DIAGNOSIS);
    }
    let mut joined = flags.join(",");
    // Newer clients ship betas this profile does not know yet; forward them.
    for flag in requested {
        if !joined.split(',').any(|known| known == flag) {
            if !joined.is_empty() {
                joined.push(',');
            }
            joined.push_str(flag);
        }
    }
    joined
}

/// The Stainless platform pair the server presents (Go `claudeStainlessArch` / `claudeStainlessOs`).
fn stainless_platform() -> (&'static str, &'static str) {
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let os = if cfg!(target_os = "macos") {
        "MacOS"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else {
        "Linux"
    };
    (arch, os)
}

/// Go `applyClaudeFingerprintHeaders`: the Stainless platform pair on every Claude request and,
/// for a confirmed native Claude Code client, that client's own per-request ids.
pub fn fingerprint_headers(client: &ClientFingerprint, request: &Value) -> Vec<(String, String)> {
    let (arch, os) = stainless_platform();
    let mut headers = vec![
        ("X-Stainless-Arch".to_owned(), arch.to_owned()),
        ("X-Stainless-Os".to_owned(), os.to_owned()),
    ];
    if detect_claude_code_request(client, request).confirmed {
        headers.extend(
            client
                .forwarded
                .iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone())),
        );
    }
    headers
}
