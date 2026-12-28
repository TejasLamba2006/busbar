#[cfg(test)]
mod api_key_go_test {
    use super::super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    // go: internal/handlers/oauth/oauth_test.go::TestHandleKiroAPIKey_MissingKey
    #[tokio::test]
    async fn api_key_import_rejects_missing_key() {
        let (state, _dir) = crate::test_support::test_state();
        let response = routes(state)
            .oneshot(Request::builder().method("POST").uri("/api/oauth/kiro/api-key").header("content-type", "application/json").body(Body::from("{}")).unwrap())
            .await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

#[cfg(test)]
mod go_tests {
    use super::super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    // go: internal/handlers/oauth/oauth_test.go::TestHandleOAuthKiroSocialAuthorize_invalidProvider
    #[tokio::test]
    async fn social_authorize_rejects_unknown_provider() {
        let response = super::super::routes(test_state())
            .oneshot(Request::builder().uri("/api/oauth/kiro/social-authorize?provider=twitter").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleOAuthKiroSocialAuthorize_google
    #[tokio::test]
    async fn social_authorize_returns_google_pkce_details() {
        let response = super::super::routes(test_state())
            .oneshot(Request::builder().uri("/api/oauth/kiro/social-authorize?provider=google").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["provider"], "google");
        assert!(value["authUrl"].as_str().is_some_and(|url| url.contains("code_challenge_method=S256")));
        assert!(value["codeVerifier"].as_str().is_some_and(|verifier| verifier.len() == 64));
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleOAuthKiroSocialExchange_missingCode
    #[tokio::test]
    async fn social_exchange_rejects_missing_code() {
        let (state, _dir) = crate::test_support::test_state();
        let response = social_exchange_at(&state, b"{}", "http://127.0.0.1:1", SOCIAL_TIMEOUT).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleOAuthKiroSocialExchange_codeOnlyRejected
    #[tokio::test]
    async fn social_exchange_rejects_code_without_verifier() {
        let (state, _dir) = crate::test_support::test_state();
        let response = social_exchange_at(&state, br#"{"code":"code-123","provider":"google"}"#, "http://127.0.0.1:1", SOCIAL_TIMEOUT).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(body.contains("missing code or codeVerifier"));
    }

    // go: internal/handlers/oauth/oauth_test.go::TestHandleOAuthKiroSocialExchange_HonorsContextAndTimeout
    #[tokio::test]
    async fn social_exchange_honors_cancellation_and_the_client_timeout() {
        let hanging = crate::test_support::serve(
            axum::Router::new().fallback(|| async { std::future::pending::<()>().await }),
        )
        .await;
        let (state, _dir) = crate::test_support::test_state();
        let body = br#"{"code":"c","codeVerifier":"v","provider":"google"}"#;

        // Request context cancelled: dropping the exchange (a client that went away) must not
        // wait out the exchange's own 15s window.
        let cancelled = tokio::time::timeout(
            Duration::from_millis(40),
            social_exchange_at(&state, body, &hanging, SOCIAL_TIMEOUT),
        )
        .await;
        assert!(cancelled.is_err(), "the exchange outlived its cancelled request");

        // Client timeout enforced.
        let response = social_exchange_at(&state, body, &hanging, Duration::from_millis(50)).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    }

    // The HandleOAuthKiroSocialExchange subtest of the Go test whose other subtests
    // (import, Codex bulk) live in `oauth_ports_seal_tests`.
    // go: internal/handlers/oauth/remaining_seal_test.go::TestHandleOAuthImportKiroSocialAndCodexBulk_SealsCredentials
    #[tokio::test]
    async fn social_exchange_seals_tokens_at_rest() {
        let (at, rt) = ("kiro-soc-at-secret", "kiro-soc-rt-secret");
        let issuer = crate::test_support::serve(axum::Router::new().fallback(move || async move {
            axum::Json(json!({"accessToken":at,"refreshToken":rt,"expiresIn":3600,"profileArn":"arn:kiro"}))
        }))
        .await;
        let (state, _dir) = crate::test_support::test_state();
        crate::test_support::with_vault(&state);
        let response = social_exchange_at(
            &state,
            br#"{"code":"code-1","codeVerifier":"ver-1","provider":"github"}"#,
            &issuer,
            SOCIAL_TIMEOUT,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let out: Value = serde_json::from_slice(&bytes).unwrap();
        let id = out["connection"]["id"].as_str().expect("connection id");
        crate::test_support::assert_sealed(&state, id, &[at, rt]);
    }

    // go: internal/handlers/oauth/remaining_seal_test.go::TestSaveKiroAPIKeyConnection_SealsCredentialsAcrossUpdate
    #[tokio::test]
    async fn api_key_connection_stays_sealed_across_update() {
        let (key1, key2) = ("kiro-apikey-secret-1", "kiro-apikey-secret-2");
        let (state, _dir) = crate::test_support::test_state();
        crate::test_support::with_vault(&state);
        let data = |key: &str| {
            Map::from_iter([("apiKey".to_owned(), json!(key)), ("accessToken".to_owned(), json!(key))])
        };

        let response = save_api_key_connection(&state, "kiro-ak-test", "Initial Kiro", "kiro@example.com", data(key1)).await;
        assert_eq!(response.status(), StatusCode::OK);
        crate::test_support::assert_sealed(&state, "kiro-ak-test", &[key1]);
        let created = state.repo.get_provider_connection_by_id("kiro-ak-test").unwrap().unwrap();
        assert_eq!(created.auth_type, "api_key");

        let response = save_api_key_connection(&state, "kiro-ak-test", "Updated Kiro", "kiro@example.com", data(key2)).await;
        assert_eq!(response.status(), StatusCode::OK);
        crate::test_support::assert_sealed(&state, "kiro-ak-test", &[key2]);
        let updated = state.repo.get_provider_connection_by_id("kiro-ak-test").unwrap().unwrap();
        assert_eq!(updated.name.as_deref(), Some("Updated Kiro"));
    }

    fn test_state() -> ApiState {
        crate::test_support::test_state().0
    }
}
