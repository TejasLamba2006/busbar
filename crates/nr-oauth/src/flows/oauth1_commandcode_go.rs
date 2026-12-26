use super::{CommandCodeGoCallback, authorize, exchange, parse_callback_url};
use axum::{extract::Query, http::StatusCode};
use std::collections::HashMap;
use url::Url;

// go: internal/handlers/oauth/commandcode_go_test.go::TestParseCommandCodeGoCallbackURL
#[test]
fn parses_callback_urls_like_go() {
    let cases = [
        (
            "http://localhost:20130/callback?apiKey=user_abc&state=st_1&userId=u1&userName=Ada&keyName=laptop",
            Ok(CommandCodeGoCallback {
                api_key: "user_abc".into(),
                state: "st_1".into(),
                user_id: "u1".into(),
                user_name: "Ada".into(),
                key_name: "laptop".into(),
            }),
        ),
        (
            "apiKey=user_abc&state=st_1&userId=u1&userName=Ada&keyName=laptop",
            Ok(CommandCodeGoCallback {
                api_key: "user_abc".into(),
                state: "st_1".into(),
                user_id: "u1".into(),
                user_name: "Ada".into(),
                key_name: "laptop".into(),
            }),
        ),
        (
            "?apiKey=user_abc&state=st_1",
            Ok(CommandCodeGoCallback {
                api_key: "user_abc".into(),
                state: "st_1".into(),
                user_id: String::new(),
                user_name: String::new(),
                key_name: String::new(),
            }),
        ),
        (
            "  apiKey=user_abc&state=st_1  ",
            Ok(CommandCodeGoCallback {
                api_key: "user_abc".into(),
                state: "st_1".into(),
                user_id: String::new(),
                user_name: String::new(),
                key_name: String::new(),
            }),
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(parse_callback_url(input), expected, "{input}");
    }
    for (input, message) in [
        (
            "https://commandcode.ai/studio/auth/cli?callback=http%3A%2F%2Flocalhost%3A20130%2Fcallback&state=st_1&mode=redirect",
            "authorization link",
        ),
        (
            "http://localhost:20130/callback?error=access_denied&error_description=user%20refused",
            "authorization denied: user refused",
        ),
        (
            "http://localhost:20130/callback?error=access_denied",
            "authorization denied: access_denied",
        ),
        (
            "http://localhost:20130/callback?state=st_1",
            "missing apiKey / state",
        ),
        (
            "http://localhost:20130/callback?apiKey=user_abc",
            "missing apiKey / state",
        ),
        ("   ", "callback link is required"),
    ] {
        assert!(
            parse_callback_url(input).unwrap_err().contains(message),
            "{input}"
        );
    }
}

// go: internal/handlers/oauth/commandcode_go_test.go::TestHandleCommandCodeGoAuthorize
#[tokio::test]
async fn authorize_builds_studio_url_and_echoes_state() {
    for (query, expected_state) in [
        (HashMap::new(), None),
        (
            HashMap::from([("state".to_owned(), "st_fixed".to_owned())]),
            Some("st_fixed"),
        ),
    ] {
        let response = authorize(Query(query)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let state = json["state"].as_str().unwrap();
        assert_eq!(json["url"], json["authUrl"]);
        assert!(
            json["url"]
                .as_str()
                .unwrap()
                .starts_with("https://commandcode.ai/studio/auth/cli?")
        );
        assert_eq!(json["provider"], "commandcode-go");
        assert_eq!(json["redirectUri"], "http://localhost:20130/callback");
        if let Some(expected) = expected_state {
            assert_eq!(state, expected);
        } else {
            assert_eq!(state.len(), 32);
        }
        let url = Url::parse(json["url"].as_str().unwrap()).unwrap();
        let params = url.query_pairs().collect::<HashMap<_, _>>();
        assert_eq!(
            params.get("mode").map(|value| value.as_ref()),
            Some("redirect")
        );
        assert_eq!(
            params.get("callback").map(|value| value.as_ref()),
            Some("http://localhost:20130/callback")
        );
        assert_eq!(params.get("state").map(|value| value.as_ref()), Some(state));
    }
}

// go: internal/handlers/oauth/commandcode_go_test.go::TestHandleCommandCodeGoExchange_Rejects
#[tokio::test]
async fn exchange_rejects_missing_invalid_and_mismatched_callbacks() {
    let (state, _dir) = crate::test_support::test_state();
    for (payload, message) in [
        (r#"{}"#, "missing callback link"),
        (
            r#"{"code":"https://commandcode.ai/studio/auth/cli?callback=x&state=s"}"#,
            "authorization link",
        ),
        (
            r#"{"code":"apiKey=user_abc&state=st_cb","state":"st_expected"}"#,
            "state mismatch",
        ),
    ] {
        let response = exchange(
            axum::extract::State(state.clone()),
            axum::body::Bytes::from(payload),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{payload}");
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        assert!(
            String::from_utf8_lossy(&body).contains(message),
            "{payload}"
        );
    }
    assert!(
        state
            .repo
            .get_provider_connections("commandcode-go", false)
            .unwrap()
            .is_empty()
    );
}

// go: internal/handlers/oauth/commandcode_go_test.go::TestHandleCommandCodeGoExchange_SavesKey
#[tokio::test]
async fn exchange_saves_key_under_stable_connection_id() {
    let (state, _dir) = crate::test_support::test_state();
    let payload = r#"{"code":"apiKey=user_cmc_go_secret&state=st_1&userId=u1&userName=Ada&keyName=laptop","state":"st_1"}"#;
    let response = exchange(
        axum::extract::State(state.clone()),
        axum::body::Bytes::from(payload),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let expected = super::super::connection_id("commandcode-go", "user_cmc_go_secret");
    assert_eq!(body["connectionId"], expected);
    assert_eq!(body["name"], "Ada");
    let row = state
        .repo
        .get_provider_connection_by_id(expected.as_str())
        .unwrap()
        .expect("saved connection");
    assert_eq!(row.provider, "commandcode-go");
    assert!(row.data.contains("user_cmc_go_secret"));
}
