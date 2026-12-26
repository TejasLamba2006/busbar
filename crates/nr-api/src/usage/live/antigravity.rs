//! Antigravity dashboard presentation (parity with upstream google.js).
//!
//! Free-tier accounts skip per-model parsing entirely (fetchAvailableModels
//! returns misleading quota info there) and show weekly quotas only; paid
//! accounts show a curated important-models list on a 100 base; both get a
//! best-effort weekly overlay with an exhaustion-reconcile rule.

use reqwest::Client;
use serde_json::{Value, json};

use super::{
    Obj, UsageResult, jn, usage_finite_num, usage_num, usage_post, usage_reset_time, usage_str,
};

pub(super) const CLI_VERSION: &str = "1.5.9";
pub(super) const CLI_USER_AGENT: &str = "antigravity/cli/1.5.9 (aidev_client; os_type=windows; arch=amd64; cl=1021519450; auth_method=consumer)";

pub(in crate::usage) struct Hosts {
    pub dashboard: String,
    /// Serves the usage RPCs. PROD reports an optimistic fraction of 1.0 while
    /// DAILY omits it for exhausted models; dashboard calls must use DAILY.
    pub daily: String,
}

impl Default for Hosts {
    fn default() -> Self {
        Self {
            dashboard: "https://cloudcode-pa.googleapis.com".into(),
            daily: "https://daily-cloudcode-pa.googleapis.com".into(),
        }
    }
}

const IMPORTANT_MODELS: &[&str] = &[
    "gemini-4-hydrogen-xhigh",
    "gemini-4-hydrogen-high",
    "gemini-4-hydrogen-medium",
    "gemini-4-hydrogen-low",
    "gemini-4-carbon-high",
    "gemini-4-carbon-medium",
    "gemini-4-carbon-low",
    "gemini-4-carbon",
    "gemini-4-argon-high",
    "gemini-4-argon-medium",
    "gemini-4-argon-low",
    "gemini-4-argon",
    "gemini-4-neon-xhigh",
    "gemini-4-neon-high",
    "gemini-4-neon-medium",
    "gemini-4-neon-low",
    "gemini-4-neon",
    "gemini-3.8-flash-high",
    "gemini-3.8-flash-medium",
    "gemini-3.8-flash-low",
    "gemini-3.7-flash-high",
    "gemini-3.7-flash-medium",
    "gemini-3.7-flash-low",
    "gemini-3.6-flash-high",
    "gemini-3.6-flash-medium",
    "gemini-3.6-flash-low",
    "gemini-3.1-pro-high",
    "gemini-pro-agent",
    "gemini-3.1-pro-low",
    "claude-sonnet-5-5-high",
    "claude-sonnet-5-5-medium",
    "claude-sonnet-5-5-low",
    "claude-sonnet-5-5-max",
    "claude-sonnet-5-5",
    "claude-opus-5-5-high",
    "claude-opus-5-5-medium",
    "claude-opus-5-5-low",
    "claude-opus-5-5",
    "claude-opus-5-5-max",
    "claude-sonnet-4-6",
    "claude-opus-4-6-thinking",
    "gpt-oss-120b-medium",
    "gemini-3.1-flash-image",
];

pub(super) fn dashboard_headers(access_token: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Authorization", format!("Bearer {access_token}")),
        ("User-Agent", CLI_USER_AGENT.into()),
        ("Content-Type", "application/json".into()),
        ("X-Client-Name", "antigravity".into()),
        ("X-Client-Version", CLI_VERSION.into()),
    ]
}

/// Only paid-tier ids verified from the provider's own responses; g1-plus-tier
/// is deliberately absent.
fn paid_tier_label(id: &str) -> Option<&'static str> {
    match id {
        "g1-pro-tier" => Some("Pro"),
        "g1-ultra-tier" => Some("Ultra"),
        "g1-ultra-lite-tier" => Some("Ultra Lite"),
        _ => None,
    }
}

const FREE_TIER_ID: &str = "free-tier";
const GENERIC_TIER_NAME: &str = "Antigravity";
const AMBIGUOUS_PLAN: &str = "Free/Plus";

#[derive(Clone, Debug, Default)]
pub(super) struct SubInfo {
    pub project_id: String,
    pub plan: String,
    /// The Free/Plus fallback, where the answer does not separate the two seats.
    pub ambiguous_plan: bool,
    pub paid_tier_id: String,
    pub current_tier_id: String,
}

/// One loadCodeAssist call reused for projectID + plan + tier detection.
pub(super) async fn fetch_sub_info(client: &Client, hosts: &Hosts, access_token: &str) -> SubInfo {
    let mut sub = SubInfo::default();
    let payload = json!({"metadata": {"ideType": 9, "platform": 2, "pluginType": 2}, "mode": 1});
    let Ok((200, Some(data))) = usage_post(
        client,
        &format!("{}/v1internal:loadCodeAssist", hosts.dashboard),
        Some(&payload),
        &dashboard_headers(access_token),
    )
    .await
    else {
        return sub;
    };
    sub.project_id = project_id(data.get("cloudaicompanionProject"));
    let tier = data.get("currentTier").and_then(Value::as_object);
    let current_name = usage_str(tier.and_then(|t| t.get("name"))).to_owned();
    sub.current_tier_id = usage_str(tier.and_then(|t| t.get("id"))).to_owned();
    let paid = data.get("paidTier").and_then(Value::as_object);
    sub.paid_tier_id = usage_str(paid.and_then(|t| t.get("id"))).to_owned();
    let paid_name = usage_str(paid.and_then(|t| t.get("name")));
    (sub.plan, sub.ambiguous_plan) = sub.plan_label(paid_name, &current_name);
    sub
}

impl SubInfo {
    /// Precedence: a verified paid-tier id, the provider's paid-tier name, the
    /// current-tier name, and only then the Free/Plus fallback.
    fn plan_label(&self, paid_name: &str, current_name: &str) -> (String, bool) {
        if let Some(label) = paid_tier_label(&self.paid_tier_id) {
            return (label.into(), false);
        }
        if !self.paid_tier_id.is_empty() {
            let name = if paid_name.trim().is_empty() {
                current_name
            } else {
                paid_name
            };
            return (name.into(), false);
        }
        if self.current_tier_id == FREE_TIER_ID
            && (current_name.is_empty() || current_name == GENERIC_TIER_NAME)
        {
            return (AMBIGUOUS_PLAN.into(), true);
        }
        (current_name.into(), false)
    }
}

/// `cloudaicompanionProject` arrives as a string id or an `{id}` object.
pub(super) fn project_id(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(id)) => id.trim().to_owned(),
        Some(Value::Object(object)) => usage_str(object.get("id")).trim().to_owned(),
        _ => String::new(),
    }
}

fn window_entry(frac: f64, reset_at: &str, name: &str, window: Option<&str>) -> Value {
    let used = ((1.0 - frac) * 100.0).round().max(0.0);
    let mut entry = json!({
        "used": jn(used), "total": 100, "resetAt": reset_at,
        "remainingPercentage": jn((frac * 100.0).round()), "unlimited": false, "displayName": name,
    });
    if let Some(window) = window {
        entry["window"] = json!(window);
    }
    entry
}

pub(super) async fn fetch_dashboard_usage(
    client: &Client,
    hosts: &Hosts,
    access_token: &str,
    project: &str,
) -> UsageResult {
    let sub = fetch_sub_info(client, hosts, access_token).await;
    let pid = if project.is_empty() {
        sub.project_id.clone()
    } else {
        project.to_owned()
    };
    let plan = sub.plan.clone();
    let mut extra = Obj::new();
    if sub.ambiguous_plan {
        extra.insert("planAmbiguous".into(), json!(true));
    }
    let failure = |message: String| UsageResult {
        plan: plan.clone(),
        message,
        extra: extra.clone(),
        ..UsageResult::default()
    };
    let mut body = json!({});
    if !pid.is_empty() {
        body["project"] = json!(pid);
    }
    let (status, models) = match usage_post(
        client,
        &format!("{}/v1internal:fetchAvailableModels", hosts.daily),
        Some(&body),
        &dashboard_headers(access_token),
    )
    .await
    {
        Ok(reply) => reply,
        Err(error) => return failure(format!("Antigravity error: {error}")),
    };
    match status {
        403 => {
            return failure("Antigravity quota API access forbidden. Chat may still work.".into());
        }
        401 => {
            return failure(
                "Antigravity quota API authentication expired. Chat may still work.".into(),
            );
        }
        s if !(200..300).contains(&s) => {
            return failure(format!("Antigravity error: quota API returned {s}."));
        }
        _ => {}
    }
    let mut quotas = Obj::new();
    let free_tier = sub.paid_tier_id.is_empty() || sub.paid_tier_id == "free-tier";
    if !free_tier
        && let Some(models) = models
            .as_ref()
            .and_then(|m| m.get("models"))
            .and_then(Value::as_object)
    {
        for (key, info) in models {
            let Some(info) = info.as_object() else {
                continue;
            };
            let Some(quota_info) = info.get("quotaInfo").and_then(Value::as_object) else {
                continue;
            };
            let internal = info
                .get("isInternal")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if internal || !IMPORTANT_MODELS.contains(&key.as_str()) {
                continue;
            }
            let frac = usage_num(quota_info.get("remainingFraction"), 0.0);
            let display = match usage_str(info.get("displayName")) {
                "" => key.as_str(),
                name => name,
            };
            quotas.insert(
                key.clone(),
                window_entry(
                    frac,
                    &usage_reset_time(quota_info.get("resetTime")),
                    display,
                    None,
                ),
            );
        }
    }
    let weekly = fetch_weekly(client, hosts, access_token, &pid).await;
    if !weekly.is_empty() {
        let has = |key: &str| weekly.contains_key(key);
        for (key, value) in &weekly {
            quotas.insert(key.clone(), value.clone());
        }
        // Only force-zero a weekly summary when there is no separate 5h session
        // bucket for that family.
        if !has("gemini_session") {
            reconcile_family(&mut quotas, "gemini-", "image", "gemini_weekly");
        }
        if !has("gemini_argon_session") && !has("argon_session") {
            reconcile_family(&mut quotas, "gemini-4-argon", "", "gemini_argon_weekly");
            reconcile_family(&mut quotas, "gemini-4-argon", "", "argon_weekly");
        }
        if !has("gemini_neon_session") && !has("neon_session") {
            reconcile_family(&mut quotas, "gemini-4-neon", "", "gemini_neon_weekly");
            reconcile_family(&mut quotas, "gemini-4-neon", "", "neon_weekly");
        }
        if !has("claude_gpt_session") {
            reconcile_family(&mut quotas, "claude-", "", "claude_gpt_weekly");
        }
        reconcile_gemini_session(&mut quotas);
    }
    UsageResult {
        plan,
        quotas,
        extra,
        ..UsageResult::default()
    }
}

/// Reconcile gemini_session when every gemini model is exhausted.
fn reconcile_gemini_session(quotas: &mut Obj) {
    if !quotas.get("gemini_session").is_some_and(Value::is_object) {
        return;
    }
    let (mut count, mut all_exhausted, mut max_reset) = (0, true, String::new());
    for (key, value) in quotas.iter() {
        if key.starts_with("gemini-") && !key.contains("image") {
            count += 1;
            if value
                .get("remainingPercentage")
                .and_then(Value::as_f64)
                .is_some_and(|r| r > 0.0)
            {
                all_exhausted = false;
            }
            let reset = usage_str(value.get("resetAt"));
            if !reset.is_empty() && (max_reset.is_empty() || reset > max_reset.as_str()) {
                max_reset = reset.to_owned();
            }
        }
    }
    if count > 0
        && all_exhausted
        && let Some(session) = quotas.get_mut("gemini_session")
    {
        session["used"] = session["total"].clone();
        session["remainingPercentage"] = json!(0);
        if !max_reset.is_empty() {
            session["resetAt"] = json!(max_reset);
        }
    }
}

/// When every model of a family reads exhausted but weekly still claims
/// availability, weekly is forced to exhausted (Free Starter misreports 1).
fn reconcile_family(quotas: &mut Obj, prefix: &str, exclude: &str, weekly_key: &str) {
    if !quotas.get(weekly_key).is_some_and(Value::is_object) {
        return;
    }
    let family: Vec<&Value> = quotas
        .iter()
        .filter(|(key, _)| {
            key.starts_with(prefix) && (exclude.is_empty() || !key.contains(exclude))
        })
        .filter(|(_, value)| value.is_object())
        .map(|(_, value)| value)
        .collect();
    if family.is_empty() {
        return;
    }
    if family.iter().any(|m| {
        m.get("remainingPercentage")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            != 0.0
    }) {
        return;
    }
    let max_reset = family
        .iter()
        .map(|m| usage_str(m.get("resetAt")))
        .max()
        .unwrap_or_default()
        .to_owned();
    let Some(weekly) = quotas.get_mut(weekly_key) else {
        return;
    };
    if weekly
        .get("remainingPercentage")
        .and_then(Value::as_f64)
        .unwrap_or(0.0)
        > 0.0
    {
        weekly["used"] = weekly["total"].clone();
        weekly["remainingPercentage"] = json!(0);
        if !max_reset.is_empty() {
            weekly["resetAt"] = json!(max_reset);
        }
    }
}

struct Target {
    key: &'static str,
    display: &'static str,
    window: &'static str,
}

struct Family {
    pattern: &'static str,
    weekly: Target,
    session: Target,
}

const FAMILIES: [Family; 4] = [
    Family {
        pattern: "argon",
        weekly: Target {
            key: "gemini_argon_weekly",
            display: "Gemini 4 Argon (Weekly)",
            window: "weekly",
        },
        session: Target {
            key: "gemini_argon_session",
            display: "Gemini 4 Argon (5h)",
            window: "5h",
        },
    },
    Family {
        pattern: "neon",
        weekly: Target {
            key: "gemini_neon_weekly",
            display: "Gemini 4 Neon (Weekly)",
            window: "weekly",
        },
        session: Target {
            key: "gemini_neon_session",
            display: "Gemini 4 Neon (5h)",
            window: "5h",
        },
    },
    Family {
        pattern: "gemini",
        weekly: Target {
            key: "gemini_weekly",
            display: "Gemini (Weekly)",
            window: "weekly",
        },
        session: Target {
            key: "gemini_session",
            display: "Gemini (5h)",
            window: "5h",
        },
    },
    Family {
        pattern: "claude",
        weekly: Target {
            key: "claude_gpt_weekly",
            display: "Claude & GPT (Weekly)",
            window: "weekly",
        },
        session: Target {
            key: "claude_gpt_session",
            display: "Claude & GPT (5h)",
            window: "5h",
        },
    },
];

/// DAILY retrieveUserQuotaSummary: weekly-only buckets plus 5h sessions, first
/// match per family wins.
pub(super) async fn fetch_weekly(
    client: &Client,
    hosts: &Hosts,
    access_token: &str,
    project: &str,
) -> Obj {
    let mut body = json!({});
    if !project.is_empty() {
        body["project"] = json!(project);
    }
    let Ok((status, Some(data))) = usage_post(
        client,
        &format!("{}/v1internal:retrieveUserQuotaSummary", hosts.daily),
        Some(&body),
        &dashboard_headers(access_token),
    )
    .await
    else {
        return Obj::new();
    };
    if !(200..300).contains(&status) {
        return Obj::new();
    }
    parse_weekly(&data)
}

pub(super) fn parse_weekly(data: &Obj) -> Obj {
    let groups = data
        .get("groups")
        .and_then(Value::as_array)
        .filter(|g| !g.is_empty())
        .or_else(|| {
            data.get("quotaSummary")
                .and_then(|q| q.get("groups"))
                .and_then(Value::as_array)
        });
    let mut result = Obj::new();
    for group in groups.into_iter().flatten().filter_map(Value::as_object) {
        let group_name = usage_str(group.get("displayName")).to_lowercase();
        for bucket in group
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
        {
            let window_type = usage_str(bucket.get("window")).to_lowercase();
            let text = format!(
                "{} {}",
                usage_str(bucket.get("bucketId")),
                usage_str(bucket.get("displayName"))
            )
            .to_lowercase();
            let weekly = window_type == "weekly" || text.contains("weekly");
            let session = window_type == "5h"
                || text.contains("five hour")
                || text.contains("5h")
                || text.contains("daily")
                || window_type == "daily";
            if !weekly && !session {
                continue;
            }
            let disabled = bucket
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if disabled && weekly {
                continue;
            }
            let frac = if disabled {
                0.0
            } else {
                match usage_finite_num(bucket.get("remainingFraction")) {
                    Some(frac) => frac,
                    None => continue,
                }
            };
            for family in &FAMILIES {
                if group_name.contains(family.pattern)
                    || (family.pattern == "claude" && group_name.contains("gpt"))
                {
                    let target = if weekly {
                        &family.weekly
                    } else {
                        &family.session
                    };
                    if result.contains_key(target.key) {
                        break;
                    }
                    let entry = window_entry(
                        frac,
                        &usage_reset_time(bucket.get("resetTime")),
                        target.display,
                        Some(target.window),
                    );
                    match target.key {
                        "gemini_argon_weekly" => {
                            result.insert("argon_weekly".into(), entry.clone());
                        }
                        "gemini_argon_session" => {
                            result.insert("argon_session".into(), entry.clone());
                        }
                        _ => {}
                    }
                    result.insert(target.key.into(), entry);
                    break;
                }
            }
        }
    }
    result
}

#[cfg(test)]
pub(super) mod tests;
