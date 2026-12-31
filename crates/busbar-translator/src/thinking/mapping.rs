//! Request-body writers for provider-native reasoning dialects.
use super::{
    Intent,
    gemini::{ensure_output_floor, gemini_config_for, set_gemini_thinking},
    levels::{self, to_budget, to_level},
    writers::{level_for, normalize_display, openai_level_for},
};
use busbar_providers::caps::CODEX_PERSISTENT;
use serde_json::{Map, Value, json};

/// Provider wire dialect used for reasoning controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderFamily {
    OpenAi,
    OpenAiResponses,
    ClaudeAdaptive,
    ClaudeBudget,
    GeminiLevel,
    GeminiBudget,
    Zai,
    Qwen,
    Deepseek,
    Kimi,
    MiniMax,
    Hunyuan,
    Step,
    TokenRouter,
    Kiro,
    CommandCode,
}

impl ProviderFamily {
    /// Writer for a thinking-format name, or `None` when the format has no writer.
    pub fn from_format(format: &str) -> Option<Self> {
        Some(match format {
            "openai" => Self::OpenAi,
            "openai-responses" => Self::OpenAiResponses,
            "claude-adaptive" => Self::ClaudeAdaptive,
            "claude-budget" => Self::ClaudeBudget,
            "gemini-level" => Self::GeminiLevel,
            "gemini-budget" => Self::GeminiBudget,
            "zai" => Self::Zai,
            "qwen" => Self::Qwen,
            "deepseek" => Self::Deepseek,
            "kimi" => Self::Kimi,
            "minimax" => Self::MiniMax,
            "hunyuan" => Self::Hunyuan,
            "step" => Self::Step,
            "tokenrouter" => Self::TokenRouter,
            "kiro" => Self::Kiro,
            "commandcode" => Self::CommandCode,
            _ => return None,
        })
    }
}

const HEADROOM: i64 = 1024;
const CLAUDE_MIN_BUDGET: i64 = 1024;
const KIRO_BUDGET_DEFAULT: i64 = 16000;
const KIRO_BUDGET_MAX: i64 = 32000;

/// Body keys through which the caller hands model facts to [`apply`]. They never reach the wire:
/// `apply` removes them before returning.
pub(super) const HINT_KEYS: [&str; 8] = [
    "thinking_can_disable",
    "thinking_levels",
    "thinking_max_output",
    "thinking_effort_supported",
    "thinking_provider",
    "thinking_range",
    "thinking_display",
    "thinking_model",
];

struct Ctx {
    can_disable: bool,
    supported: Vec<String>,
    max_output: Option<i64>,
    range: Option<(i64, i64)>,
    effort_supported: bool,
    provider: String,
    display: String,
    model: String,
}

impl Ctx {
    fn read(object: &Map<String, Value>) -> Self {
        let text = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Self {
            can_disable: object
                .get("thinking_can_disable")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            supported: object
                .get("thinking_levels")
                .and_then(Value::as_array)
                .map(|levels| {
                    levels
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            max_output: object
                .get("thinking_max_output")
                .and_then(Value::as_i64)
                .filter(|n| *n > 0),
            range: object
                .get("thinking_range")
                .and_then(Value::as_array)
                .and_then(|r| Some((r.first()?.as_i64()?, r.get(1)?.as_i64()?))),
            effort_supported: object
                .get("thinking_effort_supported")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            provider: text("thinking_provider"),
            display: text("thinking_display"),
            model: if object.contains_key("thinking_model") {
                text("thinking_model")
            } else {
                text("model")
            },
        }
    }
}

/// Write `intent` using the selected provider dialect. Model facts (disable support, level set,
/// output limit, budget range, provider, display) are read from the `thinking_*` hint keys of the
/// body, which are removed before returning. A disable on a model that cannot disable clamps to
/// `minimal` first.
pub fn apply(body: &mut Value, family: ProviderFamily, intent: &Intent) {
    let Some(object) = body.as_object_mut() else {
        return;
    };
    let ctx = Ctx::read(object);
    for key in HINT_KEYS {
        object.remove(key);
    }
    let none = matches!(intent, Intent::None);
    let clamped;
    let eff = if none && !ctx.can_disable {
        clamped = Intent::Level("minimal".into());
        &clamped
    } else {
        intent
    };
    // Writers disable only when the model can; otherwise `eff` already carries the clamp.
    let off = none && ctx.can_disable;
    let level = to_level(Some(eff));
    match family {
        ProviderFamily::OpenAi => {
            if off {
                object.insert("reasoning_effort".into(), json!("none"));
                return;
            }
            if !level.is_empty() {
                object.insert(
                    "reasoning_effort".into(),
                    json!(openai_level_for(&level, &ctx.supported)),
                );
            }
            // As in Busbar 1: without a limit of the client the answer may be as long as the model allows.
            if !limit_sent(object) {
                return;
            }
            ensure_floor(
                object,
                levels::budget_for_level(&level) + HEADROOM,
                ctx.max_output,
                &["max_tokens", "max_completion_tokens"],
                "max_tokens",
            );
        }
        ProviderFamily::OpenAiResponses => {
            if off {
                object.remove("reasoning");
                object.remove("reasoning_effort");
                return;
            }
            if !level.is_empty() {
                let mut reasoning = match object.remove("reasoning") {
                    Some(Value::Object(map)) => map,
                    _ => Map::new(),
                };
                reasoning.insert(
                    "effort".into(),
                    json!(openai_level_for(&level, &ctx.supported)),
                );
                reasoning.entry("summary").or_insert(json!("auto"));
                object.insert("reasoning".into(), Value::Object(reasoning));
            }
            object.remove("reasoning_effort");
            // As in Busbar 1: without a limit of the client the answer may be as long as the model allows.
            if !limit_sent(object) {
                return;
            }
            ensure_floor(
                object,
                levels::budget_for_level(&level) + HEADROOM,
                ctx.max_output,
                &["max_output_tokens", "max_tokens"],
                "max_output_tokens",
            );
        }
        ProviderFamily::ClaudeAdaptive => write_claude_adaptive(object, &ctx, off, &level),
        ProviderFamily::ClaudeBudget => write_claude_budget(object, &ctx, off, eff),
        ProviderFamily::GeminiLevel | ProviderFamily::GeminiBudget => {
            let format = if family == ProviderFamily::GeminiLevel {
                "gemini-level"
            } else {
                "gemini-budget"
            };
            let (config, floor) = gemini_config_for(
                Some(eff),
                format,
                ctx.can_disable,
                ctx.range,
                None,
                &ctx.supported,
            );
            if let Some(config) = config {
                let mut holder = Value::Object(std::mem::take(object));
                set_gemini_thinking(&mut holder, config);
                if floor > 0 {
                    ensure_output_floor(&mut holder, floor, ctx.max_output);
                }
                if let Value::Object(map) = holder {
                    *object = map;
                }
            }
        }
        ProviderFamily::Zai => {
            if off {
                object.insert("enable_thinking".into(), json!(false));
                object.remove("thinking");
                return;
            }
            object.insert("thinking".into(), json!({"type":"enabled"}));
            // reasoning_effort is read only from GLM-5.2 onward.
            if !ctx.effort_supported {
                return;
            }
            let effort = match level.as_str() {
                "low" | "minimal" => "low",
                "medium" | "high" => "high",
                _ => "max",
            };
            object.insert("reasoning_effort".into(), json!(effort));
        }
        ProviderFamily::Qwen => {
            if off {
                object.insert("enable_thinking".into(), json!(false));
                return;
            }
            object.insert("enable_thinking".into(), json!(true));
            if let Some(budget) = to_budget(Some(eff), ctx.range).filter(|b| *b > 0) {
                object.insert("thinking_budget".into(), json!(budget));
            }
        }
        ProviderFamily::Deepseek => {
            if off {
                object.insert("thinking".into(), json!({"type":"disabled"}));
                return;
            }
            let mut thinking = json!({"type":"enabled"});
            if ctx.provider.starts_with("openai-compatible-")
                && let Intent::Budget(budget) = eff
                && *budget > 0
            {
                thinking["budget_tokens"] = json!(budget);
            }
            object.insert("thinking".into(), thinking);
            let mut wanted = if matches!(level.as_str(), "xhigh" | "max") {
                "max"
            } else {
                "high"
            };
            // Some backends 400 on "max": clamp when the level set excludes it.
            if wanted == "max"
                && !ctx.supported.is_empty()
                && !ctx.supported.iter().any(|l| l == "max")
            {
                wanted = "high";
            }
            object.insert("reasoning_effort".into(), json!(wanted));
        }
        ProviderFamily::Kimi => {
            if off {
                object.insert("thinking".into(), json!({"type":"disabled"}));
                return;
            }
            let effort = levels::to_kimi_reasoning_effort(Some(eff));
            if !effort.is_empty() {
                object.insert("reasoning_effort".into(), json!(effort));
            }
        }
        ProviderFamily::MiniMax => {
            object.insert(
                "thinking".into(),
                json!({"type":if off {"disabled"} else {"adaptive"}}),
            );
        }
        ProviderFamily::Hunyuan => {
            if off {
                object.insert("thinking".into(), json!({"type":"disabled"}));
                return;
            }
            match to_budget(Some(eff), ctx.range) {
                Some(-1) => {
                    object.insert("thinking".into(), json!({"type":"enabled"}));
                }
                budget => {
                    let budget = budget.filter(|b| *b > 0).unwrap_or(8192);
                    object.insert(
                        "thinking".into(),
                        json!({"type":"enabled","budget_tokens":budget}),
                    );
                }
            }
        }
        // Step models mandate reasoning, so a disable omits the field.
        ProviderFamily::Step => {
            if off || level.is_empty() {
                return;
            }
            let level = level_for(&level, &ctx.supported);
            let level = if matches!(level.as_str(), "xhigh" | "max") {
                "high".to_owned()
            } else {
                level
            };
            object.insert("reasoning_effort".into(), json!(level));
        }
        // TokenRouter's enum is low/medium/high/xhigh/max, so "none" and "auto" are omitted.
        ProviderFamily::TokenRouter => {
            if off || matches!(eff, Intent::Auto) || level.is_empty() {
                return;
            }
            let level = if levels::known_effort(&level) {
                level.trim().to_ascii_lowercase()
            } else {
                "medium".into()
            };
            let level = if level == "minimal" {
                "low".into()
            } else {
                level
            };
            object.insert("reasoning_effort".into(), json!(level));
        }
        // Kiro reads a concrete budget from additionalModelRequestFields; models whose effort
        // path is not "output_config" (GPT-5.6, 4.5 and older) get nothing injected.
        ProviderFamily::Kiro => {
            if none || busbar_providers::caps::kiro_effort_path(&ctx.model) != "output_config" {
                return;
            }
            let Some(mut budget) = to_budget(Some(eff), None) else {
                return;
            };
            if budget <= 0 {
                budget = KIRO_BUDGET_DEFAULT;
            }
            budget = budget.min(KIRO_BUDGET_MAX);
            object.insert(
                "additionalModelRequestFields".into(),
                json!({"thinking":{"type":"enabled","budget_tokens":budget}}),
            );
        }
        ProviderFamily::CommandCode => {
            if let Some(params) = object.get_mut("params").and_then(Value::as_object_mut) {
                if off {
                    params.remove("reasoning_effort");
                } else if !level.is_empty() {
                    params.insert(
                        "reasoning_effort".into(),
                        json!(level_for(&level, &ctx.supported)),
                    );
                }
            } else if !off && !level.is_empty() {
                object.insert(
                    "reasoning_effort".into(),
                    json!(level_for(&level, &ctx.supported)),
                );
            }
        }
    }
}

/// Raises each output-budget spelling the client sent to `min(floor, max_output)`; with none
/// sent, writes `fallback`.
fn ensure_floor(
    object: &mut Map<String, Value>,
    floor: i64,
    max_output: Option<i64>,
    fields: &[&str],
    fallback: &str,
) {
    if floor <= 0 {
        return;
    }
    let limit = max_output.map_or(floor, |max| floor.min(max));
    let mut sent = false;
    for field in fields {
        if let Some(current) = object.get(*field).and_then(number) {
            sent = true;
            if current < limit {
                object.insert((*field).into(), json!(limit));
            }
        }
    }
    if !sent {
        object.insert(fallback.into(), json!(limit));
    }
}

fn number(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| {
            value
                .as_f64()
                .filter(|n| n.is_finite() && *n <= (1_i64 << 30) as f64)
                .map(|n| n as i64)
        })
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn with_display(mut thinking: Value, display: &str) -> Value {
    if !display.is_empty() {
        thinking["display"] = json!(normalize_display(display));
    }
    thinking
}

const CLAUDE_OUTPUT_FIELDS: [&str; 3] =
    ["max_tokens", "max_completion_tokens", "max_output_tokens"];

fn limit_sent(object: &Map<String, Value>) -> bool {
    CLAUDE_OUTPUT_FIELDS
        .iter()
        .any(|field| object.get(*field).and_then(number).is_some_and(|limit| limit > 0))
}

/// Whether a request in Claude's format goes on to a model on OpenAI's format, which needs no limit
/// when the client set none.
fn limit_stays_open(object: &Map<String, Value>, ctx: &Ctx) -> bool {
    let model = ctx.model.to_ascii_lowercase();
    let name = model.rsplit('/').next().unwrap_or_default();
    !limit_sent(object)
        && !name.contains("claude")
        && (["gpt", "codex"].iter().any(|family| name.contains(family))
            || ["o1", "o3", "o4"].iter().any(|family| name.starts_with(family))
            || ["commandcode", "cmc"].iter().any(|id| ctx.provider.starts_with(id)))
}

/// The default answer limit, when the client set none.
fn default_claude_limit(object: &Map<String, Value>, ctx: &Ctx) -> Option<i64> {
    (!limit_sent(object)).then(|| {
        busbar_providers::caps::default_claude_max_tokens(&ctx.provider, &ctx.model).into()
    })
}

fn write_claude_adaptive(object: &mut Map<String, Value>, ctx: &Ctx, off: bool, level: &str) {
    if off {
        object.insert("thinking".into(), json!({"type":"disabled"}));
        return;
    }
    // Models that can disable need the explicit adaptive switch. Permanently adaptive ones
    // accept effort directly; Claude ones still get the switch when a display was requested
    // (it defaults to "omitted" there). A thinking-off request (clamped to minimal) asks for none.
    if ctx.can_disable {
        object.insert(
            "thinking".into(),
            with_display(json!({"type":"adaptive"}), &ctx.display),
        );
    } else if !ctx.display.is_empty()
        && level != "minimal"
        && ctx.model.to_ascii_lowercase().contains("claude")
    {
        object.insert(
            "thinking".into(),
            json!({"type":"adaptive","display":normalize_display(&ctx.display)}),
        );
    } else {
        object.remove("thinking");
    }
    let effort = match level {
        "minimal" => "low".to_owned(),
        "auto" => "high".to_owned(),
        other => level_for(other, &ctx.supported),
    };
    object.insert("output_config".into(), json!({"effort":effort}));
    if let Some(limit) = default_claude_limit(object, ctx) {
        object.insert("max_tokens".into(), json!(limit));
        return;
    }
    // Reasoning runs inside max_tokens; a small client budget is eaten whole on a model that
    // cannot disable, so guarantee a level-sized output floor.
    ensure_floor(
        object,
        levels::budget_for_level(&effort) + HEADROOM,
        ctx.max_output,
        &CLAUDE_OUTPUT_FIELDS,
        "max_tokens",
    );
}

fn write_claude_budget(object: &mut Map<String, Value>, ctx: &Ctx, off: bool, eff: &Intent) {
    if off {
        object.insert("thinking".into(), json!({"type":"disabled"}));
        return;
    }
    // No budget stands for a persistent turn; the request translators read the effort instead.
    if matches!(eff, Intent::Level(level) if level == CODEX_PERSISTENT) {
        object.insert("output_config".into(), json!({"effort": CODEX_PERSISTENT}));
        return;
    }
    let budget = to_budget(Some(eff), ctx.range);
    if budget == Some(-1) {
        object.insert(
            "thinking".into(),
            with_display(json!({"type":"enabled"}), &ctx.display),
        );
        return;
    }
    // The Messages API rejects budgets below 1024, and the none->minimal clamp feeds 512 here.
    let mut budget = budget
        .filter(|b| *b > 0)
        .unwrap_or(8192)
        .max(CLAUDE_MIN_BUDGET);
    // A Claude client's request to a model on OpenAI's format takes this form on the way.
    if limit_stays_open(object, ctx) {
        object.insert("thinking".into(), json!({"type":"enabled","budget_tokens":budget}));
        return;
    }
    // The budget must stay below the limit, and the limit within what the model takes.
    if let Some(limit) = default_claude_limit(object, ctx) {
        let limit = limit.max((budget + HEADROOM).min(ctx.max_output.unwrap_or(limit)));
        budget = budget.min(limit - HEADROOM);
        object.insert("max_tokens".into(), json!(limit));
    }
    object.insert(
        "thinking".into(),
        with_display(
            json!({"type":"enabled","budget_tokens":budget}),
            &ctx.display,
        ),
    );
    ensure_floor(
        object,
        budget + HEADROOM,
        ctx.max_output,
        &CLAUDE_OUTPUT_FIELDS,
        "max_tokens",
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_families_write_expected_dialects() {
        let intent = Intent::Level("high".into());
        let cases = [
            (ProviderFamily::OpenAi, "reasoning_effort"),
            (ProviderFamily::OpenAiResponses, "reasoning"),
            (ProviderFamily::ClaudeAdaptive, "thinking"),
            (ProviderFamily::ClaudeBudget, "thinking"),
            (ProviderFamily::GeminiLevel, "generationConfig"),
            (ProviderFamily::GeminiBudget, "generationConfig"),
            (ProviderFamily::Zai, "thinking"),
            (ProviderFamily::Qwen, "enable_thinking"),
            (ProviderFamily::Deepseek, "reasoning_effort"),
            (ProviderFamily::Kimi, "reasoning_effort"),
            (ProviderFamily::MiniMax, "thinking"),
            (ProviderFamily::Hunyuan, "thinking"),
            (ProviderFamily::Step, "reasoning_effort"),
            (ProviderFamily::TokenRouter, "reasoning_effort"),
            (ProviderFamily::Kiro, "additionalModelRequestFields"),
            (ProviderFamily::CommandCode, "reasoning_effort"),
        ];
        for (family, key) in cases {
            let mut body = json!({"model":"claude-opus-5"});
            apply(&mut body, family, &intent);
            assert!(body.get(key).is_some(), "{family:?} did not write {key}");
        }
    }

    #[test]
    fn provider_dialect_outputs_match_go_examples() {
        let mut body = json!({"thinking_levels":["none","minimal","low","medium","high","xhigh"],"reasoning_effort":"max"});
        apply(
            &mut body,
            ProviderFamily::OpenAi,
            &Intent::Level("max".into()),
        );
        assert_eq!(body["reasoning_effort"], "xhigh");
        let mut body = json!({});
        apply(
            &mut body,
            ProviderFamily::OpenAiResponses,
            &Intent::Level("high".into()),
        );
        assert_eq!(body["reasoning"]["effort"], "high");
        assert_eq!(body["reasoning"]["summary"], "auto");
        assert!(body.get("reasoning_effort").is_none());
        let mut body = json!({});
        apply(
            &mut body,
            ProviderFamily::ClaudeBudget,
            &Intent::Level("minimal".into()),
        );
        assert_eq!(body["thinking"]["type"], "enabled");
        assert_eq!(body["thinking"]["budget_tokens"], 1024);
        let mut body = json!({"thinking_levels":["low","medium","high"]});
        apply(&mut body, ProviderFamily::GeminiLevel, &Intent::None);
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "low"
        );
        let mut body = json!({});
        apply(
            &mut body,
            ProviderFamily::Step,
            &Intent::Level("max".into()),
        );
        assert_eq!(body["reasoning_effort"], "high");
        let mut body = json!({});
        apply(
            &mut body,
            ProviderFamily::TokenRouter,
            &Intent::Level("minimal".into()),
        );
        assert_eq!(body["reasoning_effort"], "low");
    }

    #[test]
    fn output_floors_respect_existing_budgets_and_limits() {
        let mut body =
            json!({"max_tokens":512,"max_output_tokens":100000,"thinking_max_output":4000});
        apply(
            &mut body,
            ProviderFamily::ClaudeAdaptive,
            &Intent::Level("high".into()),
        );
        assert_eq!(body["max_tokens"], 4000);
        assert_eq!(body["max_output_tokens"], 100000);
        let mut body = json!({"max_tokens":8000});
        apply(
            &mut body,
            ProviderFamily::OpenAi,
            &Intent::Level("low".into()),
        );
        assert_eq!(body["max_tokens"], 8000);
    }
}
