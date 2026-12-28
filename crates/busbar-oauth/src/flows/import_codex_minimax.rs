use axum::{Json, http::StatusCode, response::IntoResponse};
use base64::Engine;
use busbar_api::ApiState;
use serde_json::{Map, Value, json};
use sha2::Digest;
use std::collections::HashMap;

fn endpoint(provider: &str) -> Option<&'static str> {
    match provider {
        "minimax-code" => Some("https://account.minimax.cn"),
        "minimax-code-global" => Some("https://account.minimax.io"),
        _ => None,
    }
}

pub(super) async fn start(state: &ApiState, provider: &str) -> axum::response::Response {
    let Some(base) = endpoint(provider) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"unsupported provider for device flow"})),
        )
            .into_response();
    };
    start_at(state, provider, base).await
}

async fn start_at(state: &ApiState, provider: &str, base: &str) -> axum::response::Response {
    let verifier =
        uuid::Uuid::new_v4().simple().to_string() + &uuid::Uuid::new_v4().simple().to_string();
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()));
    let response = state
        .http
        .post(format!("{base}/oauth2/device/code"))
        .form(&[
            ("client_id", "mcode-public"),
            ("scope", "agent.default"),
            ("audience", "agent-backend"),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ])
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":format!("MiniMax device code request failed: {error}")})),
            )
                .into_response();
        }
    };
    let status = response.status().as_u16();
    if status != 200 {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error":format!("MiniMax device code request failed: HTTP {status}")})),
        )
            .into_response();
    }
    let Ok(data) = response.json::<Map<String, Value>>().await else {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error":"MiniMax device code response unusable (HTTP 200)"})),
        )
            .into_response();
    };
    let user_code = str_field(&data, &["user_code"]);
    let mut device_code = str_field(&data, &["device_code"]);
    let uri = str_field(
        &data,
        &[
            "verification_uri_complete",
            "verification_uri",
            "verification_url",
        ],
    );
    if user_code.is_empty() || uri.is_empty() {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error":"MiniMax device code response unusable (HTTP 200)"})),
        )
            .into_response();
    }
    let poll_by_user = device_code.is_empty();
    if poll_by_user {
        device_code.clone_from(&user_code);
    }
    let expires_in = deadline(&data, chrono::Utc::now().timestamp_millis());
    let interval = poll_interval(&data, poll_by_user);
    Json(json!({"device_code":device_code,"user_code":user_code,"verification_uri":uri,"verification_uri_complete":uri,"expires_in":expires_in,"interval":interval,"session":{"codeVerifier":verifier,"minimaxPollByUser":poll_by_user},"provider":provider})).into_response()
}

pub(super) async fn poll(
    state: &ApiState,
    provider: &str,
    code: &str,
    session: Option<&HashMap<String, Value>>,
) -> axum::response::Response {
    let Some(base) = endpoint(provider) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"unsupported provider for device flow"})),
        )
            .into_response();
    };
    poll_at(state, provider, base, code, session).await
}

async fn poll_at(
    state: &ApiState,
    provider: &str,
    base: &str,
    code: &str,
    session: Option<&HashMap<String, Value>>,
) -> axum::response::Response {
    if code.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"missing device_code"})),
        )
            .into_response();
    }
    let poll_by_user = session
        .and_then(|data| data.get("minimaxPollByUser"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let verifier = session
        .and_then(|data| data.get("codeVerifier"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let code_field = if poll_by_user {
        "user_code"
    } else {
        "device_code"
    };
    let mut form = vec![
        (
            "grant_type",
            "urn:ietf:params:oauth:grant-type:device_code".to_owned(),
        ),
        ("client_id", "mcode-public".to_owned()),
        (code_field, code.to_owned()),
    ];
    if !verifier.is_empty() {
        form.push(("code_verifier", verifier.to_owned()));
    }
    let response = state
        .http
        .post(format!("{base}/oauth2/token"))
        .form(&form)
        .send()
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => return Json(
            json!({"status":"error","error":format!("poll_failed: {error}"),"provider":provider}),
        )
        .into_response(),
    };
    let data = response
        .json::<Map<String, Value>>()
        .await
        .unwrap_or_default();
    token_response(state, &data, provider).await
}

async fn token_response(
    state: &ApiState,
    data: &Map<String, Value>,
    provider: &str,
) -> axum::response::Response {
    let status = str_field(data, &["status"]);
    let error = str_field(data, &["error"]);
    let pending = match status.as_str() {
        "pending" => Some("authorization_pending"),
        "slow_down" => Some("slow_down"),
        "denied" | "access_denied" => Some("access_denied: sign-in denied"),
        "expired" | "expired_token" => Some("expired_token: the sign-in window closed"),
        _ => match error.as_str() {
            "authorization_pending" => Some("authorization_pending"),
            "slow_down" => Some("slow_down"),
            _ => None,
        },
    };
    if let Some(message) = pending {
        return Json(json!({"status":if matches!(message, "authorization_pending"|"slow_down") {"pending"} else {"error"},"error":message,"provider":provider})).into_response();
    }
    if !status.is_empty() {
        return Json(json!({"status":"error","error":format!("unexpected_status:{status}"),"provider":provider})).into_response();
    }
    if !error.is_empty() {
        return Json(json!({"status":"error","error":format!("{error}: {}", str_field(data, &["error_description"])),"provider":provider})).into_response();
    }
    let access = str_field(data, &["access_token"]);
    if access.is_empty() {
        return Json(json!({"status":"pending","provider":provider})).into_response();
    }
    let refresh = str_field(data, &["refresh_token"]);
    let expires = data
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|n| *n > 0)
        .unwrap_or(3600);
    let email = access
        .split('.')
        .nth(1)
        .and_then(|segment| {
            base64::engine::general_purpose::URL_SAFE
                .decode(segment)
                .ok()
        })
        .and_then(|bytes| serde_json::from_slice::<Map<String, Value>>(&bytes).ok())
        .and_then(|claims| {
            claims
                .get("email")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let id = format!(
        "{provider}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    let name = if !email.is_empty() {
        email.clone()
    } else if provider == "minimax-code" {
        "MiniMax Code".to_owned()
    } else {
        "MiniMax Code Global".to_owned()
    };
    let specific = Map::from_iter([("authMethod".into(), json!("device_code"))]);
    // Save only after a successful token response.
    let mut stored = Map::from_iter([
        ("apiKey".into(), json!(access)),
        ("accessToken".into(), json!(access)),
        ("providerSpecificData".into(), json!(specific)),
        (
            "expiresAt".into(),
            json!((chrono::Utc::now() + chrono::Duration::seconds(expires)).to_rfc3339()),
        ),
    ]);
    if !refresh.is_empty() {
        stored.insert("refreshToken".into(), json!(refresh));
    }
    if !email.is_empty() {
        stored.insert("email".into(), json!(email));
    }
    if state
        .repo
        .create_provider_connection(&id, provider, "oauth", &name, None, &stored)
        .is_err()
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"failed to save connection"})),
        )
            .into_response();
    }
    Json(json!({"status":"authorized","id":id,"connectionId":id,"provider":provider,"name":name,"email":email})).into_response()
}

fn deadline(data: &Map<String, Value>, now_millis: i64) -> i64 {
    data.get("expires_in")
        .and_then(Value::as_i64)
        .filter(|seconds| *seconds > 0)
        .or_else(|| {
            data.get("expired_in")
                .and_then(Value::as_i64)
                .filter(|value| *value > 0)
                .map(|value| {
                    if value < 1_000_000_000_000 {
                        value
                    } else {
                        (value - now_millis).max(1000).saturating_add(999) / 1000
                    }
                })
        })
        .unwrap_or(600)
}

fn poll_interval(data: &Map<String, Value>, poll_by_user: bool) -> i64 {
    let raw = data
        .get("interval")
        .and_then(Value::as_i64)
        .filter(|value| *value > 0)
        .unwrap_or(5);
    if poll_by_user && raw >= 60 {
        (raw + 500) / 1000
    } else {
        raw
    }
}

fn str_field(data: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| data.get(*key).and_then(Value::as_str))
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::{endpoint, start_at, token_response};
    use crate::test_support::test_state;
    use axum::{Router, extract::State, routing::post};
    use base64::Engine;
    use serde_json::{Map, Value, json};
    use sha2::{Digest, Sha256};
    use std::{
        collections::HashMap,
        sync::{Arc, Mutex},
    };

    #[allow(
        clippy::type_complexity,
        reason = "test handler captures submitted form fields"
    )]
    async fn device_form(
        State(seen): State<Arc<Mutex<Option<HashMap<String, String>>>>>,
        form: axum::Form<HashMap<String, String>>,
    ) -> axum::Json<Value> {
        *seen.lock().unwrap() = Some(form.0);
        axum::Json(
            json!({"device_code":"dev-1","user_code":"ABCD-1234","verification_uri":"https://account.minimax.cn/activate","expires_in":300,"interval":5}),
        )
    }

    async fn start_reply(state: &busbar_api::ApiState, provider: &str, base: &str) -> Value {
        let response = start_at(state, provider, base).await;
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    // go: internal/handlers/oauth/minimax_code_test.go::TestMiniMaxCodeStart_SendsPKCEChallenge
    #[tokio::test]
    async fn start_sends_pkce_and_returns_poll_session() {
        let seen = Arc::new(Mutex::new(None));
        let app = Router::new().route(
            "/oauth2/device/code",
            post({
                let seen = seen.clone();
                move |form| device_form(State(seen.clone()), form)
            }),
        );
        let base = crate::test_support::serve(app).await;
        let (state, _dir) = test_state();
        let result = start_reply(&state, "minimax-code", &base).await;
        assert_eq!(result["device_code"], "dev-1");
        assert_eq!(result["user_code"], "ABCD-1234");
        assert_eq!(
            result["verification_uri"],
            "https://account.minimax.cn/activate"
        );
        assert_eq!(result["expires_in"], 300);
        assert_eq!(result["interval"], 5);
        let verifier = result
            .pointer("/session/codeVerifier")
            .and_then(Value::as_str)
            .unwrap();
        let form = seen.lock().unwrap().take().unwrap();
        assert_eq!(form["client_id"], "mcode-public");
        assert_eq!(form["scope"], "agent.default");
        assert_eq!(form["audience"], "agent-backend");
        assert_eq!(form["code_challenge_method"], "S256");
        let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(form["code_challenge"], challenge);
    }

    // go: internal/handlers/oauth/minimax_code_test.go::TestMiniMaxCodeStart_FallsBackToUserCodePolling
    #[tokio::test]
    async fn start_user_code_variant_selects_poll_and_rounds_interval() {
        let seen = Arc::new(Mutex::new(None));
        let app = Router::new().route("/oauth2/device/code", post({
            let seen = seen.clone();
            move |form: axum::Form<HashMap<String, String>>| async move {
                *seen.lock().unwrap() = Some(form.0);
                axum::Json(json!({"user_code":"XYZ-9","verification_uri":"https://account.minimax.cn/activate","interval":1500}))
            }
        }));
        let base = crate::test_support::serve(app).await;
        let (state, _dir) = test_state();
        let result = start_reply(&state, "minimax-code", &base).await;
        assert_eq!(result["device_code"], "XYZ-9");
        assert_eq!(result["interval"], 2);
        assert_eq!(result["session"]["minimaxPollByUser"], true);
        assert!(
            result["session"]["codeVerifier"]
                .as_str()
                .is_some_and(|value| !value.is_empty())
        );
        assert!(seen.lock().unwrap().is_some());
    }

    // go: internal/handlers/oauth/minimax_code_test.go::TestMiniMaxCodeDeadline
    #[test]
    fn minimax_deadline_normalizes_seconds_epochs_and_default() {
        let data = |value| serde_json::from_value::<Map<String, Value>>(value).unwrap();
        assert_eq!(
            super::deadline(
                &data(json!({"expires_in":300,"expired_in":90})),
                1_767_329_045_000
            ),
            300
        );
        assert_eq!(
            super::deadline(&data(json!({"expired_in":120})), 1_767_329_045_000),
            120
        );
        assert_eq!(
            super::deadline(
                &data(json!({"expired_in":1_767_329_135_000_i64})),
                1_767_329_045_000
            ),
            90
        );
        assert_eq!(super::deadline(&data(json!({})), 1_767_329_045_000), 600);
    }

    // go: internal/handlers/oauth/minimax_code_test.go::TestMiniMaxCodePoll_StatusEnvelope
    #[tokio::test]
    async fn minimax_poll_status_envelopes_map_to_modal_errors() {
        for (status, expected) in [
            ("pending", "authorization_pending"),
            ("slow_down", "slow_down"),
            ("denied", "access_denied: sign-in denied"),
            ("expired", "expired_token: the sign-in window closed"),
            ("weird", "unexpected_status:weird"),
        ] {
            let (state, _dir) = test_state();
            let reply = token_response(
                &state,
                &Map::from_iter([("status".into(), json!(status))]),
                "minimax-code",
            )
            .await;
            let body = response_body(reply).await;
            assert!(body.contains(expected), "{status}: {body}");
        }
        let (state, _dir) = test_state();
        let reply = token_response(
            &state,
            &Map::from_iter([("error".into(), json!("invalid_request"))]),
            "minimax-code",
        )
        .await;
        assert!(response_body(reply).await.contains("invalid_request"));
        let reply = token_response(&state, &Map::new(), "minimax-code").await;
        assert!(response_body(reply).await.contains("pending"));
    }

    async fn response_body(response: axum::response::Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    // go: internal/handlers/oauth/minimax_code_test.go::TestMiniMaxCodePoll_PostsTheRightCodeField
    #[tokio::test]
    async fn minimax_poll_posts_selected_code_field_and_pkce() {
        let seen = Arc::new(Mutex::new(Vec::<HashMap<String, String>>::new()));
        let app = Router::new().route(
            "/oauth2/token",
            post({
                let seen = seen.clone();
                move |form: axum::Form<HashMap<String, String>>| {
                    let seen = seen.clone();
                    async move {
                        seen.lock().unwrap().push(form.0);
                        axum::Json(
                            json!({"access_token":"at","refresh_token":"rt","expires_in":3600}),
                        )
                    }
                }
            }),
        );
        let base = crate::test_support::serve(app).await;
        let (state, _dir) = test_state();
        let session = HashMap::from([
            ("minimaxPollByUser".into(), json!(true)),
            ("codeVerifier".into(), json!("verifier")),
        ]);
        let response = super::poll_at(&state, "minimax-code", &base, "XYZ-9", Some(&session)).await;
        assert!(response_body(response).await.contains("authorized"));
        let form = seen.lock().unwrap().pop().unwrap();
        assert_eq!(form["user_code"], "XYZ-9");
        assert!(!form.contains_key("device_code"));
        assert_eq!(
            form["grant_type"],
            "urn:ietf:params:oauth:grant-type:device_code"
        );
        assert_eq!(form["code_verifier"], "verifier");

        let response = super::poll_at(&state, "minimax-code", &base, "dev-1", None).await;
        assert!(response_body(response).await.contains("authorized"));
        let form = seen.lock().unwrap().pop().unwrap();
        assert_eq!(form["device_code"], "dev-1");
        assert!(!form.contains_key("user_code"));
    }

    // go: internal/handlers/oauth/minimax_code_test.go::TestMiniMaxCode_DeviceFlowRegistration
    #[test]
    fn minimax_device_registration_keeps_global_provider_canonical() {
        assert!(super::super::supported("minimax-code"));
        assert!(super::super::supported("minimax-code-global"));
        assert!(!super::super::supported("minimax"));
        assert_eq!(
            super::super::canonical("minimax-code-global"),
            "minimax-code-global"
        );
    }

    #[test]
    fn minimax_site_separates_cn_and_global() {
        assert_eq!(endpoint("minimax-code"), Some("https://account.minimax.cn"));
        assert_eq!(
            endpoint("minimax-code-global"),
            Some("https://account.minimax.io")
        );
        assert_eq!(endpoint("other"), None);
    }
}
