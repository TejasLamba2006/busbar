//! Go `chat_test.go`: handler-level routing, fallback and resolution.

use busbar_chat::attempt::{normalize_provider_token, resolve_provider_auth_token};
use busbar_chat::connections::SelectCtx;
use busbar_chat::resolution::resolve_model;
use busbar_chat::usage_log::{LogContext, UsageLogInfo};
use busbar_db::SqlExt;
use serde_json::{Value, json};
use std::time::Duration;

use crate::common::{Reply, call, fixture, spawn_mock};
use crate::util::{post_h, sse, user_turn};

const OK_REPLY: &str = r#"{"id":"resp-fallback","choices":[{"message":{"content":"hello from fallback"}}],"usage":{"prompt_tokens":10,"completion_tokens":5}}"#;
const CLAUDE_REPLY: &str =
    r#"{"id":"msg-1","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}]}"#;

// go: internal/handlers/chat/chat_test.go::TestGetBestConnection_NotFound
#[test]
fn get_best_connection_unknown_provider_is_an_error() {
    let f = fixture();
    assert!(
        f.state
            .get_best_connection("nonexistent-provider", "", &[], "", &SelectCtx::default())
            .is_err()
    );
}

// go: internal/handlers/chat/chat_test.go::TestGetBestConnection_PinnedID
#[test]
fn get_best_connection_pinned_id_skips_the_provider_lookup() {
    let f = fixture();
    f.deepseek("conn-1", 1, &json!({"apiKey": "sk-test-deepseek-key"}).to_string());
    f.deepseek("conn-0", 0, &json!({"apiKey": "sk-other"}).to_string());
    let selected = f
        .state
        .get_best_connection("deepseek", "conn-1", &[], "deepseek-chat", &SelectCtx::default())
        .expect("pinned connection");
    assert_eq!(selected.conn.id, "conn-1");
    assert_eq!(selected.data.api_key, "sk-test-deepseek-key");
}

// go: internal/handlers/chat/chat_test.go::TestGetBestConnection_PinnedID_NotFound
#[test]
fn get_best_connection_unknown_pinned_id_is_an_error() {
    let f = fixture();
    f.deepseek("conn-1", 1, &json!({"apiKey": "sk-test-deepseek-key"}).to_string());
    assert!(
        f.state
            .get_best_connection(
                "deepseek",
                "nonexistent-conn",
                &[],
                "deepseek-chat",
                &SelectCtx::default()
            )
            .is_err()
    );
}

// go: internal/handlers/chat/chat_test.go::TestHandleMessages_RequireClaudeToolType
#[tokio::test]
async fn messages_to_a_tool_type_provider_stamps_custom_and_claude_stays_untouched() {
    let f = fixture();
    let minimax = spawn_mock(|_, _| Reply::json(200, CLAUDE_REPLY)).await;
    f.upstream_conn("minimax-code", "conn-minimax", 0, &minimax.url);
    let claude = spawn_mock(|_, _| Reply::json(200, CLAUDE_REPLY)).await;
    f.upstream_conn("claude", "conn-claude", 0, &claude.url);
    let app = f.app();
    let tool = json!({"name": "test_tool", "description": "desc", "input_schema": {"type": "object"}});

    let body = json!({"model": "minimax-code/MiniMax-M3.1-Flash-Preview", "messages": [{"role": "user", "content": "hello"}], "tools": [tool], "max_tokens": 100});
    let (status, _, text) = post_h(&app, "/messages", &[], &body).await;
    assert_eq!(status, 200, "{text}");
    let forwarded = minimax.bodies.lock()[0].clone();
    let tools = forwarded["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["type"], "custom");

    // A Claude-native provider without the requirement keeps typeless tools typeless.
    let body = json!({"model": "claude/claude-3-7-sonnet", "messages": [{"role": "user", "content": "hello"}], "tools": [tool], "max_tokens": 100});
    let (status, _, text) = post_h(&app, "/messages", &[], &body).await;
    assert_eq!(status, 200, "{text}");
    let forwarded = claude.bodies.lock()[0].clone();
    let tools = forwarded["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 1);
    assert!(tools[0].get("type").is_none_or(Value::is_null), "{}", tools[0]);
}

// go: internal/handlers/chat/chat_test.go::TestHandleMessages_AnthropicVersionPassthrough
#[tokio::test]
async fn messages_forward_the_callers_anthropic_version_else_the_registry_default() {
    let f = fixture();
    let claude = spawn_mock(|_, _| Reply::json(200, CLAUDE_REPLY)).await;
    f.upstream_conn("claude", "conn-claude", 0, &claude.url);
    let app = f.app();
    let body = json!({"model": "claude/claude-3-7-sonnet", "messages": [{"role": "user", "content": "hello"}], "max_tokens": 100});
    for (client_version, want) in [("2024-11-05", "2024-11-05"), ("", "2023-06-01")] {
        let headers: Vec<(&str, &str)> = if client_version.is_empty() {
            vec![]
        } else {
            vec![("anthropic-version", client_version)]
        };
        let before = claude.hits();
        let (status, _, text) = post_h(&app, "/messages", &headers, &body).await;
        assert_eq!(status, 200, "{text}");
        assert_eq!(claude.hits(), before + 1, "upstream never received the request");
        let seen = claude.headers.lock().last().cloned().expect("headers");
        assert_eq!(
            seen.get("anthropic-version").map(String::as_str),
            Some(want),
            "client version {client_version:?}"
        );
    }
}

// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_UpstreamError
#[tokio::test]
async fn upstream_500_is_forwarded() {
    let f = fixture();
    let mock = spawn_mock(|_, _| {
        Reply::json(500, r#"{"error":{"message":"server error","type":"server_error"}}"#)
    })
    .await;
    f.upstream_conn("deepseek", "conn-mock", 0, &mock.url);
    let (status, _, text) = call(&f.app(), "/chat/completions", &user_turn("deepseek/deepseek-chat", "hello")).await;
    assert_eq!(status, 500, "{text}");
}

// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_AccountFallback_401
#[tokio::test]
async fn unauthorized_account_falls_over_and_only_it_is_locked() {
    let f = fixture();
    let bad = spawn_mock(|_, _| {
        Reply::json(401, r#"{"error":{"message":"invalid api key","type":"auth_error"}}"#)
    })
    .await;
    let good = spawn_mock(|_, _| Reply::json(200, OK_REPLY)).await;
    f.upstream_conn("deepseek", "conn-fail", 0, &bad.url);
    f.upstream_conn("deepseek", "conn-ok", 1, &good.url);
    let (status, _, text) = call(&f.app(), "/chat/completions", &user_turn("deepseek/deepseek-chat", "hello")).await;
    assert_eq!(status, 200, "{text}");
    assert!(f.model_locked("conn-fail", "deepseek-chat"), "failed connection must be model-locked");
    assert!(!f.model_locked("conn-ok", "deepseek-chat"), "served connection must stay unlocked");
}

// go: internal/handlers/chat/chat_test.go::TestWriteJSONError
#[tokio::test]
async fn json_error_writes_the_error_envelope() {
    let response = busbar_auth::errors::json_error(axum::http::StatusCode::BAD_REQUEST, "test error");
    assert_eq!(response.status(), 400);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16).await.expect("body");
    let parsed: Value = serde_json::from_slice(&bytes).expect("error response is JSON");
    assert_eq!(parsed["error"]["message"], "test error");
}

// go: internal/handlers/chat/chat_test.go::TestExtractAPIKey
#[test]
fn credential_prefers_the_api_key_then_the_access_token() {
    for (api_key, access_token, want) in [
        ("sk-test", "", "sk-test"),
        ("", "at-test", "at-test"),
        ("sk-test", "at-test", "sk-test"),
        ("", "", ""),
    ] {
        assert_eq!(resolve_provider_auth_token("deepseek", api_key, access_token, None), want);
    }
}

// go: internal/handlers/chat/chat_test.go::TestNormalizeProviderToken
#[test]
fn only_a_cline_workos_jwt_takes_the_workos_prefix() {
    let jwt = "eyJhbGciOiJSUzI1NiIsImtpZCI6InNzb19vaWRj.e30.sig";
    for (provider, token, want) in [
        ("cline", jwt, format!("workos:{jwt}")),
        ("cline", "workos:token_12345", "workos:token_12345".into()),
        ("cline", "sk_live_12345", "sk_live_12345".into()),
        ("clinepass", "token_pass_123", "token_pass_123".into()),
        ("clinepass", jwt, format!("workos:{jwt}")),
        ("cline", "token_12345", "token_12345".into()),
        ("openai", "token_abc", "token_abc".into()),
    ] {
        assert_eq!(normalize_provider_token(provider, token), want, "{provider} {token}");
    }
}

// go: internal/handlers/chat/chat_test.go::TestResolveProviderAlias
#[test]
fn provider_aliases_resolve_to_provider_ids() {
    for (input, want) in [
        ("ds", "deepseek"),
        ("ant", "anthropic"),
        ("oa", "openai"),
        ("deepseek", "deepseek"),
        ("unknown-provider", "unknown-provider"),
    ] {
        assert_eq!(busbar_providers::models::resolve_provider_alias(input), want);
    }
}

// go: internal/handlers/chat/chat_test.go::TestGetProviderConfig
#[tokio::test]
async fn provider_config_uses_the_registry_endpoint_unless_the_connection_overrides_it() {
    use busbar_providers::registry::{self, AuthScheme};
    let config = registry::get("deepseek").expect("deepseek config");
    assert_eq!(config.base_url, Some("https://api.deepseek.com/chat/completions"));
    assert_eq!(config.auth_scheme, Some(AuthScheme::Bearer));

    // A connection's baseUrl wins: the request lands on the override, not the registry URL.
    let f = fixture();
    let mock = spawn_mock(|_, _| Reply::json(200, OK_REPLY)).await;
    f.upstream_conn("deepseek", "conn-1", 0, &format!("{}/v1/chat/completions", mock.url));
    let (status, _, text) = call(&f.app(), "/chat/completions", &user_turn("deepseek/deepseek-chat", "hi")).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(mock.hits(), 1);
}

// go: internal/handlers/chat/chat_test.go::TestHandleMessages_ClaudeStreamTranslation
#[tokio::test]
async fn messages_stream_translates_an_openai_upstream_to_sse() {
    let f = fixture();
    let mock = spawn_mock(|_, _| {
        sse(concat!(
            "data: {\"id\":\"chatcmpl-2\",\"model\":\"deepseek-chat\",\"choices\":[{\"delta\":{\"role\":\"assistant\"},\"index\":0}]}\n\n",
            "data: {\"id\":\"chatcmpl-2\",\"model\":\"deepseek-chat\",\"choices\":[{\"delta\":{\"content\":\"hello\"},\"index\":0}]}\n\n",
            "data: {\"id\":\"chatcmpl-2\",\"model\":\"deepseek-chat\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\",\"index\":0}]}\n\n",
            "data: [DONE]\n\n",
        ))
    })
    .await;
    f.upstream_conn("deepseek", "conn-claude-stream", 0, &mock.url);
    let body = json!({"model": "deepseek/deepseek-chat", "messages": [{"role": "user", "content": "hi"}], "max_tokens": 100, "stream": true});
    let (status, _, text) = post_h(&f.app(), "/messages", &[], &body).await;
    assert_eq!(status, 200, "{text}");
    assert!(text.contains("data:"), "expected SSE data in response, got: {text}");
}

fn bun_node(f: &crate::common::Fixture, base_url: &str) {
    f.node("openai-compatible-chat-bn", "bn", "openai-compatible", base_url);
}

// go: internal/handlers/chat/chat_test.go::TestResolveModel_PrefixProvider
#[test]
fn prefix_resolves_to_the_provider_node_and_its_connection() {
    let f = fixture();
    bun_node(&f, "https://bn.example.com/v1/chat/completions");
    f.keyed_conn("openai-compatible-chat-bn", "conn-bn", 1, "sk-bn-key");
    let target = resolve_model(&f.state, "bn/claude-sonnet-4.5").expect("resolve");
    assert_eq!(target.provider, "openai-compatible-chat-bn");
    assert_eq!(target.model, "claude-sonnet-4.5");
    assert_eq!(target.connection_id, "conn-bn");
}

// go: internal/handlers/chat/chat_test.go::TestResolveModel_PrefixProvider_NoConnection
#[tokio::test]
async fn prefix_without_a_connection_falls_back_to_the_bare_prefix_and_the_route_fails() {
    let f = fixture();
    bun_node(&f, "https://bn.example.com/v1/chat/completions");
    let target = resolve_model(&f.state, "bn/claude-sonnet-4.5").expect("resolve defers the lookup");
    assert_eq!(target.provider, "bn");
    assert_eq!(target.model, "claude-sonnet-4.5");
    assert_eq!(target.connection_id, "");
    let (status, _, text) = call(&f.app(), "/chat/completions", &user_turn("bn/claude-sonnet-4.5", "hello")).await;
    assert!(matches!(status.as_u16(), 404 | 502), "{status}: {text}");
}

// go: internal/handlers/chat/chat_test.go::TestGetProviderConfig_ProviderNode
#[tokio::test]
async fn provider_node_base_url_is_where_its_connections_dial() {
    let f = fixture();
    let mock = spawn_mock(|_, _| Reply::json(200, OK_REPLY)).await;
    bun_node(&f, &format!("{}/v1/chat/completions", mock.url));
    f.keyed_conn("openai-compatible-chat-bn", "conn-bn", 1, "sk-bn-key");
    let (status, _, text) = call(&f.app(), "/chat/completions", &user_turn("bn/claude-sonnet-4.5", "hello")).await;
    assert_eq!(status, 200, "{text}");
    let seen = mock.headers.lock()[0].clone();
    assert_eq!(seen.get("authorization").map(String::as_str), Some("Bearer sk-bn-key"));
}

// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_ComboAllFail
#[tokio::test]
async fn combo_whose_members_all_fail_returns_the_last_upstream_status() {
    let f = fixture();
    let mock = spawn_mock(|_, _| {
        Reply::json(429, r#"{"error":{"message":"rate limited","type":"rate_limit_error"}}"#)
    })
    .await;
    f.upstream_conn("deepseek", "mock-ds", 0, &mock.url);
    f.upstream_conn("groq", "mock-gq", 0, &mock.url);
    f.combo("combo-allfail-test", &["deepseek/deepseek-chat", "groq/llama-3-70b"], "fallback");
    let (status, _, text) = call(&f.app(), "/chat/completions", &user_turn("combo-allfail-test", "hello")).await;
    assert!(matches!(status.as_u16(), 429 | 401), "{status}: {text}");
}

// go: internal/handlers/chat/chat_test.go::TestHandleChatCompletions_PrefixProvider
#[tokio::test]
async fn prefix_request_reaches_the_node_with_its_key_and_the_bare_model() {
    let f = fixture();
    let mock = spawn_mock(|_, _| {
        Reply::json(200, r#"{"id":"resp-bn","choices":[{"message":{"content":"hello from bn"}}],"usage":{"prompt_tokens":5,"completion_tokens":3}}"#)
    })
    .await;
    bun_node(&f, &mock.url);
    f.keyed_conn("openai-compatible-chat-bn", "conn-bn", 1, "sk-bn-key");
    let (status, _, text) = call(&f.app(), "/chat/completions", &user_turn("bn/claude-sonnet-4.5", "hello")).await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(mock.bodies.lock()[0]["model"], "claude-sonnet-4.5");
    assert_eq!(
        mock.headers.lock()[0].get("authorization").map(String::as_str),
        Some("Bearer sk-bn-key")
    );
}

// go: internal/handlers/chat/chat_test.go::TestAccountFallback_NonRetryableError
#[tokio::test]
async fn gateway_fault_500_stops_and_earns_a_model_lock_and_cooldown_badge() {
    let f = fixture();
    let mock = spawn_mock(|_, _| {
        Reply::json(500, r#"{"error":{"message":"server error","type":"server_error"}}"#)
    })
    .await;
    f.upstream_conn("deepseek", "conn-500", 0, &mock.url);
    let (status, _, text) = call(&f.app(), "/chat/completions", &user_turn("deepseek/deepseek-chat", "hello")).await;
    assert_eq!(status, 500, "{text}");
    // Go also locks the connection's model for five minutes here; Busbar files the badge only
    // so a single-account provider is not taken offline by one 500 (docs/PARITY.md).
    assert!(!f.model_locked("conn-500", "deepseek-chat"), "a 500 must not lock the connection's model");
    let dep = f
        .repo
        .get_model_deprecation("deepseek", "deepseek-chat")
        .expect("read deprecation")
        .expect("a deprecation row");
    assert_eq!(dep.status, "cooldown", "gateway fault earns a cooldown");
    assert!(!dep.cooldown_until.is_empty(), "cooldown badge must stamp cooldownUntil");
}

// go: internal/handlers/chat/chat_test.go::TestAccountFallback_AllExhaustedRetryable
#[tokio::test]
async fn every_rate_limited_account_is_locked() {
    let f = fixture();
    let mock = spawn_mock(|_, _| {
        Reply::json(429, r#"{"error":{"message":"rate limited","type":"rate_limit_error"}}"#)
    })
    .await;
    f.upstream_conn("deepseek", "conn-rl-1", 0, &mock.url);
    f.upstream_conn("deepseek", "conn-rl-2", 0, &mock.url);
    let (status, _, text) = call(&f.app(), "/chat/completions", &user_turn("deepseek/deepseek-chat", "hello")).await;
    assert_eq!(status, 429, "{text}");
    assert!(f.model_locked("conn-rl-1", "deepseek-chat"));
    assert!(f.model_locked("conn-rl-2", "deepseek-chat"));
}

// go: internal/handlers/chat/chat_test.go::TestAccountFallback_PinnedConnection
#[tokio::test]
async fn pinned_connection_serves_the_request() {
    let f = fixture();
    let mock = spawn_mock(|_, _| {
        Reply::json(200, r#"{"id":"resp-pinned","choices":[{"message":{"content":"pinned"}}],"usage":{"prompt_tokens":5,"completion_tokens":3}}"#)
    })
    .await;
    f.upstream_conn("deepseek", "conn-pinned", 0, &mock.url);
    let (status, _, text) = post_h(
        &f.app(),
        "/chat/completions",
        &[("x-connection-id", "conn-pinned")],
        &user_turn("deepseek/deepseek-chat", "hello"),
    )
    .await;
    assert_eq!(status, 200, "{text}");
    assert_eq!(mock.hits(), 1);
}

// go: internal/handlers/chat/chat_test.go::TestAccountFallback_PinnedConnection_NotFound
#[tokio::test]
async fn pinned_connection_that_does_not_exist_fails_the_request() {
    let f = fixture();
    let mock = spawn_mock(|_, _| Reply::json(200, OK_REPLY)).await;
    f.upstream_conn("deepseek", "conn-other", 0, &mock.url);
    let (status, _, text) = post_h(
        &f.app(),
        "/chat/completions",
        &[("x-connection-id", "nonexistent-conn")],
        &user_turn("deepseek/deepseek-chat", "hello"),
    )
    .await;
    assert!(status.is_client_error() || status.is_server_error(), "{status}: {text}");
    assert_eq!(mock.hits(), 0, "an unknown pin must not fall back to another account");
}

// go: internal/handlers/chat/chat_test.go::TestLogFailurePersistsSingleSanitizedError
#[test]
fn log_failure_persists_one_sanitized_error_row() {
    let f = fixture();
    let info = UsageLogInfo {
        provider: "openai".into(),
        model: "gpt-test".into(),
        connection_id: "conn-1".into(),
        api_key: "sk-secret".into(),
        endpoint: "/v1/chat/completions".into(),
        ..UsageLogInfo::default()
    };
    f.state.log_failure(
        &LogContext::default(),
        &info,
        &busbar_core::Usage { prompt_tokens: 7, cached_tokens: 3, ..busbar_core::Usage::default() },
        &busbar_core::Error::Upstream {
            status: 429,
            body: r#"{"error":{"message":"rate limited"}}"#.into(),
        },
        42,
        br#"{"model":"gpt-test","messages":[{"role":"user","content":"hello"}]}"#,
        "",
    );
    assert!(f.state.usage_writer.flush(Duration::from_secs(5)), "usage writer did not drain");
    let count: i64 = f
        .db
        .with(|c| c.query_row("SELECT COUNT(*) FROM requestDetails", [], |r| r.get(0)).db())
        .expect("count details");
    assert_eq!(count, 1, "failure details = {count}, want 1");
    let (status, data): (String, String) = f
        .db
        .with(|c| {
            c.query_row("SELECT status, data FROM requestDetails", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .db()
        })
        .expect("read detail");
    assert_eq!(status, "error");
    assert!(!data.contains("sk-secret") && data.contains("rate limited"), "unsafe or unhelpful failure detail: {data}");
}
