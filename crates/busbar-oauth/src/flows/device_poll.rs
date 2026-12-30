use std::collections::HashMap;

use base64::Engine;
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::form_urlencoded;

use super::{DeviceTokens, str_value};

/// Go `workbuddyDefaultExpiresIn`: WorkBuddy's token mapper fallback (one year).
pub(super) const WORKBUDDY_DEFAULT_EXPIRES_IN: i64 = 31_104_000;

#[derive(Clone, Default)]
pub(super) struct QoderEndpoints {
    pub origin: Option<String>,
}

impl QoderEndpoints {
    fn rewrite(&self, url: &str) -> String {
        let Some(origin) = &self.origin else {
            return url.to_owned();
        };
        let Ok(mut url) = url::Url::parse(url) else {
            return url.to_owned();
        };
        let Ok(origin) = url::Url::parse(origin) else {
            return url.to_string();
        };
        if url.set_scheme(origin.scheme()).is_err()
            || url.set_host(origin.host_str()).is_err()
            || url.set_port(origin.port()).is_err()
        {
            return url.to_string();
        }
        url.to_string()
    }
}

pub(super) async fn poll(
    state: &ApiState,
    provider: &str,
    code: &str,
    session: &serde_json::Map<String, Value>,
    qoder_endpoints: &QoderEndpoints,
    opendesign_endpoints: &super::device_opendesign::OpenDesignEndpoints,
) -> Result<DeviceTokens, String> {
    match provider {
        "qoder" | "qoder-cn" | "qoder-team" => {
            qoder(state, provider, code, session, qoder_endpoints).await
        }
        "kilocode" => kilocode(state, code).await,
        "github" => {
            oauth_form(
                state,
                "https://github.com/login/oauth/access_token",
                &[
                    ("client_id", "Iv1.b507a08c87ecfe98"),
                    ("device_code", code),
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ],
                HashMap::new(),
                true,
            )
            .await
        }
        "grok-cli" => {
            oauth_form(
                state,
                "https://auth.x.ai/oauth2/token",
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", code),
                    ("client_id", "b1a00492-073a-47ea-816f-4c329264a828"),
                ],
                HashMap::from([(
                    "User-Agent".into(),
                    "grok-pager/1.0.44 grok-shell/1.0.44 (linux; x86_64)".into(),
                )]),
                true,
            )
            .await
        }
        "kimi" => {
            let device_id = session
                .get("deviceId")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let id = if device_id.is_empty() {
                uuid::Uuid::new_v4().to_string()
            } else {
                device_id.to_string()
            };
            oauth_form(
                state,
                "https://auth.kimi.com/api/oauth/token",
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", "17e5f671-d194-4dfb-9706-5516cb48c098"),
                    ("device_code", code),
                ],
                super::device_start::kimi_headers(&id),
                false,
            )
            .await
            .map(|mut t| {
                t.extra.insert("deviceId".into(), json!(id));
                t
            })
        }
        "kiro" => {
            let region = session
                .get("region")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .unwrap_or("us-east-1");
            if !super::device_start::valid_region(region) {
                return Err("invalid region".into());
            }
            let (data,status)=post_json(state,&format!("https://oidc.{region}.amazonaws.com/token"),json!({"clientId":str_value(session,&["clientId"]),"clientSecret":str_value(session,&["clientSecret"]),"deviceCode":code,"grantType":"urn:ietf:params:oauth:grant-type:device_code"}),HashMap::new()).await?;
            let access = str_value(&data, &["accessToken", "access_token"]);
            if access.is_empty() {
                let error = str_value(&data, &["error"]);
                return if error.is_empty() {
                    Err("authorization_pending".into())
                } else {
                    Err(format!(
                        "{error}: {}",
                        str_value(&data, &["error_description", "message"])
                    ))
                };
            }
            let mut extra = Map::from_iter([
                ("clientId".into(), json!(str_value(session, &["clientId"]))),
                (
                    "clientSecret".into(),
                    json!(str_value(session, &["clientSecret"])),
                ),
                ("region".into(), json!(region)),
                (
                    "authMethod".into(),
                    json!(str_value(session, &["authMethod"])),
                ),
                ("startUrl".into(), json!(str_value(session, &["startUrl"]))),
            ]);
            if let Some(profile) = kiro_profile(state, &access).await {
                extra.insert("profileArn".into(), json!(profile));
            }
            if status != 200
                && !data.contains_key("accessToken")
                && !data.contains_key("access_token")
            {
                return Err("authorization_pending".into());
            }
            Ok(DeviceTokens {
                access: access.clone(),
                refresh: str_value(&data, &["refreshToken", "refresh_token"]),
                email: email_from_jwt(&access),
                extra,
                ..Default::default()
            })
        }
        "codebuddy-cn" | "codebuddy-intl" | "workbuddy" => {
            let (base, ua, domain) = if provider == "codebuddy-intl" {
                (
                    "https://www.codebuddy.ai",
                    "IDE/2.63.2 CodeBuddy/2.63.2",
                    "www.codebuddy.ai",
                )
            } else if provider == "workbuddy" {
                (
                    "https://www.workbuddy.ai",
                    "WorkBuddy/5.5.6",
                    "www.workbuddy.ai",
                )
            } else {
                (
                    "https://copilot.tencent.com",
                    "CLI/2.63.2 CodeBuddy/2.63.2",
                    "copilot.tencent.com",
                )
            };
            let mut headers = HashMap::<String, String>::from([
                ("User-Agent".into(), ua.into()),
                ("X-Requested-With".into(), "XMLHttpRequest".into()),
                ("X-Domain".into(), domain.into()),
                ("X-No-Authorization".into(), "true".into()),
                ("X-No-User-Id".into(), "true".into()),
                ("X-No-Enterprise-Id".into(), "true".into()),
                ("X-No-Department-Info".into(), "true".into()),
                ("X-Product".into(), "SaaS".into()),
            ]);
            if provider == "workbuddy" {
                headers.insert("X-IDE-Type".into(), "WorkBuddy".into());
                headers.insert("X-IDE-Name".into(), "WorkBuddy".into());
                headers.insert("X-IDE-Version".into(), "5.5.6".into());
            }
            let query = form_urlencoded::Serializer::new(String::new())
                .append_pair("state", code)
                .finish();
            let response = state
                .http
                .get(super::device_start::endpoint(&format!("{base}/v2/plugin/auth/token?{query}")).as_ref())
                .headers(headers.drain().fold(
                    reqwest::header::HeaderMap::new(),
                    |mut m, (k, v)| {
                        if let (Ok(name), Ok(value)) = (
                            reqwest::header::HeaderName::from_bytes(k.as_bytes()),
                            reqwest::header::HeaderValue::from_str(&v),
                        ) {
                            m.insert(name, value);
                        }
                        m
                    },
                ))
                .header("Accept", "application/json")
                .send()
                .await
                .map_err(|e| format!("poll_failed: {e}"))?;
            if response.status().as_u16() != 200 {
                return Err("request_failed".into());
            }
            let data = response
                .json::<Map<String, Value>>()
                .await
                .map_err(|_| "request_failed".to_owned())?;
            let code_num = data.get("code").and_then(Value::as_i64).unwrap_or(-1);
            let inner = data.get("data").and_then(Value::as_object);
            if code_num == 0 {
                let access = inner
                    .map(|m| str_value(m, &["accessToken"]))
                    .unwrap_or_default();
                if !access.is_empty() {
                    // The gateway token is long-lived: when the endpoint omits an expiry, use
                    // upstream's 31_104_000s fallback instead of forcing a refresh loop.
                    let expires_in = if provider == "workbuddy" {
                        inner
                            .and_then(|m| m.get("expiresIn"))
                            .and_then(Value::as_f64)
                            .filter(|seconds| *seconds > 0.0)
                            .map_or(WORKBUDDY_DEFAULT_EXPIRES_IN, |seconds| seconds as i64)
                    } else {
                        0
                    };
                    let mut extra = Map::new();
                    if provider == "workbuddy"
                        && let Some(user_id) = super::super::pkce_core::decode_jwt_claims(&access)
                            .and_then(|claims| {
                                claims
                                    .get("sub")
                                    .or_else(|| claims.get("userId"))
                                    .or_else(|| claims.get("user_id"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|id| !id.is_empty())
                                    .map(str::to_owned)
                            })
                    {
                        extra.insert("userId".into(), json!(user_id));
                    }
                    return Ok(DeviceTokens {
                        access,
                        refresh: inner
                            .map(|m| str_value(m, &["refreshToken"]))
                            .unwrap_or_default(),
                        expires_in,
                        extra,
                        ..Default::default()
                    });
                }
            }
            if code_num == 11217 {
                return Err("authorization_pending".into());
            }
            Err(str_value(&data, &["msg", "error"]))
        }
        "nous" => nous(state, code).await,
        "muse" => super::device_muse::poll(state, code).await,
        "glm" => super::device_glm::poll(state, session, code).await,
        "zcode" => super::device_zcode::poll(state, session, code).await,
        "opendesign" => {
            super::device_opendesign::poll(state, session, code, opendesign_endpoints).await
        }
        "opencode-go" | "opencode-zen" => opencode(state, code).await,
        "minimax-code" | "minimax-code-global" => {
            Err(format!("{provider} device poll not yet ported"))
        }
        _ => Err("unsupported provider".into()),
    }
}

async fn nous(state: &ApiState, code: &str) -> Result<DeviceTokens, String> {
    let form = [
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("client_id", "hermes-cli"),
        ("device_code", code),
    ];
    let response = state
        .http
        .post(super::device_start::endpoint("https://portal.nousresearch.com/api/oauth/token").as_ref())
        .header("Accept", "application/json")
        .form(&form)
        .send()
        .await
        .map_err(|error| format!("poll_failed: {error}"))?;
    let status = response.status().as_u16();
    let data = response
        .json::<Map<String, Value>>()
        .await
        .unwrap_or_default();
    let error = str_value(&data, &["error"]);
    if error == "authorization_pending" || error == "slow_down" {
        return Err(error);
    }
    if !error.is_empty() {
        return Err(format!(
            "{error}: {}",
            str_value(&data, &["error_description"])
        ));
    }
    if !(200..300).contains(&status) {
        return Err(format!("unexpected HTTP status: {status}"));
    }
    let access = str_value(&data, &["access_token"]);
    if access.is_empty() {
        return Err("no access_token in the Nous token reply".into());
    }
    let refresh = str_value(&data, &["refresh_token"]);
    let expires_in = data
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .unwrap_or(3600);
    let mut tokens = DeviceTokens {
        access: access.clone(),
        refresh,
        expires_in,
        ..Default::default()
    };
    if let Ok((key, _)) = post_json(
        state,
        "https://portal.nousresearch.com/api/oauth/agent-key",
        json!({"min_ttl_seconds":7200}),
        HashMap::from([("Authorization".into(), format!("Bearer {access}"))]),
    )
    .await
    {
        let api_key = str_value(&key, &["api_key"]);
        if !api_key.is_empty() {
            tokens.extra.insert("apiKey".into(), json!(api_key));
            tokens.extra.insert(
                "inferenceBaseUrl".into(),
                json!("https://inference-api.nousresearch.com/v1"),
            );
            for (source, target) in [
                ("key_id", "agentKeyId"),
                ("expires_at", "agentKeyExpiresAt"),
            ] {
                if let Some(value) = key.get(source).filter(|value| !value.is_null()) {
                    tokens.extra.insert(target.into(), value.clone());
                }
            }
        }
    }
    Ok(tokens)
}

async fn kilocode(state: &ApiState, code: &str) -> Result<DeviceTokens, String> {
    let response = state
        .http
        .get(format!("https://api.kilo.ai/api/device-auth/codes/{code}"))
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|error| format!("poll_failed: {error}"))?;
    match response.status().as_u16() {
        202 => return Err("authorization_pending".into()),
        403 => return Err("access_denied: authorization denied by user".into()),
        410 => return Err("expired_token: authorization code expired".into()),
        _ => {}
    }
    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("poll_failed: {error}"))?;
    if status != 200 {
        return Err(format!("poll_failed: {status}"));
    }
    let data = serde_json::from_slice::<Map<String, Value>>(&bytes)
        .map_err(|_| "poll_failed: invalid JSON".to_owned())?;
    if str_value(&data, &["status"]) != "approved" || str_value(&data, &["token"]).is_empty() {
        return Err("authorization_pending".into());
    }
    let access = str_value(&data, &["token"]);
    let email = str_value(&data, &["userEmail"]);
    let mut tokens = DeviceTokens {
        access: access.clone(),
        email,
        ..Default::default()
    };
    if let Ok(profile) = get_json(
        state,
        "https://api.kilo.ai/api/profile",
        HashMap::from([("Authorization".into(), format!("Bearer {access}"))]),
    )
    .await
        && let Some(org) = profile
            .get("organizations")
            .and_then(Value::as_array)
            .and_then(|orgs| orgs.first())
            .and_then(Value::as_object)
            .map(|org| str_value(org, &["id"]))
    {
        tokens.extra.insert("orgId".into(), json!(org));
    }
    Ok(tokens)
}

async fn qoder(
    state: &ApiState,
    provider: &str,
    code: &str,
    session: &serde_json::Map<String, Value>,
    endpoints: &QoderEndpoints,
) -> Result<DeviceTokens, String> {
    let verifier = str_value(session, &["verifier"]);
    if code.is_empty() || verifier.is_empty() {
        return Err("invalid_request: missing nonce/verifier".into());
    }
    let base = if provider == "qoder" {
        "https://openapi.qoder.sh"
    } else {
        "https://openapi.qoder.com.cn"
    };
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("nonce", code)
        .append_pair("verifier", &verifier)
        .append_pair("challenge_method", "S256")
        .finish();
    let response = state
        .http
        .get(endpoints.rewrite(&format!("{base}/api/v1/deviceToken/poll?{query}")))
        .header("Accept", "application/json")
        .header("User-Agent", "Go-http-client/2.0")
        .send()
        .await
        .map_err(|e| format!("poll_failed: {e}"))?;
    if response.status().as_u16() == 202 || response.status().as_u16() == 404 {
        return Err("authorization_pending".into());
    }
    let status = response.status().as_u16();
    let bytes = response
        .bytes()
        .await
        .map_err(|error| format!("poll_failed: {error}"))?;
    let data = serde_json::from_slice::<Map<String, Value>>(&bytes)
        .map_err(|_| "poll_failed: invalid JSON".to_owned())?;
    if status != 200 {
        return Err(format!("poll_failed: HTTP {status}"));
    }
    let error = str_value(&data, &["errorCode"]);
    if !error.is_empty() {
        return if error == "NotFound" || error == "DeviceTokenNonceRequired" {
            Err("authorization_pending".into())
        } else {
            Err(format!("poll_failed: {error}"))
        };
    }
    let access = str_value(&data, &["token"]);
    if access.is_empty() {
        return Err("poll_failed: no token".into());
    }
    let ui = get_json(
        state,
        &endpoints.rewrite(&format!("{base}/api/v1/userinfo")),
        HashMap::from([
            ("Authorization".into(), format!("Bearer {access}")),
            ("User-Agent".into(), "Go-http-client/2.0".into()),
        ]),
    )
    .await
    .unwrap_or_default()
    .as_object()
    .cloned()
    .unwrap_or_default();
    let uid = first_string(&data, &["user_id", "id"])
        .or_else(|| first_string(&ui, &["id", "userId", "user_id"]))
        .unwrap_or_default();
    if uid.is_empty() {
        return Err(
            "MISSING_UID: the Qoder connection has no user id; reconnect the Qoder account".into(),
        );
    }
    let mut extra = Map::from_iter([
        ("userId".into(), json!(uid)),
        ("machineId".into(), json!(derive_qoder_machine_id(&uid))),
    ]);
    if let Some((id, name)) = qoder_org(&ui) {
        extra.insert("organizationId".into(), json!(id.clone()));
        extra.insert("orgId".into(), json!(id));
        if !name.is_empty() {
            extra.insert("orgName".into(), json!(name));
        }
    }
    let email = first_string(&ui, &["email"]).unwrap_or_else(|| format!("qoder-user-{uid}"));
    let mut result = DeviceTokens {
        access,
        refresh: str_value(&data, &["refresh_token"]),
        email,
        name: first_string(&ui, &["name", "username"]).unwrap_or_default(),
        expires_in: data
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|v| *v > 0)
            .unwrap_or(2592000),
        extra,
        ..Default::default()
    };
    apply_qoder_team_identity(provider, &mut result);
    Ok(result)
}

pub(super) async fn oauth_form(
    state: &ApiState,
    url: &str,
    form: &[(&str, &str)],
    headers: HashMap<String, String>,
    with_identity: bool,
) -> Result<DeviceTokens, String> {
    let mut request = state
        .http
        .post(super::device_start::endpoint(url).as_ref())
        .header("Accept", "application/json")
        .form(form);
    for (key, value) in headers {
        request = request.header(key, value);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("poll_failed: {e}"))?;
    let data = response
        .json::<Map<String, Value>>()
        .await
        .unwrap_or_default();
    let error = str_value(&data, &["error"]);
    if error == "authorization_pending" || error == "slow_down" {
        let interval = data.get("interval").and_then(Value::as_i64).unwrap_or(0);
        return Err(if interval > 0 {
            format!("interval:{interval}")
        } else {
            error
        });
    }
    let access = str_value(&data, &["access_token"]);
    if access.is_empty() {
        return if error.is_empty() {
            Err("authorization_pending".into())
        } else {
            Err(format!(
                "{error}: {}",
                str_value(&data, &["error_description"])
            ))
        };
    }
    let mut t = DeviceTokens {
        access: access.clone(),
        refresh: str_value(&data, &["refresh_token"]),
        ..Default::default()
    };
    if with_identity && url.contains("github.com") {
        let user = get_json(
            state,
            "https://api.github.com/user",
            HashMap::from([
                ("Authorization".into(), format!("Bearer {access}")),
                ("X-GitHub-Api-Version".into(), "2022-11-28".into()),
                ("User-Agent".into(), "GitHubCopilotChat/0.26.7".into()),
            ]),
        )
        .await
        .unwrap_or_default();
        let user = user.as_object().cloned().unwrap_or_default();
        t.email = str_value(&user, &["email"]);
        t.name = str_value(&user, &["name", "login"]);
        t.extra.insert(
            "githubUserId".into(),
            user.get("id").cloned().unwrap_or(Value::Null),
        );
        t.extra
            .insert("githubLogin".into(), json!(str_value(&user, &["login"])));
        t.extra
            .insert("githubName".into(), json!(str_value(&user, &["name"])));
        t.extra
            .insert("githubEmail".into(), json!(str_value(&user, &["email"])));
    }
    Ok(t)
}

async fn opencode(state: &ApiState, code: &str) -> Result<DeviceTokens, String> {
    opencode_at(state, "https://opencode.ai/console", code).await
}

pub(super) async fn opencode_at(
    state: &ApiState,
    origin: &str,
    code: &str,
) -> Result<DeviceTokens, String> {
    let (data, status) = post_json(state, &format!("{origin}/auth/device/token"), json!({"grant_type":"urn:ietf:params:oauth:grant-type:device_code","device_code":code,"client_id":"opencode-cli"}), HashMap::from([("User-Agent".into(),"opencode/1.18.31".into())])).await.map_err(|error| format!("authorization_pending: {error}"))?;
    let error = data
        .get("error")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| {
            data.get("error")
                .and_then(Value::as_object)
                .and_then(|object| object.get("message"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    if error == "authorization_pending" || error == "slow_down" {
        return Err(error);
    }
    if status != 200 && error.is_empty() {
        return Err(format!(
            "poll_failed: Console token endpoint returned status {status}"
        ));
    }
    let access = str_value(&data, &["access_token"]);
    if access.is_empty() {
        return if error.is_empty() {
            Err("authorization_pending".into())
        } else if ["expired_token", "access_denied", "invalid_grant"].contains(&error.as_str()) {
            Err(format!(
                "{error}: {}",
                str_value(&data, &["error_description"])
            ))
        } else {
            Err("authorization_pending".into())
        };
    }
    let extra = Map::from_iter([
        ("authMethod".into(), json!("oauth")),
        ("server".into(), json!("https://opencode.ai/console")),
    ]);
    let member = get_json(
        state,
        &format!("{origin}/api/user"),
        HashMap::from([
            ("Authorization".into(), format!("Bearer {access}")),
            ("User-Agent".into(), "opencode/1.18.31".into()),
        ]),
    )
    .await
    .unwrap_or_default();
    let member = member.as_object().cloned().unwrap_or_default();
    let mut t = DeviceTokens {
        access: access.clone(),
        refresh: str_value(&data, &["refresh_token"]),
        email: member
            .get("email")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        expires_in: data
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|value| *value > 0)
            .unwrap_or(0),
        extra,
        ..Default::default()
    };
    if let Some(account) = member.get("id") {
        t.extra.insert("accountId".into(), account.clone());
    }
    if let Ok(orgs) = get_json(
        state,
        &format!("{origin}/api/orgs"),
        HashMap::from([
            ("Authorization".into(), format!("Bearer {access}")),
            ("User-Agent".into(), "opencode/1.18.31".into()),
        ]),
    )
    .await
    {
        let list = orgs
            .as_array()
            .or_else(|| orgs.get("orgs").and_then(Value::as_array));
        if let Some(org) = list.and_then(|orgs| {
            orgs.iter()
                .filter_map(Value::as_object)
                .find(|org| {
                    org.get("id").and_then(Value::as_str)
                        == data.get("org_id").and_then(Value::as_str)
                })
                .or_else(|| {
                    orgs.iter()
                        .filter_map(Value::as_object)
                        .min_by_key(|org| (str_value(org, &["name"]), str_value(org, &["id"])))
                })
        }) {
            let id = str_value(org, &["id"]);
            if !id.is_empty() {
                t.extra.insert("orgId".into(), json!(id));
                t.extra
                    .insert("orgName".into(), json!(str_value(org, &["name"])));
            }
        }
    }
    Ok(t)
}

pub(super) async fn post_json(
    state: &ApiState,
    url: &str,
    body: Value,
    headers: HashMap<String, String>,
) -> Result<(Map<String, Value>, u16), String> {
    let mut request = state
        .http
        .post(super::device_start::endpoint(url).as_ref())
        .header("Accept", "application/json")
        .json(&body);
    for (k, v) in headers {
        request = request.header(k, v);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    let data = response
        .json::<Map<String, Value>>()
        .await
        .unwrap_or_default();
    Ok((data, status))
}
pub(super) async fn get_json(
    state: &ApiState,
    url: &str,
    headers: HashMap<String, String>,
) -> Result<Value, String> {
    let mut request = state
        .http
        .get(super::device_start::endpoint(url).as_ref())
        .header("Accept", "application/json");
    for (k, v) in headers {
        request = request.header(k, v);
    }
    request
        .send()
        .await
        .map_err(|e| e.to_string())?
        .json::<Value>()
        .await
        .map_err(|e| e.to_string())
}
fn first_string(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        map.get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    })
}
pub(super) fn apply_qoder_team_identity(provider: &str, tokens: &mut DeviceTokens) {
    if provider != "qoder-team" {
        return;
    }
    let Some(org) = tokens
        .extra
        .get("orgName")
        .or_else(|| tokens.extra.get("orgId"))
        .and_then(Value::as_str)
    else {
        return;
    };
    if !tokens.email.ends_with(&format!(" ({org})")) {
        tokens.email.push_str(&format!(" ({org})"));
    }
    if !tokens.name.is_empty() && !tokens.name.ends_with(&format!(" · {org}")) {
        tokens.name.push_str(&format!(" · {org}"));
    }
}

pub(super) fn qoder_org(user: &Map<String, Value>) -> Option<(String, String)> {
    let nested = user.get("organization").and_then(Value::as_object);
    let id = first_string(
        user,
        &["organization_id", "organizationId", "orgId", "org_id"],
    )
    .or_else(|| nested.and_then(|v| first_string(v, &["id", "org_id", "orgId"])))?;
    let name = first_string(
        user,
        &[
            "organization_name",
            "organizationName",
            "orgName",
            "org_name",
        ],
    )
    .or_else(|| nested.and_then(|v| first_string(v, &["name", "org_name", "orgName"])))
    .unwrap_or_default();
    Some((id, name))
}
pub(super) fn derive_qoder_machine_id(seed: &str) -> String {
    let digest = Sha256::digest([b"qoder-machine\0".as_slice(), seed.as_bytes()].concat());
    let hex = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!(
        "{}-{}-5{}-a{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

fn email_from_jwt(token: &str) -> String {
    let Some(payload) = token.split('.').nth(1) else {
        return String::new();
    };
    let Ok(bytes) = base64::engine::general_purpose::URL_SAFE.decode(payload) else {
        return String::new();
    };
    let Ok(claims) = serde_json::from_slice::<Value>(&bytes) else {
        return String::new();
    };
    ["email", "unique_name", "preferred_username", "sub"]
        .into_iter()
        .filter_map(|key| claims.get(key).and_then(Value::as_str))
        .find(|value| value.contains('@'))
        .unwrap_or_default()
        .to_owned()
}
async fn kiro_profile(state: &ApiState, token: &str) -> Option<String> {
    let response = state
        .http
        .post("https://codewhisperer.us-east-1.amazonaws.com/ListAvailableProfiles")
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .json(&json!({"maxResults":10}))
        .send()
        .await
        .ok()?;
    let data = response.json::<Map<String, Value>>().await.ok()?;
    data.get("profiles")?.as_array()?.iter().find_map(|item| {
        item.get("arn")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    })
}
