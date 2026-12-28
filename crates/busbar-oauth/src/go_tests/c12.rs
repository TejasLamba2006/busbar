//! Go `autoclaw_test.go`, `background_test.go` (kiro), `chatgpt_test.go`, `cline_test.go`,
//! `cursor_test.go`, `dedup_test.go`. Refreshes run through [`crate::OauthRefresher`] against loopback
//! mocks, with each vendor URL remapped by [`mapped`]. The process-wide result cache is keyed by
//! provider and refresh token, so every test uses its own refresh token.

use super::*;
use crate::{OauthRefresher, dedup::Dedup};
use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
use busbar_core::Error;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

// ---- autoclaw_test.go ----

const AUTOCLAW: &str = "https://autoglm-api.autoglm.ai";
const AUTOCLAW_OK: &str = r#"{"code":0,"data":{"access_token":"at-2","refresh_token":"rt-2"}}"#;

// go: internal/proxy/oauth/autoclaw_test.go::TestRefreshAutoclawRoundTrip
#[tokio::test]
async fn autoclaw_round_trip() {
    let upstream = mock(|_, _| Reply::new(200, AUTOCLAW_OK)).await;
    let conn = connection(json!({
        "refreshToken": "ac-roundtrip-rt-1", "accessToken": "at-1",
        "providerSpecificData": {"device_id": "did-1"},
    }));
    let result = mapped(vec![upstream.at(AUTOCLAW, "")], refresher().refresh("autoclaw", &conn))
        .await
        .unwrap();
    assert_eq!(result.access_token, "at-2");
    assert_eq!(result.refresh_token.as_deref(), Some("rt-2"));
    let seen = &upstream.requests()[0];
    assert_eq!(seen.path, "/userapi/v1/refresh");
    let body = seen.json();
    assert_eq!(body["source_id"], "autoclaw");
    assert_eq!(body["device_id"], "did-1");
    assert_eq!(body["refresh_token"], "ac-roundtrip-rt-1");
    assert_eq!(seen.header("authorization"), "Bearer at-1");
}

// Regression: stored connections key the device id as "deviceId" while the executor passes
// "device_id"; reading only the snake_case key sent an empty device id upstream.
// go: internal/proxy/oauth/autoclaw_test.go::TestRefreshAutoclawAcceptsCamelCaseDeviceID
#[tokio::test]
async fn autoclaw_accepts_camel_case_device_id() {
    let upstream = mock(|_, _| Reply::new(200, AUTOCLAW_OK)).await;
    let device_id = || upstream.requests().last().unwrap().json()["device_id"].clone();

    // Stored-blob shape: camelCase key only.
    let conn = connection(json!({
        "refreshToken": "ac-camel-rt-1", "providerSpecificData": {"deviceId": "did-camel"},
    }));
    let result = mapped(vec![upstream.at(AUTOCLAW, "")], refresher().refresh("autoclaw", &conn))
        .await
        .unwrap();
    assert_eq!(result.access_token, "at-2");
    assert_eq!(device_id(), "did-camel", "camelCase deviceId must be honoured");

    // snake_case still wins when both are present (executor path). A forced refresh skips the
    // result cache, as Go's direct call to the refresher does.
    let conn = connection(json!({
        "refreshToken": "ac-camel-rt-1",
        "providerSpecificData": {"device_id": "did-snake", "deviceId": "did-camel"},
    }));
    mapped(vec![upstream.at(AUTOCLAW, "")], refresher().refresh_forced("autoclaw", &conn))
        .await
        .unwrap();
    assert_eq!(device_id(), "did-snake", "snake_case must win");
}

// go: internal/proxy/oauth/autoclaw_test.go::TestRefreshAutoclawRejectsEmptyRefreshToken
#[tokio::test]
async fn autoclaw_rejects_empty_refresh_token() {
    let error = refresher().refresh("autoclaw", &Default::default()).await.unwrap_err();
    assert!(error.to_string().contains("refresh_token is required"), "{error}");
}

// go: internal/proxy/oauth/autoclaw_test.go::TestRefreshAutoclawAgentFallback
#[tokio::test]
async fn autoclaw_agent_fallback() {
    let upstream = mock(|seen, _| {
        if seen.path == "/userapi/v1/refresh" {
            return Reply::new(200, r#"{"code":400002}"#);
        }
        Reply::new(200, r#"{"code":0,"data":{"access_token":"at-agent","refresh_token":"rt-agent"}}"#)
    })
    .await;
    let conn = connection(json!({
        "refreshToken": "ac-agent-rt-1", "providerSpecificData": {"device_id": "did-1"},
    }));
    let result = mapped(vec![upstream.at(AUTOCLAW, "")], refresher().refresh("autoclaw", &conn))
        .await
        .unwrap();
    let paths: Vec<_> = upstream.requests().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/userapi/v1/refresh", "/userapi/v1/agent-refresh"]);
    assert_eq!(result.access_token, "at-agent");
    assert_eq!(result.refresh_token.as_deref(), Some("rt-agent"));
}

// go: internal/proxy/oauth/autoclaw_test.go::TestRefreshAutoclawRequiresRotatedRefreshToken
#[tokio::test]
async fn autoclaw_requires_rotated_refresh_token() {
    let upstream = fixed(200, r#"{"code":0,"data":{"access_token":"at-2"}}"#).await;
    let conn = connection(json!({"refreshToken": "ac-norotate-rt-1"}));
    let outcome = mapped(vec![upstream.at(AUTOCLAW, "")], refresher().refresh("autoclaw", &conn)).await;
    assert!(outcome.is_err(), "the upstream omitted the rotated refresh token");
}

// go: internal/proxy/oauth/autoclaw_test.go::TestRefreshAutoclawSendsSigningHeaders
#[tokio::test]
async fn autoclaw_sends_signing_headers() {
    let upstream = mock(|_, _| Reply::new(200, AUTOCLAW_OK)).await;
    let conn = connection(json!({"refreshToken": "ac-signing-rt-1"}));
    mapped(vec![upstream.at(AUTOCLAW, "")], refresher().refresh("autoclaw", &conn))
        .await
        .unwrap();
    let seen = &upstream.requests()[0];
    assert_eq!(seen.header("x-auth-appid"), "100003");
    assert_eq!(seen.header("x-version"), "2.6.1");
    use md5::Digest;
    let signature = format!(
        "{:x}",
        md5::Md5::digest(
            format!("100003&{}&38d2391985e2369a5fb8227d8e6cd5e5", seen.header("x-auth-timestamp"))
                .as_bytes()
        )
    );
    assert_eq!(seen.header("x-auth-sign"), signature, "signature over the request timestamp");
}

// go: internal/proxy/oauth/autoclaw_test.go::TestRefreshAutoclawErrorsWhenAgentFallbackRepeats400002
#[tokio::test]
async fn autoclaw_errors_when_agent_fallback_repeats_400002() {
    let upstream = fixed(200, r#"{"code":400002}"#).await;
    let conn = connection(json!({"refreshToken": "ac-repeat-rt-1"}));
    let outcome = mapped(vec![upstream.at(AUTOCLAW, "")], refresher().refresh("autoclaw", &conn)).await;
    assert!(outcome.is_err(), "both the primary and the fallback answered 400002: {outcome:?}");
    let paths: Vec<_> = upstream.requests().into_iter().map(|seen| seen.path).collect();
    assert_eq!(paths, ["/userapi/v1/refresh", "/userapi/v1/agent-refresh"]);
}

// go: internal/proxy/oauth/autoclaw_test.go::TestRefreshAutoclawSurfacesNon2xxAsOAuthRefreshError
#[tokio::test]
async fn autoclaw_surfaces_non_2xx_as_a_refresh_error() {
    let upstream = fixed(401, r#"{"error":"unauthorized"}"#).await;
    let conn = connection(json!({"refreshToken": "ac-401-rt-1"}));
    let error = mapped(vec![upstream.at(AUTOCLAW, "")], refresher().refresh("autoclaw", &conn))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Upstream { status: 401, .. }), "{error}");
}

// ---- background_test.go: kiro registration ----

// go: internal/proxy/oauth/background_test.go::TestRefreshKiroRegistered
#[test]
fn kiro_refresher_is_registered() {
    let conn = connection(json!({"refreshToken": "rt"}));
    assert!(refresher().resolve_config("kiro", &conn).is_ok());
}

// go: internal/proxy/oauth/background_test.go::TestRefreshKiroRejectsInvalidRegion
#[tokio::test]
async fn kiro_rejects_invalid_region() {
    let conn = connection(json!({
        "refreshToken": "kiro-region-rt",
        "providerSpecificData": {"clientId": "cid", "clientSecret": "cs", "region": "evil;region"},
    }));
    let error = refresher().refresh("kiro", &conn).await.unwrap_err();
    assert!(error.to_string().contains("invalid region"), "{error}");
}

// ---- chatgpt_test.go ----

const CHATGPT: &str = "https://auth.openai.com/api/accounts/oauth/token";

// go: internal/proxy/oauth/chatgpt_test.go::TestRefreshChatGptToken
#[tokio::test]
async fn chatgpt_refresh_sends_issued_client_id_and_returns_rotated_material() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            r#"{"access_token":"at-2","refresh_token":"rt-2","expires_in":3600,"scope":"openid chatgpt.tokens.use.direct","earliest_refresh_at":4102444800}"#,
        )
    })
    .await;
    let conn = connection(json!({
        "refreshToken": "cg-refresh-rt-1", "providerSpecificData": {"clientId": "oaiapp_abc123"},
    }));
    let result = mapped(vec![upstream.at(CHATGPT, "/token")], refresher().refresh("chatgpt", &conn))
        .await
        .unwrap();
    assert_eq!(result.access_token, "at-2");
    assert_eq!(result.refresh_token.as_deref(), Some("rt-2"));
    assert_lifetime(result.expires_at, 3600);
    let seen = &upstream.requests()[0];
    assert_eq!(seen.form_value("grant_type"), "refresh_token");
    assert_eq!(seen.form_value("client_id"), "oaiapp_abc123");
    assert_eq!(seen.form_value("refresh_token"), "cg-refresh-rt-1");
    assert_eq!(seen.form_value("resource"), "https://api.openai.com/v1");
    // The rotated provider-specific material rides back so the refresh merges it into the row.
    let rotated = &result.extra["providerSpecificData"];
    assert_eq!(rotated["earliestRefreshAt"].as_f64(), Some(4102444800.0));
    assert_eq!(rotated["planScopeGranted"], true);
}

// A connection stored without the issued client id cannot refresh: the failure is unrecoverable
// so the row parks instead of retrying forever.
// go: internal/proxy/oauth/chatgpt_test.go::TestRefreshChatGptToken_requiresIssuedClientID
#[tokio::test]
async fn chatgpt_requires_the_issued_client_id() {
    let conn = connection(json!({
        "refreshToken": "cg-client-rt-1",
        "providerSpecificData": {"clientId": "app_EMoamEEZ73f0CkXaXp7hrann"},
    }));
    let error = refresher().refresh("chatgpt", &conn).await.unwrap_err();
    assert!(unauthorized(&error), "a placeholder client id is a 401-class failure: {error}");
    assert!(grant_dead(&error));
}

// Before the grant's earliest_refresh_at the current token is passed through while it still
// works; once it does not, the refresh reports a temporary failure.
// go: internal/proxy/oauth/chatgpt_test.go::TestRefreshChatGptToken_earliestRefreshGate
#[tokio::test]
async fn chatgpt_earliest_refresh_gate() {
    let upstream = fixed(500, "must not be dialed").await;
    let map = || vec![upstream.at(CHATGPT, "/token")];
    let future = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339();
    let live = connection(json!({
        "refreshToken": "cg-gate-rt-1", "accessToken": "at-current", "expiresAt": future,
        "providerSpecificData": {"clientId": "oaiapp_abc123", "earliestRefreshAt": "4102444800"},
    }));
    let result = mapped(map(), refresher().refresh("chatgpt", &live)).await.unwrap();
    assert_eq!(result.access_token, "at-current", "the current one passed through");

    let past = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
    let expired = connection(json!({
        "refreshToken": "cg-gate-rt-2", "accessToken": "at-expired", "expiresAt": past,
        "providerSpecificData": {"clientId": "oaiapp_abc123", "earliestRefreshAt": "4102444800"},
    }));
    let error = mapped(map(), refresher().refresh("chatgpt", &expired)).await.unwrap_err();
    assert!(error.to_string().contains("not refreshable"), "{error}");
    assert!(!grant_dead(&error), "a gate is temporary, never a dead grant");
    assert_eq!(upstream.hits(), 0, "the endpoint is never dialed before the gate opens");
}

// An unrecoverable OAuth error code keeps its classification so the row parks; anything else is a
// plain status.
// go: internal/proxy/oauth/chatgpt_test.go::TestRefreshChatGptToken_classifiesErrorCodes
#[tokio::test]
async fn chatgpt_classifies_error_codes() {
    for (name, body, unrecoverable) in [
        ("invalid_grant", r#"{"error":"invalid_grant"}"#, true),
        ("temporary 503", r#"{"error":"temporarily_unavailable"}"#, false),
        ("non-json", "<html>proxy error</html>", false),
    ] {
        let upstream = fixed(400, body).await;
        let conn = connection(json!({
            "refreshToken": format!("cg-classify-{name}"),
            "providerSpecificData": {"clientId": "oaiapp_abc123"},
        }));
        let error = mapped(vec![upstream.at(CHATGPT, "/token")], refresher().refresh("chatgpt", &conn))
            .await
            .unwrap_err();
        let Error::Upstream { status: 400, body } = &error else {
            panic!("{name}: want an upstream refusal, got {error}");
        };
        assert_eq!(body == "invalid_grant", unrecoverable, "{name}: body {body:?}");
    }
}

// go: internal/proxy/oauth/chatgpt_test.go::TestChatGptEarliestRefreshAt_parsesBothSpellings
#[test]
fn chatgpt_earliest_refresh_at_parses_both_spellings() {
    use crate::custom::chatgpt_earliest_refresh_at as parse;
    use chrono::Datelike;
    let epoch = parse(&json!("4102444800")).expect("epoch spelling");
    assert_eq!(epoch.timestamp(), 4102444800);
    let stamp = parse(&json!("2100-01-01T00:00:00Z")).expect("RFC3339 spelling");
    assert_eq!(stamp.year(), 2100);
    assert!(parse(&json!("")).is_none(), "an empty value has no gate");
}

// ---- cline_test.go ----

const CLINE: &str = "https://api.cline.bot/api/v1/auth/refresh";

// go: internal/proxy/oauth/cline_test.go::TestRefreshCline
#[tokio::test]
async fn cline_refresh_uses_the_extension_contract_and_router_identity() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            r#"{"success":true,"data":{"accessToken":"new-cline-access-token","refreshToken":"new-cline-refresh-token","expiresIn":7200}}"#,
        )
        .header("content-type", "application/json")
    })
    .await;
    for (provider, token) in [("cline", "cline-refresh-rt-1"), ("clinepass", "cline-refresh-rt-2")] {
        let conn = connection(json!({"refreshToken": token}));
        let result = mapped(vec![upstream.at(CLINE, "")], refresher().refresh(provider, &conn))
            .await
            .unwrap_or_else(|error| panic!("{provider}: {error}"));
        assert_eq!(result.access_token, "new-cline-access-token");
        assert_eq!(result.refresh_token.as_deref(), Some("new-cline-refresh-token"));
        assert_lifetime(result.expires_at, 7200);
    }
    for seen in upstream.requests() {
        assert_eq!(seen.method, "POST");
        assert_eq!(seen.header("content-type"), "application/json");
        assert_eq!(seen.header("user-agent"), concat!("9Router/", env!("CARGO_PKG_VERSION")));
        assert_eq!(seen.header("x-client-type"), "9router");
    }
}

// go: internal/proxy/oauth/cline_test.go::TestRefreshCline_ErrorHandling
#[tokio::test]
async fn cline_failed_refresh_envelope_is_an_error() {
    let upstream = fixed(
        200,
        r#"{"success":false,"error":"failed to refresh token: invalid_grant","data":""}"#,
    )
    .await;
    let conn = connection(json!({"refreshToken": "cline-errors-bad-token"}));
    let outcome = mapped(vec![upstream.at(CLINE, "")], refresher().refresh("clinepass", &conn)).await;
    assert!(outcome.is_err(), "a failed refresh must surface: {outcome:?}");
}

/// Answers the first connection with a 403 carrying `body`, and drops every later one.
async fn forbidden_once(body: &'static str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let mut first = true;
        while let Ok((mut stream, _)) = listener.accept().await {
            if !std::mem::take(&mut first) {
                continue; // dropped: the direct fallback attempt fails
            }
            let mut request = vec![0u8; 4096];
            let _ = stream.read(&mut request).await;
            let reply = format!(
                "HTTP/1.1 403 Forbidden\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes()).await;
        }
    });
    base
}

// go: internal/proxy/oauth/cline_test.go::TestRefreshCline_Preserves403WhenDirectFallbackFails
#[tokio::test]
async fn cline_preserves_the_403_when_the_direct_fallback_fails() {
    let base = forbidden_once(r#"{"error":"token_revoked"}"#).await;
    let conn = connection(json!({"refreshToken": "cline-403-old-refresh-token"}));
    let error = mapped(vec![(CLINE, base)], refresher().refresh("cline", &conn))
        .await
        .unwrap_err();
    let Error::Upstream { status, body } = &error else {
        panic!("want the 403 refusal, got {error}");
    };
    assert_eq!(*status, 403);
    assert!(body.contains("token_revoked"), "body {body:?}: the error payload is preserved");
}

// go: internal/proxy/oauth/cline_test.go::TestRefreshCline_FallsBackToExpiresInWhenExpiresAtInvalidOrPast
#[tokio::test]
async fn cline_falls_back_to_expires_in_when_expires_at_is_invalid_or_past() {
    for (name, body, want) in [
        (
            "invalid expiresAt falls back to data.expiresIn",
            r#"{"success":true,"data":{"accessToken":"at-1","refreshToken":"rt-1","expiresAt":"not-rfc3339","expiresIn":7200}}"#,
            7200,
        ),
        (
            "past expiresAt falls back to top-level expiresIn",
            r#"{"success":true,"accessToken":"at-2","refreshToken":"rt-2","expiresAt":"2020-01-01T00:00:00Z","expiresIn":5400}"#,
            5400,
        ),
    ] {
        let upstream = fixed(200, body).await;
        let conn = connection(json!({"refreshToken": format!("cline-expiry-{want}")}));
        let result = mapped(vec![upstream.at(CLINE, "")], refresher().refresh("cline", &conn))
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_lifetime(result.expires_at, want);
    }
}

// ---- cursor_test.go ----

fn cursor_jwk() -> String {
    crate::dpop::DpopKey::generate().psd_json()
}

// A session_rt_ token redeemed through the refresher with a DPoP proof, against a fake endpoint.
// go: internal/proxy/oauth/cursor_test.go::TestRefreshCursor
#[tokio::test]
async fn cursor_refresh_redeems_a_session_token_with_a_dpop_proof() {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let jwk = cursor_jwk();
    let upstream = fixed(
        200,
        r#"{"access_token":"a.b.c","refresh_token":"session_rt_next","expires_in":120,"token_type":"DPoP"}"#,
    )
    .await;
    let conn = connection(json!({
        "refreshToken": "session_rt_c12_refresh", "providerSpecificData": {"dpopJwk": &jwk},
    }));
    let result = OauthRefresher::new(reqwest::Client::new())
        .with_endpoint("cursor", format!("{}/token", upstream.base))
        .refresh("cursor", &conn)
        .await
        .unwrap();
    assert_eq!(result.access_token, "a.b.c");
    assert_eq!(result.refresh_token.as_deref(), Some("session_rt_next"));
    assert_lifetime(result.expires_at, 120);
    let seen = &upstream.requests()[0];
    assert!(seen.text().contains("session_rt_c12_refresh"), "body {}", seen.text());
    let proof = seen.header("dpop");
    let parts: Vec<_> = proof.split('.').collect();
    assert_eq!(parts.len(), 3, "DPoP proof {proof:?} must be a JWT");
    let header = String::from_utf8(URL_SAFE_NO_PAD.decode(parts[0]).unwrap()).unwrap();
    assert!(header.contains("dpop+jwt"), "proof header {header}");
    assert_eq!(URL_SAFE_NO_PAD.decode(parts[2]).unwrap().len(), 64, "a raw R||S signature");
    assert!(proof_verifies(&jwk, proof), "the refresher's DPoP signature verifies");
}

// go: internal/proxy/oauth/cursor_test.go::TestRefreshCursorGuards
#[tokio::test]
async fn cursor_refresh_guards() {
    let jwk = cursor_jwk();
    let refresher = OauthRefresher::new(reqwest::Client::new())
        .with_endpoint("cursor", "http://127.0.0.1:1/token");
    // No DPoP key stored.
    let keyless = connection(json!({
        "refreshToken": "session_rt_c12_x", "providerSpecificData": {},
    }));
    assert!(refresher.refresh("cursor", &keyless).await.is_err(), "no dpopJwk");
    // A non-session_rt_ token.
    let plain = connection(json!({
        "refreshToken": "plain_refresh", "providerSpecificData": {"dpopJwk": jwk},
    }));
    assert!(refresher.refresh("cursor", &plain).await.is_err(), "not a session_rt_ token");
}

// ---- dedup_test.go ----

fn token(access: &str) -> RefreshedToken {
    RefreshedToken {
        access_token: access.to_owned(),
        expires_at: Some(chrono::Utc::now().timestamp() + 3600),
        ..Default::default()
    }
}

// go: internal/proxy/oauth/dedup_test.go::TestDedupRefresh_ConcurrentCallsCollapse
#[tokio::test]
async fn dedup_concurrent_calls_collapse() {
    let dedup = Dedup::default();
    let calls = AtomicUsize::new(0);
    let call = || {
        dedup.run("test-provider", "old-token", false, async {
            calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            Ok(token("new-token"))
        })
    };
    let results = futures_util::future::join_all((0..10).map(|_| call())).await;
    for result in results {
        assert_eq!(result.unwrap().access_token, "new-token");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

// go: internal/proxy/oauth/dedup_test.go::TestDedupRefresh_CachedResultReturned
#[tokio::test]
async fn dedup_cached_result_returned() {
    let dedup = Dedup::default();
    let calls = AtomicUsize::new(0);
    for _ in 0..2 {
        let result = dedup
            .run("test-provider", "old-token", false, async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(token("cached-token"))
            })
            .await
            .unwrap();
        assert_eq!(result.access_token, "cached-token");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

// go: internal/proxy/oauth/dedup_test.go::TestDedupRefresh_FailureNotCached
#[tokio::test]
async fn dedup_failure_not_cached() {
    let dedup = Dedup::default();
    let calls = AtomicUsize::new(0);
    for attempt in ["first", "second"] {
        let outcome = dedup
            .run("test-provider", "old-token", false, async {
                calls.fetch_add(1, Ordering::SeqCst);
                Err(Error::Internal("test failure".into()))
            })
            .await;
        assert!(outcome.is_err(), "{attempt} call must fail");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// go: internal/proxy/oauth/dedup_test.go::TestDedupRefresh_EmptyTokenBypassesCache
#[tokio::test]
async fn dedup_empty_token_bypasses_cache() {
    let dedup = Dedup::default();
    let calls = AtomicUsize::new(0);
    for (provider, old_token) in [("", "old-token"), ("test-provider", "")] {
        let result = dedup
            .run(provider, old_token, false, async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(token("bypass-token"))
            })
            .await
            .unwrap();
        assert_eq!(result.access_token, "bypass-token");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// go: internal/proxy/oauth/dedup_test.go::TestDedupRefresh_DifferentKeysSeparateCache
#[tokio::test]
async fn dedup_different_keys_have_separate_caches() {
    let dedup = Dedup::default();
    let calls = AtomicUsize::new(0);
    for (provider, old_token) in [
        ("provider1", "old-token"),
        ("provider2", "old-token"),
        ("provider1", "old-token-2"),
    ] {
        let _ = dedup
            .run(provider, old_token, false, async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(token("token"))
            })
            .await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 3);
}

// go: internal/proxy/oauth/dedup_test.go::TestDedupRefresh_ForceBypassesCache
#[tokio::test]
async fn dedup_force_bypasses_cache() {
    let dedup = Dedup::default();
    let calls = AtomicUsize::new(0);
    let run = |force: bool| {
        dedup.run("test-provider", "old-token", force, async {
            let call = calls.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(token(&format!("token-{call}")))
        })
    };
    assert_eq!(run(false).await.unwrap().access_token, "token-1");
    assert_eq!(run(false).await.unwrap().access_token, "token-1", "from the cache");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(run(true).await.unwrap().access_token, "token-2", "from the forced refresh");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

// go: internal/proxy/oauth/dedup_test.go::TestDedupRefresh_AliasSharesCache
#[tokio::test]
async fn dedup_alias_shares_cache() {
    let dedup = Dedup::default();
    let calls = AtomicUsize::new(0);
    for provider in ["gb", "grok-cli"] {
        let result = dedup
            .run(provider, "same-token", false, async {
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(token("shared-token"))
            })
            .await
            .unwrap();
        assert_eq!(result.access_token, "shared-token");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "one call shared between the aliases");
}
