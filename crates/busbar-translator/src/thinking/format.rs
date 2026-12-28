//! Thinking-format resolution and request normalization entry points.
use std::borrow::Cow;

use super::{Intent, ProviderFamily, apply, extract, levels::effort_to_budget};
use busbar_providers::caps::{CODEX_PERSISTENT, Capabilities, get_capabilities_for_model, get_thinking_levels};
use serde_json::{Map, Value, json};

/// Capability formats that never ride an OpenAI wire: an openai/openai-responses target falls
/// back to its native writer instead.
const NATIVE_ONLY_FORMATS: [&str; 5] = [
    "gemini-level",
    "gemini-budget",
    "claude-budget",
    "claude-adaptive",
    "kiro",
];

/// Native thinking format of a target wire when the capability declares none.
fn format_to_native(target: &str) -> Option<&'static str> {
    Some(match target {
        "openai" | "openai-responses" | "openai-response" | "codex" => "openai",
        "claude" => "claude-budget",
        "gemini" | "gemini-cli" | "vertex" | "antigravity" => "gemini-budget",
        "kiro" => "kiro",
        "commandcode" => "commandcode",
        _ => return None,
    })
}

/// Picks the dialect: the wire the request goes out on, then the provider registry, then the
/// model's capability. The wire wins because the registry describes a provider in general while
/// the target describes this request (a /responses endpoint needs the field that API accepts).
pub fn resolve_format(target: &str, provider: &str, capability_format: &str) -> String {
    if target == "commandcode" {
        return "commandcode".into();
    }
    if target == "openai-responses" && !NATIVE_ONLY_FORMATS.contains(&capability_format) {
        return "openai-responses".into();
    }
    if !provider.is_empty() {
        let registered = busbar_providers::registry::thinking_format_for(provider);
        if !registered.is_empty() {
            return registered.into();
        }
    }
    let openai_wire = matches!(target, "openai" | "openai-responses");
    if !capability_format.is_empty()
        && (!openai_wire || !NATIVE_ONLY_FORMATS.contains(&capability_format))
    {
        return capability_format.into();
    }
    format_to_native(target).unwrap_or("openai").into()
}

/// Writer for the dialect [`resolve_format`] picks, ignoring the provider registry.
pub fn resolve_family(target: &str, capability: &str) -> Option<ProviderFamily> {
    ProviderFamily::from_format(&resolve_format(target, "", capability))
}

/// Request-level reasoning intent a `"model(value)"` suffix carries, plus the service tier.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Suffix {
    /// Reasoning intent, when the suffix named one.
    pub intent: Option<Intent>,
    /// `priority` (fast) or `default` (standard) service tier, when named.
    pub tier: Option<String>,
}

/// Splits `"model(a,b)"` into the clean id and its override. The id is stripped whenever the
/// suffix is well formed, even when its value is unknown (the suffix is a request override, not
/// part of the model id). The last `(` wins; the inner text holds no parens; trailing blanks
/// after `)` are allowed.
pub fn parse_suffix(model: &str) -> (String, Option<Suffix>) {
    let trimmed = model.trim_end_matches([' ', '\t']);
    if !trimmed.ends_with(')') {
        return (model.to_owned(), None);
    }
    let Some(open) = trimmed.rfind('(') else {
        return (model.to_owned(), None);
    };
    let inner = &trimmed[open + 1..trimmed.len() - 1];
    if inner.is_empty() || inner.contains(['(', ')']) {
        return (model.to_owned(), None);
    }
    let clean = trimmed[..open].trim().to_owned();
    let mut suffix = Suffix::default();
    for part in inner.split(',') {
        let raw = part.trim().to_ascii_lowercase();
        if raw.is_empty() {
            return (clean, None);
        }
        let tier = match raw.as_str() {
            "fast" | "priority" => Some("priority"),
            "standard" | "default" => Some("default"),
            _ => None,
        };
        if let Some(tier) = tier {
            if suffix.tier.is_some() {
                return (clean, None);
            }
            suffix.tier = Some(tier.into());
            continue;
        }
        if suffix.intent.is_some() {
            return (clean, None);
        }
        suffix.intent = Some(match raw.as_str() {
            "none" | "off" => Intent::None,
            "auto" => Intent::Auto,
            "ultra" | CODEX_PERSISTENT => Intent::Level(raw),
            digits if digits.bytes().all(|b| b.is_ascii_digit()) => match digits.parse() {
                Ok(budget) => Intent::Budget(budget),
                Err(_) => return (clean, None),
            },
            level if effort_to_budget(level).is_some() => Intent::Level(level.into()),
            _ => return (clean, None),
        });
    }
    (clean, Some(suffix))
}

/// The intent of a suffix, unless it asks for a persistent turn and the model has none: the
/// request's own reasoning fields count then.
pub fn suffix_intent_for(intent: Option<Intent>, provider: &str, model: &str) -> Option<Intent> {
    intent.filter(|intent| {
        !matches!(intent, Intent::Level(level) if level == CODEX_PERSISTENT)
            || get_thinking_levels(provider, model).contains(&CODEX_PERSISTENT)
    })
}

/// The model id without any `(value)` suffix.
pub fn strip_suffix(model: &str) -> String {
    parse_suffix(model).0
}

const STRIP_KEYS: [&str; 7] = [
    "thinking",
    "reasoning_effort",
    "reasoning",
    "thinkingConfig",
    "enable_thinking",
    "thinking_budget",
    "output_config",
];

/// Remove every recognized thinking dialect field from a JSON request body; reports whether
/// anything was removed.
pub fn strip(body: &mut Value) -> bool {
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for key in STRIP_KEYS {
        changed |= object.remove(key).is_some();
    }
    if let Some(config) = object
        .get_mut("generationConfig")
        .and_then(Value::as_object_mut)
    {
        changed |= config.remove("thinkingConfig").is_some();
    }
    if let Some(config) = object
        .get_mut("request")
        .and_then(|r| r.get_mut("generationConfig"))
        .and_then(Value::as_object_mut)
    {
        changed |= config.remove("thinkingConfig").is_some();
    }
    if let Some(params) = object.get_mut("params").and_then(Value::as_object_mut) {
        changed |= params.remove("thinking").is_some();
        changed |= params.remove("reasoning_effort").is_some();
    }
    changed
}

/// True when a JSON request carries any reasoning dialect field (the pass has work to do).
pub fn carries_thinking(body: &Value) -> bool {
    body.as_object().is_some_and(dialect_key_present)
}

/// True when the body still carries a reasoning dialect field.
fn dialect_key_present(object: &Map<String, Value>) -> bool {
    STRIP_KEYS.iter().any(|k| object.contains_key(*k))
        || object
            .get("generationConfig")
            .is_some_and(|g| g.get("thinkingConfig").is_some())
        || object
            .get("request")
            .and_then(|r| r.get("generationConfig"))
            .is_some_and(|g| g.get("thinkingConfig").is_some())
        || object
            .get("params")
            .is_some_and(|p| p.get("reasoning_effort").is_some() || p.get("thinking").is_some())
}

fn insert_hints(object: &mut Map<String, Value>, caps: &Capabilities, levels: &[&str]) {
    object.insert(
        "thinking_can_disable".into(),
        json!(caps.can_disable_thinking()),
    );
    object.insert("thinking_levels".into(), json!(levels));
    if caps.max_output > 0 {
        object.insert("thinking_max_output".into(), json!(caps.max_output));
    }
    if let Some(range) = caps.thinking_range {
        object.insert("thinking_range".into(), json!([range.min, range.max]));
    }
    object.insert(
        "thinking_effort_supported".into(),
        json!(caps.thinking_effort_supported),
    );
}

/// Normalises thinking for the resolved target format: strips a model suffix, strips the fields
/// of a model that cannot reason, otherwise captures the intent (override, then suffix, then
/// body), strips every dialect and writes exactly the one the target understands. Returns
/// whether the body changed, so a caller that owns the bytes can pass the client's through.
pub fn apply_for_model(
    body: &mut Value,
    target: &str,
    provider: &str,
    model: &str,
    override_intent: Option<&Intent>,
) -> bool {
    apply_for_model_with(body, target, provider, model, override_intent, "", None)
}

/// [`apply_for_model`] with the display the client asked for (used when the body carries no
/// `thinking.display` of its own) and an optional writer that replaces the one the target
/// resolves, for a body that is translated to another wire after this pass.
pub fn apply_for_model_with(
    body: &mut Value,
    target: &str,
    provider: &str,
    model: &str,
    override_intent: Option<&Intent>,
    display_hint: &str,
    family_override: Option<ProviderFamily>,
) -> bool {
    if body.as_object().is_none_or(Map::is_empty) {
        return false;
    }
    let (clean, suffix) = parse_suffix(model);
    let mut changed = false;
    // The suffix is a request override, not the model id: strip it from the body whenever present.
    if let Some(current) = body
        .get("model")
        .and_then(Value::as_str)
        .filter(|m| !m.is_empty())
    {
        let stripped = strip_suffix(current);
        if stripped != current {
            body["model"] = json!(stripped);
            changed = true;
        }
    }
    let caps = get_capabilities_for_model(provider, &clean);
    if !caps.reasoning {
        return changed || strip(body);
    }
    // A tier-only suffix names no reasoning intent, so it falls through to the body's own.
    let Some(intent) = override_intent
        .cloned()
        .or_else(|| suffix_intent_for(suffix.and_then(|s| s.intent), provider, &clean))
        .or_else(|| extract(body))
    else {
        return changed;
    };
    let family = match family_override {
        Some(family) => family,
        None => {
            let format = resolve_format(target, provider, &caps.thinking_format);
            let Some(family) = ProviderFamily::from_format(&format) else {
                return changed;
            };
            family
        }
    };
    let mut display = body
        .pointer("/thinking/display")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if display.is_empty() {
        display = display_hint.to_owned();
    }
    let stripped = strip(body);
    let levels = get_thinking_levels(provider, &clean);
    if let Some(object) = body.as_object_mut() {
        insert_hints(object, &caps, &levels);
        object.insert("thinking_provider".into(), json!(provider));
        object.insert("thinking_model".into(), json!(clean));
        if !display.is_empty() {
            object.insert("thinking_display".into(), json!(display));
        }
    }
    apply(body, family, &intent);
    changed || stripped || body.as_object().is_some_and(dialect_key_present)
}

/// [`apply_for_model`] over raw bytes. A body that asks for nothing (no override, no suffix, no
/// thinking key) is returned untouched without being decoded, and so is one the pass leaves
/// unchanged, so the client's own bytes reach the upstream. Undecodable bodies come back as-is.
pub fn apply_json<'a>(
    body: &'a [u8],
    target: &str,
    provider: &str,
    model: &str,
    override_intent: Option<&Intent>,
) -> Cow<'a, [u8]> {
    if override_intent.is_none()
        && !model.contains('(')
        && !body_mentions_thinking(body)
        && !body_model_has_suffix(body)
    {
        return Cow::Borrowed(body);
    }
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return Cow::Borrowed(body);
    };
    if !value.is_object() || !apply_for_model(&mut value, target, provider, model, override_intent)
    {
        return Cow::Borrowed(body);
    }
    match serde_json::to_vec(&value) {
        Ok(out) => Cow::Owned(out),
        Err(_) => Cow::Borrowed(body),
    }
}

const SNAPSHOT_KEYS: [&[u8]; 4] = [
    b"\"thinking",
    b"\"reasoning",
    b"\"output_config",
    b"\"enable_thinking",
];

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn skip_space(raw: &[u8], mut i: usize, colon_too: bool) -> usize {
    while i < raw.len()
        && (matches!(raw[i], b' ' | b'\t' | b'\n' | b'\r') || (colon_too && raw[i] == b':'))
    {
        i += 1;
    }
    i
}

/// True when raw JSON carries a thinking *key* (not just the word in a message). Linear, no copy.
pub fn body_mentions_thinking(raw: &[u8]) -> bool {
    for key in SNAPSHOT_KEYS {
        let mut offset = 0;
        while offset < raw.len() {
            let Some(rel) = find(&raw[offset..], key) else {
                break;
            };
            let after = offset + rel + key.len();
            let Some(end) = raw[after..].iter().position(|b| *b == b'"') else {
                break;
            };
            offset = after + end + 1;
            let next = skip_space(raw, offset, false);
            if raw.get(next) == Some(&b':') {
                return true;
            }
        }
    }
    false
}

/// True when the body's own `model` / `modelId` / `model_id` value carries a `(...)` suffix.
pub fn body_model_has_suffix(body: &[u8]) -> bool {
    for key in [&b"\"model\""[..], b"\"modelId\"", b"\"model_id\""] {
        let mut offset = 0;
        while offset < body.len() {
            let Some(rel) = find(&body[offset..], key) else {
                break;
            };
            let after = offset + rel + key.len();
            let start = skip_space(body, after, true);
            if body.get(start) != Some(&b'"') {
                offset = start;
                continue;
            }
            let Some(end) = body[start + 1..].iter().position(|b| *b == b'"') else {
                break;
            };
            let value = &body[start + 1..start + 1 + end];
            offset = start + 1 + end + 1;
            let trimmed = value.trim_ascii_end();
            if value.contains(&b'(') && trimmed.last() == Some(&b')') {
                return true;
            }
        }
    }
    false
}

/// Intent a request body's own `"model"` suffix carries, if any.
pub fn model_suffix_intent(body: &[u8]) -> Option<Suffix> {
    let key = b"\"model\"";
    let mut offset = 0;
    while offset < body.len() {
        let rel = find(&body[offset..], key)?;
        let after = offset + rel + key.len();
        offset = after;
        let start = skip_space(body, after, true);
        if body.get(start) != Some(&b'"') {
            continue;
        }
        let end = body[start + 1..].iter().position(|b| *b == b'"')?;
        let model = std::str::from_utf8(&body[start + 1..start + 1 + end]).ok()?;
        return parse_suffix(model).1;
    }
    None
}

/// Drops the request-scoped `thinking` block unless the conversation ends on a user, tool or
/// function turn (which continue the conversation). Request-level dialects such as
/// `reasoning_effort` survive. Reports whether the block was dropped.
pub fn normalize_thinking_config(body: &mut Value) -> bool {
    let last_continues = body
        .get("messages")
        .and_then(Value::as_array)
        .or_else(|| body.get("contents").and_then(Value::as_array))
        .and_then(|turns| turns.last())
        .is_none_or(|last| {
            last.as_object().is_none_or(|turn| {
                matches!(
                    turn.get("role").and_then(Value::as_str),
                    Some("user" | "tool" | "function")
                )
            })
        });
    if last_continues {
        return false;
    }
    body.as_object_mut()
        .is_some_and(|object| object.remove("thinking").is_some())
}

fn is_disable_effort(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "none" | "off")
}

/// Rewrites an explicit reasoning disable to `minimal` for a model that forbids disabling, in the
/// Chat (`reasoning_effort`), Responses (`reasoning.effort` / `reasoning.enabled`) and Claude
/// (`thinking.type: "disabled"`) dialects. Returns whether anything changed.
pub fn clamp_disable_to_minimal(body: &mut Value, can_disable: bool) -> bool {
    if can_disable {
        return false;
    }
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some(effort) = object.get_mut("reasoning_effort")
        && effort.as_str().is_some_and(is_disable_effort)
    {
        *effort = json!("minimal");
        changed = true;
    }
    if let Some(reasoning) = object.get_mut("reasoning").and_then(Value::as_object_mut) {
        if reasoning
            .get("effort")
            .and_then(Value::as_str)
            .is_some_and(is_disable_effort)
        {
            reasoning.insert("effort".into(), json!("minimal"));
            changed = true;
        }
        if reasoning.get("enabled").and_then(Value::as_bool) == Some(false) {
            // The effort now carries the intent, so the flag goes.
            reasoning.remove("enabled");
            reasoning.insert("effort".into(), json!("minimal"));
            changed = true;
        }
    }
    if let Some(thinking) = object.get_mut("thinking").and_then(Value::as_object_mut)
        && thinking.get("type").and_then(Value::as_str) == Some("disabled")
    {
        thinking.insert("type".into(), json!("enabled"));
        thinking.insert("budget_tokens".into(), json!(1024));
        changed = true;
    }
    changed
}

/// Request intent plus the thought-summary display the client asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Captured {
    pub intent: Intent,
    /// `"summarized"`, or empty when the client asked for no summary.
    pub display: &'static str,
}

/// The display an OpenAI-shaped body asks for: `reasoning.summary` (other than `none`) or any
/// `reasoning_effort`.
pub fn openai_thinking_display(body: &Value) -> &'static str {
    if let Some(reasoning) = body.get("reasoning").and_then(Value::as_object) {
        return match reasoning.get("summary").and_then(Value::as_str) {
            Some(summary) if !summary.is_empty() && summary != "none" => "summarized",
            _ => "",
        };
    }
    match body.get("reasoning_effort").and_then(Value::as_str) {
        Some(effort) if !effort.is_empty() => "summarized",
        _ => "",
    }
}

/// [`extract`] plus the display ask; a disable carries no display.
pub fn capture_thinking(body: &Value) -> Option<Captured> {
    let intent = extract(body)?;
    let display = if matches!(intent, Intent::None) {
        ""
    } else {
        openai_thinking_display(body)
    };
    Some(Captured { intent, display })
}

/// Normalize request thinking in place from explicit capability facts; explicit intent takes
/// precedence over suffix and body values.
pub fn apply_request(
    body: &mut Value,
    target: &str,
    capability: &str,
    override_intent: Option<&Intent>,
) -> bool {
    if !body.is_object() {
        return false;
    }
    let suffix = body
        .get("model")
        .and_then(Value::as_str)
        .and_then(|m| parse_suffix(m).1)
        .and_then(|s| s.intent);
    let display = body
        .get("thinking")
        .and_then(|value| value.get("display"))
        .cloned();
    let mut changed = false;
    if let Some(model) = body.get("model").and_then(Value::as_str) {
        let clean = strip_suffix(model);
        if clean != model {
            body["model"] = json!(clean);
            changed = true;
        }
    }
    let Some(intent) = override_intent
        .cloned()
        .or(suffix)
        .or_else(|| extract(body))
    else {
        return changed;
    };
    let Some(family) = resolve_family(target, capability) else {
        return changed;
    };
    if body.get("can_reason").and_then(Value::as_bool) == Some(false) {
        return changed || strip(body);
    }
    let _ = strip(body);
    if let (Some(display), Some(object)) = (
        display.as_ref().and_then(Value::as_str),
        body.as_object_mut(),
    ) {
        object.insert("thinking_display".into(), json!(display));
    }
    apply(body, family, &intent);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_model_suffix(model: &str) -> Option<Intent> {
        parse_suffix(model).1.and_then(|suffix| suffix.intent)
    }
    #[test]
    fn suffix_levels_budget_and_tier_parse() {
        assert_eq!(
            parse_model_suffix("model(high)"),
            Some(Intent::Level("high".into()))
        );
        assert_eq!(
            parse_model_suffix("model(8192)"),
            Some(Intent::Budget(8192))
        );
        assert_eq!(parse_model_suffix("model(fast)"), None);
        assert_eq!(strip_suffix("model(high)  "), "model");
    }
    #[test]
    fn family_resolution_prefers_responses_wire() {
        assert_eq!(
            resolve_family("openai-responses", "openai"),
            Some(ProviderFamily::OpenAiResponses)
        );
        assert_eq!(
            resolve_family("openai", "claude-budget"),
            Some(ProviderFamily::OpenAi)
        );
        assert_eq!(
            resolve_family("claude", "claude-budget"),
            Some(ProviderFamily::ClaudeBudget)
        );
    }
    #[test]
    fn strips_dialects_and_applies_body_effort() {
        let mut body = json!({"model":"gpt-5(high)","reasoning_effort":"high","params":{"thinking":{"type":"enabled"}},"messages":[]});
        assert!(apply_request(&mut body, "openai", "openai", None));
        assert_eq!(body["model"], "gpt-5");
        assert_eq!(body["reasoning_effort"], "high");
        assert!(body["params"].get("thinking").is_none());
    }
    #[test]
    fn body_without_intent_is_unchanged_and_explicit_override_wins() {
        let mut body = json!({"model":"m","messages":[{"role":"user"}]});
        let before = body.clone();
        assert!(!apply_request(&mut body, "openai", "openai", None));
        assert_eq!(body, before);
        let mut body = json!({"model":"m","reasoning_effort":"low"});
        assert!(apply_request(
            &mut body,
            "openai",
            "openai",
            Some(&Intent::Level("high".into()))
        ));
        assert_eq!(body["reasoning_effort"], "high");
    }
    #[test]
    fn display_and_can_reason_guards_match_request_contract() {
        let mut body = json!({"model":"claude-opus","thinking":{"type":"adaptive","display":"summarized"},"reasoning_effort":"high"});
        assert!(apply_request(&mut body, "claude", "claude-adaptive", None));
        assert_eq!(body["thinking"]["display"], "summarized");
        let mut blocked = json!({"model":"m","reasoning_effort":"high","can_reason":false});
        assert!(apply_request(&mut blocked, "openai", "openai", None));
        assert!(blocked.get("reasoning_effort").is_none());
    }

    #[test]
    fn suffix_cases_preserve_or_remove_model_and_apply_precedence() {
        for (model, clean, expected) in [
            ("m", "m", None),
            ("model(high)", "model", Some(Intent::Level("high".into()))),
            ("model(ultra)", "model", Some(Intent::Level("ultra".into()))),
            ("model(8192)", "model", Some(Intent::Budget(8192))),
            ("model(none)", "model", Some(Intent::None)),
            ("model(off)", "model", Some(Intent::None)),
            ("model(auto)", "model", Some(Intent::Auto)),
            ("model(bogus)", "model", None),
            ("model()", "model()", None),
            ("model(a(b))", "model(a(b))", None),
            ("a(b) (high)", "a(b)", Some(Intent::Level("high".into()))),
            ("model(high)  ", "model", Some(Intent::Level("high".into()))),
            (
                "ns/model(low)",
                "ns/model",
                Some(Intent::Level("low".into())),
            ),
            ("model(99999999999999999999)", "model", None),
        ] {
            assert_eq!(strip_suffix(model), clean, "{model}");
            assert_eq!(parse_model_suffix(model), expected, "{model}");
        }
        let mut suffix_wins = json!({"model":"gpt-5(low)","reasoning_effort":"high"});
        assert!(apply_request(&mut suffix_wins, "openai", "openai", None));
        assert_eq!(suffix_wins["model"], "gpt-5");
        assert_eq!(suffix_wins["reasoning_effort"], "low");
    }
}
