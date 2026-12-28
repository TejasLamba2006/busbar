//! MiniMax Code account usage: credits balance, plan tier and M Plan rate
//! windows, read the way MiniMax Code itself reads them (its signed account
//! API). The account API wants an md5 `yy` over path+query, body and the
//! clock, and an `x-signature` over ts + secret (+ body); coding_plan/remains
//! is plain Bearer.

use std::{collections::BTreeMap, sync::LazyLock};

use chrono::{DateTime, FixedOffset, Utc};
use md5::{Digest, Md5};
use regex::Regex;
use reqwest::{Client, Method};
use serde_json::{Value, json};

use super::{
    Obj, UsageResult, first_non_empty, jn, usage_do, usage_finite_num, usage_json, usage_num,
    usage_quota, usage_reset_time, usage_str,
};

const SIGN_SECRET: &str = "I*7Cf%WZ#S&%1RlZJ&C2";
const SIGN_SALT: &str = "ooui";
const BROWSER_NAME: &str = "mcode";
const VERSION_CODE: &str = "22201";
const BIZ_ID: &str = "3";
const APP_ID: &str = "3001";

/// One mcode site's account and platform hosts. Sign-ins are per site, so the
/// two are never cross-felled.
#[derive(Clone, Debug)]
pub(crate) struct Site {
    pub agent: String,
    pub platform: String,
    pub lang: &'static str,
    /// The China site's second account host, tried once when the first gets
    /// no HTTP answer at all (not a timeout, not any status).
    pub agent_fallback: Option<String>,
}

pub(crate) fn site_for(provider: &str) -> Option<Site> {
    match provider {
        "minimax-code" => Some(Site {
            agent: "https://agent.minimaxi.com".into(),
            platform: "https://www.minimaxi.com".into(),
            lang: "zh",
            agent_fallback: Some("https://agent.minimax.cn".into()),
        }),
        "minimax-code-global" => Some(Site {
            agent: "https://agent.minimax.io".into(),
            platform: "https://platform.minimax.io".into(),
            lang: "en",
            agent_fallback: None,
        }),
        _ => None,
    }
}

/// A failed read. `refused` marks an answer saying the sign-in itself is gone
/// (401/403, or statusInfo 1000048); the quota route retries once on it.
/// `unauthorized` is the 401 subset: the only refusal that means the token aged out, so the
/// only one worth spending the single-use refresh token on (Go `errMiniMaxCodeUnauthorized`).
#[derive(Clone, Debug)]
pub(crate) struct MmError {
    pub message: String,
    pub refused: bool,
    pub unauthorized: bool,
    retryable_5xx: bool,
}

impl MmError {
    pub(crate) fn other(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            refused: false,
            unauthorized: false,
            retryable_5xx: false,
        }
    }

    fn http(status: u16, what: &str, reply: &str) -> Self {
        let message = if reply.is_empty() {
            format!("{what}: HTTP {status}")
        } else {
            format!("{what}: HTTP {status}: {reply}")
        };
        Self { message, refused: false, unauthorized: false, retryable_5xx: (500..=599).contains(&status) }
    }

    fn refusal(status: u16, what: &str) -> Self {
        Self {
            message: format!("MiniMax Code sign-in refused ({what}: HTTP {status})"),
            refused: true,
            unauthorized: status == 401,
            retryable_5xx: false,
        }
    }
}

pub(crate) fn is_http_5xx(error: &MmError) -> bool {
    error.retryable_5xx
}

/// Turns a failure into the shape the route's auth-expired check recognises.
pub(super) fn failure(error: &MmError) -> UsageResult {
    if error.refused {
        return UsageResult::message(format!(
            "MiniMax Code sign-in expired — unauthorized, please re-authorize ({})",
            error.message
        ));
    }
    UsageResult::message(error.message.clone())
}

fn md5_hex(input: &str) -> String {
    hex::encode(Md5::digest(input.as_bytes()))
}

/// Percent-encodes everything outside JS `encodeURIComponent`'s safe set.
fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(super) struct Signed {
    pub url: String,
    pub headers: BTreeMap<&'static str, String>,
    pub method: Method,
    pub payload: Option<Vec<u8>>,
}

/// Builds one account-API request as mcode signs it. A `body` makes it a POST.
pub(super) fn signed_request(
    site: &Site,
    path: &str,
    access: &str,
    user_id: &str,
    body: Option<&Obj>,
    extra: &[(&str, &str)],
    now: DateTime<FixedOffset>,
) -> Signed {
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let user = if user_id.trim().is_empty() {
        "0"
    } else {
        user_id.trim()
    };
    let mut query: BTreeMap<String, String> = [
        ("device_platform", BROWSER_NAME.to_owned()),
        ("biz_id", BIZ_ID.into()),
        ("app_id", APP_ID.into()),
        ("version_code", VERSION_CODE.into()),
        ("unix", now.timestamp_millis().to_string()),
        (
            "timezone_offset",
            (-now.offset().local_minus_utc()).to_string(),
        ),
        ("sys_language", site.lang.into()),
        ("lang", site.lang.into()),
        ("device_id", "0".into()),
        ("os_name", os.into()),
        ("browser_name", BROWSER_NAME.into()),
        ("user_id", user.into()),
        ("client", BROWSER_NAME.into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    for (key, value) in extra {
        query.insert((*key).to_owned(), (*value).to_owned());
    }
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(&query)
        .finish();
    let url = format!("{}{path}?{encoded}", site.agent);
    let signed_at = format!("{path}?{encoded}");
    let ts = now.timestamp().to_string();
    let mut signed_path = format!("{}_", encode_uri_component(&signed_at));
    let (method, payload) = match body {
        Some(body) => {
            let text = serde_json::to_string(body).unwrap_or_else(|_| "{}".into());
            signed_path.push_str(&text);
            (Method::POST, Some(text.into_bytes()))
        }
        None => (Method::GET, None),
    };
    signed_path.push_str(&md5_hex(&now.timestamp_millis().to_string()));
    signed_path.push_str(SIGN_SALT);
    let payload_text = payload
        .as_deref()
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .unwrap_or_default();
    let headers = BTreeMap::from([
        ("Accept", "application/json".to_owned()),
        ("Content-Type", "application/json".into()),
        ("User-Agent", "MiniMaxCode".into()),
        ("Authorization", format!("Bearer {access}")),
        ("yy", md5_hex(&signed_path)),
        ("x-timestamp", ts.clone()),
        (
            "x-signature",
            md5_hex(&format!("{ts}{SIGN_SECRET}{payload_text}")),
        ),
    ]);
    Signed {
        url,
        headers,
        method,
        payload,
    }
}

/// One signed account call, checking the answer's own status envelope.
async fn account_call(
    client: &Client,
    site: &Site,
    path: &str,
    access: &str,
    user_id: &str,
    body: Option<&Obj>,
    what: &str,
) -> Result<Obj, MmError> {
    account_call_query(client, site, path, access, user_id, body, &[], what).await
}

/// The query MiniMax Code's own `/checkin` merges over the mcode defaults: it asks as the
/// desktop client, not as mcode (magpie's `CHECKIN_QUERY`).
pub(crate) const CHECKIN_QUERY: [(&str, &str); 3] = [
    ("device_platform", "web"),
    ("is_desktop", "1"),
    ("desktop_version", "0.6.12"),
];

/// `account_call` with `extra` query pairs merged over the default query before signing.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn account_call_query(
    client: &Client,
    site: &Site,
    path: &str,
    access: &str,
    user_id: &str,
    body: Option<&Obj>,
    extra: &[(&str, &str)],
    what: &str,
) -> Result<Obj, MmError> {
    let send = |origin: &str| {
        let mut site = site.clone();
        site.agent = origin.to_owned();
        let signed = signed_request(
            &site,
            path,
            access,
            user_id,
            body,
            extra,
            chrono::Local::now().fixed_offset(),
        );
        async move {
            let headers: Vec<(&str, String)> = signed
                .headers
                .iter()
                .map(|(k, v)| (*k, v.clone()))
                .collect();
            usage_do(client, signed.method, &signed.url, &headers, signed.payload).await
        }
    };
    let mut result = send(&site.agent).await;
    if let (Err(first), Some(fallback)) = (&result, &site.agent_fallback)
        && !first.timeout
        && *fallback != site.agent
    {
        let first = first.clone();
        result = match send(fallback).await {
            Err(second) if !second.timeout => {
                return Err(MmError::other(format!(
                    "{what}: {} couldn't be reached ({first}), nor {fallback} ({second})",
                    site.agent
                )));
            }
            other => other,
        };
    }
    let reply = result.map_err(|error| MmError::other(format!("{what}: {error}")))?;
    if reply.status == 401 || reply.status == 403 {
        return Err(MmError::refusal(reply.status, what));
    }
    if reply.status != 200 {
        return Err(MmError::http(
            reply.status,
            what,
            &reply_excerpt(&reply.body, access),
        ));
    }
    let Some(env) = usage_json(&reply.body) else {
        return Err(MmError::other(format!(
            "{what}: not JSON: {}",
            reply_excerpt(&reply.body, access)
        )));
    };
    check_envelope(env, what)
}

fn nested<'a>(object: &'a Obj, key: &str) -> Option<&'a Obj> {
    object.get(key).and_then(Value::as_object)
}

/// Rejects an error carried inside a 200.
fn check_envelope(env: Obj, what: &str) -> Result<Obj, MmError> {
    if let Some(info) = nested(&env, "statusInfo") {
        let code = usage_num(info.get("code"), 0.0);
        if code != 0.0 {
            if code == 1_000_048.0 {
                return Err(MmError {
                    message: format!("MiniMax Code sign-in refused ({what})"),
                    refused: true,
                    unauthorized: false,
                    retryable_5xx: false,
                });
            }
            return Err(MmError::other(format!(
                "{what}: {}",
                status_text(info, code)
            )));
        }
    }
    if let Some(resp) = nested(&env, "base_resp") {
        let code = usage_num(resp.get("status_code"), 0.0);
        if code != 0.0 {
            return Err(MmError::other(format!(
                "{what}: {}",
                status_text(resp, code)
            )));
        }
    }
    Ok(env)
}

/// MiniMax names the failure under status_msg (base_resp) or message/msg (statusInfo).
fn status_text(env: &Obj, code: f64) -> String {
    let msg = first_non_empty(&[
        usage_str(env.get("status_msg")),
        usage_str(env.get("message")),
        usage_str(env.get("msg")),
    ]);
    if msg.is_empty() {
        format!("status {}", fmt_num(code))
    } else {
        msg.to_owned()
    }
}

fn fmt_num(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        (value as i64).to_string()
    } else {
        value.to_string()
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct Plan {
    pub has_token_plan: bool,
    pub has_plan_known: bool,
    pub op_group_id: String,
    pub tier: String,
    pub balance: String,
    pub expires_at: f64,
}

fn pick<'a>(e: &'a Obj, data: Option<&'a Obj>, key: &str) -> Option<&'a Value> {
    e.get(key)
        .filter(|v| !v.is_null())
        .or_else(|| data.and_then(|d| d.get(key)))
}

/// Reads a membership answer (or workspace entry).
pub(super) fn parse_membership(e: &Obj) -> Plan {
    let data = nested(e, "data");
    let mut plan = Plan::default();
    if let Some(Value::Bool(has)) = pick(e, data, "has_token_plan") {
        plan.has_token_plan = *has;
        plan.has_plan_known = true;
    }
    plan.op_group_id = usage_str(pick(e, data, "op_group_id")).to_owned();
    plan.tier = usage_str(pick(e, data, "token_plan_tier")).to_owned();
    plan.expires_at = usage_num(pick(e, data, "token_plan_expires_at"), 0.0);
    plan.balance = balance_of(e, data);
    plan
}

/// Credits balance from an op_credit_summary row or a bare opcredit_balance.
fn balance_of(e: &Obj, data: Option<&Obj>) -> String {
    let summary = nested(e, "op_credit_summary")
        .filter(|s| !s.is_empty())
        .or_else(|| data.and_then(|d| nested(d, "op_credit_summary")));
    let total = usage_str(summary.and_then(|s| s.get("total_remaining_amount")));
    if !total.is_empty() {
        return total.trim().to_owned();
    }
    match pick(e, data, "opcredit_balance") {
        Some(Value::String(text)) => text.trim().to_owned(),
        Some(Value::Number(n)) => n.as_f64().map(fmt_num).unwrap_or_default(),
        _ => String::new(),
    }
}

fn merge_plan(dst: &mut Plan, src: Plan) {
    if src.has_plan_known {
        dst.has_token_plan = src.has_token_plan;
        dst.has_plan_known = true;
    }
    if !src.op_group_id.is_empty() {
        dst.op_group_id = src.op_group_id;
    }
    if !src.tier.is_empty() {
        dst.tier = src.tier;
    }
    if !src.balance.is_empty() {
        dst.balance = src.balance;
    }
    if src.expires_at > 0.0 {
        dst.expires_at = src.expires_at;
    }
}

/// Renders a credits balance: nothing spent against it, flagged as an amount.
pub(super) fn credits_quota(balance: &str) -> Obj {
    let amount = usage_num(Some(&Value::String(balance.to_owned())), 0.0);
    let mut row = usage_quota(0.0, amount, "");
    row.insert("isCreditBalance".into(), json!(true));
    row.insert("currency".into(), json!("credits"));
    row
}

/// mcode states plan expiry in seconds but M Plan windows in milliseconds.
fn epoch_millis(value: f64) -> i64 {
    if value < 1e12 {
        value as i64 * 1000
    } else {
        value as i64
    }
}

fn plan_message(has_token_plan: bool) -> &'static str {
    if has_token_plan {
        "No usage data returned"
    } else {
        "Free account (no M Plan)"
    }
}

pub(super) fn plan_label(has_token_plan: bool, tier: &str) -> String {
    if !has_token_plan {
        "Free".into()
    } else if tier.is_empty() {
        "M Plan".into()
    } else {
        format!("M Plan {tier}")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Window {
    pub name: String,
    pub remaining: f64,
    pub reset_at: String,
}

impl Window {
    fn row(&self) -> Value {
        json!({
            "name": self.name, "used": jn(100.0 - self.remaining), "total": 100,
            "remaining": jn(self.remaining), "remainingPercentage": jn(self.remaining),
            "resetAt": if self.reset_at.is_empty() { Value::Null } else { json!(self.reset_at) },
            "unlimited": false,
        })
    }
}

struct WindowSpec<'a> {
    left: Option<&'a Value>,
    status: f64,
    start: f64,
    end: f64,
    weekly: bool,
}

/// Turns coding_plan/remains into rows. A window the model reports exhausted is
/// dropped, and a model whose every window is spent is not reported at all.
pub(super) fn parse_plan_windows(body: Option<&Obj>) -> Result<Vec<Window>, String> {
    let body = body.ok_or("no plan in the reply")?;
    if let Some(resp) = nested(body, "base_resp").filter(|r| !r.is_empty()) {
        let code = usage_num(resp.get("status_code"), 0.0);
        if code != 0.0 {
            return Err(format!(
                "MiniMax said {}: {}",
                code as i64,
                status_text(resp, code)
            ));
        }
    }
    let rows = body
        .get("model_remains")
        .and_then(Value::as_array)
        .ok_or("no plan in the reply")?;
    let mut out = Vec::new();
    for row in rows.iter().filter_map(Value::as_object) {
        let name = usage_str(row.get("model_name")).trim();
        let num = |key: &str| usage_num(row.get(key), 0.0);
        let spent = num("current_interval_status") == 3.0
            && num("current_weekly_status") == 3.0
            && num("current_interval_total_count") == 0.0
            && num("current_weekly_total_count") == 0.0;
        if name.is_empty() || spent {
            continue;
        }
        let general = name.eq_ignore_ascii_case("general");
        let specs = [
            WindowSpec {
                left: row.get("current_interval_remaining_percent"),
                status: num("current_interval_status"),
                start: num("start_time"),
                end: num("end_time"),
                weekly: false,
            },
            WindowSpec {
                left: row.get("current_weekly_remaining_percent"),
                status: num("current_weekly_status"),
                start: num("weekly_start_time"),
                end: num("weekly_end_time"),
                weekly: true,
            },
        ];
        out.extend(
            specs
                .iter()
                .filter_map(|spec| window_of(spec, name, general)),
        );
    }
    Ok(out)
}

/// Status 2 is "exhausted with no percentage published": 0% left, not a hole.
fn window_of(spec: &WindowSpec, name: &str, general: bool) -> Option<Window> {
    let left_missing = spec.left.is_none_or(Value::is_null);
    if spec.status == 3.0 || (left_missing && spec.status != 2.0) {
        return None;
    }
    let left = if spec.status == 2.0 {
        0.0
    } else {
        usage_num(spec.left, 0.0).clamp(0.0, 100.0)
    };
    let mut label = window_label(spec);
    if !general {
        let mut chars = name.chars();
        let first = chars
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default();
        label = format!("{first}{} · {label}", chars.as_str());
    }
    Some(Window {
        name: label,
        remaining: left,
        reset_at: usage_reset_time(Some(&json!(spec.end))),
    })
}

/// Names a window by its actual span so "5 hours" is not a vague allowance.
fn window_label(spec: &WindowSpec) -> String {
    if spec.weekly {
        return "7 days".into();
    }
    let span_ms = if spec.start > 0.0 && spec.end > spec.start {
        epoch_millis(spec.end) - epoch_millis(spec.start)
    } else {
        0
    };
    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 24 * HOUR;
    if span_ms > 0 && span_ms % DAY == 0 {
        format!("{} days", span_ms / DAY)
    } else if span_ms > 0 && span_ms % HOUR == 0 {
        format!("{} hours", span_ms / HOUR)
    } else if span_ms > 0 {
        format!("{} minutes", span_ms / 60_000)
    } else {
        "Allowance".into()
    }
}

async fn plan_windows(
    client: &Client,
    site: &Site,
    access: &str,
    group: &str,
) -> Result<Vec<Window>, String> {
    let mut headers = vec![
        ("Accept", "application/json".to_owned()),
        ("Authorization", format!("Bearer {access}")),
    ];
    if !group.is_empty() {
        headers.push(("X-Group-Id", group.to_owned()));
    }
    let url = format!("{}/v1/api/openplatform/coding_plan/remains", site.platform);
    let reply = usage_do(client, Method::GET, &url, &headers, None)
        .await
        .map_err(|error| format!("M Plan: {error}"))?;
    if reply.status != 200 {
        return Err(format!("M Plan: HTTP {}", reply.status));
    }
    parse_plan_windows(usage_json(&reply.body).as_ref())
}

struct OwnWorkspace {
    id: Value,
    plan: Plan,
}

/// The account's own workspace (workspace_type 0). A missing row is not an
/// error: the membership API is the next source.
async fn own_workspace(
    client: &Client,
    site: &Site,
    access: &str,
    user_id: &str,
) -> Result<Option<OwnWorkspace>, MmError> {
    let empty = Obj::new();
    let env = match account_call(
        client,
        site,
        "/matrix/api/v1/user/get_user_extra_info",
        access,
        user_id,
        Some(&empty),
        "workspace",
    )
    .await
    {
        Ok(env) => env,
        Err(error) if error.refused => return Err(error),
        Err(_) => return Ok(None),
    };
    let list = env.get("workspaces").and_then(Value::as_array).or_else(|| {
        nested(&env, "data")
            .and_then(|d| d.get("workspaces"))
            .and_then(Value::as_array)
    });
    for workspace in list.into_iter().flatten().filter_map(Value::as_object) {
        if usage_num(workspace.get("workspace_type"), -1.0) != 0.0 {
            continue;
        }
        let Some(id) = workspace.get("workspace_id") else {
            continue;
        };
        if id.as_f64().is_some_and(|n| n < 0.0) {
            continue;
        }
        return Ok(Some(OwnWorkspace {
            id: id.clone(),
            plan: parse_membership(workspace),
        }));
    }
    Ok(None)
}

async fn membership_info(
    client: &Client,
    site: &Site,
    access: &str,
    user_id: &str,
    workspace: Option<&Value>,
) -> Result<Plan, MmError> {
    let mut body = Obj::new();
    if let Some(id) = workspace {
        body.insert("workspace_id".into(), id.clone());
    }
    let env = account_call(
        client,
        site,
        "/matrix/api/v1/commerce/get_membership_info",
        access,
        user_id,
        Some(&body),
        "membership",
    )
    .await?;
    Ok(parse_membership(&env))
}

async fn read_plan(
    client: &Client,
    site: &Site,
    access: &str,
    user_id: &str,
) -> Result<Plan, MmError> {
    let Some(mut workspace) = own_workspace(client, site, access, user_id).await? else {
        return membership_info(client, site, access, user_id, None).await;
    };
    // The workspace row already carries a plan; membership only enriches it.
    match membership_info(client, site, access, user_id, Some(&workspace.id)).await {
        Ok(membership) => {
            merge_plan(&mut workspace.plan, membership);
            Ok(workspace.plan)
        }
        Err(_) => Ok(workspace.plan),
    }
}

pub(crate) async fn identity_user_id(client: &Client, site: &Site, access: &str) -> Result<String, MmError> {
    let env = account_call(
        client,
        site,
        "/v1/api/user/info",
        access,
        "",
        None,
        "account",
    )
    .await?;
    let data = nested(&env, "data");
    let user = data
        .and_then(|d| nested(d, "userInfo").or_else(|| nested(d, "user_info")))
        .or_else(|| nested(&env, "userInfo"))
        .or_else(|| nested(&env, "user_info"));
    let id = user
        .map(|u| {
            first_non_empty(&[
                usage_str(u.get("realUserID")),
                usage_str(u.get("real_user_id")),
            ])
        })
        .unwrap_or_default();
    if id.is_empty() {
        return Err(MmError::other("account: no user id in the reply"));
    }
    Ok(id.to_owned())
}

pub(super) async fn fetch_minimax_code_usage(
    client: &Client,
    site: Option<&Site>,
    provider: &str,
    access_token: &str,
    user_id: &str,
) -> UsageResult {
    let Some(site) = site.filter(|_| !access_token.trim().is_empty()) else {
        return UsageResult::message(format!("Usage API not implemented for {provider}"));
    };
    let mut user_id = user_id.to_owned();
    if user_id.trim().is_empty() {
        match identity_user_id(client, site, access_token).await {
            Ok(id) => user_id = id,
            Err(error) => return failure(&error),
        }
    }
    let plan = match read_plan(client, site, access_token, &user_id).await {
        Ok(plan) => plan,
        Err(error) => return failure(&error),
    };
    let mut quotas = Obj::new();
    if !plan.balance.is_empty() {
        quotas.insert(
            "Credits".into(),
            Value::Object(credits_quota(&plan.balance)),
        );
    }
    if plan.has_token_plan && !plan.op_group_id.is_empty() {
        match plan_windows(client, site, access_token, &plan.op_group_id).await {
            Ok(windows) => {
                for window in windows {
                    quotas.insert(window.name.clone(), window.row());
                }
            }
            // The M Plan reading is additive: losing it must not lose the credits balance.
            Err(message) => {
                quotas.insert(
                    "M Plan windows".into(),
                    json!({"name": "M Plan windows", "used": 0, "total": 0, "resetAt": null, "message": message}),
                );
            }
        }
    }
    if quotas.is_empty() {
        quotas.insert(
            "Plan".into(),
            json!({"name": "Plan", "used": 0, "total": 0, "resetAt": null, "message": plan_message(plan.has_token_plan)}),
        );
    }
    let mut extra = Obj::new();
    if plan.expires_at > 0.0
        && let Some(time) = DateTime::<Utc>::from_timestamp_millis(epoch_millis(plan.expires_at))
    {
        extra.insert(
            "planExpiresAt".into(),
            json!(time.format("%Y-%m-%dT%H:%M:%SZ").to_string()),
        );
    }
    UsageResult {
        plan: plan_label(plan.has_token_plan, &plan.tier),
        quotas,
        extra,
        ..UsageResult::default()
    }
}

/// Injects the desktop app's borrowed sign-in as the access token for a
/// desktop-lease MiniMax Code connection; any failure leaves `data` untouched.
pub(super) async fn apply_lease_for_usage<F, Fut>(
    provider: &str,
    auth_type: &str,
    data: &mut Value,
    borrow: F,
) -> bool
where
    F: FnOnce(Obj) -> Fut,
    Fut: std::future::Future<Output = Option<String>>,
{
    if provider != "minimax-code" && provider != "minimax-code-global" {
        return false;
    }
    let psd = data.get("providerSpecificData").and_then(Value::as_object);
    let lease_psd = busbar_executor::mcodelease::is_lease_connection(psd)
        || busbar_executor::mcodelease::is_lease_connection(data.as_object());
    if !busbar_executor::mcodelease::is_lease_auth_type(auth_type) && !lease_psd {
        return false;
    }
    let Some(token) = borrow(data.as_object().cloned().unwrap_or_default())
        .await
        .filter(|t| !t.trim().is_empty())
    else {
        return false;
    };
    data["accessToken"] = json!(token);
    true
}

/// Borrows the desktop broker's token for a connection's data.
pub(super) async fn borrow_lease(data: Obj) -> Option<String> {
    let psd = data
        .get("providerSpecificData")
        .and_then(Value::as_object)
        .cloned();
    busbar_executor::mcodelease::get_lease_token(psd.as_ref().or(Some(&data)))
        .await
        .ok()
        .map(|lease| lease.access_token)
}

static BEARER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(bearer)\s+\S+").expect("bearer"));
static JWT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"eyJ[\w-]{6,}\.[\w-]{6,}\.[\w-]*").expect("jwt"));
static SCRIPT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<script[^>]*>.*?</script>").expect("script"));
static STYLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<style[^>]*>.*?</style>").expect("style"));
static TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").expect("tag"));
static WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("ws"));
const REPLY_MAX_RUNES: usize = 200;

/// A short, token-masked line describing one account-API reply, for errors.
pub(super) fn reply_excerpt(body: &[u8], access: &str) -> String {
    let text = String::from_utf8_lossy(body);
    let mut raw = text.trim();
    if raw.is_empty() {
        return "an empty reply".into();
    }
    if raw.len() > 16384 {
        let mut end = 16384;
        while !raw.is_char_boundary(end) {
            end -= 1;
        }
        raw = &raw[..end];
    }
    let mut out = json_reply_text(raw);
    if out.is_empty() {
        out = plain_reply_text(raw);
    }
    if access.len() >= 8 {
        out = out.replace(access, "…");
    }
    out = JWT_RE.replace_all(&out, "…").into_owned();
    out = BEARER_RE.replace_all(&out, "$1 …").into_owned();
    if out.is_empty() {
        return "an empty reply".into();
    }
    if out.chars().count() > REPLY_MAX_RUNES {
        out = format!(
            "{}…",
            out.chars().take(REPLY_MAX_RUNES).collect::<String>().trim()
        );
    }
    out
}

fn plain_reply_text(raw: &str) -> String {
    let mut head = raw.to_owned();
    if head.starts_with('<') {
        head = STYLE_RE.replace_all(&head, " ").into_owned();
        head = SCRIPT_RE.replace_all(&head, " ").into_owned();
        head = TAG_RE.replace_all(&head, " ").into_owned();
    }
    WS_RE.replace_all(&head, " ").trim().to_owned()
}

fn collapse(text: &str) -> String {
    WS_RE.replace_all(text, " ").trim().to_owned()
}

fn reply_code(value: Option<&Value>) -> String {
    let text = usage_str(value).trim();
    if !text.is_empty() {
        return if text == "0" {
            String::new()
        } else {
            text.to_owned()
        };
    }
    match usage_finite_num(value) {
        Some(n) if n != 0.0 => fmt_num(n),
        _ => String::new(),
    }
}

/// The error words a JSON reply carries; empty when it has none.
fn json_reply_text(raw: &str) -> String {
    let Some(env) = usage_json(raw.as_bytes()) else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    let mut add = |label: &str, value: String| {
        if value.is_empty() {
            return;
        }
        let value = if label.is_empty() {
            value
        } else {
            format!("{label} {value}")
        };
        if !parts.contains(&value) {
            parts.push(value);
        }
    };
    let code_of = |m: &Obj| {
        first_non_empty(&[
            &reply_code(m.get("code")),
            &reply_code(m.get("status_code")),
            &reply_code(m.get("error_code")),
        ])
        .to_owned()
    };
    let text_of = |m: &Obj, keys: &[&str]| {
        let values: Vec<&str> = keys.iter().map(|k| usage_str(m.get(*k))).collect();
        collapse(first_non_empty(&values))
    };
    match env.get("error") {
        Some(Value::String(text)) => add("error", collapse(text)),
        Some(Value::Object(error)) => {
            add("error", text_of(error, &["message", "msg"]));
            add("code", code_of(error));
        }
        _ => {}
    }
    add(
        "",
        text_of(&env, &["message", "msg", "error_description", "error_msg"]),
    );
    add("code", code_of(&env));
    if let Some(resp) = nested(&env, "base_resp") {
        add("", text_of(resp, &["message", "msg", "status_msg"]));
        add("code", code_of(resp));
    }
    if let Some(info) = nested(&env, "statusInfo") {
        add("", text_of(info, &["message", "msg"]));
        add("code", code_of(info));
    }
    parts.join("; ")
}

#[cfg(test)]
mod tests;
