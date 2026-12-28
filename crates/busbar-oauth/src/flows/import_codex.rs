//! Provider-specific OAuth imports and login handoffs.

use axum::{
    Json, Router, body::Bytes, extract::State, http::StatusCode, response::IntoResponse,
    routing::post,
};
use base64::Engine;
use busbar_api::ApiState;
use serde::Deserialize;
use serde_json::{Map, Value, json};

#[path = "import_codex_commandcode.rs"]
mod import_codex_commandcode;
#[path = "import_codex_grok.rs"]
mod import_codex_grok;
#[path = "import_codex_kiro.rs"]
mod import_codex_kiro;

pub fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/codex/bulk-import", post(bulk_import))
        .with_state(state.clone())
        .merge(import_codex_commandcode::routes(state.clone()))
        .merge(import_codex_grok::routes(state.clone()))
        .merge(import_codex_kiro::routes(state.clone()))
        .merge(super::loopback_routes::routes(state))
}

#[derive(Deserialize)]
struct BulkImportRequest {
    #[serde(default)]
    tokens: Vec<BulkImportToken>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BulkImportToken {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    name: String,
}

async fn bulk_import(State(state): State<ApiState>, body: Bytes) -> axum::response::Response {
    let Ok(request) = serde_json::from_slice::<BulkImportRequest>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"invalid JSON"})),
        )
            .into_response();
    };
    let mut imported = Vec::new();
    for token in request
        .tokens
        .into_iter()
        .filter(|token| !token.access_token.is_empty())
    {
        let id = format!(
            "codex-bulk-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        );
        let name = if token.name.is_empty() {
            "Codex import"
        } else {
            &token.name
        };
        let data = Map::from_iter([("accessToken".into(), Value::String(token.access_token))]);
        if save_connection(&state, "codex", &id, name, &data).await.is_ok() {
            imported.push(id);
        }
    }
    let count = imported.len();
    Json(json!({"imported":imported,"count":count})).into_response()
}

fn connection_hash(secret: &str) -> String {
    use sha2::Digest;

    let digest = sha2::Sha256::digest(secret.as_bytes());
    let mut short = String::with_capacity(12);
    for byte in &digest[..6] {
        use std::fmt::Write;
        let _ = write!(short, "{byte:02x}");
    }
    short
}

fn connection_id(prefix: &str, secret: &str) -> String {
    format!("{prefix}-{}", connection_hash(secret))
}

/// Creates the row or replaces its payload (which also drops an old re-login park). Holds the
/// connection's refresh lock, so a refresh in flight cannot overwrite the imported tokens.
async fn save_connection(
    state: &ApiState,
    provider: &str,
    id: &str,
    name: &str,
    data: &Map<String, Value>,
) -> Result<(), String> {
    let _lock = busbar_chat::service::lock_oauth_connection(id).await;
    if state
        .repo
        .get_provider_connection_by_id(id)
        .map_err(|error| error.to_string())?
        .is_some()
    {
        state
            .repo
            .update_provider_connection(id, name, None, true, data)
            .map_err(|error| error.to_string())?;
    } else {
        state
            .repo
            .create_provider_connection(id, provider, "oauth", name, None, data)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn success_response(provider: &str, id: &str, name: &str, email: &str) -> Value {
    json!({
        "success": true,
        "status": "authorized",
        "id": id,
        "connectionId": id,
        "provider": provider,
        "name": name,
        "email": email,
        "connection": {"id": id, "provider": provider, "email": email}
    })
}

/// Decode JWT claims for identity metadata only; token signature remains provider-verified.
pub(super) fn jwt_claims(token: &str) -> Option<Map<String, Value>> {
    let segment = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(segment)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(segment))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
fn string_claim<'a>(claims: &'a Map<String, Value>, key: &str) -> &'a str {
    claims.get(key).and_then(Value::as_str).unwrap_or_default()
}

#[cfg(test)]
#[derive(Default, Debug, PartialEq, Eq)]
struct CodexAccountClaims {
    email: String,
    account_id: String,
    plan_type: String,
}

#[cfg(test)]
fn codex_account_info(token: &str) -> CodexAccountClaims {
    let Some(claims) = jwt_claims(token) else {
        return CodexAccountClaims::default();
    };
    let auth = claims
        .get("https://api.openai.com/auth")
        .and_then(Value::as_object);
    let account_id = auth
        .and_then(|auth| auth.get("chatgpt_account_id"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| claims.get("account_id").and_then(Value::as_str))
        .unwrap_or_default();
    let plan_type = auth
        .and_then(|auth| auth.get("chatgpt_plan_type"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| claims.get("plan_type").and_then(Value::as_str))
        .unwrap_or_default();
    CodexAccountClaims {
        email: string_claim(&claims, "email").into(),
        account_id: account_id.into(),
        plan_type: plan_type.into(),
    }
}

#[cfg(test)]
mod tests {

    use super::{connection_hash, connection_id, jwt_claims, routes};
    use serde_json::Value;

    #[test]
    fn connection_id_is_stable_and_does_not_expose_secret() {
        let first = connection_id("provider", "secret-token");
        assert_eq!(first, connection_id("provider", "secret-token"));
        assert!(!first.contains("secret-token"));
        assert_eq!(connection_hash("secret-token").len(), 12);
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleOAuthCodexBulkImport
    #[tokio::test]
    async fn codex_bulk_import_persists_each_valid_token() {
        use axum::{body::Body, http::Request};
        use crate::test_support::test_state;
        use tower::ServiceExt;

        let (state, _dir) = test_state();
        let response = routes(state.clone()).oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/oauth/codex/bulk-import")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"tokens":[{"accessToken":"token-one"},{"accessToken":"token-two-longer"}]}"#))
                .unwrap(),
        ).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response["count"], 2);
        let connections = state.repo.get_provider_connections("codex", false).unwrap();
        assert_eq!(connections.len(), 2);
        assert!(connections.iter().any(|row| row.data.contains("token-one")));
        assert!(connections.iter().any(|row| row.data.contains("token-two-longer")));
    }
    // go: internal/handlers/oauth/oauth_test.go::TestCodexAccountInfo
    #[test]
    fn codex_account_info_matches_namespaced_and_legacy_claims() {
        use base64::Engine;

        let token_for = |claims: serde_json::Value| {
            let payload =
                base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string());
            format!("h.{payload}.s")
        };
        let cases = [
            (
                serde_json::json!({"email":"dev@example.com","https://api.openai.com/auth":{"chatgpt_account_id":"acct-primary","chatgpt_plan_type":"pro"}}),
                "dev@example.com",
                "acct-primary",
                "pro",
            ),
            (
                serde_json::json!({"email":"legacy@example.com","account_id":"acct-legacy","plan_type":"plus"}),
                "legacy@example.com",
                "acct-legacy",
                "plus",
            ),
            (
                serde_json::json!({"https://api.openai.com/auth":{"chatgpt_account_id":"acct-ns"},"account_id":"acct-root"}),
                "",
                "acct-ns",
                "",
            ),
            (
                serde_json::json!({"https://api.openai.com/auth":{"chatgpt_account_id":42}}),
                "",
                "",
                "",
            ),
        ];
        for (claims, email, account_id, plan_type) in cases {
            assert_eq!(
                super::codex_account_info(&token_for(claims)),
                super::CodexAccountClaims {
                    email: email.into(),
                    account_id: account_id.into(),
                    plan_type: plan_type.into(),
                }
            );
        }
        for token in ["", "opaque-token", "a.!!!!.c", "a.bm90IGpzb24.c"] {
            assert_eq!(
                super::codex_account_info(token),
                super::CodexAccountClaims::default()
            );
        }
    }

    #[test]
    fn jwt_claims_rejects_malformed_payload() {
        assert!(jwt_claims("a.!!!!.c").is_none());
    }
}
