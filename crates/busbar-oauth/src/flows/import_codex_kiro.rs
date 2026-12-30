use axum::{
    Json, Router, body::Bytes, extract::State, http::StatusCode, response::IntoResponse,
    routing::post,
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use url::Url;

use busbar_api::ApiState;

use super::{connection_id, save_connection, success_response};

pub(super) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/kiro/import-cli-proxy", post(import_cli_proxy))
        .route("/api/oauth/kiro/import", post(import_refresh_token))
        .route(
            "/api/oauth/kiro/auto-import",
            axum::routing::get(auto_import),
        )
        .with_state(state)
}

async fn auto_import() -> axum::response::Response {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    let cache = home.join(".aws/sso/cache");
    let Ok(entries) = std::fs::read_dir(&cache) else {
        return Json(json!({"found":false,"error":"Kiro token not found in AWS SSO cache. Please login to Kiro IDE first."})).into_response();
    };
    let mut entries = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .collect::<Vec<_>>();
    entries.sort_by_key(|entry| entry.file_name() != "kiro-auth-token.json");
    for entry in entries {
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(data) = serde_json::from_slice::<Map<String, Value>>(&bytes) else {
            continue;
        };
        let refresh = data
            .get("refreshToken")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !refresh.starts_with("aorAAAAAG") {
            continue;
        }
        let client_hash = data
            .get("clientIdHash")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let registration = std::fs::read(cache.join(format!("{client_hash}.json")))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .unwrap_or(Value::Null);
        let optional = |key: &str| data.get(key).filter(|v| !v.is_null()).cloned();
        let region = optional("region");
        let auth_method = optional("authMethod");
        return Json(json!({"found":true,"refreshToken":refresh,"source":entry.file_name(),"clientId":registration.get("clientId"),"clientSecret":registration.get("clientSecret"),"region":region,"authMethod":auth_method,"profileArn":null})).into_response();
    }
    Json(json!({"found":false,"error":"Kiro token not found in AWS SSO cache. Please login to Kiro IDE first."})).into_response()
}

fn first_str(map: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| map.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn decode_claims(token: &str) -> Option<Map<String, Value>> {
    super::jwt_claims(token)
}

fn expiry_from_token(token: &str) -> Option<String> {
    let exp = decode_claims(token)?.get("exp")?.as_i64()?;
    DateTime::from_timestamp(exp, 0)
        .map(|value| value.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn normalize_scope(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(scope)) => scope.split_whitespace().collect::<Vec<_>>().join(" "),
        Some(Value::Array(scopes)) => scopes
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

// Tuple order follows access, refresh, email, expiry, and provider metadata from the import wire data.
#[allow(clippy::type_complexity, reason = "keep parsed import fields in the existing flow without changing its signature")]
fn normalize_external_auth(
    raw: &Map<String, Value>,
) -> Result<(String, String, String, String, Map<String, Value>), String> {
    if raw.is_empty() {
        return Err("CLIProxyAPI auth JSON is required".into());
    }
    let method = first_str(raw, &["auth_method", "authMethod"]);
    if !method.is_empty() && method != "external_idp" {
        return Err("Only external_idp Kiro auth is supported by this importer".into());
    }
    let access = first_str(raw, &["access_token", "accessToken"]);
    let refresh = first_str(raw, &["refresh_token", "refreshToken"]);
    let client_id = first_str(raw, &["client_id", "clientId"]);
    let endpoint = first_str(raw, &["token_endpoint", "tokenEndpoint"]);
    let Ok(url) = Url::parse(&endpoint) else {
        return Err(if endpoint.is_empty() {
            "token_endpoint is required"
        } else {
            "token_endpoint must be a valid URL"
        }
        .into());
    };
    if url.scheme() != "https" {
        return Err("token_endpoint must use https".into());
    }
    if ![
        "login.microsoftonline.com",
        "login.microsoft.com",
        "login.windows.net",
    ]
    .contains(
        &url.host_str()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
    ) {
        return Err("token_endpoint must be a Microsoft login endpoint".into());
    }
    let profile_arn = first_str(raw, &["profile_arn", "profileArn"]);
    let mut region = first_str(raw, &["region"]);
    if region.is_empty() {
        region = "us-east-1".into();
    }
    let scope = normalize_scope(raw.get("scopes").or_else(|| raw.get("scope")));
    for (value, message) in [
        (access.as_str(), "access_token is required"),
        (refresh.as_str(), "refresh_token is required"),
        (client_id.as_str(), "client_id is required"),
        (scope.as_str(), "scopes is required"),
        (profile_arn.as_str(), "profile_arn is required"),
    ] {
        if value.is_empty() {
            return Err(message.into());
        }
    }
    let email = first_str(raw, &["email"]);
    let email = if email.is_empty() {
        decode_claims(&access)
            .and_then(|claims| {
                ["email", "unique_name", "preferred_username", "sub"]
                    .iter()
                    .find_map(|key| {
                        claims
                            .get(*key)
                            .and_then(Value::as_str)
                            .filter(|s| s.contains('@'))
                            .map(str::to_owned)
                    })
            })
            .unwrap_or_default()
    } else {
        email
    };
    let expires_at = ["expired", "expires_at", "expiresAt"]
        .iter()
        .find_map(|key| {
            raw.get(*key)
                .and_then(Value::as_str)
                .and_then(|s| DateTime::parse_from_rfc3339(s.trim()).ok())
                .map(|time| {
                    time.with_timezone(&Utc)
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                })
        })
        .or_else(|| {
            ["expires_in", "expiresIn"].iter().find_map(|key| {
                raw.get(*key)
                    .and_then(Value::as_i64)
                    .filter(|n| *n > 0)
                    .map(|seconds| {
                        (Utc::now() + chrono::Duration::seconds(seconds))
                            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                    })
            })
        })
        .or_else(|| expiry_from_token(&access))
        .unwrap_or_else(|| {
            (Utc::now() + chrono::Duration::hours(1))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        });
    let psd = Map::from_iter([
        ("profileArn".into(), json!(profile_arn)),
        ("region".into(), json!(region)),
        ("authMethod".into(), json!("external_idp")),
        ("provider".into(), json!("CLIProxyAPI")),
        ("clientId".into(), json!(client_id)),
        ("tokenEndpoint".into(), json!(url.as_str())),
        ("scope".into(), json!(scope)),
    ]);
    Ok((access, refresh, email, expires_at, psd))
}

async fn import_cli_proxy(
    State(state): axum::extract::State<ApiState>,
    body: Bytes,
) -> axum::response::Response {
    let Ok(mut body) = serde_json::from_slice::<Map<String, Value>>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid JSON body"})),
        )
            .into_response();
    };
    for key in ["cliProxyAuth", "auth", "json"] {
        if let Some(Value::Object(inner)) = body.get(key)
            && !inner.is_empty()
        {
            body = inner.clone();
            break;
        }
        if let Some(Value::String(inner)) = body.get(key)
            && let Ok(parsed) = serde_json::from_str::<Map<String, Value>>(inner)
            && !parsed.is_empty()
        {
            body = parsed;
            break;
        }
    }
    let (access, refresh, email, expires_at, psd) = match normalize_external_auth(&body) {
        Ok(normalized) => normalized,
        Err(error) => {
            return (StatusCode::BAD_REQUEST, Json(json!({"error":error}))).into_response();
        }
    };
    let id = connection_id("kiro", &access);
    let name = if email.is_empty() {
        "Kiro".into()
    } else {
        format!("Kiro ({email})")
    };
    let mut data = Map::from_iter([
        ("apiKey".into(), json!(access)),
        ("accessToken".into(), json!(access)),
        ("refreshToken".into(), json!(refresh)),
        ("expiresAt".into(), json!(expires_at)),
        ("providerSpecificData".into(), json!(psd)),
    ]);
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    if let Err(error) = save_connection(&state, "kiro", &id, &name, &data).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("failed to save connection: {error}")})),
        )
            .into_response();
    }
    Json(success_response("kiro", &id, &name, &email)).into_response()
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct KiroImportRequest {
    refresh_token: String,
    #[serde(default)]
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    region: String,
    #[serde(default)]
    auth_method: String,
    #[serde(default)]
    profile_arn: String,
}

async fn import_refresh_token(
    State(state): axum::extract::State<ApiState>,
    body: Bytes,
) -> axum::response::Response {
    let Ok(request) = serde_json::from_slice::<KiroImportRequest>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid JSON body"})),
        )
            .into_response();
    };
    let refresh = request.refresh_token.trim();
    if refresh.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"Refresh token is required"})),
        )
            .into_response();
    }
    let region = if request.region.trim().is_empty() {
        "us-east-1"
    } else {
        request.region.trim()
    };
    let is_idc = !request.client_id.trim().is_empty() && !request.client_secret.trim().is_empty();
    let specific = if is_idc {
        Map::from_iter([
            ("clientId".into(), json!(request.client_id.trim())),
            ("clientSecret".into(), json!(request.client_secret.trim())),
            ("region".into(), json!(region)),
        ])
    } else {
        Map::new()
    };
    let input = Map::from_iter([
        ("refreshToken".into(), json!(refresh)),
        ("providerSpecificData".into(), json!(specific)),
    ]);
    let refreshed = match state.token_refresher.refresh("kiro", &input).await {
        Ok(token) if !token.access_token.is_empty() => token,
        Ok(_) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":"token validation failed: empty access token"})),
            )
                .into_response();
        }
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":format!("token validation failed: {error}")})),
            )
                .into_response();
        }
    };
    let email = super::jwt_claims(&refreshed.access_token)
        .and_then(|claims| {
            claims
                .get("email")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let auth_method = if is_idc {
        "idc"
    } else if !request.auth_method.trim().is_empty() && request.auth_method.trim() != "idc" {
        request.auth_method.trim()
    } else {
        "imported"
    };
    let name = if email.is_empty() {
        "Kiro".to_owned()
    } else {
        format!("Kiro ({email})")
    };
    let mut psd = Map::from_iter([
        ("profileArn".into(), json!(request.profile_arn.trim())),
        ("authMethod".into(), json!(auth_method)),
        (
            "provider".into(),
            json!(if is_idc { "Enterprise" } else { "Imported" }),
        ),
    ]);
    if is_idc {
        psd.insert("clientId".into(), json!(request.client_id.trim()));
        psd.insert("clientSecret".into(), json!(request.client_secret.trim()));
        psd.insert("region".into(), json!(region));
    }
    let expires_at = refreshed
        .expires_at
        .and_then(|seconds| {
            chrono::DateTime::from_timestamp(seconds, 0)
                .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        })
        .unwrap_or_else(|| {
            (Utc::now() + chrono::Duration::hours(1))
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        });
    let mut data = Map::from_iter([
        ("apiKey".into(), json!(refreshed.access_token)),
        ("accessToken".into(), json!(refreshed.access_token)),
        (
            "refreshToken".into(),
            json!(
                refreshed
                    .refresh_token
                    .unwrap_or_else(|| refresh.to_owned())
            ),
        ),
        ("expiresAt".into(), json!(expires_at)),
        ("providerSpecificData".into(), json!(psd)),
    ]);
    if !email.is_empty() {
        data.insert("email".into(), json!(email));
    }
    let id = connection_id("kiro", &refreshed.access_token);
    if let Err(error) = save_connection(&state, "kiro", &id, &name, &data).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":format!("failed to save connection: {error}")})),
        )
            .into_response();
    }
    Json(success_response("kiro", &id, &name, &email)).into_response()
}

#[cfg(test)]
mod tests {
    use super::{connection_id, normalize_external_auth};
    use crate::test_support::test_state;
    use axum::{body::Body, http::Request};
    use serde_json::{Map, json};
    use tower::ServiceExt;

    // go: internal/handlers/oauth/oauth_test.go::TestNormalizeKiroExternalIDPAuth_Valid
    #[test]
    fn normalize_external_idp_checks_https_microsoft_and_claims() {
        let raw = serde_json::from_value::<Map<String, serde_json::Value>>(json!({
            "access_token":"at", "refresh_token":"rt", "client_id":"client",
            "token_endpoint":"https://login.microsoftonline.com/tenant/oauth2/token",
            "profile_arn":"arn:aws:codewhisperer:eu-west-1:123:profile/p", "scope":["openid", "profile"]
        })).expect("valid JSON map");
        let normalized = normalize_external_auth(&raw).expect("valid IdP auth");
        assert_eq!(normalized.4["authMethod"], "external_idp");
        assert_eq!(normalized.4["scope"], "openid profile");
    }

    // go: internal/handlers/oauth/oauth_test.go::TestNormalizeKiroExternalIDPAuth_RejectsNonHTTPS
    #[test]
    fn normalize_external_idp_rejects_non_https_endpoint() {
        let raw = serde_json::from_value::<Map<String, serde_json::Value>>(json!({
            "access_token":"at", "refresh_token":"rt", "client_id":"client",
            "token_endpoint":"http://login.microsoftonline.com/token",
            "profile_arn":"arn", "scope":"openid"
        }))
        .expect("valid JSON map");
        assert_eq!(
            normalize_external_auth(&raw).unwrap_err(),
            "token_endpoint must use https"
        );
    }

    #[tokio::test]
    // Keep the test module scoped to route behavior, avoiding a stale production helper import.
    async fn cli_proxy_import_clears_parked_account_through_route() {
        let (state, _dir) = test_state();
        let id = connection_id("kiro", "fresh-access");
        let parked = Map::from_iter([
            ("accessToken".into(), json!("old-access")),
            ("refreshToken".into(), json!("old-refresh")),
            ("testStatus".into(), json!("reauth_required")),
            ("oauthLockedUntil".into(), json!("2099-01-01T00:00:00Z")),
        ]);
        state.repo.create_provider_connection(&id, "kiro", "oauth", "Kiro", None, &parked).unwrap();
        let router = crate::flows::dashboard_routes(state.clone());

        let response = router.oneshot(
            Request::post("/api/oauth/kiro/import-cli-proxy")
                .header("content-type", "application/json")
                .body(Body::from(json!({
                    "access_token":"fresh-access", "refresh_token":"fresh-refresh", "client_id":"client",
                    "token_endpoint":"https://login.microsoftonline.com/tenant/oauth2/token",
                    "profile_arn":"arn:aws:codewhisperer:eu-west-1:123:profile/p", "scope":["openid", "profile"]
                }).to_string())).unwrap(),
        ).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);

        let saved = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
        let data: serde_json::Value = serde_json::from_str(&saved.data).unwrap();
        assert_eq!(data["accessToken"], "fresh-access");
        assert_eq!(data["refreshToken"], "fresh-refresh");
        assert_ne!(data["testStatus"], "reauth_required");
        assert!(data.get("oauthLockedUntil").is_none());
    }
}
