use crate::common::*;
use axum::http::Method;
use serde_json::json;

// go: internal/integration/auth_test.go::TestHealthIsPublic
#[tokio::test]
async fn health_is_public() {
    let env = Env::new();
    let res = env.req(Method::GET, "/health").no_auth().send().await;
    res.assert_status(200);
    assert_eq!(res.json()["status"], "ok");
}

// go: internal/integration/auth_test.go::TestEngineRoutesRejectMissingCredentials
#[tokio::test]
async fn engine_routes_reject_missing_credentials() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek Integration",
        &up,
        "sk-upstream",
    )
    .await;
    env.repo
        .create_api_key(busbar_db::repo::CreateApiKeyParams {
            id: "disabled-key".into(),
            key: "sk-integration-disabled".into(),
            name: Some("Disabled".into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("seed disabled key");
    env.repo
        .set_api_key_status("disabled-key", false)
        .expect("deactivate key");

    let cases = [
        (
            "no credential at all",
            "",
            Method::POST,
            "/v1/chat/completions",
        ),
        (
            "unknown client key",
            "sk-not-a-real-key",
            Method::POST,
            "/v1/chat/completions",
        ),
        (
            "deactivated client key",
            "sk-integration-disabled",
            Method::GET,
            "/v1/models",
        ),
    ];
    for (name, key, method, path) in cases {
        let mut req = env.req(method.clone(), path).api_key(key);
        if method == Method::POST {
            req = req.json(&chat_body("deepseek/deepseek-chat", false));
        }
        let res = req.send().await;
        assert_eq!(res.status, 401, "{name}: {}", res.trunc());
        let body = res.json();
        assert_eq!(body["error"]["type"], "authentication_error", "{name}");
        assert_eq!(body["error"]["code"], "invalid_api_key", "{name}");
        assert!(!res.error_message().is_empty(), "{name}");
    }
    assert_eq!(
        up.count(),
        0,
        "rejected credentials must not reach the upstream"
    );
}

// go: internal/integration/auth_test.go::TestAPIKeyIsAcceptedFromBearerAndHeader
#[tokio::test]
async fn api_key_is_accepted_from_bearer_and_header() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection(
        "conn-deepseek",
        "deepseek",
        "DeepSeek Integration",
        &up,
        "sk-upstream",
    )
    .await;
    let body = chat_body("deepseek/deepseek-chat", false);
    env.req(Method::POST, "/v1/chat/completions")
        .json(&body)
        .send()
        .await
        .assert_status(200);
    env.req(Method::POST, "/v1/chat/completions")
        .json(&body)
        .api_key("")
        .header("X-API-Key", &env.api_key)
        .send()
        .await
        .assert_status(200);
    assert_eq!(up.count(), 2);
}

// go: internal/integration/auth_test.go::TestQueryParamKeyIsRejectedOnNonStream
#[tokio::test]
async fn query_param_key_is_rejected_on_non_stream() {
    let env = Env::new();
    let path = format!("/v1/models?key={}", env.api_key);
    let res = env.req(Method::GET, &path).no_auth().send().await;
    res.assert_status(401);
}

// go: internal/integration/auth_test.go::TestV1AndUnversionedPathsReachTheSameHandler
#[tokio::test]
async fn v1_and_unversioned_paths_reach_the_same_handler() {
    let (env, up) = Env::provider().await;
    for path in ["/v1/chat/completions", "/chat/completions"] {
        let res = env
            .post(path, &chat_body("deepseek/deepseek-chat", false))
            .await;
        res.assert_status(200);
        assert_eq!(up.last().model(), "deepseek-chat", "{path}");
    }
    assert_eq!(up.count(), 2);
}

// go: internal/integration/auth_test.go::TestDashboardAuthGate
#[tokio::test]
async fn dashboard_auth_gate() {
    let env = Env::new();
    env.patch_settings(json!({"requireLogin": true}));
    let password = env
        .state
        .config
        .initial_password
        .clone()
        .unwrap_or_default();
    let session = busbar_auth::sign_session(
        "integration-suite-jwt-secret",
        std::time::SystemTime::now(),
        busbar_auth::TOKEN_TTL,
        0,
        &password,
    )
    .expect("sign session");

    env.req(Method::GET, "/api/connections")
        .no_auth()
        .send()
        .await
        .assert_status(401);
    env.req(Method::GET, "/api/connections")
        .api_key(&env.api_key)
        .send()
        .await
        .assert_status(401);
    env.req(Method::GET, "/api/connections")
        .api_key("")
        .header("Cookie", &format!("{}={session}", busbar_auth::COOKIE_NAME))
        .send()
        .await
        .assert_status(200);
    env.req(Method::GET, "/api/connections")
        .api_key("")
        .header(busbar_auth::CLI_TOKEN_HEADER, &env.state.auth.cli_token)
        .send()
        .await
        .assert_status(200);

    env.post(
        "/admin/health/reset?provider=deepseek&model=deepseek-chat",
        &json!(null),
    )
    .await
    .assert_status(401);
    env.req(Method::POST, "/api/blocked-ips").api_key(&env.api_key).json(&json!(null)).send()
        .await
        .assert_status(401);

    env.patch_settings(json!({"requireLogin": false}));
    env.req(Method::GET, "/api/connections")
        .no_auth()
        .send()
        .await
        .assert_status(200);
}
