//! Go chat handler test slice c11.

use std::{sync::Arc, time::Duration};

use busbar_chat::usage_log::{LogContext, UsageLogInfo};
use busbar_core::Usage;
use busbar_db::{SqlExt, usage::UsageWriter};
use serde_json::{Value, json};

use crate::common;

// go: internal/handlers/chat/thinking_wire_determinism_test.go::TestPrepareInboundThinkingDeterministic
#[test]
fn rewritten_thinking_request_serializes_deterministically() {
    let source = br#"{"model":"gpt-5.3-codex","reasoning_effort":"high","max_tokens":128,"temperature":0.5,"thinking":{"type":"enabled","budget_tokens":1024},"messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"yo"}]}"#;
    let first = busbar_translator::thinking::apply_json(source, "openai", "openai", "gpt-5.3-codex", None).into_owned();
    assert_ne!(first, source);
    let decoded: serde_json::Value = serde_json::from_slice(&first).expect("rewritten JSON");
    assert!(decoded.get("thinking").is_none());
    for _ in 0..99 {
        assert_eq!(busbar_translator::thinking::apply_json(source, "openai", "openai", "gpt-5.3-codex", None).as_ref(), first);
    }
}

// go: internal/handlers/chat/thinking_wire_modes_test.go::TestInjectProviderThinkingDialectKeys
#[test]
fn provider_thinking_modes_preserve_client_dialects_and_extracted_intents() {
    use busbar_translator::thinking::{Intent, extract, inject_provider_mode};
    let dialect_cases = [
        (json!({"reasoning":{"enabled":false}}), Some(Intent::None)),
        (json!({"reasoning":{"enabled":true}}), Some(Intent::Auto)),
        (json!({"reasoning":{"enabled":"false"}}), None),
        (json!({"thinking":{"type":"enabled","budget_tokens":8192}}), Some(Intent::Budget(8192))),
        (json!({"output_config":{"effort":"high"}}), Some(Intent::Level("high".into()))),
        (json!({"thinkingConfig":{"thinkingLevel":"high"}}), Some(Intent::Level("high".into()))),
        (json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":0}}}), Some(Intent::None)),
        (json!({"request":{"generationConfig":{"thinkingConfig":{"thinkingBudget":4096}}}}), Some(Intent::Budget(4096))),
        (json!({"enable_thinking":false}), Some(Intent::None)),
        (json!({"enable_thinking":true,"thinking_budget":2048}), Some(Intent::Budget(2048))),
        (json!({"thinking_budget":4096}), None),
        (json!({"reasoning":{"summary":"auto"}}), None),
        (json!({"thinking":{"display":"summarized"}}), None),
        (json!({"params":{"reasoning_effort":"high"}}), None),
    ];
    for (body, expected) in dialect_cases {
        assert_eq!(extract(&body), expected);
    }
    let enabled = json!({"type":"enabled","budget_tokens":10000});
    let disabled = json!({"type":"disabled"});
    let cases = [
        ("on", json!({}), json!({"thinking":enabled.clone()}), Some(Intent::Budget(10000))),
        ("on", json!({"thinking":disabled.clone()}), json!({"thinking":disabled.clone()}), Some(Intent::None)),
        ("on", json!({"reasoning_effort":"high"}), json!({"reasoning_effort":"high","thinking":enabled.clone()}), Some(Intent::Level("high".into()))),
        ("on", json!({"reasoning":{"effort":"high"}}), json!({"reasoning":{"effort":"high"},"thinking":enabled.clone()}), Some(Intent::Level("high".into()))),
        ("on", json!({"thinking":"x"}), json!({"thinking":"x"}), None),
        ("off", json!({}), json!({"thinking":disabled.clone()}), Some(Intent::None)),
        ("off", json!({"reasoning_effort":"high"}), json!({"reasoning_effort":"high","thinking":disabled.clone()}), Some(Intent::Level("high".into()))),
        ("auto", json!({}), json!({}), None),
        ("", json!({}), json!({}), None),
        ("low", json!({}), json!({"reasoning_effort":"low"}), Some(Intent::Level("low".into()))),
        ("low", json!({"reasoning_effort":"high"}), json!({"reasoning_effort":"high"}), Some(Intent::Level("high".into()))),
        ("low", json!({"thinking":disabled.clone()}), json!({"reasoning_effort":"low","thinking":disabled.clone()}), Some(Intent::Level("low".into()))),
        ("low", json!({"reasoning":{"effort":"high"}}), json!({"reasoning":{"effort":"high"},"reasoning_effort":"low"}), Some(Intent::Level("low".into()))),
        ("Enabled", json!({}), json!({}), None),
    ];
    for (mode, client, expected, expected_intent) in cases {
        let mut body = client;
        inject_provider_mode(&mut body, mode, false, "openai", "gpt-5.3-codex");
        assert_eq!(body, expected, "mode={mode}");
        assert_eq!(extract(&body), expected_intent, "mode={mode}");
    }
}

// go: internal/handlers/chat/tool_pairing_orphan_block_test.go::TestRepairToolPairingDropsOrphanedToolResultBlockInsideSurvivingMessage
#[test]
fn tool_pairing_drops_orphan_tool_result_but_keeps_sibling_text() {
    let mut body = json!({"model":"claude","messages":[
        {"role":"user","content":"hi"},
        {"role":"user","content":[
            {"type":"tool_result","tool_use_id":"toolu_1","content":"tool output"},
            {"type":"text","text":"and the answer is 42"}
        ]}
    ]});
    assert!(busbar_chat::combo::history::repair_tool_pairing(&mut body));
    assert!(!body.to_string().contains("tool_result"));
    assert!(body.to_string().contains("answer is 42"));
}

// go: internal/handlers/chat/tool_repair_test.go::TestRepairToolCallIDsInMap
#[test]
fn tool_call_id_repair_pairs_missing_and_preserves_existing_ids() {
    use busbar_chat::tool_history::repair_tool_call_ids;
    let mut body = json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"call_123","type":"function","function":{"name":"bash"}}]},
        {"role":"tool","content":"output text"}
    ]});
    repair_tool_call_ids(&mut body);
    assert_eq!(body["messages"][1]["tool_call_id"], "call_123");
    let mut existing = json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"call_existing","type":"function","function":{"name":"bash"}}]},
        {"role":"tool","tool_call_id":"call_existing","content":"output text"}
    ]});
    repair_tool_call_ids(&mut existing);
    assert_eq!(existing["messages"][1]["tool_call_id"], "call_existing");
    let mut orphan = json!({"messages":[{"role":"tool","content":"orphan output"}]});
    repair_tool_call_ids(&mut orphan);
    assert!(!orphan["messages"][0]["tool_call_id"].as_str().unwrap_or_default().is_empty());
}

// go: internal/handlers/chat/token_dedup_test.go::TestApplyTokenSavers_DedupFoldsRepeats
#[tokio::test]
async fn enabled_token_dedup_replaces_repeated_tool_result() {
    use busbar_chat::token_saver::{SaverRequest, apply_token_savers};
    use busbar_tokensaver::TokenSaverConfig;
    let config = TokenSaverConfig::default();
    config.set_dedup(true);
    let text = (0..60).map(|i| format!("build step {i} completed with detailed diagnostic output line\\n")).collect::<String>();
    let mut body = json!({"model":"m","messages":[
        {"role":"user","content":"run the build twice"},
        {"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{\\\"command\\\":\\\"make build\\\"}"}}]},
        {"role":"tool","tool_call_id":"c1","name":"bash","content":text},
        {"role":"assistant","tool_calls":[{"id":"c2","type":"function","function":{"name":"bash","arguments":"{\\\"command\\\":\\\"make build\\\"}"}}]},
        {"role":"tool","tool_call_id":"c2","name":"bash","content":text}
    ]});
    let before = body.to_string();
    let outcome = apply_token_savers(&config, &mut body, SaverRequest::default()).await;
    let after = body.to_string();
    assert_ne!(after, before);
    assert_eq!(after.matches("duplicate tool output").count(), 1);
    assert!(outcome.orig_tokens > 0 && outcome.saved_tokens > 0);
    assert!((1..=100).contains(&outcome.saved_pct));
}

// go: internal/handlers/chat/token_dedup_test.go::TestApplyTokenSavers_DedupOffLeavesRepeats
#[tokio::test]
async fn disabled_token_dedup_leaves_repeated_tool_result_untouched() {
    use busbar_chat::token_saver::{SaverRequest, apply_token_savers};
    use busbar_tokensaver::TokenSaverConfig;
    let config = TokenSaverConfig::default();
    let mut body = json!({"model":"m","messages":[
        {"role":"assistant","tool_calls":[{"id":"c1","type":"function","function":{"name":"bash","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"c1","name":"bash","content":"same large result ".repeat(100)},
        {"role":"assistant","tool_calls":[{"id":"c2","type":"function","function":{"name":"bash","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"c2","name":"bash","content":"same large result ".repeat(100)}
    ]});
    let before = body.clone();
    let outcome = apply_token_savers(&config, &mut body, SaverRequest::default()).await;
    assert_eq!(body, before);
    assert_eq!((outcome.orig_tokens, outcome.saved_tokens, outcome.saved_pct), (0, 0, 0));
}

// go: internal/handlers/chat/usage_trailing_test.go::TestLogUsagePersistsUsageEvidence
#[test]
fn usage_log_row_persists_usage_evidence_and_estimated_counts() {
    let body = br#"{"messages":[{"role":"user","content":"hello world, this is a long enough prompt to estimate"}]}"#;
    let response = "a long enough response text to estimate the output count";
    // (name, usage, response text, input, output, cacheRead, cacheCreation, prompt, completion)
    let cases = [
        ("reported usage with absent cache", Usage { prompt_tokens: 30, completion_tokens: 10, ..Usage::default() }, "", "reported", "reported", "unknown", "unknown", 30, 10),
        ("positive cache is reported", Usage { prompt_tokens: 30, completion_tokens: 10, cached_tokens: 8, cache_creation_tokens: 5, ..Usage::default() }, "", "reported", "reported", "reported", "reported", 30, 10),
        ("empty receipt keeps legacy estimates", Usage::default(), response, "estimated", "estimated", "unknown", "unknown", 24, 14),
        ("reported input keeps a zero output", Usage { prompt_tokens: 20, ..Usage::default() }, response, "reported", "unknown", "unknown", "unknown", 20, 0),
    ];
    for (index, (name, usage, text, input, output, cache_read, cache_creation, prompt, completion)) in cases.into_iter().enumerate() {
        let f = common::fixture();
        let connection = format!("c11-evidence-{index}");
        f.state.log_usage(
            &LogContext::default(),
            &UsageLogInfo { provider: "test-provider".into(), model: "test-model".into(), connection_id: connection.clone(), ..UsageLogInfo::default() },
            &usage,
            120,
            body,
            text,
            0,
        );
        assert!(f.state.usage_writer.flush(std::time::Duration::from_secs(2)), "{name}");
        let row: String = f.db.with(|conn| conn.query_row(
            "SELECT tokens FROM usageHistory WHERE connectionId = ? ORDER BY rowid DESC LIMIT 1",
            [&connection], |row| row.get(0),
        ).db()).expect("usage history row");
        let stored: Value = serde_json::from_str(&row).expect("usage json");
        // The numeric accounting is the legacy estimate's.
        assert_eq!(stored["prompt_tokens"], prompt, "{name}: {stored}");
        assert_eq!(stored["completion_tokens"], completion, "{name}: {stored}");
        assert_eq!(stored["total_tokens"], prompt + completion, "{name}: {stored}");
        let evidence = &stored["usage_evidence"];
        assert_eq!(evidence["input"]["source"], input, "{name}: {stored}");
        assert_eq!(evidence["output"]["source"], output, "{name}: {stored}");
        assert_eq!(evidence["cacheRead"]["source"], cache_read, "{name}: {stored}");
        assert_eq!(evidence["cacheCreation"]["source"], cache_creation, "{name}: {stored}");
    }
}

// go: internal/handlers/chat/thinking_wire_test.go::TestPrepareInboundDialectCapture
#[test]
fn inbound_thinking_capture_preserves_dialect_fields_and_intents() {
    use busbar_translator::thinking::{Captured, Intent, capture_thinking, normalize_thinking_config};

    let cases = [
        ("reasoning_effort", json!({"reasoning_effort":"high"}), "reasoning_effort", Some(Captured { intent: Intent::Level("high".into()), display: "summarized" })),
        ("reasoning disabled", json!({"reasoning":{"enabled":false}}), "reasoning", Some(Captured { intent: Intent::None, display: "" })),
        ("reasoning enabled", json!({"reasoning":{"enabled":true}}), "reasoning", Some(Captured { intent: Intent::Auto, display: "" })),
        ("unsupported reasoning enabled", json!({"reasoning":{"enabled":"false"}}), "reasoning", None),
        ("thinking disabled", json!({"thinking":{"type":"disabled"}}), "thinking", Some(Captured { intent: Intent::None, display: "" })),
        ("thinking budget", json!({"thinking":{"type":"enabled","budget_tokens":8192}}), "thinking", Some(Captured { intent: Intent::Budget(8192), display: "" })),
        ("output config effort", json!({"output_config":{"effort":"high"}}), "output_config", Some(Captured { intent: Intent::Level("high".into()), display: "" })),
        ("thinking config level", json!({"thinkingConfig":{"thinkingLevel":"high"}}), "thinkingConfig", Some(Captured { intent: Intent::Level("high".into()), display: "" })),
        ("generation config zero budget", json!({"generationConfig":{"thinkingConfig":{"thinkingBudget":0}}}), "generationConfig", Some(Captured { intent: Intent::None, display: "" })),
        ("reasoning effort display precedence", json!({"reasoning":{"effort":"high"},"reasoning_effort":"high"}), "reasoning", Some(Captured { intent: Intent::Level("high".into()), display: "" })),
        ("request envelope budget", json!({"request":{"generationConfig":{"thinkingConfig":{"thinkingBudget":4096}}}}), "request", Some(Captured { intent: Intent::Budget(4096), display: "" })),
        ("disabled enable_thinking", json!({"enable_thinking":false}), "enable_thinking", Some(Captured { intent: Intent::None, display: "" })),
        ("enable_thinking budget", json!({"enable_thinking":true,"thinking_budget":2048}), "thinking_budget", Some(Captured { intent: Intent::Budget(2048), display: "" })),
        ("unsupported standalone budget", json!({"thinking_budget":4096}), "thinking_budget", None),
        ("display only reasoning summary", json!({"reasoning":{"summary":"auto"}}), "reasoning", None),
        ("display only thinking field", json!({"thinking":{"display":"summarized"}}), "thinking", None),
        ("params envelope", json!({"params":{"reasoning_effort":"high"}}), "params", None),
    ];
    for (name, mut body, key, expected) in cases {
        assert_eq!(capture_thinking(&body), expected, "{name}");
        normalize_thinking_config(&mut body);
        assert!(body.get(key).is_some(), "inbound pass stripped {key}: {name}");
    }
}

// go: internal/handlers/chat/usage_cost_stamp_test.go::TestForwardRequestStreamUsageObjectCarriesCost
// go: internal/handlers/chat/usage_cost_test.go::TestForwardRequestClaudeStreamUsageCarriesCost
#[tokio::test]
async fn claude_stream_usage_carries_priced_cost_into_response_and_ledger() {
    let upstream = common::spawn_mock(|_, _| common::Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: concat!(
            "data: {\"id\":\"c1\",\"model\":\"gpt-4o\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":2000}}\n\n",
            "data: [DONE]\n\n"
        ).into(),
        delay: Duration::ZERO,
    }).await;
    let f = common::fixture();
    f.upstream_conn("openai", "conn-c11-cost-stream", 0, &upstream.url);
    let request = json!({"model":"openai/gpt-4o","max_tokens":16,"stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = common::call(&f.app(), "/messages", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let terminal = body.lines().find(|line| line.starts_with("data: ") && line.contains("message_delta")).expect("message_delta usage frame");
    let event: Value = serde_json::from_str(terminal.trim_start_matches("data: ")).expect("Claude event JSON");
    let usage = &event["usage"];
    let cost = busbar_policy::pricing::estimate_cost("openai", "gpt-4o", &busbar_policy::pricing::TokenCounts { prompt_tokens: 1000, completion_tokens: 2000, ..Default::default() });
    assert!(cost > 0.0, "fixture model should have a price");
    assert!((usage["cost"].as_f64().unwrap_or_default() - cost).abs() < 1e-12, "{usage}");
    assert!(usage.get("cost_details").is_some(), "missing cost_details: {usage}");
    assert!((usage["cost_details"]["upstream_inference_prompt_cost"].as_f64().unwrap_or_default() - 0.0025).abs() < 1e-12, "{usage}");
    assert!((usage["cost_details"]["upstream_inference_completions_cost"].as_f64().unwrap_or_default() - 0.02).abs() < 1e-12, "{usage}");
    assert!(f.state.usage_writer.flush(Duration::from_secs(2)));
    let ledger_cost: f64 = f.db.with(|conn| conn.query_row("SELECT cost FROM usageHistory WHERE connectionId = 'conn-c11-cost-stream'", [], |row| row.get(0)).db()).expect("usage cost row");
    assert!((ledger_cost - cost).abs() < 1e-12, "ledger cost={ledger_cost}, wire cost={cost}");
}

// go: internal/handlers/chat/usage_cost_test.go::TestForwardRequestClaudeJSONUsageCarriesCost
#[tokio::test]
async fn claude_json_usage_carries_priced_cost() {
    let upstream = common::spawn_mock(|_, _| common::Reply::json(200, r#"{"id":"r1","model":"gpt-4o","choices":[{"index":0,"message":{"role":"assistant","content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000,"completion_tokens":2000}}"#)).await;
    let f = common::fixture();
    f.upstream_conn("openai", "conn-c11-cost-json", 0, &upstream.url);
    let request = json!({"model":"openai/gpt-4o","max_tokens":16,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = common::call(&f.app(), "/messages", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let response: Value = serde_json::from_str(&body).expect("Claude response JSON");
    let usage = &response["usage"];
    let cost = busbar_policy::pricing::estimate_cost("openai", "gpt-4o", &busbar_policy::pricing::TokenCounts { prompt_tokens: 1000, completion_tokens: 2000, ..Default::default() });
    assert!(cost > 0.0, "fixture model should have a price");
    assert!((usage["cost"].as_f64().unwrap_or_default() - cost).abs() < 1e-12, "{usage}");
    assert!(usage.get("cost_details").is_some(), "missing cost_details: {usage}");
    assert!((usage["cost_details"]["upstream_inference_prompt_cost"].as_f64().unwrap_or_default() - 0.0025).abs() < 1e-12, "{usage}");
    assert!((usage["cost_details"]["upstream_inference_completions_cost"].as_f64().unwrap_or_default() - 0.02).abs() < 1e-12, "{usage}");
}

// go: internal/handlers/chat/usage_cost_test.go::TestForwardRequestClaudeStreamUnpricedModelOmitsCost
#[tokio::test]
async fn claude_stream_usage_omits_unpriced_model_cost() {
    let upstream = common::spawn_mock(|_, _| common::Reply {
        status: 200,
        headers: vec![("content-type".into(), "text/event-stream".into())],
        body: concat!(
            "data: {\"id\":\"c1\",\"model\":\"fake-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hi\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":2000}}\n\n",
            "data: [DONE]\n\n"
        ).into(),
        delay: Duration::ZERO,
    }).await;
    let f = common::fixture();
    f.upstream_conn("openai", "conn-c11-cost-unpriced", 0, &upstream.url);
    let request = json!({"model":"openai/no-such-priced-model","max_tokens":16,"stream":true,"messages":[{"role":"user","content":"hi"}]});
    let (status, _, body) = common::call(&f.app(), "/messages", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let terminal = body.lines().find(|line| line.starts_with("data: ") && line.contains("message_delta")).expect("message_delta usage frame");
    let event: Value = serde_json::from_str(terminal.trim_start_matches("data: ")).expect("Claude event JSON");
    assert!(event["usage"].get("cost").is_none(), "unpriced model gained cost: {event}");
    assert!(event["usage"].get("cost_details").is_none(), "unpriced model gained cost_details: {event}");
}

// go: internal/handlers/chat/tool_fit_e2e_test.go::TestE2E_FitToolNames_OpenAI_NonStreaming
#[tokio::test]
async fn long_tool_name_fits_upstream_and_restores_nonstream_response() {
    const LONG: &str = "mcp__server_name__action_detail_something_long_tool_name_exceed_64_ab";
    let upstream = common::spawn_mock(|_, request| {
        let name = request["tools"][0]["function"]["name"].as_str().unwrap_or_default();
        let response = json!({"id":"chatcmpl-fit","object":"chat.completion","model":"deepseek-chat","choices":[{"index":0,"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_fit","type":"function","function":{"name":name,"arguments":json!({"arg":"val"}).to_string()}}]},"finish_reason":"tool_calls"}]});
        common::Reply::json(200, &response.to_string())
    }).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "conn-c11-fit-json", 0, &upstream.url);
    let request = json!({"model":"deepseek/deepseek-chat","messages":[{"role":"user","content":"run mcp tool"}],"tools":[{"type":"function","function":{"name":LONG,"description":"long tool","parameters":{"type":"object","properties":{"arg":{"type":"string"}}}}}]});
    let (status, _, body) = common::call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let sent = upstream.bodies.lock();
    let fitted = sent[0]["tools"][0]["function"]["name"].as_str().expect("fitted tool name");
    assert!(fitted.len() <= 64, "upstream name length {}: {fitted}", fitted.len());
    assert!(fitted.ends_with("_1"), "expected fitted name suffix: {fitted}");
    drop(sent);
    let response: Value = serde_json::from_str(&body).expect("client response JSON");
    assert_eq!(response["choices"][0]["message"]["tool_calls"][0]["function"]["name"], LONG);
}

// go: internal/handlers/chat/tool_fit_e2e_test.go::TestE2E_FitToolNames_OpenAI_Streaming
#[tokio::test]
async fn long_tool_name_fits_upstream_and_restores_stream_response() {
    const LONG: &str = "mcp__server_name__action_detail_something_long_tool_name_exceed_64_ab";
    let upstream = common::spawn_mock(|_, request| {
        let name = request["tools"][0]["function"]["name"].as_str().unwrap_or_default();
        let first = json!({"id":"chatcmpl-fit-stream","choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":name,"arguments":""}}]}}]});
        let finish = json!({"id":"chatcmpl-fit-stream","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]});
        common::Reply { status: 200, headers: vec![("content-type".into(), "text/event-stream".into())], body: format!("data: {first}\n\ndata: {finish}\n\ndata: [DONE]\n\n"), delay: Duration::ZERO }
    }).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "conn-c11-fit-stream", 0, &upstream.url);
    let request = json!({"model":"deepseek/deepseek-chat","stream":true,"messages":[{"role":"user","content":"run mcp stream"}],"tools":[{"type":"function","function":{"name":LONG}}]});
    let (status, _, body) = common::call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let sent = upstream.bodies.lock();
    let fitted = sent[0]["tools"][0]["function"]["name"].as_str().expect("fitted tool name");
    assert!(fitted.len() <= 64, "upstream name length {}: {fitted}", fitted.len());
    assert!(fitted.ends_with("_1"), "expected fitted name suffix: {fitted}");
    assert!(body.contains(LONG), "stream omitted original tool name: {body}");
    assert!(!body.contains(fitted), "stream leaked fitted name {fitted}: {body}");
}

// go: internal/handlers/chat/tool_fit_e2e_test.go::TestE2E_FitToolNames_MultiTurn_Conversation
#[tokio::test]
async fn long_tool_name_fits_multi_turn_history() {
    const LONG: &str = "mcp__server_name__action_detail_something_long_tool_name_exceed_64_ab";
    let upstream = common::spawn_mock(|_, _| common::Reply::ok("Action completed successfully!")).await;
    let f = common::fixture();
    f.upstream_conn("deepseek", "conn-c11-fit-history", 0, &upstream.url);
    let request = json!({"model":"deepseek/deepseek-chat","messages":[
        {"role":"user","content":"run mcp tool"},
        {"role":"assistant","content":null,"tool_calls":[{"id":"call_turn_1","type":"function","function":{"name":LONG,"arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"call_turn_1","content":json!({"status":"ok"}).to_string()},
        {"role":"user","content":"what happened?"}],
        "tools":[{"type":"function","function":{"name":LONG}}]});
    let (status, _, body) = common::call(&f.app(), "/chat/completions", &request).await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let sent = upstream.bodies.lock();
    let message_name = sent[0]["messages"][1]["tool_calls"][0]["function"]["name"].as_str().expect("history tool name");
    let declared_name = sent[0]["tools"][0]["function"]["name"].as_str().expect("declared tool name");
    assert_eq!(message_name, declared_name);
    assert!(message_name.len() <= 64, "history tool name length {}: {message_name}", message_name.len());
    assert!(message_name.ends_with("_1"), "expected fitted history name suffix: {message_name}");
}


// go: internal/handlers/chat/usage_reasoning_test.go::TestUsageHistoryStoresReasoningTokens
#[test]
fn usage_history_persists_reasoning_and_cache_counters() {
    let f = common::fixture();
    let cases = [
        ("reported-reasoning-cache", Usage { prompt_tokens: 25_421, completion_tokens: 120, reasoning_tokens: 65, ..Usage::default() }, 65, 0),
        ("reported-reasoning", Usage { prompt_tokens: 100, completion_tokens: 40, reasoning_tokens: 32, ..Usage::default() }, 32, 0),
        ("reported-cache", Usage { prompt_tokens: 900, completion_tokens: 10, cached_tokens: 800, cache_creation_tokens: 50, ..Usage::default() }, 0, 800),
        ("no-reasoning", Usage { prompt_tokens: 80, completion_tokens: 12, ..Usage::default() }, 0, 0),
    ];
    for (id, usage, _, _) in cases {
        f.state.log_usage(
            &LogContext::default(),
            &UsageLogInfo { provider: "openai".into(), model: "gpt-4o".into(), connection_id: format!("c11-reasoning-{id}"), ..UsageLogInfo::default() },
            &usage,
            120,
            br#"{"messages":[{"role":"user","content":"test"}]}"#,
            "",
            0,
        );
    }
    assert!(f.state.usage_writer.flush(Duration::from_secs(2)));
    for (id, usage, reasoning, cached) in cases {
        let raw: String = f.db.with(|conn| conn.query_row(
            "SELECT tokens FROM usageHistory WHERE connectionId = ?",
            [format!("c11-reasoning-{id}")],
            |row| row.get(0),
        ).db()).expect("usage history row");
        let stored: Value = serde_json::from_str(&raw).expect("stored usage JSON");
        assert_eq!(stored["reasoning_tokens"].as_u64(), Some(reasoning), "{id}");
        assert_eq!(stored["cached_tokens"].as_u64(), Some(cached), "{id}");
        assert_eq!(stored["prompt_tokens"].as_u64(), Some(usage.prompt_tokens), "{id}");
        assert_eq!(stored["completion_tokens"].as_u64(), Some(usage.completion_tokens), "{id}");
    }
}

// go: internal/handlers/chat/usage_failure_accounting_test.go::TestLogFailure_DifferentiatesCanceledFromError
#[test]
fn failure_logging_distinguishes_canceled_from_provider_errors() {
    let f = common::fixture();
    let info = |id: &str| UsageLogInfo { provider: "openai".into(), model: "gpt-4o".into(), endpoint: "/v1/chat/completions".into(), connection_id: id.into(), ..UsageLogInfo::default() };
    f.state.log_failure(
        &LogContext { client_canceled: true, ..LogContext::default() },
        &info("c11-failure-canceled"),
        &Usage { prompt_tokens: 10, ..Usage::default() },
        &busbar_core::Error::Upstream { status: 502, body: r#"{"error":{"message":"context canceled"}}"#.into() },
        100,
        br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hello"}]}"#,
        "",
    );
    f.state.log_failure(
        &LogContext::default(),
        &info("c11-failure-provider"),
        &Usage { prompt_tokens: 10, ..Usage::default() },
        &busbar_core::Error::Upstream { status: 500, body: r#"{"error":{"message":"internal error"}}"#.into() },
        250,
        br#"{"model":"gpt-4o","messages":[{"role":"user","content":"hello"}]}"#,
        "",
    );
    assert!(f.state.usage_writer.flush(Duration::from_secs(2)));
    let recent = f.state.tracker.recent();
    assert!(recent.len() >= 2, "recent requests = {}: {recent:?}", recent.len());
    assert!(recent.iter().any(|request| request.status == "canceled"), "missing canceled request: {recent:?}");
    assert!(recent.iter().any(|request| request.status == "error"), "missing error request: {recent:?}");
    let details = f.scalar_int("SELECT COUNT(*) FROM requestDetails WHERE status = 'error'");
    let usage = f.scalar_int("SELECT COUNT(*) FROM usageHistory");
    assert!(details >= 2, "diagnostic details = {details}, expected both failures");
    assert_eq!(usage, 0, "failed requests must not write billed usage rows");
}

// go: internal/handlers/chat/usage_writer_test.go::TestUsageWriter_JobsLandAfterFlush
#[test]
fn usage_writer_flush_lands_queued_jobs_in_fifo_order() {
    let f = common::fixture();
    let writer = UsageWriter::new(f.repo.clone());
    let landed = Arc::new(std::sync::Mutex::new(Vec::new()));
    for i in 0..3 {
        let landed = Arc::clone(&landed);
        writer.defer(move |_| landed.lock().expect("jobs lock").push(i));
    }
    assert!(writer.flush(Duration::from_secs(2)), "flush timed out with idle queue");
    assert_eq!(*landed.lock().expect("jobs lock"), [0, 1, 2]);
}

// go: internal/handlers/chat/usage_writer_test.go::TestUsageWriter_FlushWithoutWorker
#[test]
fn usage_writer_flush_of_an_idle_writer_reports_success_at_once() {
    let f = common::fixture();
    let writer = UsageWriter::new(f.repo.clone());
    let started = std::time::Instant::now();
    assert!(writer.flush(Duration::from_secs(5)), "flush waited on a queue with nothing in it");
    assert!(started.elapsed() < Duration::from_secs(1), "an idle flush waited out its timeout");
}

// go: internal/handlers/chat/usage_writer_test.go::TestUsageWriter_FullQueueDropsInsteadOfBlocking
#[test]
fn usage_writer_drops_overflow_without_blocking_and_drains_afterward() {
    let f = common::fixture();
    let writer = UsageWriter::new(f.repo.clone());
    // A job that parks until released occupies the worker; the queue then fills behind it and every
    // further enqueue must drop, not block.
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    writer.defer(move |_| {
        started_tx.send(()).expect("worker start signal");
        release_rx.recv().expect("release worker");
    });
    started_rx.recv_timeout(Duration::from_secs(2)).expect("worker parked");
    let before = writer.dropped();
    let mut accepted = 0;
    while writer.dropped() == before {
        writer.defer(|_| {});
        accepted += 1;
    }
    assert!(accepted > 1, "the queue never accepted a job; the worker is not parked as arranged");

    let dropped = writer.dropped();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let queued_writer = writer.clone();
    std::thread::spawn(move || {
        queued_writer.defer(|_| {});
        let _ = done_tx.send(());
    });
    done_rx.recv_timeout(Duration::from_secs(2)).expect("enqueue blocked on a full queue");
    assert_eq!(writer.dropped(), dropped + 1);

    release_tx.send(()).expect("release parked worker");
    assert!(writer.flush(Duration::from_secs(2)), "flush timed out after unblocking the worker");
}
