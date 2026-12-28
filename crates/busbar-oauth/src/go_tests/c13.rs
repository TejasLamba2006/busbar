//! Go `google_ai_plan_test.go`, `kiro_failsoft_test.go`, `kiro_test.go`, `minimax_code_test.go`,
//! `nous_test.go`, `opencode_console_test.go`. Refreshes run through [`crate::OauthRefresher`]
//! against loopback mocks, with each vendor URL remapped by [`mapped`]; every test uses its own
//! refresh token because the result cache is keyed by provider and token.

use super::*;
use crate::{OauthRefresher, dpop::DpopKey, google_ai_plan::TestConfig};
use busbar_auth::token_refresh::TokenRefresher;
use busbar_core::Error;
use serde_json::json;

// ---- google_ai_plan_test.go ----

const GOOGLE_OK: &str = r#"{"access_token":"fresh-token","expires_in":3600,"scope":"https://www.googleapis.com/auth/generative-language.peruserquota"}"#;

/// One scripted answer of the fake token endpoint.
struct Answer {
    status: u16,
    body: &'static str,
    headers: Vec<(&'static str, String)>,
}

fn answer(status: u16, body: &'static str, headers: Vec<(&'static str, String)>) -> Answer {
    Answer { status, body, headers }
}

/// A token endpoint that gives `script` in order and repeats its last answer.
async fn google_fake(script: Vec<Answer>) -> Mock {
    mock(move |_, index| {
        let answer = &script[index.min(script.len() - 1)];
        let mut reply = Reply::new(
            answer.status,
            if answer.body.is_empty() { GOOGLE_OK } else { answer.body },
        )
        .header("content-type", "application/json");
        for (name, value) in &answer.headers {
            reply = reply.header(name, value);
        }
        reply
    })
    .await
}

/// One refresh against the fake, with the public client id configured the way the environment
/// would.
async fn google_refresh(
    fake: &Mock,
    psd: Value,
    refresh_token: &str,
) -> Result<busbar_auth::token_refresh::RefreshedToken, Error> {
    let conn = connection(json!({"refreshToken": refresh_token, "providerSpecificData": psd}));
    let config = TestConfig {
        client_id: "test-client-id".into(),
        client_secret: String::new(),
        token_url: None,
    };
    crate::google_ai_plan::TEST_CONFIG
        .scope(
            config,
            OauthRefresher::new(reqwest::Client::new())
                .with_endpoint("google-ai-plan", fake.base.clone())
                .refresh("google-ai-plan", &conn),
        )
        .await
}

fn bound_key() -> (String, Value) {
    let jwk = DpopKey::generate().psd_json();
    let psd = json!({"dpopJwk": jwk});
    (jwk, psd)
}

// The DPoP binding: without a verifiable proof on the wire the grant cannot be redeemed, and with
// one the endpoint's tokens come back unchanged.
// go: internal/proxy/oauth/google_ai_plan_test.go::TestGoogleAiPlanRefreshSignsEveryRequest
#[tokio::test]
async fn google_ai_plan_refresh_signs_every_request() {
    let (jwk, psd) = bound_key();
    let fake = google_fake(vec![answer(200, "", vec![("dpop-nonce", "endpoint-nonce".into())])]).await;
    let result = google_refresh(&fake, psd, "grant-token-1").await.unwrap();
    assert_eq!(result.access_token, "fresh-token");
    assert_lifetime(result.expires_at, 3600);
    assert_eq!(fake.hits(), 1, "token requests");
    let seen = &fake.requests()[0];
    // The public client id rides the form; only its presence is asserted.
    assert_eq!(seen.form_value("grant_type"), "refresh_token");
    assert_eq!(seen.form_value("refresh_token"), "grant-token-1");
    assert!(seen.form().iter().any(|(name, _)| name == "client_id"), "form {:?}", seen.form());
    assert!(proof_verifies(&jwk, seen.header("dpop")), "the proof verifies against the bound key");
    // The endpoint's nonce is persisted for the next redeem, and the bound key is never rotated.
    let kept = &result.extra["providerSpecificData"];
    assert_eq!(kept["dpopNonce"], "endpoint-nonce");
    let stored: Value = serde_json::from_str(kept["dpopJwk"].as_str().unwrap()).unwrap();
    let wanted: Value = serde_json::from_str(&jwk).unwrap();
    assert_eq!(stored, wanted, "the bound DPoP key changed across a refresh");
}

// An endpoint answering use_dpop_nonce: the retry carries the issued nonce, and there is one retry.
// go: internal/proxy/oauth/google_ai_plan_test.go::TestGoogleAiPlanRefreshRetriesOnceOnNonce
#[tokio::test]
async fn google_ai_plan_refresh_retries_once_on_nonce() {
    let (_, psd) = bound_key();
    let nonce = || vec![("dpop-nonce", "issued-nonce".to_owned())];
    let fake = google_fake(vec![
        answer(400, r#"{"error":"use_dpop_nonce"}"#, nonce()),
        answer(200, "", nonce()),
    ])
    .await;
    google_refresh(&fake, psd, "grant-nonce").await.unwrap();
    assert_eq!(fake.hits(), 2, "token requests (retry on nonce)");
    let requests = fake.requests();
    // The retry's proof carries the issued nonce; the first one could not.
    assert!(!proof_claims(requests[0].header("dpop")).contains("issued-nonce"));
    assert!(proof_claims(requests[1].header("dpop")).contains("issued-nonce"));
}

// An endpoint that refuses a proof whose iat disagrees with its clock: the Date header teaches the
// offset and the single retry succeeds.
// go: internal/proxy/oauth/google_ai_plan_test.go::TestGoogleAiPlanRefreshRetriesOnceOnClockSkew
#[tokio::test]
async fn google_ai_plan_refresh_retries_once_on_clock_skew() {
    let (_, psd) = bound_key();
    let skewed = (chrono::Utc::now() - chrono::Duration::seconds(90))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let fake = google_fake(vec![
        answer(400, r#"{"error":"invalid_dpop_proof"}"#, vec![("date", skewed)]),
        answer(200, "", vec![]),
    ])
    .await;
    google_refresh(&fake, psd, "grant-clock").await.unwrap();
    assert_eq!(fake.hits(), 2, "token requests (retry on clock skew)");
    // The offset learned from the Date header is applied to the retry's iat: a clock 90 seconds
    // behind local yields a proof stamped 90 seconds back.
    let iat = |proof: &str| {
        serde_json::from_str::<Value>(&proof_claims(proof)).unwrap()["iat"].as_i64().unwrap()
    };
    let requests = fake.requests();
    let (before, after) = (iat(requests[0].header("dpop")), iat(requests[1].header("dpop")));
    let want = chrono::Utc::now().timestamp() - 90;
    assert!(
        after <= before && (want - 5..=want + 5).contains(&after),
        "retry iat = {after}, want the server's clock (~{want}), first proof stamped {before}"
    );
}

// The refusal that ends the grant: only a new sign-in fixes it, so the row parks.
// go: internal/proxy/oauth/google_ai_plan_test.go::TestGoogleAiPlanRefreshDeadGrantIsTerminal
#[tokio::test]
async fn google_ai_plan_refresh_dead_grant_is_terminal() {
    let (_, psd) = bound_key();
    let fake = google_fake(vec![answer(
        400,
        r#"{"error":"invalid_grant","error_description":"token revoked"}"#,
        vec![],
    )])
    .await;
    let error = google_refresh(&fake, psd, "grant-dead-invalid_grant").await.unwrap_err();
    assert!(grant_dead(&error), "invalid_grant is not recognised as a dead grant: {error}");
    assert_eq!(fake.hits(), 1, "token requests for a dead grant");
}

// A connection that predates DPoP: without the key every redeem is refused, and a refused redeem
// spends the refresh token.
// go: internal/proxy/oauth/google_ai_plan_test.go::TestGoogleAiPlanRefreshWithoutBoundKeyIsTerminal
#[tokio::test]
async fn google_ai_plan_refresh_without_bound_key_is_terminal() {
    let fake = google_fake(vec![answer(200, "", vec![])]).await;
    let error = google_refresh(&fake, Value::Null, "grant-no-key").await.unwrap_err();
    assert!(grant_dead(&error), "a missing key is not recognised as terminal: {error}");
    assert_eq!(fake.hits(), 0, "token requests without a key");
}

// A 500 is retried by the background ticker, not parked.
// go: internal/proxy/oauth/google_ai_plan_test.go::TestGoogleAiPlanRefreshServerErrorKeepsTheGrant
#[tokio::test]
async fn google_ai_plan_refresh_server_error_keeps_the_grant() {
    let (_, psd) = bound_key();
    let fake = google_fake(vec![answer(500, r#"{"error":"server_error"}"#, vec![])]).await;
    let error = google_refresh(&fake, psd, "grant-server-error").await.unwrap_err();
    assert!(!grant_dead(&error), "a 500 must not park the grant: {error}");
}

// ---- kiro_test.go ----

const KIRO_TOKENS: &str = r#"{"accessToken":"new-access-token","refreshToken":"new-refresh-token","expiresIn":3600}"#;
const KIRO_AWS: &str = "https://oidc.us-east-1.amazonaws.com";
const KIRO_SOCIAL: &str = "https://prod.us-east-1.auth.desktop.kiro.dev";

fn assert_kiro_identity(upstream: &Mock) {
    let requests = upstream.requests();
    assert_eq!(requests.len(), 1, "exactly one refresh request");
    for name in ["user-agent", "x-amz-user-agent"] {
        let value = requests[0].header(name);
        assert!(value.contains("KiroIDE-1.4.154-"), "{name} missing KiroIDE identity: {value:?}");
        assert!(!value.contains("kiro-cli/1.0.0"), "{name} still carries legacy identity: {value:?}");
    }
}

fn kiro_aws(token: &str) -> Map<String, Value> {
    connection(json!({
        "refreshToken": token, "accessToken": "current-access-token",
        "providerSpecificData": {"clientId": "cid-secret", "clientSecret": "cs-secret", "region": "us-east-1"},
    }))
}

fn kiro_social(token: &str) -> Map<String, Value> {
    connection(json!({"refreshToken": token, "accessToken": "current-access-token"}))
}

// go: internal/proxy/oauth/kiro_test.go::TestRefreshKiroAWSIdentityHeaders
#[tokio::test]
async fn kiro_aws_refresh_carries_the_kiro_ide_identity() {
    let upstream = fixed(200, KIRO_TOKENS).await;
    let got = mapped(vec![upstream.at(KIRO_AWS, "")], refresher().refresh("kiro", &kiro_aws("kiro-aws-identity-rt")))
        .await
        .unwrap();
    assert_eq!(got.access_token, "new-access-token");
    assert_eq!(upstream.requests()[0].path, "/token");
    assert_kiro_identity(&upstream);
}

// go: internal/proxy/oauth/kiro_test.go::TestRefreshKiroSocialIdentityHeaders
#[tokio::test]
async fn kiro_social_refresh_carries_the_kiro_ide_identity() {
    let upstream = fixed(200, KIRO_TOKENS).await;
    let got = mapped(
        vec![upstream.at(KIRO_SOCIAL, "")],
        refresher().refresh("kiro", &kiro_social("kiro-social-identity-rt")),
    )
    .await
    .unwrap();
    assert_eq!(got.access_token, "new-access-token");
    assert_kiro_identity(&upstream);
}

// ---- kiro_failsoft_test.go ----

// Network and parse errors say nothing about the grant: the current token rides on and the next
// request refreshes again.
// go: internal/proxy/oauth/kiro_failsoft_test.go::TestKiroRefreshFailsSoftOnTransportAndParseErrors
#[tokio::test]
async fn kiro_refresh_fails_soft_on_transport_and_parse_errors() {
    let unparsable = fixed(200, "not json at all").await;
    for (lane, vendor) in [("aws", KIRO_AWS), ("social", KIRO_SOCIAL)] {
        for (case, target) in [
            ("transport failure", "http://127.0.0.1:1".to_owned()),
            ("unparsable 200 body", unparsable.base.clone()),
        ] {
            let token = format!("kiro-failsoft-{lane}-{case}");
            let conn = if lane == "aws" { kiro_aws(&token) } else { kiro_social(&token) };
            let got = mapped(vec![(vendor, target)], refresher().refresh("kiro", &conn))
                .await
                .unwrap_or_else(|error| panic!("{lane}/{case}: fail-soft returned an error: {error}"));
            assert_eq!(got.access_token, "current-access-token", "{lane}/{case}");
            assert_eq!(got.refresh_token, None, "{lane}/{case}: carried a refresh token the upstream never sent");
        }
    }
}

// A non-200 IS the upstream's verdict on the grant and stays a hard error.
// go: internal/proxy/oauth/kiro_failsoft_test.go::TestKiroRefreshStaysHardOnHTTPVerdicts
#[tokio::test]
async fn kiro_refresh_stays_hard_on_http_verdicts() {
    let upstream = fixed(400, r#"{"error":"invalid_grant"}"#).await;
    let error = mapped(
        vec![upstream.at(KIRO_AWS, "")],
        refresher().refresh("kiro", &kiro_aws("kiro-hard-verdict-rt")),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, Error::Upstream { status: 400, .. }), "a 400 invalid_grant must stay a hard error: {error}");
    assert!(grant_dead(&error), "an invalid_grant 400 must still read as a dead grant");
}

// ---- minimax_code_test.go ----

const MCODE_CN: &str = "https://account.minimax.cn/oauth2/token";
const MCODE_GLOBAL: &str = "https://account.minimax.io/oauth2/token";
const MCODE_OK: &str = r#"{"access_token":"a2","refresh_token":"r2","expires_in":3600}"#;

fn mcode_site(provider: &str) -> &'static str {
    if provider == "minimax-code" { MCODE_CN } else { MCODE_GLOBAL }
}

/// Refreshes `refresh_token` for `provider` against `upstream`, and checks the grant it sent.
async fn mcode_refresh(
    upstream: &Mock,
    provider: &str,
    refresh_token: &str,
) -> Result<busbar_auth::token_refresh::RefreshedToken, Error> {
    let conn = connection(json!({"refreshToken": refresh_token}));
    let outcome = mapped(vec![upstream.at(mcode_site(provider), "")], refresher().refresh(provider, &conn)).await;
    for seen in upstream.requests() {
        for (field, want) in [
            ("client_id", "mcode-public"),
            ("grant_type", "refresh_token"),
            ("scope", "agent.default"),
            ("audience", "agent-backend"),
        ] {
            assert_eq!(seen.form_value(field), want, "{field}");
        }
    }
    outcome
}

// The answer's refresh token replaces the one that was spent, so the next refresh does not resend it.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_RotatesRefreshToken
#[tokio::test]
async fn minimax_code_rotates_the_refresh_token() {
    let upstream = fixed(200, MCODE_OK).await;
    let result = mcode_refresh(&upstream, "minimax-code", "rotate-token").await.unwrap();
    assert_eq!(result.access_token, "a2");
    assert_eq!(result.refresh_token.as_deref(), Some("r2"), "the rotated token");
    assert_lifetime(result.expires_at, 3600);
    assert_eq!(upstream.hits(), 1, "token endpoint calls");
}

// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_KeepsRefreshTokenWhenOmitted
#[tokio::test]
async fn minimax_code_keeps_the_refresh_token_when_omitted() {
    let upstream = fixed(200, r#"{"access_token":"a2","expires_in":60}"#).await;
    let result = mcode_refresh(&upstream, "minimax-code", "keeps-token").await.unwrap();
    assert_eq!(result.refresh_token.as_deref(), Some("keeps-token"));
    assert_lifetime(result.expires_at, 60);
}

// An answer without expires_in must not be stored as already-expired.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_DefaultsExpiry
#[tokio::test]
async fn minimax_code_defaults_the_expiry() {
    let upstream = fixed(200, r#"{"access_token":"a2","refresh_token":"r2"}"#).await;
    let result = mcode_refresh(&upstream, "minimax-code", "expiry-token").await.unwrap();
    assert_lifetime(result.expires_at, 3600);
}

// The two sites are distinct accounts, so neither may borrow the other's host.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_SitesAreDistinct
#[test]
fn minimax_code_sites_are_distinct() {
    let conn = connection(json!({"refreshToken": "rt"}));
    let site = |provider: &str| refresher().resolve_config(provider, &conn).unwrap().0;
    for provider in ["minimax-code", "minimax-code-global"] {
        assert!(!site(provider).is_empty(), "no token endpoint registered for {provider}");
    }
    assert_ne!(site("minimax-code"), site("minimax-code-global"), "sign-ins are per site");
}

// A spent refresh token is the only answer that means the sign-in is gone.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_SpentTokenIsGrantDead
#[tokio::test]
async fn minimax_code_spent_token_is_grant_dead() {
    let upstream = fixed(400, r#"{"error":"invalid_grant"}"#).await;
    let error = mcode_refresh(&upstream, "minimax-code", "spent-token").await.unwrap_err();
    assert!(grant_dead(&error), "a spent refresh token must read as a dead grant: {error}");
}

// A blip is not a dead sign-in: the account must keep serving.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_TransientFailureIsNotGrantDead
#[tokio::test]
async fn minimax_code_transient_failure_is_not_grant_dead() {
    for (name, status, body) in [
        ("token endpoint down", 502, "boom"),
        ("rate limited", 429, r#"{"error":"slow_down"}"#),
        ("server error with a body", 500, r#"{"error":"internal"}"#),
    ] {
        let upstream = fixed(status, body).await;
        let error = mcode_refresh(&upstream, "minimax-code", &format!("transient-{status}"))
            .await
            .expect_err(&format!("{name}: a {status} answer returned no error"));
        assert!(!grant_dead(&error), "{name}: {error}");
    }
}

// Two concurrent refreshes of one single-use token produce exactly one upstream send.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_DedupesConcurrentRefreshes
#[tokio::test]
async fn minimax_code_dedupes_concurrent_refreshes() {
    let upstream = fixed(200, MCODE_OK).await;
    let conn = connection(json!({"refreshToken": "concurrent-token"}));
    let refresher = refresher();
    let (first, second) = mapped(
        vec![upstream.at(MCODE_CN, "")],
        async { tokio::join!(refresher.refresh("minimax-code", &conn), refresher.refresh("minimax-code", &conn)) },
    )
    .await;
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.access_token, second.access_token);
    assert_eq!(first.refresh_token, second.refresh_token);
    assert_eq!(upstream.hits(), 1, "a single-use token cannot be spent twice");
}

// A refresh that lands a few milliseconds after the previous one finished: the flight is gone, so
// only the cached answer keeps the single-use token from being posted again.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_SequentialRefreshesShareOneResult
#[tokio::test]
async fn minimax_code_sequential_refreshes_share_one_result() {
    let upstream = fixed(200, MCODE_OK).await;
    let first = mcode_refresh(&upstream, "minimax-code", "sequential-token").await.unwrap();
    let second = mcode_refresh(&upstream, "minimax-code", "sequential-token").await.unwrap();
    assert_eq!(upstream.hits(), 1, "a single-use token cannot be spent twice");
    assert_eq!(second.access_token, first.access_token);
    assert_eq!(second.refresh_token, first.refresh_token);
    // The cached answer carries the ROTATED refresh token, so the caller stores r2 rather than
    // resending the spent one.
    assert_eq!(second.refresh_token.as_deref(), Some("r2"));
}

// A failed refresh must not be cached: the next attempt reaches the endpoint again.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_FailedRefreshIsNotCached
#[tokio::test]
async fn minimax_code_failed_refresh_is_not_cached() {
    let upstream = mock(|_, index| {
        if index == 0 {
            Reply::new(500, "boom")
        } else {
            Reply::new(200, MCODE_OK)
        }
    })
    .await;
    assert!(mcode_refresh(&upstream, "minimax-code", "failed-token").await.is_err());
    let second = mcode_refresh(&upstream, "minimax-code", "failed-token").await.unwrap();
    assert_eq!(upstream.hits(), 2, "a failed refresh must not be cached");
    assert_eq!(second.access_token, "a2", "from the retry");
}

// minimax-code and minimax-code-global are separate sites: a grant for one says nothing about the
// other, so the same token value under a different provider must not share an answer.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_CacheDoesNotCrossProviders
#[tokio::test]
async fn minimax_code_cache_does_not_cross_providers() {
    let code = fixed(200, MCODE_OK).await;
    let global = fixed(200, r#"{"access_token":"g2","refresh_token":"gr2","expires_in":3600}"#).await;
    let shared = "cross-provider-token";
    let code_result = mcode_refresh(&code, "minimax-code", shared).await.unwrap();
    let global_result = mcode_refresh(&global, "minimax-code-global", shared).await.unwrap();
    assert_eq!((code.hits(), global.hits()), (1, 1), "the cache must not cross providers");
    assert_ne!(code_result.access_token, global_result.access_token, "the cache leaked across providers");
    assert_eq!(global_result.access_token, "g2");
}

// A provider with no registered site is refused before any request goes out.
// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_RejectsUnknownProvider
#[tokio::test]
async fn minimax_code_rejects_an_unknown_provider() {
    let conn = connection(json!({"refreshToken": "r1"}));
    assert!(
        refresher().refresh("minimax", &conn).await.is_err(),
        "the API-key minimax provider was accepted by the mcode refresher"
    );
}

// go: internal/proxy/oauth/minimax_code_test.go::TestRefreshMiniMaxCode_Registered
#[test]
fn minimax_code_is_registered_for_both_sites() {
    let conn = connection(json!({"refreshToken": "rt"}));
    for provider in ["minimax-code", "minimax-code-global"] {
        assert!(refresher().resolve_config(provider, &conn).is_ok(), "no refresher for {provider}");
    }
}

// ---- nous_test.go ----

const NOUS: &str = "https://portal.nousresearch.com";

// go: internal/proxy/oauth/nous_test.go::TestRefreshNousToken
#[tokio::test]
async fn nous_refresh_exchanges_the_token_and_mints_an_agent_key() {
    let upstream = mock(|seen, _| match seen.path.as_str() {
        "/api/oauth/token" => Reply::new(
            200,
            r#"{"access_token":"at_refreshed_123","refresh_token":"rt_refreshed_456","expires_in":3600}"#,
        ),
        "/api/oauth/agent-key" => Reply::new(
            200,
            r#"{"api_key":"sk-nous-agent-refreshed","key_id":"key_refreshed_abc","expires_at":"2026-10-15T02:00:00Z"}"#,
        ),
        _ => Reply::new(404, "not found"),
    })
    .await;
    let conn = connection(json!({"refreshToken": "rt_initial_999"}));
    let result = mapped(vec![upstream.at(NOUS, "")], refresher().refresh("nous", &conn)).await.unwrap();
    let requests = upstream.requests();
    let token = requests.iter().find(|seen| seen.path == "/api/oauth/token").expect("token request");
    assert_eq!(token.form_value("grant_type"), "refresh_token");
    assert_eq!(token.form_value("refresh_token"), "rt_initial_999");
    assert_eq!(token.header("x-nous-refresh-token"), "rt_initial_999");
    let agent = requests.iter().find(|seen| seen.path == "/api/oauth/agent-key").expect("agent-key request");
    assert_eq!(agent.header("authorization"), "Bearer at_refreshed_123");
    assert_eq!(result.access_token, "at_refreshed_123");
    assert_eq!(result.refresh_token.as_deref(), Some("rt_refreshed_456"));
    assert_eq!(result.extra["apiKey"], "sk-nous-agent-refreshed");
}

/// The statuses a revoked, rejected and unavailable token endpoint answers, with how each reads.
fn refusal_cases(filler: u8) -> Vec<(&'static str, u16, String, bool, bool)> {
    vec![
        ("401 revoked grant truncates long body", 401, String::from_utf8(vec![filler; 4096]).unwrap(), true, true),
        ("400 invalid_grant marks grant dead", 400, r#"{"error":"invalid_grant"}"#.into(), false, true),
        ("500 server error is retryable", 500, "upstream unavailable".into(), false, false),
    ]
}

fn assert_refusal(name: &str, error: &Error, status: u16, unauthorized_want: bool, dead_want: bool) {
    let Error::Upstream { status: got, body } = error else {
        panic!("{name}: want an upstream refusal, got {error}");
    };
    assert_eq!(*got, status, "{name}: status");
    assert!(body.len() <= 200, "{name}: body length = {}, want <= 200", body.len());
    assert_eq!(unauthorized(error), unauthorized_want, "{name}: unauthorized");
    assert_eq!(grant_dead(error), dead_want, "{name}: grant dead");
}

// go: internal/proxy/oauth/nous_test.go::TestRefreshNous_SurfacesOAuthRefreshErrorAndTruncatesBody
#[tokio::test]
async fn nous_surfaces_the_refresh_error_and_truncates_the_body() {
    for (name, status, body, unauthorized_want, dead_want) in refusal_cases(b's') {
        let upstream = mock(move |_, _| Reply::new(status, body.clone())).await;
        let conn = connection(json!({"refreshToken": format!("nous-refusal-{status}")}));
        let error = mapped(vec![upstream.at(NOUS, "")], refresher().refresh("nous", &conn))
            .await
            .unwrap_err();
        assert_refusal(name, &error, status, unauthorized_want, dead_want);
    }
}

// go: internal/proxy/oauth/nous_test.go::TestRefreshZcode_SurfacesOAuthRefreshError
#[tokio::test]
async fn zcode_surfaces_the_refresh_error() {
    for (name, status, body, unauthorized_want, dead_want) in refusal_cases(b'z') {
        let upstream = mock(move |_, _| Reply::new(status, body.clone())).await;
        let conn = connection(json!({"refreshToken": format!("zcode-refusal-{status}")}));
        let error = OauthRefresher::new(reqwest::Client::new())
            .with_endpoint("zcode", format!("{}/api/v1/oauth/token", upstream.base))
            .refresh("zcode", &conn)
            .await
            .unwrap_err();
        assert_refusal(name, &error, status, unauthorized_want, dead_want);
    }
}

// ---- opencode_console_test.go ----

const OPENCODE: &str = "https://opencode.ai/console/auth/device/token";

// go: internal/proxy/oauth/opencode_console_test.go::TestOpencodeConsoleRefreshRegisteredForBothLanes
#[test]
fn opencode_console_refresh_is_registered_for_both_lanes() {
    let conn = connection(json!({"refreshToken": "rt"}));
    for provider in ["opencode-go", "opencode-zen"] {
        assert!(
            refresher().resolve_config(provider, &conn).is_ok(),
            "{provider}: one Console grant serves both lanes"
        );
    }
}

// go: internal/proxy/oauth/opencode_console_test.go::TestRefreshOpencodeConsole_success
#[tokio::test]
async fn opencode_console_refresh_success() {
    let upstream = fixed(
        200,
        r#"{"access_token":"oc-access-2","refresh_token":"oc-refresh-2","expires_in":7200,"org_id":"org-7"}"#,
    )
    .await;
    let conn = connection(json!({"refreshToken": "opencode-success-rt-1"}));
    let result = mapped(vec![upstream.at(OPENCODE, "")], refresher().refresh("opencode-go", &conn))
        .await
        .unwrap();
    // The request is JSON, not form-encoded, and carries the CLI agent.
    let seen = &upstream.requests()[0];
    let body = seen.json();
    assert_eq!(body["grant_type"], "refresh_token");
    assert_eq!(body["refresh_token"], "opencode-success-rt-1");
    assert_eq!(body["client_id"], "opencode-cli");
    assert_eq!(seen.header("content-type"), "application/json");
    assert_eq!(seen.header("user-agent"), "opencode/1.18.31");
    assert_eq!(result.access_token, "oc-access-2");
    assert_eq!(result.refresh_token.as_deref(), Some("oc-refresh-2"), "the rotated token");
    assert_lifetime(result.expires_at, 7200);
    assert_eq!(result.extra["providerSpecificData"]["orgId"], "org-7");
}

// The Console may omit the rotated refresh token; the stored one is kept.
// go: internal/proxy/oauth/opencode_console_test.go::TestRefreshOpencodeConsole_keepsOldRefreshToken
#[tokio::test]
async fn opencode_console_keeps_the_old_refresh_token() {
    let upstream = fixed(200, r#"{"access_token":"oc-access-3"}"#).await;
    let conn = connection(json!({"refreshToken": "opencode-keeps-rt-2"}));
    let result = mapped(vec![upstream.at(OPENCODE, "")], refresher().refresh("opencode-zen", &conn))
        .await
        .unwrap();
    assert_eq!(result.refresh_token.as_deref(), Some("opencode-keeps-rt-2"));
    assert_lifetime(result.expires_at, 3600);
}

// go: internal/proxy/oauth/opencode_console_test.go::TestRefreshOpencodeConsole_invalidGrantIsGrantDead
#[tokio::test]
async fn opencode_console_invalid_grant_is_grant_dead() {
    let upstream = fixed(400, r#"{"error":"invalid_grant","error_description":"refresh token rejected"}"#).await;
    let conn = connection(json!({"refreshToken": "opencode-dead-rt-3"}));
    let error = mapped(vec![upstream.at(OPENCODE, "")], refresher().refresh("opencode-go", &conn))
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Upstream { status: 400, .. }), "{error}");
    assert!(grant_dead(&error), "the rejected Console grant must read as grant-dead");
}

// A 5xx or a transport failure is not proof the sign-in is gone.
// go: internal/proxy/oauth/opencode_console_test.go::TestRefreshOpencodeConsole_transientFailuresStayAlive
#[tokio::test]
async fn opencode_console_transient_failures_stay_alive() {
    let down = fixed(500, r#"{"error":"temporary"}"#).await;
    let conn = connection(json!({"refreshToken": "opencode-transient-rt-4"}));
    let error = mapped(vec![down.at(OPENCODE, "")], refresher().refresh("opencode-go", &conn))
        .await
        .unwrap_err();
    assert!(!grant_dead(&error), "a 500 must not read as grant-dead: {error}");

    let empty = fixed(200, r#"{"expires_in":3600}"#).await;
    let conn = connection(json!({"refreshToken": "opencode-transient-rt-5"}));
    let outcome = mapped(vec![empty.at(OPENCODE, "")], refresher().refresh("opencode-go", &conn)).await;
    assert!(outcome.is_err(), "an answer without an access token must fail");
}

// An error field on a 200 body is still a rejection.
// go: internal/proxy/oauth/opencode_console_test.go::TestRefreshOpencodeConsole_errorFieldOnOK
#[tokio::test]
async fn opencode_console_error_field_on_ok_is_a_rejection() {
    let upstream = fixed(200, r#"{"error":"invalid_grant"}"#).await;
    let conn = connection(json!({"refreshToken": "opencode-errorok-rt-6"}));
    let error = mapped(vec![upstream.at(OPENCODE, "")], refresher().refresh("opencode-zen", &conn))
        .await
        .unwrap_err();
    assert!(grant_dead(&error), "a 200 body naming invalid_grant must read as grant-dead: {error}");
}

// go: internal/proxy/oauth/opencode_console_test.go::TestRefreshOpencodeConsole_requiresRefreshToken
#[tokio::test]
async fn opencode_console_requires_a_refresh_token() {
    let upstream = fixed(200, "{}").await;
    let outcome = mapped(
        vec![upstream.at(OPENCODE, "")],
        refresher().refresh("opencode-go", &Default::default()),
    )
    .await;
    assert!(outcome.is_err(), "expected an error with no refresh token");
    assert_eq!(upstream.hits(), 0, "the token endpoint must not be called without a refresh token");
}
