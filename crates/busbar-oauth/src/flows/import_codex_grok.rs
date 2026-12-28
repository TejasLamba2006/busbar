use super::{jwt_claims, save_connection};
use axum::{
    Json, Router, body::Bytes, extract::State, http::StatusCode, response::IntoResponse,
    routing::post,
};
use chrono::{Duration, Utc};
use busbar_api::ApiState;
use serde_json::{Map, Value, json};

pub(super) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/api/oauth/grok-cli/bulk-import", post(import_bulk))
        .with_state(state)
}

fn parse_items(raw: &[u8]) -> Result<Vec<Map<String, Value>>, String> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| "invalid JSON payload: must be object or array")?
        .trim();
    if text.is_empty() {
        return Err("empty request body".into());
    }
    if let Ok(items) = serde_json::from_str::<Vec<Map<String, Value>>>(text) {
        return Ok(items);
    }
    if let Ok(object) = serde_json::from_str::<Map<String, Value>>(text) {
        for key in ["accounts", "tokens"] {
            if let Some(Value::Array(items)) = object.get(key) {
                return Ok(items.iter().filter_map(Value::as_object).cloned().collect());
            }
        }
        return Ok(vec![object]);
    }
    if !text.starts_with('[') {
        let wrapped = format!(
            "[{}]",
            text.replace("}\r\n{", "},{")
                .replace("}\n{", "},{")
                .replace("}{", "},{")
                .trim_end_matches(',')
        );
        if let Ok(items) = serde_json::from_str::<Vec<Map<String, Value>>>(&wrapped) {
            return Ok(items);
        }
    }
    Err("invalid JSON payload: must be object or array".into())
}

fn text(map: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| map.get(*key).and_then(Value::as_str))
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn email_from_jwt(token: &str) -> String {
    let Some(claims) = jwt_claims(token) else {
        return String::new();
    };
    ["email", "unique_name", "preferred_username", "sub"]
        .iter()
        .filter_map(|key| claims.get(*key).and_then(Value::as_str))
        .find(|value| value.contains('@'))
        .unwrap_or_default()
        .to_owned()
}

async fn import_bulk(State(state): State<ApiState>, body: Bytes) -> axum::response::Response {
    let items = match parse_items(&body) {
        Ok(items) if !items.is_empty() => items,
        Ok(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"invalid request payload: invalid JSON payload: must be object or array"})),
            )
                .into_response();
        }
        Err(error) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":format!("invalid request payload: {error}")})),
            )
                .into_response();
        }
    };
    let total = items.len();
    let mut results = Vec::with_capacity(total);
    let mut success = 0usize;
    for (index, item) in items.into_iter().enumerate() {
        let access = text(&item, &["access_token", "accessToken"]);
        if access.is_empty() {
            results.push(
                json!({"index":index,"ok":false,"error":"missing access_token / accessToken"}),
            );
            continue;
        }
        let refresh = text(&item, &["refresh_token", "refreshToken"]);
        let id_token = text(&item, &["id_token", "idToken"]);
        let email = {
            let provided = text(&item, &["email"]);
            if !provided.is_empty() {
                provided
            } else {
                let from_id = email_from_jwt(&id_token);
                if from_id.is_empty() {
                    email_from_jwt(&access)
                } else {
                    from_id
                }
            }
        };
        let name = {
            let provided = text(&item, &["displayName", "name"]);
            if !provided.is_empty() {
                provided
            } else if !email.is_empty() {
                email.clone()
            } else {
                "Grok CLI Account".into()
            }
        };
        let expires_at = {
            let provided = text(&item, &["expires_at", "expiresAt"]);
            if !provided.is_empty() {
                provided
            } else {
                item.get("expires_in")
                    .or_else(|| item.get("expiresIn"))
                    .and_then(Value::as_i64)
                    .filter(|seconds| *seconds > 0)
                    .map(|seconds| {
                        (Utc::now() + Duration::seconds(seconds))
                            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                    })
                    .unwrap_or_default()
            }
        };
        let id = format!(
            "grok-cli-oauth-{}",
            uuid::Uuid::new_v4().simple().to_string()[..12].to_owned()
        );
        let mut psd = Map::from_iter([("authMethod".into(), json!("device_code"))]);
        if !id_token.is_empty() {
            psd.insert("idToken".into(), json!(id_token));
        }
        if !email.is_empty() {
            psd.insert("email".into(), json!(email));
        }
        if let Some(Value::Object(extra)) = item.get("providerSpecificData") {
            psd.extend(extra.clone());
        }
        let mut data = Map::from_iter([
            ("accessToken".into(), json!(access)),
            ("providerSpecificData".into(), json!(psd)),
        ]);
        if !refresh.is_empty() {
            data.insert("refreshToken".into(), json!(refresh));
        }
        if !expires_at.is_empty() {
            data.insert("expiresAt".into(), json!(expires_at));
        }
        if !email.is_empty() {
            data.insert("email".into(), json!(email));
        }
        match save_connection(&state, "grok-cli", &id, &name, &data).await {
            Ok(()) => {
                success += 1;
                results.push(json!({"index":index,"ok":true,"id":id,"email":email}));
            }
            Err(error) => results.push(json!({"index":index,"ok":false,"error":error})),
        }
    }
    Json(json!({"total":total,"success":success,"failed":total-success,"results":results}))
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::routes;
    use crate::test_support::test_state;
    use axum::{body::Body, http::Request};
    use serde_json::Value;
    use tower::ServiceExt;

    // go: internal/handlers/oauth/grokcli_bulk_test.go::TestHandleOAuthGrokCliBulkImport_Array
    #[tokio::test]
    async fn imports_token_array_and_persists_both_connections() {
        let (state, _dir) = test_state();
        let response = routes(state.clone()).oneshot(
            Request::builder().method("POST").uri("/api/oauth/grok-cli/bulk-import")
                .header("content-type", "application/json")
                .body(Body::from(r#"[{"access_token":"token-1","refresh_token":"refresh-1","email":"user1@x.ai"},{"accessToken":"token-2","refreshToken":"refresh-2","displayName":"User 2 Account"}]"#)).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
        let result: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["total"], 2);
        assert_eq!(result["success"], 2);
        assert_eq!(result["failed"], 0);
        assert_eq!(result["results"][0]["email"], "user1@x.ai");
        assert_eq!(state.repo.get_provider_connections("grok-cli", false).unwrap().len(), 2);
    }

    // go: internal/handlers/oauth/grokcli_bulk_test.go::TestHandleOAuthGrokCliBulkImport_WrappedAndConcatenated
    #[tokio::test]
    async fn imports_wrapped_and_concatenated_payloads() {
        let (state, _dir) = test_state();
        let app = routes(state.clone());
        for (body, expected) in [
            (r#"{"accounts":[{"access_token":"tok-a","email":"a@x.ai"}]}"#, 1),
            (r#"{"access_token":"tok-b","email":"b@x.ai"}{"access_token":"tok-c","email":"c@x.ai"}"#, 2),
        ] {
            let response = app.clone().oneshot(
                Request::builder().method("POST").uri("/api/oauth/grok-cli/bulk-import")
                    .header("content-type", "application/json").body(Body::from(body)).unwrap()
            ).await.unwrap();
            assert_eq!(response.status(), axum::http::StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 8192).await.unwrap();
            let result: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(result["success"], expected);
        }
        assert_eq!(state.repo.get_provider_connections("grok-cli", false).unwrap().len(), 3);
    }

    // go: internal/handlers/oauth/grokcli_bulk_test.go::TestHandleOAuthGrokCliBulkImport_Invalid
    #[tokio::test]
    async fn rejects_invalid_bulk_payload() {
        let (state, _dir) = test_state();
        let response = routes(state).oneshot(
            Request::builder().method("POST").uri("/api/oauth/grok-cli/bulk-import")
                .header("content-type", "application/json").body(Body::from("invalid json")).unwrap()
        ).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    }
}
