//! Claude OAuth usage (5h / weekly windows) and seat tier.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use busbar_chat::egress_client::Dial;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    Obj, UsageResult, jn, pointer, usage_do, usage_finite_num, usage_json, usage_reset_time,
    usage_str,
};

pub(super) const USAGE_BETA: &str = "oauth-2025-04-20";
pub(super) const USAGE_VERSION: &str = "2023-06-01";
pub(super) const USAGE_USER_AGENT: &str = "claude-cli/2.1.337 (external, cli)";
/// A successful read is reused this long: the tracker polls every connection in one tick.
const USAGE_TTL: Duration = Duration::from_secs(60);
/// After a 429 the token is not asked again for this long.
const COOLDOWN_429: Duration = Duration::from_secs(180);
const MAX_ENTRIES: usize = 128;

pub struct ClaudeUrls {
    pub usage: String,
    pub profile: String,
}

impl Default for ClaudeUrls {
    fn default() -> Self {
        Self {
            usage: "https://api.anthropic.com/api/oauth/usage".into(),
            profile: "https://api.anthropic.com/api/oauth/profile".into(),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Entry {
    pub result: UsageResult,
    pub has_result: bool,
    pub expires_at: Option<Instant>,
    pub cooldown_until: Option<Instant>,
}

static STATE: LazyLock<Mutex<HashMap<String, Entry>>> = LazyLock::new(Mutex::default);

/// A redeemed reset credit changes the windows: drop the cached reading and any 429 cooldown for `token`.
pub(in crate::usage) fn forget_window(token: &str) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = state.get_mut(&usage_key(token)) {
        entry.expires_at = None;
        entry.cooldown_until = None;
    }
}

/// Hashes the token so the credential never sits in a map key.
pub(super) fn usage_key(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn lookup(key: &str, now: Instant) -> (Entry, bool) {
    let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    match state.get(key) {
        None => (Entry::default(), false),
        Some(entry) => {
            let fresh = entry.has_result && entry.expires_at.is_some_and(|at| now < at);
            (entry.clone(), fresh)
        }
    }
}

pub(super) fn update(key: &str, change: impl FnOnce(&mut Entry)) {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if !state.contains_key(key)
        && state.len() >= MAX_ENTRIES
        && let Some(victim) = state.keys().next().cloned()
    {
        state.remove(&victim);
    }
    change(state.entry(key.to_owned()).or_default());
}

pub(in crate::usage) fn claude_headers(token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", format!("Bearer {token}")),
        ("Accept", "application/json".into()),
        ("anthropic-beta", USAGE_BETA.into()),
        ("anthropic-version", USAGE_VERSION.into()),
        ("User-Agent", USAGE_USER_AGENT.into()),
    ]
}

#[derive(Debug)]
pub enum ReactiveUsageError {
    Transport,
    Status(u16, Option<String>),
}

pub async fn fetch_reactive_usage(
    client: &impl busbar_chat::egress_client::Dial,
    url: &str,
    token: &str,
) -> Result<(f64, String), ReactiveUsageError> {
    let separator = if url.contains('?') { "&" } else { "?" };
    let url = format!("{url}{separator}cedar_ember=1&skip_spend=1");
    // Go `ApplyClaudeCLIVersionHeader`: the reactive read presents the live claude-cli version.
    let mut headers = claude_headers(token);
    let version = busbar_chat::lanes::claude_version::current();
    for (name, value) in &mut headers {
        if *name == "User-Agent" {
            *value = busbar_chat::lanes::claude_version::apply_user_agent_version(value, &version);
        }
    }
    let reply = super::usage_do(client, reqwest::Method::GET, &url, &headers, None)
        .await
        .map_err(|_| ReactiveUsageError::Transport)?;
    if !(200..300).contains(&reply.status) {
        return Err(ReactiveUsageError::Status(
            reply.status,
            reply
                .headers
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned),
        ));
    }
    let result = parse_claude_usage(usage_json(&reply.body));
    // No session window reads as zero remaining and no deadline, like Go.
    let session = result.quotas.get("session (5h)");
    Ok((
        session
            .and_then(|row| row.get("remainingPercentage"))
            .and_then(Value::as_f64)
            .unwrap_or_default(),
        session
            .and_then(|row| row.get("resetAt"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
    ))
}

pub(in crate::usage) async fn fetch_claude_usage(
    client: &impl Dial,
    urls: &ClaudeUrls,
    token: &str,
) -> UsageResult {
    let token = token.trim();
    if token.is_empty() {
        return UsageResult::message(
            "Claude access token not available. Please re-authorize the connection.",
        );
    }
    let key = usage_key(token);
    let now = Instant::now();
    let (entry, fresh) = lookup(&key, now);
    if fresh {
        return entry.result;
    }
    if entry.cooldown_until.is_some_and(|until| now < until) {
        return fallback(
            &entry,
            "Claude connected. Usage API is rate-limited, try again shortly.",
        );
    }
    let separator = if urls.usage.contains('?') { "&" } else { "?" };
    let url = format!("{}{separator}cedar_ember=1&skip_spend=1", urls.usage);
    // The windows and the seat tier are two independent reads.
    let headers = claude_headers(token);
    let (reply, plan) = tokio::join!(
        usage_do(client, reqwest::Method::GET, &url, &headers, None),
        fetch_claude_plan(client, &urls.profile, token),
    );
    let reply = match reply {
        Ok(reply) => reply,
        Err(error) => {
            return fallback(
                &entry,
                &format!("Claude connected. Unable to fetch usage: {error}"),
            );
        }
    };
    match reply.status {
        401 | 403 => {
            // "expired" / "authentication" make the handler refresh and read once more.
            return UsageResult {
                message: format!(
                    "Claude usage API authentication expired ({}). Please re-authorize the connection.",
                    reply.status
                ),
                bare: true,
                ..UsageResult::default()
            };
        }
        429 => {
            let wait = reply
                .headers
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|secs| (1..=900).contains(secs))
                .map_or(COOLDOWN_429, Duration::from_secs);
            update(&key, |e| e.cooldown_until = Some(Instant::now() + wait));
            return fallback(
                &entry,
                "Claude connected. Usage API is rate-limited, try again shortly.",
            );
        }
        status if !(200..300).contains(&status) => {
            return fallback(
                &entry,
                &format!("Claude connected. Usage API temporarily unavailable ({status})."),
            );
        }
        _ => {}
    }
    let mut res = parse_claude_usage(usage_json(&reply.body));
    if let Some(plan) = plan {
        res.extra
            .insert("subscription".into(), json!({"plan": plan}));
    }
    if !res.quotas.is_empty() {
        let stored = res.clone();
        update(&key, |e| {
            e.result = stored;
            e.has_result = true;
            e.expires_at = Some(Instant::now() + USAGE_TTL);
            e.cooldown_until = None;
        });
    }
    res
}

/// `res`, or when it holds no window the ones Claude stated with its last answers on this connection.
pub(in crate::usage) fn with_seen_windows(connection: &str, res: UsageResult) -> UsageResult {
    if !res.quotas.is_empty() {
        return res;
    }
    let seen = busbar_chat::claude_windows::latest(connection, chrono::Utc::now().timestamp());
    let mut quotas = Obj::new();
    for (label, window) in [("session (5h)", seen.five_hour), ("weekly (7d)", seen.seven_day)] {
        if let Some(window) = window
            && let Some(row) = window_row(Some(window.used_percent), Some(&json!(window.resets_at)))
        {
            quotas.insert(label.into(), row);
        }
    }
    if quotas.is_empty() {
        return res;
    }
    UsageResult { plan: "Claude Code".into(), quotas, ..UsageResult::default() }
}

/// Prefers the last good reading over a transient failure.
fn fallback(entry: &Entry, message: &str) -> UsageResult {
    if entry.has_result {
        return entry.result.clone();
    }
    UsageResult {
        message: message.to_owned(),
        bare: true,
        ..UsageResult::default()
    }
}

pub(super) fn parse_claude_usage(data: Option<Obj>) -> UsageResult {
    let Some(data) = data else {
        return UsageResult {
            message: "Claude connected, but the usage response could not be read.".into(),
            bare: true,
            ..UsageResult::default()
        };
    };
    let mut quotas = Obj::new();
    for (key, label) in [("five_hour", "session (5h)"), ("seven_day", "weekly (7d)")] {
        if let Some(window) = data.get(key).and_then(Value::as_object)
            && let Some(row) = window_row(
                utilization(window.get("utilization")),
                window.get("resets_at"),
            )
        {
            quotas.insert(label.into(), row);
        }
    }
    // Model-scoped weekly windows arrive as seven_day_<model> keys...
    let mut keys: Vec<&String> = data.keys().collect();
    keys.sort();
    for key in keys {
        let Some(model) = key.strip_prefix("seven_day_") else {
            continue;
        };
        let Some(window) = data[key].as_object() else {
            continue;
        };
        if let Some(row) = window_row(
            utilization(window.get("utilization")),
            window.get("resets_at"),
        ) {
            quotas.insert(format!("weekly {model} (7d)"), row);
        }
    }
    // ...or in limits[] as {kind:"weekly_scoped", percent, resets_at, scope:{model:{display_name}}}.
    for limit in data
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        if usage_str(limit.get("kind")) != "weekly_scoped" {
            continue;
        }
        let name = usage_str(pointer(limit, "/scope/model/display_name"))
            .trim()
            .to_lowercase();
        if name.is_empty() {
            continue;
        }
        if let Some(row) = window_row(utilization(limit.get("percent")), limit.get("resets_at")) {
            quotas.insert(format!("weekly {name} (7d)"), row);
        }
    }
    let mut extra = Obj::new();
    // Present on every readable payload, `null` included: it marks the read as evidence.
    extra.insert(
        "extraUsage".into(),
        data.get("extra_usage").cloned().unwrap_or(Value::Null),
    );
    if let Some(ember) = data.get("cedar_ember").and_then(Value::as_object) {
        extra.insert(
            "resetCredits".into(),
            json!({"availableCount": available_reset_credits(ember)}),
        );
    }
    if quotas.is_empty() {
        return UsageResult {
            plan: "Claude Code".into(),
            message: "Claude connected, but no usage windows were returned.".into(),
            extra,
            ..UsageResult::default()
        };
    }
    UsageResult {
        plan: "Claude Code".into(),
        quotas,
        extra,
        ..UsageResult::default()
    }
}

fn available_reset_credits(ember: &Obj) -> i64 {
    ember
        .get("grants")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|grant| grant.get("usable_now").and_then(Value::as_bool) != Some(false))
        .filter(|grant| grant.get("paused").and_then(Value::as_bool) != Some(true))
        .filter_map(|grant| grant.get("resets_left").and_then(Value::as_f64))
        .filter(|left| *left > 0.0)
        .map(|left| left as i64)
        .sum()
}

fn utilization(value: Option<&Value>) -> Option<f64> {
    usage_finite_num(value)
}

/// One percent-used window; `total` is 100 like the Codex rows. Shared with ClinePass.
pub(super) fn window_row(utilization: Option<f64>, resets_at: Option<&Value>) -> Option<Value> {
    let used = utilization?.clamp(0.0, 100.0);
    let remaining = 100.0 - used;
    let reset = usage_reset_time(resets_at);
    Some(json!({
        "used": jn(used), "total": 100, "remaining": jn(remaining),
        "remainingPercentage": jn(remaining),
        "resetAt": if reset.is_empty() { Value::Null } else { json!(reset) },
        "unlimited": false,
    }))
}

/// Seat tier from an `oauth/profile` body; unknown or absent yields empty.
pub(super) fn claude_profile_plan(body: &[u8]) -> String {
    let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    let org = |key: &str| {
        root.get("organization")
            .and_then(|o| o.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_lowercase()
    };
    let plan = match org("organization_type").as_str() {
        "claude_max" => "Max",
        "claude_pro" => "Pro",
        "claude_team" => "Team",
        "claude_enterprise" => "Enterprise",
        _ => return String::new(),
    };
    if plan == "Max" {
        match org("rate_limit_tier").as_str() {
            "default_claude_max_20x" | "claude_max_20x" => return "Max 20x".into(),
            "default_claude_max_5x" | "claude_max_5x" => return "Max 5x".into(),
            _ => {}
        }
    }
    plan.into()
}

/// Fail-open: a plan badge is decoration, never worth losing the quota rows.
async fn fetch_claude_plan(client: &impl Dial, url: &str, token: &str) -> Option<String> {
    let reply = usage_do(
        client,
        reqwest::Method::GET,
        url,
        &claude_headers(token),
        None,
    )
    .await
    .ok()?;
    if reply.status != 200 {
        return None;
    }
    Some(claude_profile_plan(&reply.body)).filter(|plan| !plan.is_empty())
}

/// True when one usage row is at or past its limit; a row saying nothing is not spent.
fn window_spent(row: Option<&Value>) -> bool {
    let Some(row) = row.and_then(Value::as_object) else {
        return false;
    };
    if let Some(used) = usage_finite_num(row.get("used")) {
        return used >= 100.0;
    }
    if let Some(remaining) = usage_finite_num(row.get("remainingPercentage")) {
        return remaining <= 0.0;
    }
    false
}

/// True only when the live payload explicitly reports capacity for every
/// window that binds `model`; an empty model asks about the account-wide
/// windows alone.
pub(in crate::usage) fn claude_usage_available(res: &UsageResult, model: &str) -> bool {
    if res.plan != "Claude Code" || res.quotas.is_empty() {
        return false;
    }
    if window_spent(res.quotas.get("session (5h)")) || window_spent(res.quotas.get("weekly (7d)")) {
        return false;
    }
    let model = model.to_lowercase();
    if model.is_empty() {
        return true;
    }
    for (name, row) in &res.quotas {
        let Some(family) = name
            .strip_prefix("weekly ")
            .and_then(|rest| rest.strip_suffix(" (7d)"))
        else {
            continue;
        };
        if model.contains(&family.to_lowercase()) && window_spent(Some(row)) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests;
