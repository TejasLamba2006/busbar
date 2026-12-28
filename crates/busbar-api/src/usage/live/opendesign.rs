//! Open Design Cloud (open-design.ai) Design Plan allowance windows.
//!
//! Quota reads come from the control host on the control key (`vela_ctrl_…`);
//! the personal workspace id is read once per key and cached ~10 minutes.
//! Credit values are decimals that can exceed float64 exactness, so the
//! percentage is computed with exact rationals.

use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use reqwest::Client;
use serde_json::{Value, json};

use super::{
    Obj, USAGE_USER_AGENT, UsageResult, jn, usage_get, usage_json, usage_num, usage_reset_time,
    usage_str,
};

pub(super) const CONTROL_HOST: &str = "https://amr-api.open-design.ai";
const WORKSPACE_TTL: Duration = Duration::from_secs(600);
/// Bounds the cache: a control key is client-supplied.
const WORKSPACE_MAX: usize = 500;

#[derive(Clone)]
pub(in crate::usage) struct WorkspaceEntry {
    pub id: String,
    pub at: Instant,
    pub expire: Instant,
}

pub(in crate::usage) struct OpenDesign {
    pub host: String,
    pub cache: Mutex<HashMap<String, WorkspaceEntry>>,
}

impl OpenDesign {
    pub fn new(host: &str) -> Self {
        Self {
            host: host.trim_end_matches('/').to_owned(),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Caches `entry` under `key`, staying at or below [`WORKSPACE_MAX`]:
    /// expired entries go first, then the oldest insertion.
    pub fn store(&self, key: &str, entry: WorkspaceEntry) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        store_entry(&mut cache, key, entry);
    }
}

pub(super) fn store_entry(
    cache: &mut HashMap<String, WorkspaceEntry>,
    key: &str,
    entry: WorkspaceEntry,
) {
    if !cache.contains_key(key) && cache.len() >= WORKSPACE_MAX {
        let now = Instant::now();
        cache.retain(|_, cached| now < cached.expire);
        while cache.len() >= WORKSPACE_MAX {
            let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, cached)| cached.at)
                .map(|(key, _)| key.clone())
            else {
                return;
            };
            cache.remove(&oldest);
        }
    }
    cache.insert(key.to_owned(), entry);
}

/// The PSD `controlKey` wins; otherwise a pasted `vela_ctrl_` credential.
pub(super) fn control_key_of_psd(psd: Option<&Obj>, api_key: &str) -> String {
    if let Some(key) = psd
        .and_then(|psd| psd.get("controlKey"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
    {
        return key.to_owned();
    }
    if api_key.starts_with("vela_ctrl_") {
        return api_key.to_owned();
    }
    String::new()
}

pub(super) async fn fetch_open_design_usage(
    client: &Client,
    od: &OpenDesign,
    data: &Value,
) -> UsageResult {
    let (_, api_key, psd) = super::usage_creds(data);
    let control_key = control_key_of_psd(Some(&psd), &api_key);
    if control_key.is_empty() {
        return UsageResult::message(
            "Signed in with an API key: the Design Plan allowance needs the account sign-in.",
        );
    }
    let id = match od
        .workspace(
            client,
            &control_key,
            usage_str(psd.get("opendesignWorkspaceId")),
        )
        .await
    {
        Ok(id) => id,
        Err(error) => {
            return UsageResult::message(format!(
                "could not resolve the OpenDesign workspace: {error}"
            ));
        }
    };
    let url = format!("{}/api/v1/workspaces/{id}/billing/preflight", od.host);
    let reply = usage_get(
        client,
        &url,
        &[
            ("Authorization", format!("Bearer {control_key}")),
            ("Accept", "application/json".into()),
            ("User-Agent", USAGE_USER_AGENT.into()),
            ("x-vela-workspace-id", id.clone()),
        ],
    )
    .await;
    let mut plan = "Open Design".to_owned();
    let reply = match reply {
        Ok(reply) => reply,
        Err(error) => {
            return UsageResult::plan_message(plan, format!("Open Design usage: {error}"));
        }
    };
    if reply.status == 401 || reply.status == 403 {
        return UsageResult::empty(
            plan,
            "Open Design refused the account's sign-in — sign in again.",
        );
    }
    if !(200..300).contains(&reply.status) {
        return UsageResult::empty(
            plan,
            format!("the Design Plan read answered {}", reply.status),
        );
    }
    let Some(payload) = usage_json(&reply.body) else {
        return UsageResult::empty(plan, "the Design Plan read answered no reading");
    };
    // The endpoint accepts whatever id rides in the header: refuse an answer
    // naming another workspace.
    if usage_str(payload.get("workspaceId")).trim() != id {
        return UsageResult::empty(plan, "the Design Plan read answered for another workspace");
    }
    let plan_map = payload.get("codingPlan").and_then(Value::as_object);
    let summary = payload.get("summary").and_then(Value::as_object);
    let mut balance = usage_num(payload.get("balanceUsd"), f64::NAN);
    if balance.is_nan() {
        balance = usage_num(summary.and_then(|s| s.get("balanceUsd")), f64::NAN);
    }
    let balance_str = if balance.is_nan() {
        String::new()
    } else {
        format!("${balance:.2}")
    };
    let mut tier = usage_str(summary.and_then(|s| s.get("membershipTier"))).to_owned();
    if let Some(t) = plan_map
        .map(|p| usage_str(p.get("tier")))
        .filter(|t| !t.is_empty())
    {
        tier = t.to_owned();
    }
    plan = plan_label(&tier);
    let eligible = plan_map
        .and_then(|p| p.get("eligible"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut quotas = Obj::new();
    let windows = plan_map
        .and_then(|p| p.get("windows"))
        .and_then(Value::as_array);
    for window in windows.into_iter().flatten().filter_map(Value::as_object) {
        let used = decimal(window.get("usedCredits"));
        let Some(limit) = decimal(window.get("limitCredits")).filter(|l| l.sign() > 0) else {
            continue;
        };
        let used = used.unwrap_or(Rat::ZERO);
        // usedPercent = round(max(0, used/limit*100)*10)/10, exact.
        let pct_f = used
            .mul(Rat::int(1000))
            .and_then(|r| r.div(limit))
            .and_then(|r| r.mul(Rat { n: 1, d: 10 }))
            .map_or_else(|| used.to_f64() / limit.to_f64() * 100.0, Rat::to_f64);
        let pct = ((pct_f * 10.0).round() / 10.0).max(0.0);
        let (used_f, limit_f) = (used.to_f64(), limit.to_f64());
        quotas.insert(
            window_name(window.get("durationSeconds")),
            json!({
                "used": jn(used_f),
                "total": jn(limit_f),
                "remaining": jn((limit_f - used_f).max(0.0)),
                "remainingPercentage": jn(pct),
                "resetAt": usage_reset_time(window.get("resetsAt")),
                "unlimited": false,
            }),
        );
    }
    if !eligible {
        return UsageResult {
            plan,
            message:
                "This account has no Design Plan allowance: its requests draw on the wallet balance."
                    .into(),
            quotas,
            ..UsageResult::default()
        };
    }
    let mut extra = Obj::new();
    extra.insert("balance".into(), json!(balance_str));
    UsageResult {
        plan,
        quotas,
        extra,
        ..UsageResult::default()
    }
}

impl OpenDesign {
    /// Workspace a control key may read. A pinned id wins; otherwise the key's
    /// list is read and a multi-workspace key is refused, never guessed.
    pub async fn workspace(
        &self,
        client: &Client,
        control_key: &str,
        pinned: &str,
    ) -> Result<String, String> {
        let pinned = pinned.trim();
        if !pinned.is_empty() {
            return Ok(pinned.to_owned());
        }
        {
            let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = cache.get(control_key)
                && Instant::now() < entry.expire
            {
                return Ok(entry.id.clone());
            }
        }
        let reply = usage_get(
            client,
            &format!("{}/api/v1/workspaces", self.host),
            &[
                ("Authorization", format!("Bearer {control_key}")),
                ("Accept", "application/json".into()),
                ("User-Agent", USAGE_USER_AGENT.into()),
            ],
        )
        .await
        .map_err(|error| format!("the workspaces read answered: {error}"))?;
        if !(200..300).contains(&reply.status) {
            return Err(format!("the workspaces read answered {}", reply.status));
        }
        let payload = usage_json(&reply.body)
            .ok_or_else(|| "the workspaces read answered no reading".to_owned())?;
        let ids: Vec<String> = payload
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("workspaceId").and_then(Value::as_str))
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty())
            .collect();
        match ids.len() {
            0 => return Err("this Control Key sees no workspace".into()),
            1 => {}
            count => {
                return Err(format!(
                    "this Control Key sees {count} workspaces ({}): pin providerSpecificData.opendesignWorkspaceId so another account's quota is never shown",
                    ids.join(", ")
                ));
            }
        }
        let now = Instant::now();
        self.store(
            control_key,
            WorkspaceEntry {
                id: ids[0].clone(),
                at: now,
                expire: now + WORKSPACE_TTL,
            },
        );
        Ok(ids[0].clone())
    }
}

/// Exact rational over `i128`; overflow yields `None` (no silent rounding).
// shortcut: i128 holds ~38 digits, enough for credit values; switch to a bignum if vendors exceed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rat {
    pub n: i128,
    pub d: i128,
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.abs()
}

impl Rat {
    const ZERO: Rat = Rat { n: 0, d: 1 };

    fn int(n: i128) -> Self {
        Self { n, d: 1 }
    }

    fn reduced(n: i128, d: i128) -> Option<Self> {
        if d == 0 {
            return None;
        }
        let g = gcd(n, d).max(1);
        let sign = if d < 0 { -1 } else { 1 };
        Some(Self {
            n: sign * n / g,
            d: sign * d / g,
        })
    }

    fn sign(self) -> i32 {
        self.n.signum() as i32
    }

    fn mul(self, other: Self) -> Option<Self> {
        Self::reduced(self.n.checked_mul(other.n)?, self.d.checked_mul(other.d)?)
    }

    fn div(self, other: Self) -> Option<Self> {
        Self::reduced(self.n.checked_mul(other.d)?, self.d.checked_mul(other.n)?)
    }

    fn to_f64(self) -> f64 {
        self.n as f64 / self.d as f64
    }

    /// Reduced `n/d`, the string form Go's `big.Rat` prints; only the parser table test reads it.
    #[cfg(test)]
    pub fn render(self) -> String {
        format!("{}/{}", self.n, self.d)
    }

    fn from_f64(value: f64) -> Option<Self> {
        if !value.is_finite() {
            return None;
        }
        if value == 0.0 {
            return Some(Self::ZERO);
        }
        let bits = value.to_bits();
        let exponent = ((bits >> 52) & 0x7ff) as i32;
        let fraction = (bits & ((1u64 << 52) - 1)) as i128;
        let (mantissa, exponent) = if exponent == 0 {
            (fraction, -1074)
        } else {
            (fraction | (1i128 << 52), exponent - 1075)
        };
        let mantissa = if value < 0.0 { -mantissa } else { mantissa };
        if exponent >= 0 {
            Self::reduced(
                mantissa.checked_mul(1i128.checked_shl(exponent as u32)?)?,
                1,
            )
        } else {
            Self::reduced(mantissa, 1i128.checked_shl((-exponent) as u32)?)
        }
    }

    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (negative, text) = match text.as_bytes().first()? {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        let (mantissa, exponent) = match text.find(['e', 'E']) {
            Some(at) => (&text[..at], text[at + 1..].parse::<i32>().ok()?),
            None => (text, 0),
        };
        let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
        if int_part.is_empty() && frac_part.is_empty() {
            return None;
        }
        if !int_part
            .bytes()
            .chain(frac_part.bytes())
            .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let digits: i128 = format!("{int_part}{frac_part}").parse().ok()?;
        let scale = frac_part.len() as i32 - exponent;
        let (n, d) = if scale >= 0 {
            (digits, 10i128.checked_pow(scale as u32)?)
        } else {
            (digits.checked_mul(10i128.checked_pow((-scale) as u32)?)?, 1)
        };
        Self::reduced(if negative { -n } else { n }, d)
    }
}

/// Parses a decimal credit value without float64 rounding.
pub(super) fn decimal(value: Option<&Value>) -> Option<Rat> {
    match value? {
        Value::String(text) => Rat::parse(text),
        Value::Number(number) => number.as_f64().and_then(Rat::from_f64),
        _ => None,
    }
}

/// Names a window span: week → `N days`, day → days, hour → hours, else minutes.
pub(super) fn window_name(seconds: Option<&Value>) -> String {
    let s = usage_num(seconds, f64::NAN);
    if s.is_nan() || s <= 0.0 {
        return "Allowance".into();
    }
    const WEEK: f64 = 7.0 * 24.0 * 3600.0;
    const DAY: f64 = 24.0 * 3600.0;
    const HOUR: f64 = 3600.0;
    if s % WEEK == 0.0 {
        format!("{} days", (s / WEEK) as i64 * 7)
    } else if s % DAY == 0.0 {
        format!("{} days", (s / DAY) as i64)
    } else if s % HOUR == 0.0 {
        format!("{} hours", (s / HOUR) as i64)
    } else {
        format!("{:.0} minutes", (s / 60.0).round())
    }
}

pub(super) fn plan_label(tier: &str) -> String {
    let tier = tier.trim();
    let mut chars = tier.chars();
    match chars.next() {
        None => "Open Design".into(),
        Some(first) => format!("Design Plan {}{}", first.to_uppercase(), chars.as_str()),
    }
}

#[cfg(test)]
mod tests;
