mod common;

use common::{Reply, call, fixture, spawn_mock};
use busbar_chat::lanes::body_shape::{sanitize_outbound_tool_schemas, should_sanitize_openai_tools};
use busbar_providers::registry::{ProviderConfig, ProviderFormat};
use serde_json::{Value, json};

fn parse(raw: &str) -> Value {
    serde_json::from_str(raw).expect("test body is JSON")
}

// go: internal/handlers/chat/fallback_tool_schema_flat_test.go::TestSanitizeOutboundToolSchemasStripsUniqueItemsOnResponsesShape
#[test]
fn sanitize_outbound_tool_schemas_strips_unique_items_on_responses_shape() {
    let mut body = parse(
        r#"{"model":"gpt-5-codex","tools":[{"type":"function","name":"tag","parameters":{"type":"object","properties":{"tags":{"type":"array","uniqueItems":true,"items":{"type":"string"},"description":"labels"}},"required":["tags"]}}]}"#,
    );
    assert!(sanitize_outbound_tool_schemas(&mut body, "codex"));
    let raw = body.to_string();
    assert!(
        !raw.contains("uniqueItems"),
        "uniqueItems reached the dispatch: {raw}"
    );
    for keep in [
        r#""description":"labels""#,
        r#""required":["tags"]"#,
        r#""items":{"type":"string"}"#,
    ] {
        assert!(
            raw.contains(keep),
            "{keep} was dropped with uniqueItems: {raw}"
        );
    }
}

// go: internal/handlers/chat/fallback_tool_schema_flat_test.go::TestSanitizeOutboundToolSchemasLeavesCleanResponsesShapeAlone
#[test]
fn sanitize_outbound_tool_schemas_leaves_clean_responses_shape_alone() {
    let original = parse(
        r#"{"model":"gpt-5-codex","tools":[{"type":"function","name":"lookup","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}]}"#,
    );
    let mut body = original.clone();
    assert!(!sanitize_outbound_tool_schemas(&mut body, "codex"));
    assert_eq!(body, original);
}

// go: internal/handlers/chat/fallback_tool_schema_flat_test.go::TestSanitizeOutboundToolSchemasLeavesChatShapeUniqueItems
#[test]
fn sanitize_outbound_tool_schemas_leaves_chat_shape_unique_items() {
    let mut body = parse(
        r#"{"model":"gpt-5-codex","tools":[{"type":"function","function":{"name":"tag","parameters":{"type":"object","properties":{"tags":{"type":"array","uniqueItems":true,"items":{"type":"string"}}}}}}]}"#,
    );
    sanitize_outbound_tool_schemas(&mut body, "codex");
    assert!(
        body.to_string().contains("uniqueItems"),
        "chat-shaped uniqueItems stripped out of scope: {body}"
    );
}

// go: internal/handlers/chat/fallback_tool_schema_test.go::TestFallbackForwardPreservesStrictAdditionalProperties
#[tokio::test]
async fn fallback_forward_preserves_strict_additional_properties() {
    let upstream = spawn_mock(|_, _| Reply::ok("done")).await;
    let f = fixture();
    f.upstream_conn(
        "openai-compatible-ok",
        "conn-strict-schema",
        0,
        &upstream.url,
    );
    let mut request = common::chat("openai-compatible-ok/custom-model");
    request["tools"] = json!([{"type":"function","function":{"name":"call_tool","strict":true,"parameters":{"type":"object","additionalProperties":false,"properties":{"a":{"type":"string"}},"required":["a"]}}}]);
    let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status, 200, "{body}");
    let sent = upstream.bodies.lock()[0].to_string();
    assert!(
        sent.contains(r#""additionalProperties":false"#),
        "upstream request lost additionalProperties:false: {sent}"
    );
}

// go: internal/handlers/chat/fallback_tool_schema_test.go::TestShouldSanitizeOpenAITools
#[test]
fn should_sanitize_openai_tools_only_for_gemini_openai_wire() {
    let with_format = |format| ProviderConfig {
        format: Some(format),
        ..ProviderConfig::EMPTY
    };
    let cases = [
        (
            "Gemini OpenAI-compatible wire is sanitized",
            Some(with_format(ProviderFormat::GeminiOpenAi)),
            true,
        ),
        (
            "Responses wire keeps strict schema keywords",
            Some(with_format(ProviderFormat::OpenAiResponses)),
            false,
        ),
        (
            "OpenAI Chat Completions wire skips Gemini cleanup",
            Some(with_format(ProviderFormat::OpenAi)),
            false,
        ),
        (
            "Anthropic-compatible custom node does not use Gemini cleanup",
            Some(with_format(ProviderFormat::Claude)),
            false,
        ),
        (
            "nil config does not infer wire format from provider id",
            None,
            false,
        ),
    ];
    for (name, config, want) in cases {
        assert_eq!(
            should_sanitize_openai_tools(config.as_ref()),
            want,
            "{name}"
        );
    }
}
