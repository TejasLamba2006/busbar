use std::net::SocketAddr;

use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{
    go_validation_tests::{create_node, error_message, post_to, validate},
    tests::test_state,
    validate_probe::stub::{static_probe_stub, with_probe_stub},
};
use crate::providers;

fn deepseek_body(token: &str) -> Vec<u8> {
    json!({"code":0,"data":{"biz_data":{"token":token}}})
        .to_string()
        .into_bytes()
}

fn quote(value: &str) -> String {
    serde_json::to_string(value).unwrap()
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateDeepSeekWeb
#[tokio::test]
async fn validate_deep_seek_web() {
    type Case<'a> = (
        &'a str,
        &'a str,
        Result<(u16, Vec<u8>), String>,
        bool,
        &'a str,
    );
    let cases: Vec<Case> = vec![
        (
            "valid token",
            "user-token-1",
            Ok((200, deepseek_body("access-token"))),
            true,
            "",
        ),
        (
            "json-wrapped localStorage value",
            r#"{"value":"user-token-2"}"#,
            Ok((200, deepseek_body("access-token"))),
            true,
            "",
        ),
        (
            "rejected credential arrives as HTTP 200",
            "stale-token",
            Ok((
                200,
                json!({"code":40003,"msg":"Authorization Failed"})
                    .to_string()
                    .into_bytes(),
            )),
            false,
            "userToken is invalid or expired",
        ),
        (
            "HTTP 401",
            "stale-token",
            Ok((401, Vec::new())),
            false,
            "userToken is invalid or expired",
        ),
        (
            "HTTP 200 without a token is not a valid session",
            "user-token-3",
            Ok((200, json!({"code":0,"data":{}}).to_string().into_bytes())),
            false,
            "no access token",
        ),
        (
            "missing credential",
            "   ",
            Err("must not reach upstream".into()),
            false,
            "Missing userToken",
        ),
        (
            "a muted account is named, not reported as a dead token",
            "user-token-4",
            Ok((
                200,
                json!({"code":0,"data":{"biz_code":5,"biz_msg":"user is muted"}})
                    .to_string()
                    .into_bytes(),
            )),
            false,
            "refused this account",
        ),
    ];
    for (name, api_key, response, want_valid, want_message) in cases {
        let guard = with_probe_stub(move |_, _| response.clone());
        let (status, out) = validate(&format!(
            r#"{{"provider":"deepseek-web","apiKey":{}}}"#,
            quote(api_key)
        ))
        .await;
        assert_eq!(status, StatusCode::OK, "{name}");
        assert_eq!(out["valid"], want_valid, "{name}: {out}");
        if !want_message.is_empty() {
            assert!(error_message(&out).contains(want_message), "{name}: {out}");
        }
        if name == "missing credential" {
            assert!(
                guard.calls().is_empty(),
                "a probe with no credential must not reach upstream"
            );
        }
    }
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateDeepSeekWebSendsBrowserFingerprint
#[tokio::test]
async fn validate_deep_seek_web_sends_browser_fingerprint() {
    let guard = with_probe_stub(|_, _| Ok((200, deepseek_body("access-token"))));
    validate(r#"{"provider":"deepseek-web","apiKey":"user-token-1"}"#).await;
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    let probe = &calls[0];
    assert_eq!(probe.url, "https://chat.deepseek.com/api/v0/users/current");
    assert_eq!(probe.header("Authorization"), "Bearer user-token-1");
    for (header, want) in [
        ("Sec-Fetch-Mode", "cors"),
        ("Sec-Fetch-Site", "same-origin"),
        ("Referer", "https://chat.deepseek.com/"),
        (
            "User-Agent",
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/152.0.0.0 Safari/537.36",
        ),
    ] {
        assert_eq!(probe.header(header), want, "{header}");
    }
    // The client block and hints belong to the settings calls, not the chat ones.
    for header in [
        "X-Client-Bundle-Id",
        "X-Client-Version",
        "X-Client-Platform",
        "Sec-Ch-Ua-Platform",
    ] {
        assert_eq!(probe.header(header), "", "{header} must be absent");
    }
    // The token exchange is a GET and the site leaves the origin off its GETs.
    assert_eq!(probe.header("Origin"), "");
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateDeepSeekWebSendsTheConfiguredCookie
#[tokio::test]
async fn validate_deep_seek_web_sends_the_configured_cookie() {
    let guard = with_probe_stub(|_, _| Ok((200, deepseek_body("access-token"))));
    validate(
        r#"{"provider":"deepseek-web","apiKey":"user-token-1","providerSpecificData":{"deepSeekCookie":"ds_session_id=abc; aws-waf-token=def"}}"#,
    )
    .await;
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].header("Cookie").contains("aws-waf-token=def"));
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateDeepSeekWebNormalizesJSONCookieExport
#[tokio::test]
async fn validate_deep_seek_web_normalizes_json_cookie_export() {
    let guard = with_probe_stub(|_, _| Ok((200, deepseek_body("access-token"))));
    let export =
        quote(r#"[{"name":"ds_session_id","value":"abc"},{"name":"aws-waf-token","value":"def"}]"#);
    validate(&format!(
        r#"{{"provider":"deepseek-web","apiKey":"user-token-1","providerSpecificData":{{"deepSeekCookie":{export}}}}}"#
    ))
    .await;
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].header("Cookie"),
        "ds_session_id=abc; aws-waf-token=def"
    );
}

const REGISTRY: &str =
    r#"[["wrb.fr","otAQ7b","[6,[],[],[[\"cf41b0e0dd7d53e5\",\"Flash-Lite\"]]]"]]"#;

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateGeminiWebProbesTheSessionAndReportsAStaleCookie
#[tokio::test]
async fn validate_gemini_web_probes_the_session_and_reports_a_stale_cookie() {
    let guard = with_probe_stub(|_, probe| {
        assert!(probe.url.contains("batchexecute"), "{}", probe.url);
        assert!(probe.body.contains("otAQ7b"), "{}", probe.body);
        assert!(
            probe
                .header("Cookie")
                .contains("__Secure-1PSID=cookie-value")
        );
        Ok((200, b"[null,false,false,1016]".to_vec()))
    });
    let (status, out) =
        validate(r#"{"provider":"gemini-web","apiKey":"__Secure-1PSID=cookie-value"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert!(error_message(&out).contains("__Secure-1PSID"));
    assert_eq!(guard.calls().len(), 1);
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateGeminiWebDoesNotMistakeTheRegistryConstantForARejection
#[tokio::test]
async fn validate_gemini_web_does_not_mistake_the_registry_constant_for_a_rejection() {
    // A live anonymous registry carries 1016 too, the same number the failure envelope uses.
    let _guard = with_probe_stub(|_, _| {
        Ok((
            200,
            br#"[["wrb.fr","otAQ7b","[6,[false,null,false],false,null,null,null,false,null,null,null,null,null,false,false,1016,[[\"cf41b0e0dd7d53e5\",\"Flash-Lite\"]]]"]]"#.to_vec(),
        ))
    });
    let (status, out) = validate(
        r#"{"provider":"gemini-web","apiKey":"__Secure-1PSID=cookie-value; __Secure-1PSIDTS=sidts-value"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true, "{out}");
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateGeminiWebAcceptsAWorkingCookie
#[tokio::test]
async fn validate_gemini_web_accepts_a_working_cookie() {
    let _guard = with_probe_stub(|_, _| Ok((200, REGISTRY.as_bytes().to_vec())));
    let (status, out) = validate(
        r#"{"provider":"gemini-web","apiKey":"__Secure-1PSID=cookie-value; __Secure-1PSIDTS=sidts-value"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true, "{out}");
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateGeminiWebWithoutACookieSaysItStillWorks
#[tokio::test]
async fn validate_gemini_web_without_a_cookie_says_it_still_works() {
    let guard = with_probe_stub(|_, _| Err("an empty credential has nothing to probe".into()));
    let (status, out) = validate(r#"{"provider":"gemini-web","apiKey":""}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true);
    assert!(guard.calls().is_empty());
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateGeminiWebSignsItsRegistryProbe
#[tokio::test]
async fn validate_gemini_web_signs_its_registry_probe() {
    let _guard = with_probe_stub(|_, probe| {
        assert!(
            probe.header("Authorization").starts_with("SAPISIDHASH "),
            "{}",
            probe.header("Authorization")
        );
        Ok((200, REGISTRY.as_bytes().to_vec()))
    });
    let (status, out) = validate(
        r#"{"provider":"gemini-web","apiKey":"__Secure-1PSID=psid; __Secure-1PSIDTS=sidts-value; SAPISID=sapisid-value"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true, "{out}");
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateGeminiWebReportsACookieWithoutTheSessionTimestamp
#[tokio::test]
async fn validate_gemini_web_reports_a_cookie_without_the_session_timestamp() {
    let _guard = with_probe_stub(|_, _| Ok((200, REGISTRY.as_bytes().to_vec())));
    let (status, out) =
        validate(r#"{"provider":"gemini-web","apiKey":"__Secure-1PSID=psid-only"}"#).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert!(error_message(&out).contains("__Secure-1PSIDTS"));
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateCookieProviderNormalizesJSONExport
#[tokio::test]
async fn validate_cookie_provider_normalizes_json_export() {
    let guard = with_probe_stub(|_, _| Ok((200, br#"[null,false,false,0,"wrb.fr"]"#.to_vec())));
    let export = quote(
        r#"[{"name":"__Secure-1PSID","value":"psid"},{"name":"__Secure-1PSIDTS","value":"sidts"}]"#,
    );
    let (status, out) =
        validate(&format!(r#"{{"provider":"gemini-web","apiKey":{export}}}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true, "{out}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].header("Cookie"),
        "__Secure-1PSID=psid; __Secure-1PSIDTS=sidts"
    );
}

// go: internal/handlers/dashboard/validate_web_providers_test.go::TestValidateCookieProviderReportsAMalformedJSONExport
#[tokio::test]
async fn validate_cookie_provider_reports_a_malformed_json_export() {
    let guard = static_probe_stub(&[200]);
    let bad = quote(r#"[{"name":"__Secure-1PSID","value":"#);
    let (status, out) = validate(&format!(r#"{{"provider":"gemini-web","apiKey":{bad}}}"#)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false);
    assert!(guard.calls().is_empty());
}

// go: internal/handlers/dashboard/validate_kimi_test.go::TestValidateKimiPlatformKeyProbesThePlatform
#[tokio::test]
async fn validate_kimi_platform_key_probes_the_platform() {
    let guard = with_probe_stub(|_, probe| {
        assert!(
            probe.url.starts_with("https://api.moonshot.ai/v1/models"),
            "{}",
            probe.url
        );
        assert_eq!(probe.method, "GET");
        assert!(probe.header("Authorization").starts_with("Be"));
        Ok((200, Vec::new()))
    });
    let (_, out) = validate(r#"{"provider":"kimi","apiKey":"sk-platformkey123"}"#).await;
    assert_eq!(out["valid"], true, "{out}");
    assert_eq!(guard.calls().len(), 1);
}

// go: internal/handlers/dashboard/validate_kimi_test.go::TestValidateKimiPlatformKeyRejectsAuthFailures
#[tokio::test]
async fn validate_kimi_platform_key_rejects_auth_failures() {
    let guard = static_probe_stub(&[401]);
    let (_, out) = validate(r#"{"provider":"kimi","apiKey":"sk-platformkey123"}"#).await;
    assert_eq!(out["valid"], false);
    assert_eq!(guard.calls().len(), 1);
}

// go: internal/handlers/dashboard/validate_kimi_test.go::TestValidateKimiCodeKeyKeepsCodingProbe
#[tokio::test]
async fn validate_kimi_code_key_keeps_coding_probe() {
    let guard = with_probe_stub(|_, probe| {
        assert!(
            !probe.url.starts_with("https://api.moonshot.ai"),
            "{}",
            probe.url
        );
        Ok((200, Vec::new()))
    });
    let (_, out) = validate(r#"{"provider":"kimi","apiKey":"sk-kimi-abc123"}"#).await;
    assert_eq!(out["valid"], true, "{out}");
    assert_eq!(guard.calls().len(), 1);
}

// ---- POST /api/provider-nodes/validate ----

async fn validate_node(body: &str, local: bool) -> (StatusCode, Value) {
    let (_file, state) = test_state();
    let mut request = Request::builder()
        .method("POST")
        .uri("/api/provider-nodes/validate")
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let peer: SocketAddr = if local {
        "127.0.0.1:3456"
    } else {
        "203.0.113.9:3456"
    }
    .parse()
    .unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = providers::dashboard_routes()
        .with_state(state)
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let payload =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap())
            .unwrap_or(Value::Null);
    (status, payload)
}

fn valid(out: &Value) -> bool {
    out["valid"].as_bool().unwrap_or(false)
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_RequiresBaseURLAndKey
#[tokio::test]
async fn validate_provider_node_requires_base_url_and_key() {
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate_node("{}", true).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!valid(&out));
    assert_eq!(out["error"], "Base URL and API key required");
    let (_, out) = validate_node(r#"{"baseUrl":"https://api.openai.com/v1"}"#, true).await;
    assert_eq!(out["error"], "Base URL and API key required");
    let (_, out) = validate_node(r#"{"apiKey":"sk-test"}"#, true).await;
    assert_eq!(out["error"], "Base URL and API key required");
    assert!(guard.calls().is_empty());
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_InvalidURLFormat
#[tokio::test]
async fn validate_provider_node_invalid_url_format() {
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate_node(r#"{"baseUrl":"not a url","apiKey":"k"}"#, true).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["error"], "Invalid URL format");
    assert!(guard.calls().is_empty());
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_PrivateTargetForRemoteCaller
#[tokio::test]
async fn validate_provider_node_private_target_for_remote_caller() {
    super::node_validate::test_override::set(Some(true));
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate_node(
        r#"{"baseUrl":"http://127.0.0.1:11434","apiKey":"k"}"#,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(valid(&out), "{out}");
    assert!(!guard.calls().is_empty());
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_StrictModeBlocksPrivateForRemoteCaller
#[tokio::test]
async fn validate_provider_node_strict_mode_blocks_private_for_remote_caller() {
    super::node_validate::test_override::set(Some(false));
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate_node(
        r#"{"baseUrl":"http://127.0.0.1:11434","apiKey":"k"}"#,
        false,
    )
    .await;
    super::node_validate::test_override::set(None);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["error"], "URL not allowed");
    assert!(guard.calls().is_empty());
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_LocalCallerAllowsSelfHostedNode
#[tokio::test]
async fn validate_provider_node_local_caller_allows_self_hosted_node() {
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate_node(
        r#"{"baseUrl":"http://localhost:11434","apiKey":"k","type":"openai-compatible"}"#,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(valid(&out), "{out}");
    assert!(!guard.calls().is_empty());
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_OpenAIValid
#[tokio::test]
async fn validate_provider_node_openai_valid() {
    let guard = static_probe_stub(&[200]);
    let (status, out) = validate_node(
        r#"{"baseUrl":"https://api.example.com/v1","apiKey":"sk-test","type":"openai-compatible"}"#,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(valid(&out), "{out}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].url, "https://api.example.com/v1/models");
    assert_eq!(calls[0].header("Authorization"), "Bearer sk-test");
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_OpenAIUnauthorized
#[tokio::test]
async fn validate_provider_node_openai_unauthorized() {
    let guard = static_probe_stub(&[401]);
    let (_, out) = validate_node(
        r#"{"baseUrl":"https://api.example.com/v1","apiKey":"bad","type":"openai-compatible"}"#,
        true,
    )
    .await;
    assert!(!valid(&out));
    assert_eq!(out["error"], "API key unauthorized");
    assert_eq!(guard.calls().len(), 1, "401 must not fall back to chat");
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_OpenAIModels404FallsBackToChat
#[tokio::test]
async fn validate_provider_node_openai_models404_falls_back_to_chat() {
    let guard = static_probe_stub(&[404, 200]);
    let (_, out) = validate_node(
        r#"{"baseUrl":"https://api.example.com/v1","apiKey":"k","type":"openai-compatible","modelId":"gpt-4"}"#,
        true,
    )
    .await;
    assert!(valid(&out), "{out}");
    assert_eq!(out["method"], "chat");
    let calls = guard.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].method, "POST");
    assert_eq!(calls[1].url, "https://api.example.com/v1/chat/completions");
    assert!(
        calls[1].body.contains(r#""model":"gpt-4""#),
        "{}",
        calls[1].body
    );
}

/// A gateway without a model list, in front of a GPT model that refuses `max_tokens`.
#[tokio::test]
async fn a_node_whose_model_refuses_max_tokens_has_a_good_key() {
    for (answer, good) in [
        (r#"{"error":{"message":"Unsupported parameter: 'max_tokens' is not supported with this model."}}"#, true),
        (r#"{"error":{"message":"unknown model"}}"#, false),
    ] {
        let _guard = with_probe_stub(move |call, _| {
            Ok(if call == 0 { (404, Vec::new()) } else { (400, answer.as_bytes().to_vec()) })
        });
        let (_, out) = validate_node(
            r#"{"baseUrl":"https://api.example.com/v1","apiKey":"k","type":"openai-compatible","modelId":"gpt-6-luna"}"#,
            true,
        )
        .await;
        assert_eq!(valid(&out), good, "{out}");
    }
}

#[tokio::test]
async fn compatible_node_validation_uses_first_listed_model_without_assignment() {
    let guard = with_probe_stub(|call, _| {
        if call == 0 {
            Ok((200, br#"{"data":[{"id":"custom-chat-v2"}]}"#.to_vec()))
        } else {
            Ok((
                200,
                br#"{"choices":[{"message":{"content":"ok"}}]}"#.to_vec(),
            ))
        }
    });
    let (_file, state) = test_state();
    create_node(
        &state,
        "openai-compatible-chat-unlisted",
        "openai-compatible",
        "Unlisted Model Node",
        json!({"baseUrl":"https://api.example.com/v1","prefix":"unlisted"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"openai-compatible-chat-unlisted","apiKey":"k"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(valid(&out), "{out}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1].body.contains(r#""model":"custom-chat-v2""#),
        "{}",
        calls[1].body
    );
    assert!(!calls[1].body.contains("gpt-4o-mini"), "{}", calls[1].body);
}

#[tokio::test]
async fn compatible_node_validation_probes_only_a_model_the_node_lists() {
    let guard = with_probe_stub(|call, _probe| {
        if call == 0 {
            Ok((200, br#"{"data":[{"id":"custom-chat-v2"}]}"#.to_vec()))
        } else {
            Ok((
                200,
                br#"{"choices":[{"message":{"content":"ok"}}]}"#.to_vec(),
            ))
        }
    });
    let (_file, state) = test_state();
    create_node(
        &state,
        "openai-compatible-chat-listed",
        "openai-compatible",
        "Listed Model Node",
        json!({"baseUrl":"https://api.example.com/v1","prefix":"listed"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"openai-compatible-chat-listed","apiKey":"k"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(valid(&out), "{out}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1].body.contains(r#""model":"custom-chat-v2""#),
        "{}",
        calls[1].body
    );
    assert!(!calls[1].body.contains("gpt-4o-mini"), "{}", calls[1].body);
}

#[tokio::test]
async fn openai_compatible_listed_model_auth_failure_is_invalid() {
    let guard = with_probe_stub(|call, _| {
        if call == 0 {
            Ok((200, br#"{"data":[{"id":"custom-chat-v2"}]}"#.to_vec()))
        } else {
            Ok((401, Vec::new()))
        }
    });
    let (_file, state) = test_state();
    create_node(
        &state,
        "openai-compatible-chat-listed-auth",
        "openai-compatible",
        "Listed Auth Node",
        json!({"baseUrl":"https://api.example.com/v1","prefix":"listed-auth"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"openai-compatible-chat-listed-auth","apiKey":"bad"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false, "{out}");
    assert_eq!(out["error"], "Invalid API key");
    assert_eq!(guard.calls().len(), 2);
}

#[tokio::test]
async fn compatible_node_with_no_listed_model_is_saved_as_unchecked() {
    let guard = with_probe_stub(|_, _| Ok((200, br#"{"data":[]}"#.to_vec())));
    let (_file, state) = test_state();
    create_node(
        &state,
        "openai-compatible-chat-unlisted",
        "openai-compatible",
        "Unlisted Model Node",
        json!({"baseUrl":"https://api.example.com/v1","prefix":"unlisted"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"openai-compatible-chat-unlisted","apiKey":"k"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["supported"], false, "{out}");
    assert_eq!(out["error"], "No model available for validation");
    assert_eq!(guard.calls().len(), 1, "must not probe an invented model");
}

#[tokio::test]
async fn openai_compatible_model_list_server_error_does_not_become_inconclusive() {
    let guard = static_probe_stub(&[503]);
    let (_file, state) = test_state();
    create_node(
        &state,
        "openai-compatible-chat-models-down",
        "openai-compatible",
        "Models Down Node",
        json!({"baseUrl":"https://api.example.com/v1","prefix":"down"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"openai-compatible-chat-models-down","apiKey":"k"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["supported"], true, "{out}");
    assert_eq!(out["valid"], false, "{out}");
    assert_eq!(out["error"], "Unexpected status (503)");
    assert_eq!(guard.calls().len(), 1);
}

#[tokio::test]
async fn anthropic_compatible_model_list_rate_limit_does_not_become_inconclusive() {
    let guard = static_probe_stub(&[429]);
    let (_file, state) = test_state();
    create_node(
        &state,
        "anthropic-compatible-chat-models-limited",
        "anthropic-compatible",
        "Models Limited Node",
        json!({"baseUrl":"https://api.anthropic.com","prefix":"limited"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"anthropic-compatible-chat-models-limited","apiKey":"k"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["supported"], true, "{out}");
    assert_eq!(out["valid"], false, "{out}");
    assert_eq!(out["error"], "Unexpected status (429)");
    assert_eq!(guard.calls().len(), 1);
}

#[tokio::test]
async fn openai_compatible_assigned_model_auth_failure_is_invalid() {
    let guard = static_probe_stub(&[401]);
    let (_file, state) = test_state();
    create_node(
        &state,
        "openai-compatible-chat-auth-failure",
        "openai-compatible",
        "Assigned OpenAI Node",
        json!({"baseUrl":"https://api.example.com/v1","prefix":"auth-failure"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"openai-compatible-chat-auth-failure","apiKey":"bad","providerSpecificData":{"assignedModel":"gpt-test"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false, "{out}");
    assert_eq!(out["supported"], true, "{out}");
    assert_eq!(out["error"], "Invalid API key");
    assert_eq!(guard.calls().len(), 1);
    assert_eq!(guard.calls()[0].method, "GET");
}
#[tokio::test]
async fn anthropic_compatible_without_assignment_does_not_probe_models() {
    let guard = with_probe_stub(|_, _| Ok((200, br#"{"data":[]}"#.to_vec())));
    let (_file, state) = test_state();
    create_node(
        &state,
        "anthropic-compatible-chat-unassigned",
        "anthropic-compatible",
        "Unassigned Anthropic Node",
        json!({"baseUrl":"https://api.anthropic.com","prefix":"anthropic-unassigned"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"anthropic-compatible-chat-unassigned","apiKey":"sk-ant-test"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["supported"], false, "{out}");
    assert_eq!(out["error"], "No model available for validation");
    let calls = guard.calls();
    assert_eq!(calls.len(), 1, "listing cannot prove the key");
    assert_eq!(calls[0].method, "GET");
    assert_eq!(calls[0].url, "https://api.anthropic.com/v1/models");
}
#[tokio::test]
async fn anthropic_compatible_without_assignment_tests_first_listed_model() {
    let guard = with_probe_stub(|call, _| {
        if call == 0 {
            Ok((200, br#"{"data":[{"id":"claude-listed"}]}"#.to_vec()))
        } else {
            Ok((200, br#"{"content":[{"text":"ok"}]}"#.to_vec()))
        }
    });
    let (_file, state) = test_state();
    create_node(
        &state,
        "anthropic-compatible-chat-listed",
        "anthropic-compatible",
        "Listed Anthropic Node",
        json!({"baseUrl":"https://api.anthropic.com","prefix":"anthropic-listed"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"anthropic-compatible-chat-listed","apiKey":"sk-ant-test"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], true, "{out}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].url, "https://api.anthropic.com/v1/models");
    assert_eq!(calls[1].method, "POST");
    assert_eq!(calls[1].url, "https://api.anthropic.com/v1/messages");
    assert!(
        calls[1].body.contains(r#""model":"claude-listed""#),
        "{}",
        calls[1].body
    );
}
#[tokio::test]
async fn anthropic_compatible_assigned_model_auth_failure_is_invalid() {
    let guard = static_probe_stub(&[403]);
    let (_file, state) = test_state();
    create_node(
        &state,
        "anthropic-compatible-chat-assigned",
        "anthropic-compatible",
        "Assigned Anthropic Node",
        json!({"baseUrl":"https://api.anthropic.com","prefix":"anthropic-assigned"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"anthropic-compatible-chat-assigned","apiKey":"bad","providerSpecificData":{"assignedModel":"claude-test"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false, "{out}");
    assert_eq!(out["supported"], true, "{out}");
    assert_eq!(out["error"], "Invalid API key");
    assert_eq!(guard.calls().len(), 1);
    assert_eq!(guard.calls()[0].method, "POST");
    assert_eq!(
        guard.calls()[0].url,
        "https://api.anthropic.com/v1/messages"
    );
}

#[tokio::test]
async fn anthropic_compatible_listed_model_auth_failure_is_invalid() {
    let guard = with_probe_stub(|call, _| {
        if call == 0 {
            Ok((200, br#"{"data":[{"id":"claude-listed"}]}"#.to_vec()))
        } else {
            Ok((403, Vec::new()))
        }
    });
    let (_file, state) = test_state();
    create_node(
        &state,
        "anthropic-compatible-chat-listed-auth",
        "anthropic-compatible",
        "Listed Anthropic Auth Node",
        json!({"baseUrl":"https://api.anthropic.com","prefix":"anthropic-listed-auth"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"anthropic-compatible-chat-listed-auth","apiKey":"bad"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false, "{out}");
    assert_eq!(out["error"], "Invalid API key");
    assert_eq!(guard.calls().len(), 2);
}

#[tokio::test]
async fn anthropic_assigned_model_transport_error_is_not_proved_by_public_models() {
    let guard = with_probe_stub(|call, _| {
        if call == 0 {
            Err("connection reset".into())
        } else {
            Ok((200, br#"{"data":[{"id":"public-model"}]}"#.to_vec()))
        }
    });
    let (_file, state) = test_state();
    create_node(
        &state,
        "anthropic-compatible-chat-transport",
        "anthropic-compatible",
        "Transport Error Node",
        json!({"baseUrl":"https://api.anthropic.com","prefix":"transport"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"anthropic-compatible-chat-transport","apiKey":"sk-ant-test","providerSpecificData":{"assignedModel":"claude-test"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(out["valid"], false, "{out}");
    assert_eq!(out["error"], "Connection refused - provider node offline or unreachable");
    assert_eq!(guard.calls().len(), 1, "must not fall back to a public model list");
}

// Chat requests go to the same addresses: `compatible_node_lane_url`.
#[tokio::test]
async fn an_anthropic_node_is_checked_at_the_address_its_chats_use() {
    for (base, root) in [
        ("https://ac.example", "https://ac.example/v1"),
        ("https://ac.example/v1", "https://ac.example/v1"),
        ("https://ac.example/v1/", "https://ac.example/v1"),
        ("https://ac.example/v1/messages", "https://ac.example/v1"),
        ("https://ac.example/anthropic", "https://ac.example/anthropic"),
    ] {
        let guard = with_probe_stub(|call, _| {
            let list: &[u8] = br#"{"data":[{"id":"claude-listed"}]}"#;
            Ok((200, if call == 0 { list.to_vec() } else { br#"{"content":[]}"#.to_vec() }))
        });
        let (_file, state) = test_state();
        create_node(
            &state,
            "anthropic-compatible-address",
            "anthropic-compatible",
            "Address Node",
            json!({"baseUrl": base, "prefix": "address"}),
        );
        for psd in [json!({}), json!({"assignedModel": "claude-test"})] {
            let body = json!({"provider": "anthropic-compatible-address", "apiKey": "k", "providerSpecificData": psd});
            let (_, out) = post_to(&state, "/api/providers/validate", &body.to_string()).await;
            assert!(valid(&out), "{base}: {out}");
        }
        let calls = guard.calls();
        let urls: Vec<&str> = calls.iter().map(|call| call.url.as_str()).collect();
        let (models, messages) = (format!("{root}/models"), format!("{root}/messages"));
        assert_eq!(urls, [&models, &messages, &messages], "{base}");
    }
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_OpenAIModels404WithoutModelID
#[tokio::test]
async fn validate_provider_node_openai_models404_without_model_id() {
    let guard = static_probe_stub(&[404]);
    let (_file, state) = test_state();
    create_node(
        &state,
        "openai-compatible-chat-no-models",
        "openai-compatible",
        "No Models Node",
        json!({"baseUrl":"https://api.example.com/v1","prefix":"nomodels"}),
    );
    let (status, out) = post_to(
        &state,
        "/api/providers/validate",
        r#"{"provider":"openai-compatible-chat-no-models","apiKey":"k"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!valid(&out));
    assert_eq!(out["supported"], true, "{out}");
    assert_eq!(
        out["error"],
        "/models endpoint not found - try chat validation with model ID"
    );
    assert_eq!(guard.calls().len(), 1);
}

// The message above sends the user to a model ID, so one has to work.
#[tokio::test]
async fn a_node_without_a_model_list_is_checked_with_the_assigned_model() {
    let refused_cap = r#"{"error":{"message":"Unsupported parameter: 'max_tokens' is not supported with this model."}}"#;
    for (chat, answer, want_valid, want_error) in [
        (200, "", true, Value::Null),
        (401, "", false, json!("Invalid API key")),
        (404, "", false, json!("Unexpected status (404)")),
        (400, refused_cap, true, Value::Null),
        (400, "unknown model", false, json!("Unexpected status (400)")),
    ] {
        let guard = with_probe_stub(move |call, _| {
            Ok(if call == 0 { (404, Vec::new()) } else { (chat, answer.as_bytes().to_vec()) })
        });
        let (_file, state) = test_state();
        create_node(
            &state,
            "openai-compatible-chat-no-list",
            "openai-compatible",
            "No List Node",
            json!({"baseUrl":"https://api.example.com/v1","prefix":"nolist"}),
        );
        let (_, out) = post_to(
            &state,
            "/api/providers/validate",
            r#"{"provider":"openai-compatible-chat-no-list","apiKey":"k","providerSpecificData":{"assignedModel":"my-model"}}"#,
        )
        .await;
        assert_eq!(out["valid"], want_valid, "chat answered {chat}: {out}");
        assert_eq!(out["error"], want_error, "chat answered {chat}");
        let calls = guard.calls();
        assert_eq!(calls[1].url, "https://api.example.com/v1/chat/completions");
        assert!(calls[1].body.contains(r#""model":"my-model""#), "{}", calls[1].body);
    }
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_AnthropicUsesXAPIKeyHeaders
#[tokio::test]
async fn validate_provider_node_anthropic_uses_x_api_key_headers() {
    let guard = static_probe_stub(&[200]);
    let (_, out) = validate_node(
        r#"{"baseUrl":"https://api.anthropic.com/v1","apiKey":"sk-ant-1","type":"anthropic-compatible"}"#,
        true,
    )
    .await;
    assert!(valid(&out), "{out}");
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].header("x-api-key"), "sk-ant-1");
    assert_eq!(calls[0].header("anthropic-version"), "2023-06-01");
    assert_eq!(calls[0].header("Authorization"), "Bearer sk-ant-1");
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_AnthropicMessagesSuffixStripped
#[tokio::test]
async fn validate_provider_node_anthropic_messages_suffix_stripped() {
    let guard = static_probe_stub(&[200]);
    validate_node(
        r#"{"baseUrl":"https://api.anthropic.com/v1/messages","apiKey":"k","type":"anthropic-compatible"}"#,
        true,
    )
    .await;
    let calls = guard.calls();
    assert!(!calls.is_empty());
    assert_eq!(calls[0].url, "https://api.anthropic.com/v1/models");
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_CustomEmbeddingReportsDimensions
#[tokio::test]
async fn validate_provider_node_custom_embedding_reports_dimensions() {
    let guard = with_probe_stub(|_, _| {
        Ok((
            200,
            br#"{"data":[{"embedding":[0.1,0.2,0.3,0.4]}]}"#.to_vec(),
        ))
    });
    let (_, out) = validate_node(
        r#"{"baseUrl":"https://embed.example.com","apiKey":"k","type":"custom-embedding","modelId":"text-embedding-3"}"#,
        true,
    )
    .await;
    assert!(valid(&out), "{out}");
    assert_eq!(out["method"], "embeddings");
    assert_eq!(out["dimensions"], 4);
    let calls = guard.calls();
    assert_eq!(calls[0].method, "POST");
    assert_eq!(calls[0].url, "https://embed.example.com/embeddings");
    assert!(calls[0].body.contains(r#""model":"text-embedding-3""#));
}

// go: internal/handlers/dashboard/provider_nodes_validate_test.go::TestValidateProviderNode_NetworkErrorMapsToFriendlyMessage
#[tokio::test]
async fn validate_provider_node_network_error_maps_to_friendly_message() {
    let guard = with_probe_stub(|_, _| {
        Err("error sending request: tcp connect error: Connection refused (os error 111)".into())
    });
    let (status, out) = validate_node(
        r#"{"baseUrl":"https://api.example.com/v1","apiKey":"k","type":"openai-compatible"}"#,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(!valid(&out));
    assert_eq!(
        out["error"],
        "Connection refused - provider node offline or unreachable"
    );
    assert_eq!(guard.calls().len(), 1);
}

// go: internal/handlers/dashboard/provider_nodes_g23b_test.go::TestValidateProviderNode_LocalCallerStillBlockedFromCloudMetadata
#[tokio::test]
async fn validate_provider_node_local_caller_still_blocked_from_cloud_metadata() {
    for target in [
        "http://169.254.169.254/latest/meta-data/",
        "http://[fe80::1]/latest/meta-data/",
        "http://100.100.100.200/latest/meta-data/", // Alibaba
        "http://192.0.0.192/latest/meta-data/",     // Oracle
    ] {
        let guard = static_probe_stub(&[200]);
        let (status, out) = validate_node(
            &format!(r#"{{"baseUrl":"{target}","apiKey":"k","type":"openai-compatible"}}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            out["error"], "URL not allowed",
            "a local caller reached a metadata endpoint {target}"
        );
        assert!(
            guard.calls().is_empty(),
            "the gateway probed a metadata endpoint {target}"
        );
    }
    // The allowed half: a loopback caller keeps its self-hosted node.
    let guard = static_probe_stub(&[200]);
    let (_, out) = validate_node(
        r#"{"baseUrl":"http://127.0.0.1:11434","apiKey":"k","type":"openai-compatible"}"#,
        true,
    )
    .await;
    assert!(valid(&out), "self-hosted loopback node was refused: {out}");
    assert!(
        !guard.calls().is_empty(),
        "expected a probe for the self-hosted node"
    );
}

// go: internal/handlers/dashboard/provider_nodes_g23b_test.go::TestValidateProviderNode_LocalCallerBlockedFromMetadataSpellings
#[tokio::test]
async fn validate_provider_node_local_caller_blocked_from_metadata_spellings() {
    for target in [
        "http://2852039166/latest/meta-data/", // 169.254.169.254 decimal
        "http://metadata.google.internal/latest/meta-data/", // GCP documented name
        "http://169.254.169.254.nip.io/latest/meta-data/", // wildcard DNS, dotted
        "http://169-254-169-254.sslip.io/latest/meta-data/", // wildcard DNS, dashed
    ] {
        let guard = static_probe_stub(&[200]);
        let (status, out) = validate_node(
            &format!(r#"{{"baseUrl":"{target}","apiKey":"k","type":"openai-compatible"}}"#),
            true,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            out["error"], "URL not allowed",
            "a local caller reached metadata via {target}"
        );
        assert!(guard.calls().is_empty(), "the gateway probed {target}");
    }
    // The control: a public address written the same way stays usable.
    let guard = static_probe_stub(&[200]);
    let (_, out) = validate_node(
        r#"{"baseUrl":"http://134744072/v1","apiKey":"k","type":"openai-compatible"}"#,
        true,
    )
    .await; // 8.8.8.8
    assert!(valid(&out), "public address in decimal was refused: {out}");
    assert!(
        !guard.calls().is_empty(),
        "expected a probe for the public node"
    );
}

// go: internal/handlers/dashboard/provider_nodes_g23b_test.go::TestKnownProviders_MMFIsHidden
#[test]
fn known_providers_mmf_is_hidden() {
    let cfg =
        busbar_providers::registry::get("mimo-free").expect("mimo-free missing from the registry");
    assert!(
        busbar_providers::registry::get_metadata("mimo-free").is_some_and(|meta| meta.hidden),
        "mimo-free must declare Hidden"
    );
    assert!(
        cfg.no_auth,
        "mimo-free lost NoAuth: connections with no key would be refused"
    );
    for id in ["claude", "deepseek", "openai"] {
        if busbar_providers::registry::get(id).is_some() {
            assert!(
                !busbar_providers::registry::get_metadata(id).is_some_and(|meta| meta.hidden),
                "{id} is hidden; only the MMF family should be"
            );
        }
    }
}

// go: internal/handlers/dashboard/provider_nodes_g23b_test.go::TestValidateProviderNode_SpecAcceptanceMatrix
#[tokio::test]
async fn validate_provider_node_spec_acceptance_matrix() {
    let lan = ["http://192.168.1.50:11434", "http://10.0.0.7:8000/v1"];
    // a local caller may point a node at a LAN address while private networking is on
    for (local, name) in [(true, "local caller"), (false, "remote caller by default")] {
        for target in lan {
            let guard = static_probe_stub(&[200]);
            let (_, out) = validate_node(
                &format!(r#"{{"baseUrl":"{target}","apiKey":"k","type":"openai-compatible"}}"#),
                local,
            )
            .await;
            assert!(valid(&out), "{name} refused LAN node {target}: {out}");
            assert!(
                !guard.calls().is_empty(),
                "no probe ran for LAN node {target}"
            );
        }
    }
    // strict mode blocks LAN addresses for a remote caller
    super::node_validate::test_override::set(Some(false));
    for target in lan {
        let guard = static_probe_stub(&[200]);
        let (_, out) = validate_node(
            &format!(r#"{{"baseUrl":"{target}","apiKey":"k","type":"openai-compatible"}}"#),
            false,
        )
        .await;
        assert_eq!(
            out["error"], "URL not allowed",
            "strict mode: remote caller reached LAN node {target}"
        );
        assert!(
            guard.calls().is_empty(),
            "strict mode: the gateway probed LAN node {target}"
        );
    }
    super::node_validate::test_override::set(None);
    // no caller may use a scheme outside http/https
    for target in [
        "ftp://example.com/x",
        "file:///etc/passwd",
        "gopher://example.com:70/",
    ] {
        let guard = static_probe_stub(&[200]);
        let (_, out) = validate_node(
            &format!(r#"{{"baseUrl":"{target}","apiKey":"k","type":"openai-compatible"}}"#),
            true,
        )
        .await;
        assert_eq!(
            out["error"], "Invalid URL format",
            "scheme of {target} was accepted"
        );
        assert!(
            guard.calls().is_empty(),
            "the gateway probed a non-http URL: {target}"
        );
    }
}
