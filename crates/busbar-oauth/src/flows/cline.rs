//! Cline and ClinePass sign-in (Go `handlers/oauth/cline.go`).

use super::{
    pkce_core::{connection_display_name, encode_query, random_string, sha256_base64, short_hash},
    redirect::{callback_redirect_uri, exchange_redirect_uri},
};
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{
    Engine as _, alphabet,
    engine::{GeneralPurpose, GeneralPurposeConfig},
};
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};

/// Cline's endpoints; replaceable so the flow can be pointed at a test issuer.
#[derive(Clone)]
pub(crate) struct ClineEndpoints {
    pub authorize_url: String,
    pub token_url: String,
}

impl Default for ClineEndpoints {
    fn default() -> Self {
        Self {
            authorize_url: "https://api.cline.bot/api/v1/auth/authorize".into(),
            token_url: "https://api.cline.bot/api/v1/auth/token".into(),
        }
    }
}

const UNSUPPORTED: &str = "unsupported provider (want cline|clinepass)";

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

fn cline_provider(provider: &str) -> Option<&'static str> {
    match provider {
        "clinepass" => Some("clinepass"),
        "" | "cline" => Some("cline"),
        _ => None,
    }
}

/// GET /api/oauth/cline/authorize
pub(crate) fn authorize(
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    endpoints: &ClineEndpoints,
) -> Response {
    let get = |key: &str| query.get(key).map_or("", String::as_str);
    let Some(provider) = cline_provider(get("provider")) else {
        return error(StatusCode::BAD_REQUEST, UNSUPPORTED);
    };
    let state = match get("state") {
        "" => random_string(32),
        given => given.to_owned(),
    };
    let verifier = random_string(64);
    let challenge = sha256_base64(&verifier);
    let redirect_uri = callback_redirect_uri(Some(get("redirect_uri")), headers);
    let params = BTreeMap::from([
        ("client_type", "extension".to_owned()),
        ("callback_url", redirect_uri.clone()),
        ("redirect_uri", redirect_uri.clone()),
    ]);
    let auth_url = format!("{}?{}", endpoints.authorize_url, encode_query(&params));
    Json(json!({
        "url": auth_url,
        "authUrl": auth_url,
        "state": state,
        "codeVerifier": verifier,
        "codeChallenge": challenge,
        "redirectUri": redirect_uri,
        "flowType": "authorization_code",
        "callbackPath": "/callback",
        "provider": provider,
    }))
    .into_response()
}

fn pad_base64(text: &str) -> String {
    let missing = (4 - text.len() % 4) % 4;
    format!("{text}{}", "=".repeat(missing))
}

/// Go's decoders accept non-zero trailing bits; the strict defaults would reject real codes.
fn engine(alphabet: &alphabet::Alphabet) -> GeneralPurpose {
    GeneralPurpose::new(
        alphabet,
        GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
    )
}

/// The JSON bundle inside a pasted code: base64url, else standard base64, cut at its last `}`
/// (the extension appends a trailing segment).
fn decode_bundle(code: &str) -> Option<Value> {
    let padded = pad_base64(code.trim());
    let raw = engine(&alphabet::URL_SAFE)
        .decode(&padded)
        .or_else(|_| engine(&alphabet::STANDARD).decode(&padded))
        .ok()?;
    let end = raw.iter().rposition(|byte| *byte == b'}')?;
    serde_json::from_slice(&raw[..=end]).ok()
}

/// `(accessToken, refreshToken)` when the pasted code already is the token bundle.
pub(crate) fn decode_cline_code(code: &str) -> Option<(String, String)> {
    let mut trimmed = code.trim().to_owned();
    if let Some(end) = trimmed.find('}')
        && let Ok(raw) = engine(&alphabet::STANDARD).decode(pad_base64(&trimmed[..=end]))
    {
        trimmed = String::from_utf8_lossy(&raw).into_owned();
    }
    let bundle = decode_bundle(&trimmed)?;
    let text = |key: &str| {
        bundle
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let access = text("accessToken");
    (!access.is_empty()).then(|| (access, text("refreshToken")))
}

/// `(email, firstName, lastName)` of the account named in the bundle, when it carries them.
pub(crate) fn decode_cline_identity(code: &str) -> (String, String, String) {
    let bundle = decode_bundle(code).unwrap_or(Value::Null);
    let text = |key: &str| {
        bundle
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    (text("email"), text("firstName"), text("lastName"))
}

/// Identity headers upstream expects from the extension (Go `providers.ClineIdentityHeaders`).
pub(crate) fn identity_headers() -> Vec<(&'static str, String)> {
    let version = env!("CARGO_PKG_VERSION");
    vec![
        ("HTTP-Referer", "https://cline.bot".into()),
        ("X-Title", "Cline".into()),
        ("User-Agent", format!("9Router/{version}")),
        (
            "X-PLATFORM",
            std::env::consts::OS.replace("windows", "win32"),
        ),
        ("X-PLATFORM-VERSION", "v22.0.0".into()),
        ("X-CLIENT-TYPE", "9router".into()),
        ("X-CLIENT-VERSION", version.into()),
        ("X-CORE-VERSION", version.into()),
        ("X-IS-MULTIROOT", "false".into()),
    ]
}

fn truncate_token_body(body: &[u8]) -> String {
    String::from_utf8_lossy(&body[..body.len().min(200)]).into_owned()
}

async fn exchange_cline_code(
    state: &ApiState,
    token_url: &str,
    code: &str,
    verifier: &str,
    redirect_uri: &str,
) -> Result<(String, String), String> {
    let mut request = state
        .http
        .post(token_url)
        .json(&json!({
            "code": code,
            "code_verifier": verifier,
            "redirect_uri": redirect_uri,
            "grant_type": "authorization_code",
            "client_type": "extension",
        }))
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(15));
    for (name, value) in identity_headers() {
        request = request.header(name, value);
    }
    let response = request.send().await.map_err(|reason| reason.to_string())?;
    let status = response.status();
    let body = response
        .bytes()
        .await
        .map_err(|reason| reason.to_string())?;
    if status != StatusCode::OK {
        return Err(format!(
            "status {}: {}",
            status.as_u16(),
            truncate_token_body(&body)
        ));
    }
    let parsed: Value = serde_json::from_slice(&body).map_err(|reason| reason.to_string())?;
    if parsed.get("success").and_then(Value::as_bool) != Some(true)
        && let Some(failure) = parsed.get("error").filter(|failure| !failure.is_null())
    {
        let text = failure
            .as_str()
            .map_or_else(|| failure.to_string(), str::to_owned);
        if !text.is_empty() {
            return Err(text);
        }
    }
    let pick = |nested: &str, top: &str| {
        let value = parsed
            .pointer(nested)
            .and_then(Value::as_str)
            .unwrap_or_default();
        if value.is_empty() {
            parsed.get(top).and_then(Value::as_str).unwrap_or_default()
        } else {
            value
        }
        .to_owned()
    };
    Ok((
        pick("/data/accessToken", "accessToken"),
        pick("/data/refreshToken", "refreshToken"),
    ))
}

/// POST /api/oauth/cline/exchange
pub(crate) async fn exchange(
    state: &ApiState,
    body: &[u8],
    headers: &HeaderMap,
    endpoints: &ClineEndpoints,
) -> Response {
    let request: Value =
        serde_json::from_slice(&body[..body.len().min(1 << 20)]).unwrap_or(Value::Null);
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let Some(provider) = cline_provider(text("provider")) else {
        return error(StatusCode::BAD_REQUEST, UNSUPPORTED);
    };
    let code = text("code");
    if code.is_empty() {
        return error(StatusCode::BAD_REQUEST, "missing code parameter");
    }
    let redirect_uri = exchange_redirect_uri(headers, text("redirectUri"), text("redirect_uri"));
    let (access_token, refresh_token) = match decode_cline_code(code) {
        Some(tokens) => tokens,
        None => {
            if text("codeVerifier").is_empty() {
                return error(StatusCode::BAD_REQUEST, "missing codeVerifier parameter");
            }
            match exchange_cline_code(
                state,
                &endpoints.token_url,
                code,
                text("codeVerifier"),
                &redirect_uri,
            )
            .await
            {
                Ok(tokens) => tokens,
                Err(reason) => {
                    tracing::warn!(provider, %reason, "cline token exchange failed");
                    return error(
                        StatusCode::BAD_GATEWAY,
                        format!("Cline token exchange failed: {reason}"),
                    );
                }
            }
        }
    };
    if access_token.is_empty() {
        return error(
            StatusCode::BAD_GATEWAY,
            "missing accessToken in token response",
        );
    }
    let (email, first_name, last_name) = decode_cline_identity(code);
    let full_name = format!("{} {}", first_name.trim(), last_name.trim());
    let name = connection_display_name(provider, text("name"), &email, full_name.trim());
    let connection_id = format!("{provider}-{}", short_hash(&access_token));
    let mut data = Map::new();
    data.insert("apiKey".into(), json!(access_token));
    data.insert("accessToken".into(), json!(access_token));
    if !refresh_token.is_empty() {
        data.insert("refreshToken".into(), json!(refresh_token));
    }
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    data.insert(
        "providerSpecificData".into(),
        json!({"authMethod": "authorization_code", "firstName": first_name, "lastName": last_name}),
    );
    let _lock = busbar_chat::service::lock_oauth_connection(&connection_id).await;
    let saved = match state.repo.get_provider_connection_by_id(&connection_id) {
        Ok(Some(existing)) => {
            let old: Value = serde_json::from_str(&existing.data).unwrap_or(Value::Null);
            let parked = old.get("testStatus").and_then(Value::as_str) == Some("reauth_required");
            if refresh_token.is_empty() && !parked
                && let Some(old) = serde_json::from_str::<Value>(&existing.data)
                    .ok()
                    .and_then(|old| old.get("refreshToken")?.as_str().map(str::to_owned))
                    .filter(|old| !old.is_empty())
            {
                data.insert("refreshToken".into(), json!(old));
            }
            busbar_chat::service::clear_oauth_park(&mut data);
            serde_json::to_string(&data)
                .map_err(|reason| reason.to_string())
                .and_then(|encoded| {
                    state
                        .repo
                        .replace_provider_connection_payload(&connection_id, &name, &encoded)
                        .map_err(|reason| reason.to_string())
                })
        }
        _ => state
            .repo
            .create_provider_connection(&connection_id, provider, "oauth", &name, None, &data)
            .map_err(|reason| reason.to_string()),
    };
    if let Err(reason) = saved {
        tracing::error!(conn = %connection_id, %reason, "save cline connection failed");
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save connection: {reason}"),
        );
    }
    Json(json!({
        "status": "authorized",
        "id": connection_id,
        "connectionId": connection_id,
        "provider": provider,
        "name": name,
    }))
    .into_response()
}
