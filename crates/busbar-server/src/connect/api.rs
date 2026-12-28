//! Go `connect_api.go`: the dashboard requests the command makes. Errors name
//! the fault and never carry the password or a key.

use std::collections::BTreeMap;

use http::{HeaderValue, Method, header};
use busbar_api::media::clientconfig::{Tool, ToolError};
use serde::Deserialize;

use super::{
    ConnectArgs, ConnectOptions, ConnectReport,
    errors::{ConnectError, Kind},
    password::{PASSWORD_ENV_VAR, PasswordOptions, process_env, read_connect_password},
    redirect::{ConnectClient, ConnectRequest},
    saved::{default_key_name, save_password, saved_password, saved_path},
};

fn invalid(detail: impl std::fmt::Display) -> ConnectError {
    ConnectError::new(Kind::InvalidUrl, detail)
}

/// Runs the dashboard login and returns the session cookie and the API key to
/// use. The saved password is written only when `--save` was given.
pub(super) async fn connect_login(
    client: &ConnectClient,
    server: &str,
    args: &ConnectArgs,
    opts: &mut ConnectOptions<'_>,
    report: &mut ConnectReport,
) -> Result<(String, String), ConnectError> {
    let env = opts.env.clone().unwrap_or_else(process_env);
    let mut password = opts.password.clone();
    let mut saved = String::new();
    if password.is_empty() {
        password = saved_password(server, &env);
        saved = password.clone();
    }
    if password.is_empty() {
        let warn: Option<&mut dyn std::io::Write> = match opts.out.as_mut() {
            Some(out) => Some(&mut **out),
            None => None,
        };
        password = read_connect_password(PasswordOptions {
            env: Some(env.clone()),
            stdin: opts.stdin,
            is_tty: opts.is_tty,
            warn,
            ..Default::default()
        })?;
    }

    let cookie = match connect_do_login(client, server, &password).await {
        Ok(cookie) => cookie,
        Err(error) if !saved.is_empty() => {
            return Err(error.suffixed(&format!(
                " (saved password may be stale; delete {} or pass {PASSWORD_ENV_VAR})",
                saved_path(&env).display()
            )));
        }
        Err(error) => return Err(error),
    };
    if args.save && password != saved {
        let path = save_password(server, &password, &env)?;
        report.saved_password_file = path.display().to_string();
    }

    let name = if args.key_name.is_empty() {
        default_key_name()
    } else {
        args.key_name.clone()
    };
    let key = connect_get_or_create_key(client, server, &cookie, &name).await?;
    Ok((cookie, key))
}

/// Posts the password and returns the session cookie. The body is JSON, so the
/// redirect policy's body check is what keeps the password from following a
/// cross-origin hop.
async fn connect_do_login(
    client: &ConnectClient,
    server: &str,
    password: &str,
) -> Result<String, ConnectError> {
    let body = serde_json::to_vec(&serde_json::json!({ "password": password }))
        .map_err(|error| invalid(format!("encode login: {error}")))?;
    let mut request = ConnectRequest::new(Method::POST, &format!("{server}/api/auth/login"))?;
    request
        .headers
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    request.body = body;
    let response = client.do_request(request).await?;
    if response.status != 200 {
        return Err(invalid(format!("login failed ({})", response.status)));
    }
    for value in response.headers.get_all(header::SET_COOKIE) {
        let Ok(text) = value.to_str() else { continue };
        let pair = text.split(';').next().unwrap_or_default();
        if let Some((name, value)) = pair.split_once('=')
            && name.trim() == "auth_token"
            && !value.trim().is_empty()
        {
            return Ok(format!("auth_token={}", value.trim()));
        }
    }
    Err(invalid("login returned no session cookie"))
}

#[derive(Deserialize)]
struct KeyList {
    keys: Option<Vec<KeyItem>>,
}

#[derive(Deserialize)]
struct KeyItem {
    name: Option<String>,
    key: Option<String>,
    #[serde(rename = "isActive")]
    is_active: Option<bool>,
}

#[derive(Deserialize)]
struct CreatedKey {
    key: Option<String>,
}

/// Reuses the named key when the server lists it, otherwise creates it. Only the
/// name travels; the key never leaves the response body.
async fn connect_get_or_create_key(
    client: &ConnectClient,
    server: &str,
    cookie: &str,
    name: &str,
) -> Result<String, ConnectError> {
    let (status, body) =
        connect_request(client, Method::GET, &format!("{server}/api/keys"), cookie, None).await?;
    if status != 200 {
        return Err(invalid(format!("listing API keys failed ({status})")));
    }
    let list: KeyList = serde_json::from_slice(&body)
        .map_err(|error| invalid(format!("parse key list: {error}")))?;
    for item in list.keys.unwrap_or_default() {
        let key = item.key.unwrap_or_default();
        if item.name.as_deref() == Some(name) && !key.is_empty() && item.is_active.unwrap_or(true) {
            return Ok(key);
        }
    }
    let payload = serde_json::to_vec(&serde_json::json!({ "name": name }))
        .map_err(|error| invalid(format!("encode key create: {error}")))?;
    let (status, body) = connect_request(
        client,
        Method::POST,
        &format!("{server}/api/keys"),
        cookie,
        Some(payload),
    )
    .await?;
    if status != 200 && status != 201 {
        return Err(invalid(format!("creating API key failed ({status})")));
    }
    match serde_json::from_slice::<CreatedKey>(&body) {
        Ok(CreatedKey { key: Some(key) }) if !key.is_empty() => Ok(key),
        _ => Err(invalid("created key carried no secret")),
    }
}

/// The model choices the operator already made on the server, one route per
/// selected client. Only model ids are taken, never the server's baseUrl or
/// apiKey, which belong to that host. The cookie is the session the login just
/// obtained; a caller that skipped the login has none, the route answers 401 and
/// the table stays empty.
pub(super) async fn connect_server_models(
    client: &ConnectClient,
    server: &str,
    cookie: &str,
    tools: &[Tool],
) -> BTreeMap<&'static str, String> {
    let mut models = BTreeMap::new();
    for tool in tools {
        // claude takes its models per tier, read by connect_claude_tiers.
        if *tool == Tool::Claude {
            continue;
        }
        if let Some(model) = connect_tool_model(client, server, cookie, tool.id()).await {
            models.insert(tool.id(), model);
        }
    }
    models
}

#[derive(Deserialize)]
struct SettingsReply {
    #[serde(rename = "currentConfig")]
    current_config: Option<CurrentConfig>,
}

#[derive(Deserialize)]
struct CurrentConfig {
    model: Option<String>,
    tiers: Option<BTreeMap<String, Option<String>>>,
}

async fn settings_reply(
    client: &ConnectClient,
    server: &str,
    cookie: &str,
    id: &str,
) -> Option<CurrentConfig> {
    let url = format!("{server}/api/cli-tools/{id}-settings");
    let (status, body) = connect_request(client, Method::GET, &url, cookie, None).await.ok()?;
    if status != 200 {
        return None;
    }
    serde_json::from_slice::<SettingsReply>(&body).ok()?.current_config
}

/// One client's own settings route, reduced to the model id the operator already
/// chose there. The "busbar/" prefix is opencode's; configs written before the rename say "9router/".
async fn connect_tool_model(
    client: &ConnectClient,
    server: &str,
    cookie: &str,
    id: &str,
) -> Option<String> {
    let model = settings_reply(client, server, cookie, id).await?.model?;
    let model = model.strip_prefix("busbar/").or_else(|| model.strip_prefix("9router/")).unwrap_or(&model);
    (!model.is_empty()).then(|| model.to_owned())
}

/// The four Claude tier models the server has set.
pub(super) async fn connect_claude_tiers(
    client: &ConnectClient,
    server: &str,
    cookie: &str,
) -> BTreeMap<String, String> {
    let tiers = settings_reply(client, server, cookie, "claude")
        .await
        .and_then(|config| config.tiers)
        .unwrap_or_default();
    tiers
        .into_iter()
        .filter_map(|(tier, model)| Some((tier, model?)))
        .filter(|(_, model)| !model.trim().is_empty())
        .collect()
}

/// The one send path: build, send through the client, drain.
async fn connect_request(
    client: &ConnectClient,
    method: Method,
    url: &str,
    cookie: &str,
    body: Option<Vec<u8>>,
) -> Result<(u16, Vec<u8>), ConnectError> {
    let mut request = ConnectRequest::new(method, url)?;
    if let Some(body) = body {
        request
            .headers
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
        request.body = body;
    }
    if !cookie.is_empty() {
        let value = HeaderValue::from_str(cookie)
            .map_err(|error| invalid(format!("build request: {error}")))?;
        request.headers.insert(header::COOKIE, value);
    }
    let response = client.do_request(request).await?;
    Ok((response.status, response.body))
}

impl From<ToolError> for ConnectError {
    fn from(error: ToolError) -> Self {
        Self::other(error.to_string())
    }
}
