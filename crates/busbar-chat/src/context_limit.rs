//! Per-key context ceiling (Go `key_context_limit.go`): bounds ONE request to the tokens the
//! caller's key may use, trimming the history first and refusing what cannot be trimmed to fit.
//! The ceiling is a total: the input the request carries plus the answer it may produce.

use busbar_auth::middleware::ratelimit::estimate_prompt_tokens_from_map;
use busbar_db::repo::ApiKey;
use serde_json::Value;

use crate::combo::history::{repair_tool_pairing, strip_history_for_context};

/// The fields declaring how many tokens the answer may use, across the dialects the gateway
/// speaks (Chat/Claude `max_tokens`, o-series `max_completion_tokens`, Responses
/// `max_output_tokens`).
const OUTPUT_BUDGET_FIELDS: [&str; 3] =
    ["max_tokens", "max_completion_tokens", "max_output_tokens"];

/// A request that does not fit the key's ceiling even after the history was trimmed as far as it
/// can go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextLimitError {
    pub window: usize,
    pub used: usize,
}

impl std::fmt::Display for ContextLimitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "request context is {} tokens, above this API key's {}-token context limit",
            self.used, self.window
        )
    }
}

impl std::error::Error for ContextLimitError {}

/// The ceiling the key carries, in tokens; 0 means the model's own window applies.
pub fn key_context_limit(key: &ApiKey) -> usize {
    key.extra
        .get("contextLimit")
        .and_then(Value::as_i64)
        .map_or(0, |limit| usize::try_from(limit).unwrap_or(0))
}

/// The window and output allowance the model catalogue publishes.
pub fn model_context_limits(provider: &str, model: &str) -> (usize, usize) {
    let caps = busbar_providers::caps::get_capabilities_detail_for_model(provider, model);
    (caps.context_window as usize, caps.max_output as usize)
}

/// Splits a window into the input it may carry and the output it may produce: the smaller of the
/// key's ceiling and the model's window binds, the requested output is reserved first, and a
/// reserve that would leave no room for input is given back.
pub fn context_allowance(
    limit: usize,
    model_window: usize,
    model_max_output: usize,
    declared_output: usize,
) -> (usize, usize, usize) {
    let mut window = model_window;
    if limit > 0 && (window == 0 || limit < window) {
        window = limit;
    }
    let mut reserved = model_max_output;
    if declared_output > 0 && (reserved == 0 || declared_output < reserved) {
        reserved = declared_output;
    }
    reserved = reserved.min(window);
    let mut max_input = window - reserved;
    if max_input == 0 {
        reserved = 0;
        max_input = window;
    }
    (window, max_input, reserved)
}

/// The token budget of one request, as the context headers report it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContextBudget {
    /// Total context the served model (or the key's ceiling) offers.
    pub window: usize,
    pub max_output: usize,
    /// Input the request carries.
    pub input: usize,
}

impl ContextBudget {
    /// The part of the window that may carry input: the window minus the output the model must be
    /// allowed to produce.
    pub fn max_input(&self) -> usize {
        if self.max_output == 0 || self.max_output >= self.window {
            self.window
        } else {
            self.window - self.max_output
        }
    }

    pub fn remaining_input(&self) -> usize {
        self.max_input().saturating_sub(self.input)
    }
}

/// Go `resolveContextBudget`: the window of the model that will serve the request, narrowed to
/// the key's ceiling, with the request's own input size. `input` is only evaluated when the model
/// declares a window, since the headers are skipped otherwise.
pub fn resolve_context_budget(
    key_limit: usize,
    provider: &str,
    model: &str,
    input: impl FnOnce() -> usize,
) -> ContextBudget {
    let (model_window, model_max_output) = model_context_limits(provider, model);
    let (window, _, max_output) = context_allowance(key_limit, model_window, model_max_output, 0);
    ContextBudget {
        window,
        max_output,
        input: if window > 0 { input() } else { 0 },
    }
}

const CONTEXT_HEADERS: [&str; 6] = [
    "x-busbar-context-window",
    "x-busbar-max-input-tokens",
    "x-busbar-max-output-tokens",
    "x-busbar-input-tokens",
    "x-busbar-remaining-input-tokens",
    "x-busbar-remaining-output-tokens",
];

/// Go `injectContextHeaders`: writes the budget of the request being served. The output allowance
/// is reported whole because the headers go out before the upstream has produced a token. An
/// unknown window writes nothing: a zero would read as "no room at all".
pub fn inject_context_headers(headers: &mut http::HeaderMap, budget: &ContextBudget) {
    if budget.window == 0 {
        return;
    }
    let mut set = |name: &'static str, value: usize| {
        headers.insert(
            http::HeaderName::from_static(name),
            http::HeaderValue::from(value as u64),
        );
    };
    set(CONTEXT_HEADERS[0], budget.window);
    set(CONTEXT_HEADERS[1], budget.max_input());
    set(CONTEXT_HEADERS[3], budget.input);
    set(CONTEXT_HEADERS[4], budget.remaining_input());
    if budget.max_output > 0 {
        set(CONTEXT_HEADERS[2], budget.max_output);
        set(CONTEXT_HEADERS[5], budget.max_output);
    }
}

fn number_field(body: &Value, name: &str) -> Option<i64> {
    let value = body.get(name)?;
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|float| float as i64))
}

fn used_tokens(body: &Value) -> usize {
    body.as_object().map_or(0, |object| {
        estimate_prompt_tokens_from_map(object).max(0) as usize
    })
}

/// Drops as much of the conversation's middle as it takes to fit `budget`, and gives up when
/// dropping more would not help.
fn trim_to_context_budget(body: &mut Value, budget: usize) {
    let mut used = used_tokens(body);
    let mut window = budget;
    while window > 0 && used > budget {
        let mut candidate = body.clone();
        strip_history_for_context(&mut candidate, window);
        let candidate_used = used_tokens(&candidate);
        if candidate_used >= used {
            break;
        }
        *body = candidate;
        used = candidate_used;
        window /= 2;
    }
}

/// Trims `body` to the key's ceiling in place. Returns whether it changed; a request that cannot
/// be made to fit is an error and is left as it was.
pub fn apply_key_context_limit(
    body: &mut Value,
    limit: usize,
    model_window: usize,
    model_max_output: usize,
) -> Result<bool, ContextLimitError> {
    if limit == 0 || !body.is_object() {
        return Ok(false);
    }
    let declared = OUTPUT_BUDGET_FIELDS
        .iter()
        .find_map(|field| number_field(body, field))
        .map_or(0, |declared| usize::try_from(declared).unwrap_or(0));
    let (window, max_input, _) = context_allowance(limit, model_window, model_max_output, declared);
    let mut used = used_tokens(body);
    let mut changed = false;
    let mut working = None;
    if used > max_input {
        let mut cut = body.clone();
        trim_to_context_budget(&mut cut, max_input);
        repair_tool_pairing(&mut cut);
        used = used_tokens(&cut);
        if used > max_input {
            return Err(ContextLimitError { window, used });
        }
        working = Some(cut);
        changed = true;
    }
    // The answer may not push the request past the ceiling either; every spelling the client used
    // is clamped so whichever one reaches the wire is the clamped one.
    let room = window.saturating_sub(used).max(1) as i64;
    let target = working.as_mut().unwrap_or(&mut *body);
    for field in OUTPUT_BUDGET_FIELDS {
        if number_field(target, field).is_some_and(|value| value > room) {
            target[field] = Value::from(room);
            changed = true;
        }
    }
    if let Some(cut) = working {
        *body = cut;
    }
    Ok(changed)
}
