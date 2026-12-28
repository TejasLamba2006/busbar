mod common;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use common::{Mock, Reply, fixture, spawn_mock};
use busbar_chat::attempt::{lane_url, merge_anthropic_beta};
use busbar_core::ClientFormat;
use busbar_providers::registry::{self, ProviderFormat};
use serde_json::{Value, json};
use tower::ServiceExt;

const BETA_FLAG: &str = "context-1m-2025-08-07";

fn claude_reply() -> Reply {
    Reply::json(
        200,
        r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":2,"output_tokens":1}}"#,
    )
}

async fn post_with_beta(app: &Router, model: &str, beta: Option<&str>) -> (u16, String) {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/chat/completions")
        .header("content-type", "application/json");
    if let Some(beta) = beta {
        builder = builder.header("anthropic-beta", beta);
    }
    let body =
        json!({"model": model, "max_tokens": 16, "messages": [{"role": "user", "content": "hi"}]});
    let response = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("route");
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 22)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn beta_values(header: &str) -> Vec<String> {
    header
        .split(',')
        .map(str::trim)
        .filter(|flag| !flag.is_empty())
        .map(str::to_owned)
        .collect()
}

fn assert_single_flag(header: &str, flag: &str) {
    let count = beta_values(header)
        .iter()
        .filter(|got| *got == flag)
        .count();
    assert_eq!(
        count, 1,
        "Anthropic-Beta = {header:?}, want {flag:?} exactly once"
    );
}

fn received_beta(mock: &Mock) -> String {
    mock.headers
        .lock()
        .last()
        .and_then(|headers| headers.get("anthropic-beta").cloned())
        .unwrap_or_default()
}

/// Seeds one active connection for `provider` aimed at `base_url`; a compatible node keeps its
/// endpoint in providerSpecificData, every registry provider takes it as data.baseUrl.
fn seed(f: &common::Fixture, provider: &str, id: &str, base_url: &str, psd: Value) {
    let mut data = json!({"apiKey": "sk-test", "allowPrivateNetworking": true});
    if provider.starts_with("anthropic-compatible-") {
        let mut specific = json!({"baseUrl": base_url});
        if let Some(extra) = psd.as_object() {
            specific.as_object_mut().unwrap().extend(extra.clone());
        }
        data["providerSpecificData"] = specific;
    } else {
        data["baseUrl"] = json!(base_url);
        if psd.as_object().is_some_and(|extra| !extra.is_empty()) {
            data["providerSpecificData"] = psd;
        }
    }
    f.insert_conn(provider, id, 1, &data.to_string());
}

// go: internal/handlers/chat/anthropic_beta_forward_test.go::TestForwardClientAnthropicBeta_Table
#[tokio::test]
async fn forward_client_anthropic_beta_table() {
    let cases = [
        (
            "claude connection on a custom base URL merges",
            "claude",
            "claude-sonnet-4-5",
            true,
            false,
        ),
        (
            "anthropic-compatible node merges and keeps the profile default",
            "anthropic-compatible-acme",
            "claude-sonnet-4-5",
            true,
            true,
        ),
        (
            "a non-Messages OpenAI provider gets no Anthropic-Beta",
            "deepseek",
            "deepseek-chat",
            false,
            false,
        ),
    ];
    for (name, provider, model, want_merged, want_default) in cases {
        let deepseek = provider == "deepseek";
        let mock = spawn_mock(move |_, _| {
            if deepseek {
                Reply::ok("hi")
            } else {
                claude_reply()
            }
        })
        .await;
        let f = fixture();
        seed(&f, provider, "conn-beta", &mock.url, json!({}));
        let (status, body) =
            post_with_beta(&f.app(), &format!("{provider}/{model}"), Some(BETA_FLAG)).await;
        assert_eq!(status, 200, "{name}: forward failed: {body}");
        let beta = received_beta(&mock);
        if !want_merged {
            assert!(
                beta_values(&beta).is_empty(),
                "{name}: Anthropic-Beta = {beta:?}, want the header absent"
            );
            continue;
        }
        assert!(
            !beta_values(&beta).is_empty(),
            "{name}: Anthropic-Beta is empty, want the caller's {BETA_FLAG:?}"
        );
        assert_single_flag(&beta, BETA_FLAG);
        if want_default {
            assert_single_flag(&beta, "claude-code-20250219");
        }
    }
}

// go: internal/handlers/chat/anthropic_beta_forward_test.go::TestForwardClientAnthropicBeta_BedrockIsUpstreamIsAnthropic
#[test]
fn forward_client_anthropic_beta_bedrock_is_upstream_is_anthropic() {
    // Bedrock signs its own header set, so what is pinned is that the resolved config speaks
    // Claude Messages and that the merge carries the caller's flag once.
    let config = registry::get("bedrock").expect("bedrock in the registry");
    assert_eq!(
        config.format,
        Some(ProviderFormat::Claude),
        "bedrock config Format"
    );
    let registry_beta = config
        .static_headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("anthropic-beta"))
        .map_or("", |(_, value)| *value);
    let merged = merge_anthropic_beta(&[registry_beta, BETA_FLAG]);
    assert!(
        merged.contains(BETA_FLAG),
        "merged Anthropic-Beta = {merged:?}, want it to contain {BETA_FLAG:?}"
    );
    assert_single_flag(&merged, BETA_FLAG);
}

// go: internal/handlers/chat/anthropic_beta_forward_test.go::TestForwardClientAnthropicBeta_DoesNotMutateRegistry
#[tokio::test]
async fn forward_client_anthropic_beta_does_not_mutate_registry() {
    let registry_beta = || {
        registry::get("claude")
            .and_then(|config| {
                config
                    .static_headers
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case("anthropic-beta"))
            })
            .map(|(_, value)| (*value).to_owned())
    };
    let before = registry_beta();
    let mock = spawn_mock(|_, _| claude_reply()).await;
    let f = fixture();
    seed(
        &f,
        "claude",
        "conn-reg",
        &format!("{}/relay/v1/messages", mock.url),
        json!({}),
    );
    let (status, body) =
        post_with_beta(&f.app(), "claude/claude-sonnet-4-5", Some(BETA_FLAG)).await;
    assert_eq!(status, 200, "forward: {body}");
    assert_single_flag(&received_beta(&mock), BETA_FLAG);
    assert_eq!(registry_beta(), before, "registry Anthropic-Beta mutated");
}

// go: internal/handlers/chat/anthropic_beta_forward_test.go::TestForwardClientAnthropicBeta_RepeatedFlagIsNotDuplicated
#[tokio::test]
async fn forward_client_anthropic_beta_repeated_flag_is_not_duplicated() {
    let mock = spawn_mock(|_, _| claude_reply()).await;
    let f = fixture();
    seed(
        &f,
        "anthropic-compatible-acme",
        "conn-dup",
        &format!("{}/proxy/v1", mock.url),
        json!({}),
    );
    for attempt in 0..2 {
        let (status, body) = post_with_beta(
            &f.app(),
            "anthropic-compatible-acme/claude-sonnet-4-5",
            Some(BETA_FLAG),
        )
        .await;
        assert_eq!(status, 200, "attempt {attempt}: {body}");
        assert_single_flag(&received_beta(&mock), BETA_FLAG);
    }
}

// go: internal/handlers/chat/anthropic_beta_forward_test.go::TestForwardClientAnthropicBeta_MinimaxCodeKeepsPriorHeaderSet
#[tokio::test]
async fn forward_client_anthropic_beta_minimax_code_keeps_prior_header_set() {
    const MODEL: &str = "MiniMax-M3.1-Flash-Preview";
    for (name, provider, client_beta) in [
        (
            "caller flag is not injected on the cn site",
            "minimax-code",
            Some(BETA_FLAG),
        ),
        (
            "caller flag is not injected on the global site",
            "minimax-code-global",
            Some(BETA_FLAG),
        ),
        (
            "no caller flag keeps the prior header set",
            "minimax-code",
            None,
        ),
    ] {
        let mock = spawn_mock(|_, _| claude_reply()).await;
        let f = fixture();
        seed(&f, provider, "conn-mm", &mock.url, json!({}));
        let (status, body) =
            post_with_beta(&f.app(), &format!("{provider}/{MODEL}"), client_beta).await;
        assert_eq!(status, 200, "{name}: forward: {body}");
        let headers = mock
            .headers
            .lock()
            .last()
            .cloned()
            .expect("a request reached the upstream");
        assert!(
            !headers.contains_key("anthropic-beta"),
            "{name}: Anthropic-Beta = {:?}, want absent",
            headers.get("anthropic-beta")
        );
        assert_eq!(
            headers.get("anthropic-version").map(String::as_str),
            Some("2023-06-01"),
            "{name}"
        );
        assert_eq!(
            headers.get("user-agent").map(String::as_str),
            Some("MiniMaxAgent"),
            "{name}"
        );
        assert_eq!(
            headers.get("x-mavis-agent-id").map(String::as_str),
            Some("main"),
            "{name}"
        );
        assert!(
            headers
                .get("authorization")
                .is_some_and(|value| value.starts_with("Bearer ")),
            "{name}"
        );
    }
}

// go: internal/handlers/chat/alitp_claude_transport_test.go::TestAlitpClaudeTransport_LaneSelection
#[test]
fn alitp_claude_transport_lane_selection() {
    // The registry is static, so the lane choice is pinned on the URL each client wire selects
    // for a connection with no baseUrl of its own (the shape a real Token Plan connection has).
    let config = registry::get("alitp-intl").expect("alitp-intl");
    let claude = config
        .claude_messages_url
        .expect("alitp-intl declares a Claude lane");
    let compat = config
        .base_url
        .expect("alitp-intl declares a compatible-mode lane");
    assert!(claude.ends_with("/apps/anthropic/v1/messages"), "{claude}");
    assert!(
        compat.ends_with("/compatible-mode/v1/chat/completions"),
        "{compat}"
    );
    assert_eq!(
        lane_url("alitp-intl", compat, false, ClientFormat::Claude),
        claude
    );
    assert_eq!(
        lane_url("alitp-intl", compat, false, ClientFormat::Chat),
        compat
    );
}

// go: internal/handlers/chat/alitp_claude_transport_test.go::TestAlitpClaudeTransport_Registry
#[test]
fn alitp_claude_transport_registry() {
    let config = registry::get("alitp-intl").expect("alitp-intl missing from the registry");
    assert_eq!(
        config.claude_messages_url,
        Some("https://token-plan.ap-southeast-1.maas.aliyuncs.com/apps/anthropic/v1/messages")
    );
    assert_eq!(
        config.format, None,
        "Format must keep the OpenAI default so the existing lane is unchanged"
    );
    for sibling in ["alims-intl", "alicode-intl", "alicode"] {
        let declared = registry::get(sibling).and_then(|config| config.claude_messages_url);
        assert_eq!(
            declared, None,
            "{sibling} must not inherit alitp-intl's Claude endpoint"
        );
    }
}

// go: internal/handlers/chat/alitp_claude_transport_test.go::TestAlitpClaudeTransport_EffectiveCatalogLimits
#[test]
fn alitp_claude_transport_effective_catalog_limits() {
    let detail = busbar_providers::caps::get_capabilities_detail_for_model("alitp-intl", "qwen4-max");
    assert_eq!(
        (detail.context_window, detail.max_output),
        (1_000_000, 393_216),
        "qwen4-max window"
    );
}
