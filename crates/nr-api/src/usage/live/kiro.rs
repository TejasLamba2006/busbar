//! Kiro (CodeWhisperer) `getUsageLimits` with three fallback attempts.

use reqwest::{Client, Method};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{
    Obj, UsageResult, jn, snippet, usage_do, usage_json, usage_num, usage_reset_time, usage_str,
};

const LIMITS_PATH: &str = "/getUsageLimits";
const PROFILE_ARN_BUILDER: &str =
    "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
const PROFILE_ARN_SOCIAL: &str =
    "arn:aws:codewhisperer:us-east-1:699475941385:profile/EHGA3GRVQMUK";
/// Kiro's client-version gate rejects older identities on every call.
const IDE_VERSION: &str = "1.4.154";

pub(in crate::usage) struct KiroHosts {
    pub cw: String,
    pub q: String,
}

impl Default for KiroHosts {
    fn default() -> Self {
        Self {
            cw: "https://codewhisperer.us-east-1.amazonaws.com".into(),
            q: "https://q.us-east-1.amazonaws.com".into(),
        }
    }
}

fn default_profile_arn(auth_method: &str) -> &'static str {
    if auth_method == "google" || auth_method == "github" {
        PROFILE_ARN_SOCIAL
    } else {
        PROFILE_ARN_BUILDER
    }
}

fn reset_or_null(value: Option<&Value>) -> Value {
    let reset = usage_reset_time(value);
    if reset.is_empty() {
        Value::Null
    } else {
        json!(reset)
    }
}

pub(super) fn parse_kiro_quota_data(data: &Obj) -> UsageResult {
    let reset_at = usage_reset_time(
        data.get("nextDateReset")
            .filter(|v| !v.is_null())
            .or_else(|| data.get("resetDate")),
    );
    let reset_value = if reset_at.is_empty() {
        Value::Null
    } else {
        json!(reset_at)
    };
    let mut quotas = Obj::new();
    for item in data
        .get("usageBreakdownList")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
    {
        let mut name = usage_str(item.get("resourceType")).trim().to_lowercase();
        if name.is_empty() {
            name = "unknown".into();
        }
        // A pooling seat answers two CREDIT rows; the dimension tells them apart
        // and always joins the key so row order never decides a quota's name.
        let dimension = usage_str(item.get("dimensionType")).trim().to_lowercase();
        if !dimension.is_empty() {
            name = format!("{name}_{dimension}");
        }
        let used = usage_num(item.get("currentUsageWithPrecision"), 0.0);
        let limit = item.get("usageLimitWithPrecision").filter(|v| !v.is_null());
        let unlimited = limit.is_none();
        let (total, remaining) = match limit {
            Some(limit) => {
                let total = usage_num(Some(limit), 0.0);
                (total, total - used)
            }
            None => (0.0, 0.0),
        };
        quotas.insert(
            name.clone(),
            json!({
                "used": jn(used), "total": jn(total), "remaining": jn(remaining),
                "resetAt": reset_value, "unlimited": unlimited,
            }),
        );
        if let Some(trial) = item.get("freeTrialInfo").and_then(Value::as_object) {
            let used = usage_num(trial.get("currentUsageWithPrecision"), 0.0);
            let total = usage_num(trial.get("usageLimitWithPrecision"), 0.0);
            let mut reset = usage_reset_time(trial.get("freeTrialExpiry"));
            if reset.is_empty() {
                reset.clone_from(&reset_at);
            }
            quotas.insert(
                format!("{name}_freetrial"),
                json!({
                    "used": jn(used), "total": jn(total), "remaining": jn(total - used),
                    "resetAt": reset_or_null(Some(&json!(reset))), "unlimited": false,
                }),
            );
        }
    }
    let plan = data
        .get("subscriptionInfo")
        .and_then(|s| s.get("subscriptionTitle"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .unwrap_or("Kiro");
    UsageResult {
        plan: plan.into(),
        quotas,
        ..UsageResult::default()
    }
}

/// Credential the chat path sends: an api_key connection's key wins, then the
/// access token, then whatever sits in apiKey.
pub(super) fn kiro_usage_token<'a>(access_token: &'a str, api_key: &'a str, psd: &Obj) -> &'a str {
    if usage_str(psd.get("authMethod")) == "api_key" && !api_key.is_empty() {
        return api_key;
    }
    if !access_token.is_empty() {
        return access_token;
    }
    api_key
}

/// Stable identity seed: clientId > profileArn > apiKey > accessToken > anonymous.
fn identity_seed(psd: &Obj, access_token: &str) -> String {
    for key in ["clientId", "profileArn", "apiKey"] {
        let value = usage_str(psd.get(key)).trim();
        if !value.is_empty() {
            return value.to_owned();
        }
    }
    let token = access_token.trim();
    if token.is_empty() {
        "kiro-anonymous".into()
    } else {
        token.to_owned()
    }
}

/// `(user-agent, x-amz-user-agent)` for the runtime SDK client.
pub(super) fn identity_headers(seed: &str) -> (String, String) {
    let machine = hex::encode(Sha256::digest(seed.as_bytes()));
    let identity = format!("KiroIDE-{IDE_VERSION}-{machine}");
    (
        format!(
            "aws-sdk-js/1.0.0 ua/2.1 os/windows#10.0.26200 lang/js md/nodejs#22.21.1 api/codewhispererruntime#1.0.0 m/N,E {identity}"
        ),
        format!("aws-sdk-js/1.0.0 {identity}"),
    )
}

fn query(pairs: &[(&str, &str)]) -> String {
    let mut sorted = pairs.to_vec();
    sorted.sort_by_key(|(key, _)| *key);
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(sorted)
        .finish()
}

fn empty_with(message: impl Into<String>) -> UsageResult {
    UsageResult::empty("", message)
}

pub(super) async fn fetch_kiro_usage(
    client: &Client,
    hosts: &KiroHosts,
    access_token: &str,
    psd: &Obj,
) -> UsageResult {
    // Without a credential every attempt reads as an auth rejection when the
    // real problem is that the connection was saved without one.
    if access_token.trim().is_empty() {
        return empty_with("No Kiro credential is stored for this connection.");
    }
    let auth_method = match usage_str(psd.get("authMethod")) {
        "" => "builder-id",
        method => method,
    };
    let mut extra: Vec<(&str, String)> = Vec::new();
    match auth_method {
        "api_key" => extra.push(("tokentype", "API_KEY".into())),
        "external_idp" => extra.push(("TokenType", "EXTERNAL_IDP".into())),
        _ => {}
    }
    let mut profile_arn = usage_str(psd.get("profileArn")).to_owned();
    if auth_method != "api_key" && profile_arn.is_empty() {
        profile_arn = default_profile_arn(auth_method).to_owned();
    }
    let mut params = vec![
        ("isEmailRequired", "true"),
        ("origin", "AI_EDITOR"),
        ("resourceType", "AGENTIC_REQUEST"),
    ];
    let mut q_params = vec![("origin", "AI_EDITOR"), ("resourceType", "AGENTIC_REQUEST")];
    let mut post_body = json!({"origin": "AI_EDITOR", "resourceType": "AGENTIC_REQUEST"});
    if !profile_arn.is_empty() {
        post_body["profileArn"] = json!(profile_arn);
        q_params.push(("profileArn", &profile_arn));
    }
    params.sort_by_key(|(key, _)| *key);
    let (user_agent, amz_user_agent) = identity_headers(&identity_seed(psd, access_token));
    let identity: Vec<(&str, String)> = vec![
        ("Authorization", format!("Bearer {access_token}")),
        ("Accept", "application/json".into()),
        ("x-amz-user-agent", amz_user_agent),
        ("user-agent", user_agent),
    ];
    let get_headers: Vec<(&str, String)> = identity
        .iter()
        .cloned()
        .chain(extra.iter().cloned())
        .collect();
    let mut post_headers = get_headers.clone();
    post_headers.push(("Content-Type", "application/x-amz-json-1.0".into()));
    post_headers.push((
        "x-amz-target",
        "AmazonCodeWhispererService.GetUsageLimits".into(),
    ));

    let attempts = [
        (
            "codewhisperer-get",
            Method::GET,
            format!("{}{LIMITS_PATH}?{}", hosts.cw, query(&params)),
            &get_headers,
            None,
        ),
        (
            "codewhisperer-post",
            Method::POST,
            hosts.cw.clone(),
            &post_headers,
            Some(post_body.to_string().into_bytes()),
        ),
        (
            "q-get",
            Method::GET,
            format!("{}{LIMITS_PATH}?{}", hosts.q, query(&q_params)),
            &get_headers,
            None,
        ),
    ];
    let mut saw_auth_error = false;
    let mut last_err = String::new();
    for (name, method, url, headers, body) in attempts {
        let reply = match usage_do(client, method, &url, headers, body).await {
            Ok(reply) => reply,
            Err(error) => {
                last_err = format!("{name}:{error}");
                continue;
            }
        };
        if !(200..300).contains(&reply.status) {
            saw_auth_error |= reply.status == 401 || reply.status == 403;
            last_err = format!(
                "{name}:{}{}",
                reply.status,
                snippet(&reply.body).replacen(": ", ":", 1)
            );
            continue;
        }
        if let Some(data) = usage_json(&reply.body) {
            return parse_kiro_quota_data(&data);
        }
        last_err = format!("{name}:invalid JSON");
    }
    if saw_auth_error && auth_method == "idc" {
        return empty_with(
            "Kiro quota API is unavailable for the current AWS IAM Identity Center session. Chat may still work. If this persists after renewing your session, reconnect Kiro.",
        );
    }
    if saw_auth_error && (auth_method == "google" || auth_method == "github") {
        return empty_with("Kiro quota API authentication expired. Chat may still work.");
    }
    if saw_auth_error {
        return empty_with("Kiro quota API rejected the current token. Chat may still work.");
    }
    if last_err.is_empty() {
        return empty_with("Unable to fetch Kiro usage right now.");
    }
    empty_with(format!(
        "Unable to fetch Kiro usage right now. ({last_err})"
    ))
}

#[cfg(test)]
mod tests;
