//! Go `live_catalog_test.go`, and the parse halves of the codex, commandcode, models-feed and
//! opencode test files.

use busbar_chat::live_catalog::{
    resolve,
    Endpoints, LiveModel, declared_model_formats, expand_kiro_variants,
    kiro_display_name, kiro_region, parse_codex_live_models, parse_commandcode_live_models,
    parse_grok_cli_live_models, parse_models_feed_live_models, parse_opencode_live_models,
};
use busbar_providers::models::WireFormat;
use serde_json::json;

use crate::{Answer, conn, fixture_with, upstream};

fn live_ids(models: &[LiveModel]) -> Vec<&str> {
    models.iter().map(|model| model.id.as_str()).collect()
}
// go: internal/handlers/chat/mistral_vibe_catalog_test.go::TestParseModelsFeedCompletionChatCapability
#[test]
fn parse_models_feed_completion_chat_capability_matches_all_go_cases() {
    let models = parse_models_feed_live_models(
        br#"{"data":[
            {"id":"chat","capabilities":{"completion_chat":true}},
            {"id":"embed","capabilities":{"completion_chat":false}},
            {"id":"unknown"}
        ]}"#,
    );
    assert_eq!(models.len(), 3);
    assert_eq!(models[0].completion_chat, Some(true));
    assert_eq!(models[1].completion_chat, Some(false));
    assert_eq!(models[2].completion_chat, None);
}


// go: internal/handlers/chat/live_catalog_test.go::TestExpandKiroVariants
#[test]
fn expand_kiro_variants_builds_the_synthetic_set() {
    let cases = [
        ("auto", vec!["auto", "auto-thinking"]),
        (
            "claude-sonnet-4",
            vec![
                "claude-sonnet-4",
                "claude-sonnet-4-thinking",
                "claude-sonnet-4-agentic",
                "claude-sonnet-4-thinking-agentic",
            ],
        ),
        (
            "claude-sonnet-4-thinking-agentic",
            vec![
                "claude-sonnet-4",
                "claude-sonnet-4-thinking",
                "claude-sonnet-4-agentic",
                "claude-sonnet-4-thinking-agentic",
            ],
        ),
    ];
    for (upstream_id, want) in cases {
        let got = expand_kiro_variants(upstream_id, "Kiro x", 200_000);
        assert_eq!(live_ids(&got), want, "{upstream_id}");
        assert_eq!(got[0].context_length, 200_000);
    }
}

// go: internal/handlers/chat/live_catalog_test.go::TestKiroDisplayName
#[test]
fn kiro_display_name_shows_the_credit_multiplier() {
    assert_eq!(kiro_display_name("Sonnet", "claude-sonnet-4", 1.0), "Kiro Sonnet");
    assert_eq!(
        kiro_display_name("Sonnet", "claude-sonnet-4", 2.5),
        "Kiro Sonnet (2.5x credit)"
    );
    assert_eq!(kiro_display_name("", "auto", 1.0), "Kiro auto");
}

// go: internal/handlers/chat/live_catalog_test.go::TestParseGrokCLILiveModels
#[test]
fn parse_grok_cli_live_models_reads_every_envelope() {
    type Case<'a> = (&'a str, Vec<(&'a str, i64, i64)>);
    let cases: [Case; 5] = [
        (
            r#"{"data":[{"id":"grok-build","context_length":300000},{"model_id":"grok-4.7"}]}"#,
            vec![("grok-build", 300_000, 64_000), ("grok-4.7", 0, 0)],
        ),
        (
            r#"[{"id":"grok-4.5-high","maxOutputTokens":8000}]"#,
            vec![("grok-4.5-high", 0, 8_000)],
        ),
        (
            r#"{"grok-4.6":{"contextWindow":128000}}"#,
            vec![("grok-4.6", 128_000, 0)],
        ),
        (r#"{"data":[{"id":"grok-4.5"},{"id":"grok-4.5"}]}"#, vec![("grok-4.5", 0, 0)]),
        ("not-json", vec![]),
    ];
    for (body, want) in cases {
        let got = parse_grok_cli_live_models(body.as_bytes());
        let got = got
            .iter()
            .map(|model| (model.id.as_str(), model.context_length, model.max_output))
            .collect::<Vec<_>>();
        assert_eq!(got, want, "{body}");
    }
}

// go: internal/handlers/chat/live_catalog_test.go::TestKiroRegion
#[test]
fn kiro_region_only_passes_regions_the_host_serves() {
    let cases = [
        ("arn:aws:codewhisperer:eu-central-1:123456789012:profile/ABC", "eu-central-1"),
        ("arn:aws:codewhisperer:us-east-1:123456789012:profile/ABC", "us-east-1"),
        ("arn:aws:codewhisperer:eu-west-1:123456789012:profile/ABC", "us-east-1"),
        ("", "us-east-1"),
        ("not-an-arn", "us-east-1"),
        // A hostile region must never reach the hostname.
        ("arn:aws:codewhisperer:x.attacker.tld:1:profile/A", "us-east-1"),
    ];
    for (arn, want) in cases {
        assert_eq!(kiro_region(arn), want, "{arn:?}");
    }
}

// go: internal/handlers/chat/live_catalog_codex_test.go::TestParseCodexLiveModels
#[test]
fn parse_codex_live_models_publishes_variants_and_reasoning_levels() {
    let body = r#"{"models":[
        {"slug":"gpt-6-luna","display_name":"GPT-6-Luna","context_window":272000,"max_context_window":872000,
         "default_reasoning_level":"medium","input_modalities":["text","image"],
         "supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"}]},
        {"slug":"gpt-reserve","display_name":"GPT-Reserve","context_window":272000,"max_context_window":272000,
         "input_modalities":["text"]},
        {"slug":"gpt-6-luna"},
        {"slug":""}
    ]}"#;
    let got = parse_codex_live_models(body.as_bytes());
    assert_eq!(
        live_ids(&got),
        [
            "gpt-6-luna",
            "gpt-6-luna[1m]",
            "gpt-6-luna-review",
            "gpt-reserve",
            "gpt-reserve-review"
        ]
    );
    let luna = &got[0];
    assert_eq!(luna.context_length, 272_000);
    assert!(luna.limits_authoritative, "a feed-declared window must be authoritative");
    let caps = luna.capabilities.as_ref().expect("the feed block");
    assert!(caps.thinking && caps.vision && caps.agentic, "{caps:?}");
    assert_eq!(caps.thinking_levels, ["low", "medium", "high"]);
    assert_eq!(caps.thinking_default, "medium");

    // max_context_window > context_window publishes the [1m] variant with the wider window.
    let extended = &got[1];
    assert_eq!(extended.context_length, 872_000);
    assert_eq!(extended.capabilities.as_ref().map(|c| c.context_window), Some(872_000));
    assert!(!got.iter().any(|model| model.id == "gpt-reserve[1m]"));
}

// go: internal/handlers/chat/live_catalog_codex_test.go::TestParseCodexLiveModels_Invalid
#[test]
fn parse_codex_live_models_rejects_unusable_bodies() {
    for body in ["not json", "{}", r#"{"models":[]}"#] {
        assert!(parse_codex_live_models(body.as_bytes()).is_empty(), "{body}");
    }
}

// go: internal/handlers/chat/live_catalog_commandcode_test.go::TestParseCommandcodeLiveModels
#[test]
fn parse_commandcode_live_models_drops_hidden_models() {
    let body = r#"{"object":"list","catalogVersion":"abc","data":[
        {"id":"claude-sonnet-5-5","name":"Claude Sonnet 5.5","context_length":1000000,"display":{"label":"Claude Sonnet 5.5"},"hidden":false},
        {"id":"xiaomi/mimo-v2.5","name":"MiMo v2.5","context_length":262144,"hidden":true},
        {"id":"gpt-6-astra","name":"GPT-6 Astra","context_length":1050000,"display":{"label":"GPT-6 Astra"}},
        {"id":"gpt-6-astra","name":"duplicate","context_length":1},
        {"id":"nvidia/nemotron-3-ultra-550b-a55b","name":"Nemotron","context_length":200000},
        {"id":"","name":"no id","context_length":1000}
    ]}"#;
    let model = |id: &str, name: &str, context: i64| LiveModel {
        id: id.into(),
        name: name.into(),
        context_length: context,
        limits_authoritative: true,
        ..LiveModel::default()
    };
    assert_eq!(
        parse_commandcode_live_models(body.as_bytes()),
        [
            model("claude-sonnet-5-5", "Claude Sonnet 5.5", 1_000_000),
            model("gpt-6-astra", "GPT-6 Astra", 1_050_000),
            model("nvidia/nemotron-3-ultra-550b-a55b", "Nemotron", 200_000),
        ]
    );
    assert!(parse_commandcode_live_models(b"not-json").is_empty());
}





#[tokio::test]
async fn mistral_api_lane_does_not_add_vibe_aliases() {
    let up = upstream(|_, _| Answer::json(r#"{"data":[{"id":"mistral-embed","capabilities":{"completion_chat":false}}]}"#)).await;
    let fixture = fixture_with(Endpoints::default());
    fixture.insert_conn("mistral", "conn-mistral-api-catalog", 1,
        &serde_json::json!({"apiKey":"api-lane-key","baseUrl":format!("{}/v1/chat/completions", up.url),"providerSpecificData":{"usageLane":"api"}}).to_string());
    let connection = fixture.repo.get_provider_connection_by_id("conn-mistral-api-catalog").expect("connection").expect("Mistral connection");
    resolve(&fixture.state, &connection, "mistral").await.expect("live feed");
    let ids = crate::ids(&crate::models(&fixture).await);
    assert!(!ids.iter().any(|id| id.contains("mistral-large")), "{ids:?}");
}

// go: internal/handlers/chat/live_catalog_modelsfeed_test.go::TestParseModelsFeedLiveModels
#[test]
fn parse_models_feed_live_models_reads_either_limit_spelling() {
    let body = r#"{"object":"list","data":[
        {"id":"qwen/qwen4-max","name":"Qwen4 Max","context_length":1000000,"top_provider":{"context_length":1000000,"max_completion_tokens":131072}},
        {"id":"vendor/camel","contextLength":262144,"maxOutputTokens":32000},
        {"id":"claude-fable-5","name":"Claude Fable 5","limit":{"context":1000000,"output":128000}},
        {"id":"vendor/bare","name":"No Limits"},
        {"id":"qwen/qwen4-max","name":"duplicate","context_length":1},
        {"id":"","context_length":1000}
    ]}"#;
    let model = |id: &str, name: &str, context: i64, output: i64| LiveModel {
        id: id.into(),
        name: name.into(),
        context_length: context,
        max_output: output,
        limits_authoritative: context > 0 || output > 0,
        ..LiveModel::default()
    };
    assert_eq!(
        parse_models_feed_live_models(body.as_bytes()),
        [
            model("qwen/qwen4-max", "Qwen4 Max", 1_000_000, 131_072),
            model("vendor/camel", "", 262_144, 32_000),
            model("claude-fable-5", "Claude Fable 5", 1_000_000, 128_000),
            model("vendor/bare", "No Limits", 0, 0),
        ]
    );
    assert!(parse_models_feed_live_models(b"not-json").is_empty());
}

// go: internal/handlers/chat/live_catalog_modelsfeed_test.go::TestDeclaredModelFormatsFromFeed
#[test]
fn declared_model_formats_reach_routing_from_the_feed() {
    let responses_only = declared_model_formats(&json!({
        "id": "brand-new-responses-free",
        "api": {"responses": {}},
        "recommended_api": "responses",
    }))
    .expect("responses-only declaration");
    assert_eq!(responses_only.target_format, WireFormat::OpenAiResponses);
    assert_eq!(responses_only.supported_formats, [WireFormat::OpenAiResponses]);

    let chat_only = declared_model_formats(&json!({
        "id": "big-pickle",
        "api": {"chat-completions": {}},
        "recommended_api": "chat-completions",
    }))
    .expect("chat-only declaration");
    assert_eq!(chat_only.target_format, WireFormat::OpenAi);
    assert_eq!(chat_only.supported_formats.len(), 1);

    let multi = declared_model_formats(&json!({
        "id": "multi-lane",
        "api": {"responses": {}, "chat-completions": {}},
        "recommended_api": "responses",
    }))
    .expect("multi-lane declaration");
    assert_eq!(multi.target_format, WireFormat::OpenAiResponses);
    assert_eq!(multi.supported_formats.len(), 2);

    assert!(declared_model_formats(&json!({"id": "no-api"})).is_none());

    // And the parser wires it onto the live model.
    let parsed = parse_models_feed_live_models(
        br#"{"data":[{"id":"brand-new-responses-free","api":{"responses":{}},"recommended_api":"responses","limit":{"context":1000,"output":10}}]}"#,
    );
    assert_eq!(parsed.len(), 1);
    assert_eq!(
        parsed[0].formats.as_ref().map(|formats| formats.target_format),
        Some(WireFormat::OpenAiResponses)
    );
}

// go: internal/handlers/chat/live_catalog_opencode_test.go::TestFetchOpenCodeLiveCatalog
#[tokio::test]
async fn opencode_catalog_lists_the_free_models_with_their_limits() {
    let upstream = upstream(|_, _| {
        Answer::json(
            r#"{"models":[
            {"id":"seaglass-alpha-free","name":"Seaglass Alpha Free",
             "limit":{"context":1000000,"output":131072},
             "capabilities":{"reasoning":{"supported":true}}},
            {"id":"big-pickle","name":"Big Pickle","limit":{"context":200000,"output":32000}},
            {"id":"deepseek-v4-flash-free","name":"Dead model"},
            {"id":"paid-model","name":"Paid Model"}
        ]}"#,
        )
    })
    .await;
    let fixture = fixture_with(Endpoints {
        opencode: Some(upstream.url.clone()),
        ..Endpoints::default()
    });
    // The zen feed needs no credential.
    let live = busbar_chat::live_catalog::resolve(
        &fixture.state,
        &conn("conn-opencode", "opencode", r#"{"providerSpecificData":{}}"#),
        "opencode",
    )
    .await
    .expect("the free models");

    assert_eq!(upstream.last().header("x-opencode-client"), "desktop");
    assert_eq!(live_ids(&live), ["seaglass-alpha-free", "big-pickle"]);
    assert_eq!(live[0].context_length, 1_000_000);
    assert_eq!(live[0].capabilities.as_ref().map(|caps| caps.thinking), Some(true));
    assert_eq!(live[1].context_length, 200_000);
    assert!(parse_opencode_live_models(b"not-json").is_empty());
}
