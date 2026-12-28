//! 1:1 ports of `deepseek_web_browser_test.go`: the browser fingerprint and the error taxonomy.

use super::client::{DsError, auth_failure};
use super::deepseek_web_test::*;
use super::enforce::{
    CODE_AUTH_FAILED, CODE_IP_RESTRICTED, CODE_MISSING_TOKEN, CODE_MUTED, CODE_USER_BANNED,
};
use super::stealth::{self, COMPLETION_PATH};
use serde_json::json;

const OK_FRAMES: [&str; 2] = [
    "data: {\"p\":\"response\",\"v\":{\"response\":{\"fragments\":[{\"type\":\"ANSWER\",\"content\":\"ok\"}]}}}\n\n",
    "data: {\"p\":\"response/status\",\"v\":\"FINISHED\"}\n\n",
];

// go: internal/proxy/executor/deepseek_web_browser_test.go::TestDeepSeekChatCallCarriesNoClientBlock
#[test]
fn go_deepseek_chat_call_carries_no_client_block() {
    let headers = stealth::browser_headers("https://chat.deepseek.com", &stealth::Headers::new());
    for name in [
        "x-client-bundle-id",
        "x-client-version",
        "x-client-platform",
        "x-client-locale",
        "x-client-timezone-offset",
        "x-device-id",
        "x-device-model",
    ] {
        assert!(
            !headers.contains_key(name),
            "chat call carries {name}, want it absent"
        );
    }
}

// go: internal/proxy/executor/deepseek_web_browser_test.go::TestDeepSeekClientVersionMatchesTheSite
#[test]
fn go_deepseek_client_version_matches_the_site() {
    assert_eq!(stealth::CLIENT_VERSION, "2.10.0");
}

// go: internal/proxy/executor/deepseek_web_browser_test.go::TestDeepSeekTurnSendsTheConfiguredCookie
#[tokio::test]
async fn go_deepseek_turn_sends_the_configured_cookie() {
    let fake = Fake::new(&OK_FRAMES).await;
    let request = with_conn(
        streaming(turn(
            &fake,
            "user-token-1",
            "",
            chat_body("deepseek-v4-pro", &[user("hello")]),
        )),
        "deepSeekCookie",
        json!("ds_session_id=abc; aws-waf-token=def"),
    );
    assert_eq!(run(request).await.status, 200);
    let paths: Vec<String> = fake.state.lock().headers.keys().cloned().collect();
    assert!(!paths.is_empty());
    for path in paths {
        assert_ne!(fake.header(&path, "cookie"), "", "{path} carried no cookie");
    }
}

// go: internal/proxy/executor/deepseek_web_browser_test.go::TestDeepSeekTurnNeverFabricatesACookie
#[tokio::test]
async fn go_deepseek_turn_never_fabricates_a_cookie() {
    let fake = Fake::new(&OK_FRAMES).await;
    let request = streaming(turn(
        &fake,
        "user-token-1",
        "",
        chat_body("deepseek-v4-pro", &[user("hello")]),
    ));
    assert_eq!(run(request).await.status, 200);
    let paths: Vec<String> = fake.state.lock().headers.keys().cloned().collect();
    for path in paths {
        let cookie = fake.header(&path, "cookie");
        assert!(
            !cookie.contains("HWWAFSESID=") && !cookie.contains("Hm_lvt_"),
            "{path} carried a fabricated cookie: {cookie:?}"
        );
    }
}

// go: internal/proxy/executor/deepseek_web_browser_test.go::TestDeepSeekOriginIsOnlyOnThePostCalls
#[tokio::test]
async fn go_deepseek_origin_is_only_on_the_post_calls() {
    let fake = Fake::new(&OK_FRAMES).await;
    let request = streaming(turn(
        &fake,
        "user-token-origin",
        "",
        chat_body("deepseek-v4-pro", &[user("hello")]),
    ));
    assert_eq!(run(request).await.status, 200);
    assert_eq!(
        fake.header("/api/v0/users/current", "origin"),
        "",
        "the token exchange must carry no Origin"
    );
    assert_eq!(fake.header(COMPLETION_PATH, "origin"), fake.base);
}

// go: internal/proxy/executor/deepseek_web_browser_test.go::TestDeepSeekPlainPathAlsoSplitsTheOrigin
#[tokio::test]
async fn go_deepseek_plain_path_also_splits_the_origin() {
    let fake = Fake::new(&[&turn_frames(1, "ok")]).await;
    let request = with_conn(
        turn(
            &fake,
            "user-token-plain",
            "conversation-plain",
            chat_body("deepseek-chat", &[user("hi")]),
        ),
        "stealth",
        json!(false),
    );
    assert_eq!(run(request).await.status, 200);
    assert_eq!(fake.header("/api/v0/users/current", "origin"), "");
    assert_eq!(fake.header(COMPLETION_PATH, "origin"), fake.base);
}

// go: internal/proxy/executor/deepseek_web_browser_test.go::TestDeepSeekAuthFailureMapsEachCodeToItsStatus
#[test]
fn go_deepseek_auth_failure_maps_each_code_to_its_status() {
    for (name, code, want) in [
        ("a rejected credential is a 401", CODE_AUTH_FAILED, 401),
        ("a missing token is a 401", CODE_MISSING_TOKEN, 401),
        ("a ban is a 403", CODE_USER_BANNED, 403),
        ("an address refusal is a 403", CODE_IP_RESTRICTED, 403),
        ("a mute is a 429", CODE_MUTED, 429),
        ("anything else is a 502", 49999, 502),
    ] {
        let (status, _) = auth_failure(&DsError::api(code, "refused"), "user-token-1");
        assert_eq!(status, want, "{name}");
    }
}

// go: internal/proxy/executor/deepseek_web_browser_test.go::TestDeepSeekAuthFailureDropsTheCachedToken
#[test]
fn go_deepseek_auth_failure_drops_the_cached_token() {
    stealth::TOKENS.put("user-token-drop", "access-token");
    assert!(
        stealth::TOKENS.get("user-token-drop").is_some(),
        "the token was not cached"
    );
    let _ = auth_failure(
        &DsError::api(CODE_AUTH_FAILED, "refused"),
        "user-token-drop",
    );
    assert!(
        stealth::TOKENS.get("user-token-drop").is_none(),
        "the cached token survived an auth failure"
    );
}

// go: internal/proxy/executor/deepseek_web_browser_test.go::TestDeepSeekBanKeepsTheCachedToken
#[test]
fn go_deepseek_ban_keeps_the_cached_token() {
    stealth::TOKENS.put("user-token-banned", "access-token");
    let _ = auth_failure(
        &DsError::api(CODE_USER_BANNED, "banned"),
        "user-token-banned",
    );
    assert!(
        stealth::TOKENS.get("user-token-banned").is_some(),
        "the cached token was dropped for a ban"
    );
}
