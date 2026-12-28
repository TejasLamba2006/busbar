//! Go `handlers/oauth/antigravity_test.go` and `agy_acp_test.go`.

use super::google::{
    AGY_ACP, ANTIGRAVITY, GoogleEndpoints, antigravity_redirect_uri, authorize, exchange,
};
use crate::test_support::{serve, test_state};
use axum::{
    Router,
    body::Body,
    extract::Form,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tower::ServiceExt;

const REDIRECT: &str = "http://localhost:20130/callback";

fn query(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

async fn json_of(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn url_param(url: &str, key: &str) -> String {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

/// A token endpoint that insists on the code and redirect, answering with `id_token` claims.
async fn token_server(
    code: &'static str,
    id_token: &'static str,
    access: &'static str,
    refresh: &'static str,
) -> GoogleEndpoints {
    let router = Router::new().route(
        "/token",
        axum::routing::post(
            move |Form(form): Form<HashMap<String, String>>| async move {
                if form.get("redirect_uri").map(String::as_str) != Some(REDIRECT) {
                    return (StatusCode::BAD_REQUEST, "redirect mismatch").into_response();
                }
                if form.get("code").map(String::as_str) != Some(code) {
                    return (StatusCode::BAD_REQUEST, r#"{"error":"invalid_grant"}"#)
                        .into_response();
                }
                axum::Json(json!({
                    "access_token": access, "refresh_token": refresh, "expires_in": 3600,
                    "token_type": "Bearer", "id_token": id_token,
                    "scope": "https://www.googleapis.com/auth/cloud-platform",
                }))
                .into_response()
            },
        ),
    );
    GoogleEndpoints {
        token_url: format!("{}/token", serve(router).await),
        ..GoogleEndpoints::default()
    }
}

// go: internal/handlers/oauth/antigravity_test.go::TestHandleAntigravityAuthorize
#[tokio::test]
async fn authorize_builds_the_google_url() {
    let q = query(&[("state", "custom_state_123"), ("redirect_uri", REDIRECT)]);
    let (status, body) = json_of(authorize(&q, 20130, ANTIGRAVITY, &GoogleEndpoints::default())).await;
    assert_eq!(status, StatusCode::OK);
    let url = body["url"].as_str().unwrap();
    assert_eq!(
        url::Url::parse(url).unwrap().host_str(),
        Some("accounts.google.com")
    );
    assert_eq!(url_param(url, "redirect_uri"), REDIRECT);
    assert_eq!(body["redirectUri"], REDIRECT);
    assert_eq!(url_param(url, "state"), "custom_state_123");
    assert_eq!(url_param(url, "access_type"), "offline");
    assert_eq!(
        url_param(url, "scope"),
        "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile https://www.googleapis.com/auth/cclog https://www.googleapis.com/auth/experimentsandconfigs https://www.googleapis.com/auth/aicode"
    );
    assert_eq!(url_param(url, "code_challenge_method"), "S256");
    assert_eq!(url_param(url, "code_challenge").len(), 43);
    assert!(!body.to_string().contains("erifier"), "the verifier stays on the server");
    let redirect = authorize(
        &query(&[("redirect", "true")]),
        20130,
        ANTIGRAVITY,
        &GoogleEndpoints::default(),
    );
    assert_eq!(redirect.status(), StatusCode::FOUND);
    assert!(
        redirect.headers()[header::LOCATION]
            .to_str()
            .unwrap()
            .starts_with("https://accounts.google.com/")
    );
}

// go: internal/handlers/oauth/antigravity_test.go::TestGetAntigravityRedirectURI
#[test]
fn the_redirect_uri_rules() {
    assert_eq!(
        antigravity_redirect_uri(&query(&[("redirect_uri", REDIRECT)]), 20130),
        REDIRECT,
        "explicit loopback callback wins"
    );
    assert_eq!(
        antigravity_redirect_uri(
            &query(&[
                ("proxy", "1"),
                ("redirect_uri", "http://localhost:80/callback")
            ]),
            20130
        ),
        REDIRECT,
        "reverse proxy pins the callback to the gateway listener"
    );
    assert_eq!(
        antigravity_redirect_uri(&query(&[]), 20130),
        "http://localhost:8080/callback",
        "invalid callback falls back"
    );
}

// go: internal/handlers/oauth/antigravity_test.go::TestHandleAntigravityAuthorizeProxyRedirect
#[tokio::test]
async fn a_proxied_authorize_uses_the_gateway_callback() {
    let q = query(&[
        ("proxy", "1"),
        ("redirect_uri", "http://localhost:80/callback"),
        ("state", "proxy-state"),
    ]);
    let (status, body) = json_of(authorize(&q, 20130, ANTIGRAVITY, &GoogleEndpoints::default())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["redirectUri"], REDIRECT);
    assert_eq!(
        url_param(body["authUrl"].as_str().unwrap(), "redirect_uri"),
        REDIRECT
    );
}

// go: internal/handlers/oauth/antigravity_test.go::TestHandleAntigravityExchangeErrors
#[tokio::test]
async fn exchange_errors() {
    let (state, _dir) = test_state();
    let router = super::dashboard_routes(state.clone());
    let get = router
        .clone()
        .oneshot(
            Request::get("/api/oauth/antigravity/exchange")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        get.status(),
        StatusCode::METHOD_NOT_ALLOWED,
        "method must be post"
    );
    for (name, body) in [
        (
            "missing code",
            r#"{"redirectUri":"http://localhost:20130/callback"}"#,
        ),
        ("missing redirect uri", r#"{"code":"code-123"}"#),
        (
            "invalid redirect uri",
            r#"{"code":"code-123","redirectUri":"javascript:alert(1)"}"#,
        ),
    ] {
        let (status, _) = json_of(
            exchange(
                &state,
                ANTIGRAVITY,
                body.as_bytes(),
                &GoogleEndpoints::default(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
    }
}

const ACCESS: &str = "ya29.mock_access_token_xyz";

/// Google for one account: the token endpoint checks the PKCE verifier against `challenge`, and the
/// account answers are `user`, then `loads` (the last one repeats), then `setup`.
#[derive(Clone, Default)]
struct Google {
    challenge: Arc<Mutex<String>>,
    tokens: Value,
    user: Value,
    loads: Vec<Value>,
    setup: Vec<Value>,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Google {
    fn new(load: Value) -> Self {
        Self {
            tokens: json!({"access_token": ACCESS, "refresh_token": "1//mock_refresh_token_uvw", "expires_in": 3600,
                "token_type": "Bearer", "scope": "https://www.googleapis.com/auth/aicode"}),
            user: json!({"id": "1234567890", "email": "antigravity-user@gmail.com", "verified_email": true}),
            loads: vec![load],
            ..Self::default()
        }
    }

    async fn answer(self, request: axum::extract::Request) -> Response {
        let (parts, body) = request.into_parts();
        let path = parts.uri.path().to_owned();
        let raw = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        if path == "/token" {
            let form: HashMap<String, String> = url::form_urlencoded::parse(&raw).into_owned().collect();
            let verifier = form.get("code_verifier").cloned().unwrap_or_default();
            if form["redirect_uri"] != REDIRECT || super::pkce_core::sha256_base64(&verifier) != *self.challenge.lock().unwrap() {
                return (StatusCode::BAD_REQUEST, r#"{"error":"invalid_grant","error_description":"secret-detail"}"#).into_response();
            }
            return axum::Json(self.tokens).into_response();
        }
        assert_eq!(parts.headers[header::AUTHORIZATION], format!("Bearer {ACCESS}"));
        let sent = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        let mut calls = self.calls.lock().unwrap();
        let earlier = |prefix: &str| calls.iter().filter(|(path, _)| path.starts_with(prefix)).count();
        let reply = match path.as_str() {
            "/userinfo" => self.user,
            "/v1internal:loadCodeAssist" => self.loads[earlier("/v1internal:load").min(self.loads.len() - 1)].clone(),
            _ => self.setup[earlier("/v1internal:onboard") + earlier("/v1internal/")].clone(),
        };
        calls.push((path, sent));
        axum::Json(reply).into_response()
    }

    async fn serve(&self) -> GoogleEndpoints {
        let google = self.clone();
        let base = serve(Router::new().fallback(move |request: axum::extract::Request| google.clone().answer(request))).await;
        GoogleEndpoints {
            token_url: format!("{base}/token"),
            user_info_url: format!("{base}/userinfo"),
            load_url: format!("{base}/v1internal:loadCodeAssist"),
            onboard_url: format!("{base}/v1internal:onboardUser"),
            poll_every: std::time::Duration::from_millis(1),
            ..GoogleEndpoints::default()
        }
    }

    /// The whole sign-in: authorize, then the exchange the dashboard sends for its callback.
    async fn sign_in(&self, state: &busbar_api::ApiState, endpoints: &GoogleEndpoints) -> (StatusCode, Value) {
        let (_, started) = json_of(authorize(&query(&[("redirect_uri", REDIRECT)]), 20130, ANTIGRAVITY, endpoints)).await;
        *self.challenge.lock().unwrap() = url_param(started["url"].as_str().unwrap(), "code_challenge");
        let body = json!({"code": "valid_google_code_123", "redirectUri": REDIRECT, "state": started["state"]});
        json_of(exchange(state, ANTIGRAVITY, body.to_string().as_bytes(), endpoints).await).await
    }

    fn paths(&self) -> Vec<String> {
        self.calls.lock().unwrap().iter().map(|(path, _)| path.clone()).collect()
    }
}

fn paid_account() -> Google {
    Google::new(json!({"paidTier": {"id": "g1-pro-tier"}, "cloudaicompanionProject": "bold-star-12"}))
}

fn antigravity_rows(state: &busbar_api::ApiState) -> usize {
    state.repo.get_provider_connections("antigravity", false).unwrap().len()
}

#[tokio::test]
async fn a_sign_in_is_exchanged_once_and_only_for_its_own_callback() {
    let google = paid_account();
    let endpoints = google.serve().await;
    let (state, _dir) = test_state();
    let (_, started) = json_of(authorize(&query(&[("redirect_uri", REDIRECT)]), 20130, ANTIGRAVITY, &endpoints)).await;
    *google.challenge.lock().unwrap() = url_param(started["url"].as_str().unwrap(), "code_challenge");
    for (login, redirect, want) in [
        (json!("someone-elses-state"), REDIRECT, StatusCode::BAD_REQUEST),
        (Value::Null, REDIRECT, StatusCode::BAD_REQUEST),
        (started["state"].clone(), "http://localhost:9999/callback", StatusCode::BAD_REQUEST),
        (started["state"].clone(), REDIRECT, StatusCode::OK),
        (started["state"].clone(), REDIRECT, StatusCode::BAD_REQUEST),
    ] {
        let body = json!({"code": "c", "redirectUri": redirect, "state": login});
        let (status, reply) = json_of(exchange(&state, ANTIGRAVITY, body.to_string().as_bytes(), &endpoints).await).await;
        assert_eq!(status, want, "{body} {reply}");
    }
}

#[tokio::test]
async fn an_account_google_does_not_accept_is_not_stored() {
    let ready = json!({"currentTier": {"id": "free-tier"}, "cloudaicompanionProject": "bold-star-12"});
    let base = Google::new(ready.clone());
    let mut unverified = base.clone();
    unverified.user["verified_email"] = json!(false);
    let mut no_refresh = base.clone();
    no_refresh.tokens["refresh_token"] = json!("");
    let denied = |tier: &str| {
        let mut load = ready.clone();
        load["ineligibleTiers"] = json!([{"tierId": tier, "reasonCode": "UNSUPPORTED_LOCATION", "reasonMessage": "secret-detail"}]);
        load
    };
    let mut moved = base.clone();
    moved.loads.push(json!({"cloudaicompanionProject": "other-star-34"}));
    for (name, google, want) in [
        ("unverified email", unverified, StatusCode::FORBIDDEN),
        ("no refresh token", no_refresh, StatusCode::BAD_GATEWAY),
        ("own tier refused", Google::new(denied("free-tier")), StatusCode::FORBIDDEN),
        ("project changed between lookups", moved, StatusCode::FORBIDDEN),
        ("no plan at all", Google::new(json!({})), StatusCode::FORBIDDEN),
        ("another tier refused", Google::new(denied("standard-tier")), StatusCode::OK),
    ] {
        let (state, _dir) = test_state();
        let google = Google { calls: Arc::default(), challenge: Arc::default(), ..google };
        let (status, reply) = google.sign_in(&state, &google.serve().await).await;
        assert_eq!(status, want, "{name} {reply}");
        assert!(!reply.to_string().contains("secret-detail"), "{name} {reply}");
        assert_eq!(antigravity_rows(&state), usize::from(want == StatusCode::OK), "{name}");
    }
}

#[tokio::test]
async fn an_account_without_a_project_gets_one_set_up() {
    let mut google = Google::new(json!({"allowedTiers": [{"id": "free-tier", "isDefault": true}]}));
    google.setup = vec![
        json!({"done": false, "name": "operations/setup.1"}),
        json!({"done": false, "name": "operations/setup.1"}),
        json!({"done": true, "response": {"cloudaicompanionProject": {"id": "fresh-star-56"}}}),
    ];
    let (state, _dir) = test_state();
    let (status, reply) = google.sign_in(&state, &google.serve().await).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let rows = state.repo.get_provider_connections("antigravity", false).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&rows[0].data).unwrap()["projectId"], "fresh-star-56");
    let setup = "/v1internal/operations/setup.1";
    assert_eq!(google.paths(), ["/userinfo", "/v1internal:loadCodeAssist", "/v1internal:onboardUser", setup, setup]);
    let calls = google.calls.lock().unwrap();
    assert_eq!(calls[1].1["mode"], "FULL_ELIGIBILITY_CHECK");
    assert_eq!(calls[2].1["tierId"], "free-tier");
}

#[tokio::test]
async fn a_mail_address_that_moved_to_another_account_does_not_take_over_the_connection() {
    let (state, _dir) = test_state();
    let google = paid_account();
    assert_eq!(google.sign_in(&state, &google.serve().await).await.0, StatusCode::OK);
    let mut other = paid_account();
    other.user["id"] = json!("999");
    let (status, reply) = other.sign_in(&state, &other.serve().await).await;
    assert_eq!(status, StatusCode::CONFLICT, "{reply}");
}

// go: internal/handlers/oauth/antigravity_test.go::TestHandleAntigravityExchangeSuccess
#[tokio::test]
async fn a_successful_exchange_stores_the_connection_and_keeps_a_custom_project() {
    let google = paid_account();
    let endpoints = google.serve().await;
    let (state, _dir) = test_state();
    let (status, response) = google.sign_in(&state, &endpoints).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["success"], true);
    assert_eq!(response["connection"]["provider"], "antigravity");
    assert_eq!(
        response["connection"]["email"],
        "antigravity-user@gmail.com"
    );
    let id = response["connection"]["id"]
        .as_str()
        .expect("connection id")
        .to_owned();
    let row = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("row");
    assert_eq!(
        (row.provider.as_str(), row.auth_type.as_str(), row.is_active),
        ("antigravity", "oauth", 1)
    );
    assert!(
        row.name
            .as_deref()
            .unwrap_or_default()
            .contains("antigravity-user@gmail.com")
    );
    let mut data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["accessToken"], "ya29.mock_access_token_xyz");
    assert_eq!(data["refreshToken"], "1//mock_refresh_token_uvw");
    assert_eq!(data["email"], "antigravity-user@gmail.com");
    assert_eq!(data["projectId"], "bold-star-12");
    assert_eq!(data["providerSpecificData"]["aicodeScopeGranted"], true);
    // A sign-in from before the check: the placeholder project and no account binding.
    data["projectId"] = json!("aicode-consumers");
    data["providerSpecificData"] = json!({"clientProfile": "ide"});
    let name = row.name.clone().unwrap_or_default();
    state.repo.replace_provider_connection_payload(&id, &name, &data.to_string()).unwrap();
    assert_eq!(google.sign_in(&state, &endpoints).await.0, StatusCode::OK);
    let row = state.repo.get_provider_connection_by_id(&id).unwrap().expect("row");
    let mut data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["projectId"], "bold-star-12");
    assert_eq!(data["providerSpecificData"]["clientProfile"], "ide");
    assert!(data["providerSpecificData"]["antigravityAccountBinding"].is_string());
    data["projectId"] = json!("my-custom-project");
    state
        .repo
        .replace_provider_connection_payload(
            &id,
            row.name.as_deref().unwrap_or_default(),
            &data.to_string(),
        )
        .unwrap();
    let (status, _) = google.sign_in(&state, &endpoints).await;
    assert_eq!(status, StatusCode::OK, "second exchange");
    let again = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("row");
    assert_eq!(
        serde_json::from_str::<Value>(&again.data).unwrap()["projectId"],
        "my-custom-project"
    );
}

// go: internal/handlers/oauth/agy_acp_test.go::TestHandleAGYACPAuthorize
#[tokio::test]
async fn agy_acp_authorize_builds_the_google_url() {
    let q = query(&[("state", "acp_state_1"), ("redirect_uri", REDIRECT)]);
    let (status, body) = json_of(authorize(&q, 20130, AGY_ACP, &GoogleEndpoints::default())).await;
    assert_eq!(status, StatusCode::OK);
    let url = body["url"].as_str().unwrap();
    assert_eq!(
        url::Url::parse(url).unwrap().host_str(),
        Some("accounts.google.com")
    );
    assert_eq!(url_param(url, "redirect_uri"), REDIRECT);
    assert_eq!(body["state"], "acp_state_1");
    assert_eq!(url_param(url, "access_type"), "offline");
    assert_eq!(url_param(url, "code_challenge"), "", "agy-acp signs in as before");
    assert!(!url_param(url, "scope").contains("aicode"));
}

// go: internal/handlers/oauth/agy_acp_test.go::TestHandleAGYACPExchangeStoresOwnConnection
#[tokio::test]
async fn agy_acp_stores_its_own_connection() {
    let endpoints = token_server(
        "acp_code_123",
        "eyJhbGciOiJub25lIn0.eyJlbWFpbCI6ImFjcC11c2VyQGdtYWlsLmNvbSJ9.",
        "ya29.acp_access",
        "1//acp_refresh",
    )
    .await;
    let (state, _dir) = test_state();
    let body = format!(r#"{{"code":"acp_code_123","redirectUri":"{REDIRECT}"}}"#);
    let (status, response) =
        json_of(exchange(&state, AGY_ACP, body.as_bytes(), &endpoints).await).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(
        (
            response["success"].as_bool(),
            response["connection"]["provider"].as_str()
        ),
        (Some(true), Some("agy-acp"))
    );
    assert_eq!(response["connection"]["email"], "acp-user@gmail.com");
    let id = response["connection"]["id"].as_str().unwrap().to_owned();
    assert!(
        id.starts_with("agcpy-"),
        "connection id = {id}, want agcpy- prefix"
    );
    let row = state
        .repo
        .get_provider_connection_by_id(&id)
        .unwrap()
        .expect("row");
    assert_eq!(
        (row.provider.as_str(), row.auth_type.as_str()),
        ("agy-acp", "oauth")
    );
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(
        (data["accessToken"].as_str(), data["refreshToken"].as_str()),
        (Some("ya29.acp_access"), Some("1//acp_refresh"))
    );
    assert!(
        data["expiresAt"]
            .as_str()
            .is_some_and(|value| !value.is_empty()),
        "missing expiresAt: {data}"
    );
    assert!(
        state
            .repo
            .get_provider_connections("antigravity", false)
            .unwrap()
            .is_empty(),
        "agy-acp login wrote antigravity rows"
    );
    let (status, _) = json_of(exchange(&state, AGY_ACP, body.as_bytes(), &endpoints).await).await;
    assert_eq!(status, StatusCode::OK, "second exchange");
    assert_eq!(
        state
            .repo
            .get_provider_connections("agy-acp", false)
            .unwrap()
            .len(),
        1,
        "re-login created extra rows"
    );
}

// go: internal/handlers/oauth/agy_acp_test.go::TestHandleAGYACPExchangeErrors
#[tokio::test]
async fn agy_acp_exchange_errors() {
    let (state, _dir) = test_state();
    for (name, body) in [
        (
            "missing code",
            r#"{"redirectUri":"http://localhost:20130/callback"}"#,
        ),
        ("missing redirect", r#"{"code":"abc"}"#),
        (
            "invalid redirect",
            r#"{"code":"abc","redirectUri":"not-a-url"}"#,
        ),
    ] {
        let (status, _) = json_of(
            exchange(
                &state,
                AGY_ACP,
                body.as_bytes(),
                &GoogleEndpoints::default(),
            )
            .await,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
    }
}
