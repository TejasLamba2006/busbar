use std::collections::HashMap;

use base64::Engine;
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::str_value;

pub(super) use crate::endpoint::endpoint;
#[cfg(test)]
pub(super) use crate::endpoint::TEST_ENDPOINTS;

pub(super) async fn start(
    state: &ApiState,
    provider: &str,
    region: &str,
    start_url: &str,
    auth_method: &str,
    opendesign_endpoints: &super::device_opendesign::OpenDesignEndpoints,
) -> Result<Map<String, Value>, String> {
    let mut session = Map::new();
    let result: Value = match provider {
        "qoder" | "qoder-cn" | "qoder-team" => {
            let nonce = Uuid::new_v4().to_string();
            let verifier = Uuid::new_v4().simple().to_string();
            let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(Sha256::digest(verifier.as_bytes()));
            let origin = if provider == "qoder" {
                "https://qoder.com/device/selectAccounts"
            } else {
                "https://qoder.com.cn/device/selectAccounts"
            };
            let machine_id = Uuid::new_v4().to_string();
            let query = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("challenge", &challenge)
                .append_pair("challenge_method", "S256")
                .append_pair("machine_id", &machine_id)
                .append_pair("nonce", &nonce)
                .finish();
            session = Map::from_iter([
                (String::from("nonce"), json!(nonce)),
                (String::from("verifier"), json!(verifier)),
                (String::from("machineId"), json!(machine_id)),
            ]);
            json!({"device_code":nonce,"user_code":nonce.chars().take(8).collect::<String>().to_uppercase(),"verification_uri":origin,"verification_uri_complete":format!("{origin}?{query}"),"expires_in":300,"interval":2})
        }
        "kilocode" => {
            let (data, status) = post_json(
                state,
                "https://api.kilo.ai/api/device-auth/codes",
                json!({}),
                HashMap::new(),
            )
            .await?;
            if status == 429 {
                return Err("too many pending authorization requests, try again later".into());
            }
            if status != 200 {
                return Err(format!("device auth initiation failed: status {status}"));
            }
            json!({"device_code":str_value(&data,&["code"]),"user_code":str_value(&data,&["code"]),"verification_uri":str_value(&data,&["verificationUrl"]),"verification_uri_complete":str_value(&data,&["verificationUrl"]),"expires_in":300,"interval":3})
        }
        "github" | "grok-cli" | "kimi" => {
            let (url, form, headers, label) = match provider {
                "github" => (
                    "https://github.com/login/device/code",
                    vec![
                        ("client_id", "Iv1.b507a08c87ecfe98"),
                        ("scope", "read:user"),
                    ],
                    HashMap::new(),
                    "device code request failed",
                ),
                "grok-cli" => (
                    "https://auth.x.ai/oauth2/device/code",
                    vec![
                        ("client_id", "b1a00492-073a-47ea-816f-4c329264a828"),
                        (
                            "scope",
                            "openid profile email offline_access grok-cli:access api:access conversations:read conversations:write",
                        ),
                        ("referrer", "grok-build"),
                    ],
                    HashMap::from([(
                        "User-Agent".into(),
                        "grok-pager/1.0.44 grok-shell/1.0.44 (linux; x86_64)".into(),
                    )]),
                    "grok CLI device code request failed",
                ),
                _ => (
                    "https://auth.kimi.com/api/oauth/device_authorization",
                    vec![("client_id", "17e5f671-d194-4dfb-9706-5516cb48c098")],
                    kimi_headers(""),
                    "device code request failed",
                ),
            };
            let (data, status) = post_form(state, url, &form, headers.clone()).await?;
            if status != 200 {
                return Err(format!("{label}: status {status}"));
            }
            if provider == "kimi" {
                session.insert("deviceId".into(), headers["X-Msh-Device-Id"].clone().into());
            }
            Value::Object(data)
        }
        "nous" => {
            let (data, status) = post_form(
                state,
                "https://portal.nousresearch.com/api/oauth/device/code",
                &[
                    ("client_id", "hermes-cli"),
                    ("scope", "inference:invoke inference:mint_agent_key"),
                ],
                HashMap::new(),
            )
            .await?;
            if status != 200 {
                return Err(format!(
                    "nous device code request failed: HTTP {status} {}",
                    str_value(&data, &["error", "error_description", "message"])
                ));
            }
            let code = str_value(&data, &["device_code"]);
            let user_code = str_value(&data, &["user_code"]);
            let uri = str_value(&data, &["verification_uri", "verification_url"]);
            if code.is_empty() || user_code.is_empty() || uri.is_empty() {
                return Err(format!(
                    "nous device code response unusable (HTTP {status})"
                ));
            }
            json!({"device_code":code,"user_code":user_code,"verification_uri":uri,"verification_uri_complete":if str_value(&data,&["verification_uri_complete"]).is_empty(){uri.clone()}else{str_value(&data,&["verification_uri_complete"])},"expires_in":data.get("expires_in").and_then(Value::as_i64).filter(|n|*n>0).unwrap_or(900),"interval":data.get("interval").and_then(Value::as_i64).filter(|n|*n>0).unwrap_or(5)})
        }
        "kiro" => {
            let region = if region.trim().is_empty() {
                "us-east-1"
            } else {
                region
            };
            if !valid_region(region) {
                return Err("invalid region".into());
            }
            let start_url = if start_url.trim().is_empty() {
                "https://view.awsapps.com/start"
            } else {
                start_url
            };
            let auth_method = if auth_method == "idc" {
                "idc"
            } else {
                "builder-id"
            };
            let url = format!("https://oidc.{region}.amazonaws.com/client/register");
            let (reg,status)=post_json(state,&url,json!({"clientName":"kiro-oauth-client","clientType":"public","scopes":["codewhisperer:completions","codewhisperer:analysis","codewhisperer:conversations"],"grantTypes":["urn:ietf:params:oauth:grant-type:device_code","refresh_token"],"issuerUrl":"https://identitycenter.amazonaws.com/ssoins-722374e8c3c8e6c6"}),HashMap::new()).await?;
            if status != 200 {
                return Err(format!("client registration failed: status {status}"));
            }
            let (dev,status)=post_json(state,&format!("https://oidc.{region}.amazonaws.com/device_authorization"),json!({"clientId":str_value(&reg,&["clientId"]),"clientSecret":str_value(&reg,&["clientSecret"]),"startUrl":start_url}),HashMap::new()).await?;
            if status != 200 {
                return Err(format!("device authorization failed: status {status}"));
            }
            session=json!({"clientId":str_value(&reg,&["clientId"]),"clientSecret":str_value(&reg,&["clientSecret"]),"region":region,"authMethod":auth_method,"startUrl":start_url}).as_object().cloned().unwrap_or_default();
            json!({"device_code":str_value(&dev,&["deviceCode"]),"user_code":str_value(&dev,&["userCode"]),"verification_uri":str_value(&dev,&["verificationUri"]),"verification_uri_complete":str_value(&dev,&["verificationUriComplete"]),"expires_in":dev.get("expiresIn").cloned().unwrap_or(Value::Null),"interval":dev.get("interval").and_then(Value::as_i64).filter(|v|*v>0).unwrap_or(5)})
        }
        "codebuddy-cn" | "codebuddy-intl" | "workbuddy" => {
            let (base, ua, domain, platform, label) = match (provider, provider == "workbuddy") {
                ("workbuddy", true) => (
                    "https://www.workbuddy.ai",
                    "WorkBuddy/5.5.6",
                    "www.workbuddy.ai",
                    "CLI",
                    "WorkBuddy",
                ),
                ("codebuddy-intl", false) => (
                    "https://www.codebuddy.ai",
                    "IDE/2.63.2 CodeBuddy/2.63.2",
                    "www.codebuddy.ai",
                    "ide",
                    "CodeBuddy",
                ),
                _ => (
                    "https://copilot.tencent.com",
                    "CLI/2.63.2 CodeBuddy/2.63.2",
                    "copilot.tencent.com",
                    "CLI",
                    "CodeBuddy",
                ),
            };
            let mut headers = HashMap::from([
                ("User-Agent".into(), ua.into()),
                ("X-Requested-With".into(), "XMLHttpRequest".into()),
                ("X-Domain".into(), domain.into()),
                ("X-No-Authorization".into(), "true".into()),
                ("X-No-User-Id".into(), "true".into()),
                ("X-Product".into(), "SaaS".into()),
            ]);
            if provider == "workbuddy" {
                headers.insert("X-IDE-Type".into(), "WorkBuddy".into());
                headers.insert("X-IDE-Name".into(), "WorkBuddy".into());
                headers.insert("X-IDE-Version".into(), "5.5.6".into());
            }
            if provider != "workbuddy" {
                headers.insert("X-No-Enterprise-Id".into(), "true".into());
            }
            let (data, status) = post_json(
                state,
                &format!("{base}/v2/plugin/auth/state?platform={platform}"),
                if provider == "workbuddy" {
                    json!({"platform":"CLI"})
                } else {
                    json!({})
                },
                headers,
            )
            .await?;
            if status != 200 {
                return Err(format!("{label} state request failed: status {status}"));
            }
            let inner = data.get("data").and_then(Value::as_object);
            let code = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
            let state_code = inner
                .and_then(|m| m.get("state"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let auth_url = inner
                .and_then(|m| m.get("authUrl").or_else(|| m.get("url")))
                .and_then(Value::as_str)
                .unwrap_or("");
            if code != 0 || state_code.is_empty() || auth_url.is_empty() {
                return Err(format!(
                    "{label} state error: {}",
                    str_value(&data, &["msg"])
                ));
            }
            session = Map::new();
            Value::Object(Map::from_iter([
                ("device_code".into(), json!(state_code)),
                ("user_code".into(), json!("")),
                ("verification_uri".into(), json!(auth_url)),
                ("verification_uri_complete".into(), json!(auth_url)),
                ("interval".into(), json!(5)),
            ]))
        }
        "opencode-go" | "opencode-zen" => {
            opencode_start_at(state, "https://opencode.ai/console").await?
        }
        "muse" => json!(super::device_muse::start(state).await?),
        "glm" => json!(super::device_glm::start(state).await?),
        "zcode" => json!(super::device_zcode::start(state).await?),
        "opendesign" => json!(super::device_opendesign::start(state, opendesign_endpoints).await?),
        "minimax-code" | "minimax-code-global" => {
            return Err(format!("{provider} device flow not yet ported"));
        }
        _ => return Err("unsupported provider".into()),
    };
    let mut out = result.as_object().cloned().unwrap_or_default();
    if !out.contains_key("session") {
        out.insert("session".into(), Value::Object(session));
    }
    Ok(out)
}

/// Kimi device-flow identity headers (Go `kimiHeaders`); a blank id mints a fresh one.
pub(super) fn kimi_headers(device_id: &str) -> HashMap<String, String> {
    let device_id = match device_id.trim() {
        "" => Uuid::new_v4().to_string(),
        id => id.to_owned(),
    };
    HashMap::from([
        ("X-Msh-Platform".into(), "9router".into()),
        ("X-Msh-Version".into(), "1.0".into()),
        ("X-Msh-Device-Name".into(), "unknown".into()),
        ("X-Msh-Device-Model".into(), "server".into()),
        ("X-Msh-Device-Id".into(), device_id),
    ])
}

pub(super) async fn opencode_start_at(state: &ApiState, origin: &str) -> Result<Value, String> {
    let (data, status) = post_json(
        state,
        &format!("{origin}/auth/device/code"),
        json!({"client_id":"opencode-cli","supports_org_scope":true}),
        HashMap::from([("User-Agent".into(), "opencode/1.18.31".into())]),
    )
    .await?;
    if status != 200 {
        let detail = data
            .get("error")
            .and_then(Value::as_object)
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("no detail");
        return Err(format!(
            "OpenCode Console device code request failed (HTTP {status}): {detail}"
        ));
    }
    let code = str_value(&data, &["device_code"]);
    let user_code = str_value(&data, &["user_code"]);
    let uri = str_value(&data, &["verification_uri"]);
    if code.is_empty() || user_code.is_empty() || uri.is_empty() {
        return Err("OpenCode Console device code response is missing device credentials".into());
    }
    let complete = str_value(&data, &["verification_uri_complete", "verification_uri"]);
    Ok(json!({
        "device_code":code,
        "user_code":user_code,
        "verification_uri":absolute_console_url_at(origin, &uri),
        "verification_uri_complete":absolute_console_url_at(origin, &complete),
        "expires_in":data.get("expires_in").and_then(Value::as_i64).filter(|v|*v>0).unwrap_or(600),
        "interval":data.get("interval").and_then(Value::as_i64).filter(|v|*v>0).unwrap_or(5),
        "session": {}
    }))
}

pub(super) fn absolute_console_url_at(origin: &str, value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        return String::new();
    }
    if value.starts_with("https://") || value.starts_with("http://") {
        value.into()
    } else {
        format!(
            "{}/{}",
            origin.trim_end_matches('/'),
            value.trim_start_matches('/')
        )
    }
}
pub(super) async fn post_json(
    state: &ApiState,
    url: &str,
    body: Value,
    headers: HashMap<String, String>,
) -> Result<(Map<String, Value>, u16), String> {
    let mut request = state
        .http
        .post(endpoint(url).as_ref())
        .header("Accept", "application/json")
        .json(&body);
    for (key, value) in headers {
        request = request.header(key, value);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    let data = serde_json::from_slice::<Map<String, Value>>(&bytes).map_err(|_| {
        format!(
            "invalid JSON: {}",
            String::from_utf8_lossy(&bytes)
                .lines()
                .next()
                .unwrap_or_default()
                .chars()
                .take(200)
                .collect::<String>()
        )
    })?;
    Ok((data, status))
}
pub(super) async fn post_form(
    state: &ApiState,
    url: &str,
    form: &[(&str, &str)],
    headers: HashMap<String, String>,
) -> Result<(Map<String, Value>, u16), String> {
    let mut request = state
        .http
        .post(endpoint(url).as_ref())
        .header("Accept", "application/json")
        .form(form);
    for (key, value) in headers {
        request = request.header(key, value);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    let data = serde_json::from_slice::<Map<String, Value>>(&bytes).unwrap_or_else(|_| {
        Map::from_iter([(
            "_raw".into(),
            Value::String(String::from_utf8_lossy(&bytes).into_owned()),
        )])
    });
    Ok((data, status))
}
pub(super) fn valid_region(region: &str) -> bool {
    let mut parts = region.split('-');
    matches!((parts.next(),parts.next(),parts.next(),parts.next()),(Some(a),Some(b),Some(c),None) if a.len()==2 && a.bytes().all(|b|b.is_ascii_lowercase()) && !b.is_empty() && b.bytes().all(|b|b.is_ascii_lowercase()) && (1..=2).contains(&c.len()) && c.bytes().all(|b|b.is_ascii_digit()))
}
