//! Free Pi device-flow accounts: session headers, one session per account, conflict recovery.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine;
use serde_json::{Value, json};

use crate::common::*;
use crate::util::*;

/// Go `freePiToken`: an unsigned JWT-shaped token expiring in 2100.
fn free_pi_token(sub: &str) -> String {
    let claims = json!({"sub": sub, "exp": 4_102_444_800_i64}).to_string();
    format!(
        "hdr.{}.sig",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims)
    )
}

fn add_free_pi(env: &Env, id: &str, token: &str, up: &Upstream, extra: Value) {
    let mut specific = json!({"authMethod": "device_flow"});
    specific
        .as_object_mut()
        .expect("specific")
        .extend(extra.as_object().cloned().unwrap_or_default());
    env.add_connection_data(
        id,
        "free-pi",
        &format!("Free Pi {id}"),
        json!({
            "apiKey": token,
            "accessToken": token,
            "baseUrl": format!("{}/v1/chat/completions", up.url),
            "providerSpecificData": specific,
        }),
    );
}

fn free_pi_body() -> Value {
    chat_body("free-pi/deepseek/deepseek-v4-flash", false)
}

/// Fails the first chat with a concurrent-session 409 and counts `/session/reset` calls.
async fn conflict_upstream(env: &Env) -> (Upstream, Arc<AtomicUsize>) {
    let resets = Arc::new(AtomicUsize::new(0));
    let chats = Arc::new(AtomicUsize::new(0));
    let (seen_resets, seen_chats) = (resets.clone(), chats.clone());
    let up = env
        .upstream(move |req| {
            if req.path == "/session/reset" {
                seen_resets.fetch_add(1, Ordering::SeqCst);
                return Reply::json(200, r#"{"released":true}"#);
            }
            if seen_chats.fetch_add(1, Ordering::SeqCst) == 0 {
                return Reply::json(
                    409,
                    r#"{"code":"concurrent_session","message":"You've already got 4 free-pi CLI sessions running."}"#,
                );
            }
            chat_completion()
        })
        .await;
    (up, resets)
}

// go: internal/integration/free_pi_test.go::TestFreePi_ForwardsSessionHeadersToUpstream
#[tokio::test]
async fn free_pi_forwards_session_headers_to_upstream() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    let token = free_pi_token(&unique("headers"));
    add_free_pi(&env, "conn-freepi", &token, &up, json!({}));
    env.post("/v1/chat/completions", &free_pi_body())
        .await
        .assert_status(200);
    let got = up.last();
    assert_eq!(
        got.header("authorization"),
        format!("Bearer {token}"),
        "want the connection credential"
    );
    assert!(
        !got.header("x-session-id").is_empty(),
        "x-session-id missing: upstream ties every completion to it"
    );
    assert!(
        !got.header("x-client-version").is_empty(),
        "x-client-version missing: upstream refuses clients below its published minimum"
    );
    assert_eq!(
        got.model(),
        "deepseek/deepseek-v4-flash",
        "want the provider's own id"
    );
}

// go: internal/integration/free_pi_test.go::TestFreePi_SessionIDIsStablePerAccount
#[tokio::test]
async fn free_pi_session_id_is_stable_per_account() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    let token = free_pi_token(&unique("shared"));
    add_free_pi(&env, "conn-freepi-a", &token, &up, json!({}));
    add_free_pi(&env, "conn-freepi-b", &token, &up, json!({}));
    env.post("/v1/chat/completions", &free_pi_body())
        .await
        .assert_status(200);
    let first = up.last().header("x-session-id");
    env.post("/v1/chat/completions", &free_pi_body())
        .await
        .assert_status(200);
    let second = up.last().header("x-session-id");
    assert_eq!(
        first, second,
        "two connections on one account must occupy exactly one upstream session"
    );
}

// Go's TestFreePi_ConflictResetsOnceAndRetries resets the account's other sessions here; Busbar
// 1.0.80, like free-pi-cli, answers with the 409 and leaves them alone.
#[tokio::test]
async fn free_pi_conflict_is_returned_and_resets_no_session() {
    let env = Env::new();
    let (up, resets) = conflict_upstream(&env).await;
    add_free_pi(
        &env,
        "conn-freepi",
        &free_pi_token(&unique("conflict")),
        &up,
        json!({}),
    );
    let res = env.post("/v1/chat/completions", &free_pi_body()).await;
    res.assert_status(409);
    assert_eq!(
        resets.load(Ordering::SeqCst),
        0,
        "another session was closed"
    );
}

// go: internal/integration/free_pi_test.go::TestFreePi_ConflictSurfacesWhenAutoResetOff
#[tokio::test]
async fn free_pi_conflict_surfaces_when_auto_reset_off() {
    let env = Env::new();
    let (up, resets) = conflict_upstream(&env).await;
    add_free_pi(
        &env,
        "conn-freepi",
        &free_pi_token(&unique("optout")),
        &up,
        json!({"freePiAutoReset": false}),
    );
    let res = env.post("/v1/chat/completions", &free_pi_body()).await;
    assert_ne!(
        res.status,
        200,
        "a 409 was reported as success: {}",
        res.trunc()
    );
    assert_eq!(
        resets.load(Ordering::SeqCst),
        0,
        "no session reset when auto-reset is off"
    );
}

// go: internal/integration/free_pi_test.go::TestFreePi_AdGateIsReportedVerbatim
#[tokio::test]
async fn free_pi_ad_gate_is_reported_verbatim() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::json(
                403,
                r#"{"code":"ads_not_showing","message":"Ads aren't showing for this account."}"#,
            )
        })
        .await;
    add_free_pi(
        &env,
        "conn-freepi",
        &free_pi_token(&unique("noads")),
        &up,
        json!({}),
    );
    let res = env.post("/v1/chat/completions", &free_pi_body()).await;
    assert_ne!(
        res.status,
        200,
        "the ad gate was reported as success: {}",
        res.trunc()
    );
    assert_eq!(res.status, 403, "the upstream 403 must reach the client");
    assert!(
        up.requests().iter().all(|r| r.path != "/ads/impression"),
        "an ad impression was posted without an ad being displayed"
    );
}

// go: internal/integration/free_pi_test.go::TestFreePi_NoImpressionWithoutARender
#[tokio::test]
async fn free_pi_no_impression_without_a_render() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    add_free_pi(
        &env,
        "conn-freepi",
        &free_pi_token(&unique("render")),
        &up,
        json!({}),
    );
    env.post("/v1/chat/completions", &free_pi_body())
        .await
        .assert_status(200);
    assert!(
        up.requests().iter().all(|r| r.path != "/ads/impression"),
        "an ad impression was posted without an ad being displayed"
    );
}

#[tokio::test]
async fn free_pi_ads_required_recovers_once() {
    let env = Env::new();
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let ad_token = "ad-token";
    let up = env
        .upstream(move |req| {
            if req.path == "/ads/next" {
                return Reply::json(
                    200,
                    r#"{"ad_id":"ad-1","click_token":"ad-token","creative":{}}"#,
                );
            }
            if req.path == "/ads/impression" {
                return Reply::json(200, "{}");
            }
            let attempt = seen.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 || req.header("x-freepi-ad-token") != ad_token {
                Reply::json(
                    403,
                    r#"{"code":"ads_required","message":"Ads are required"}"#,
                )
            } else {
                chat_completion()
            }
        })
        .await;
    for id in ["conn-ads-a", "conn-ads-b"] {
        add_free_pi(&env, id, &free_pi_token(&unique(id)), &up, json!({}));
    }
    for request in 1..=2 {
        env.post("/v1/chat/completions", &free_pi_body())
            .await
            .assert_status(200);
        assert_eq!(hits.load(Ordering::SeqCst), request * 2);
    }
    let requests = up.requests();
    let next = requests
        .iter()
        .find(|req| req.path == "/ads/next")
        .unwrap();
    let chat = requests
        .iter()
        .filter(|req| req.path == "/v1/chat/completions")
        .collect::<Vec<_>>();
    assert_eq!(
        next.header("x-turn-id"),
        chat[0].header("x-turn-id"),
        "ad fetch and initial completion share turn id"
    );
    assert_eq!(chat[1].header("x-freepi-ad-token"), ad_token);
    assert_eq!(chat[3].header("x-freepi-ad-token"), ad_token);
}
