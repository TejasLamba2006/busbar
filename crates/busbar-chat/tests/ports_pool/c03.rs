//! Batch of ported Go tests.

use crate::common::{self, Fixture, Reply, call, chat, fixture, spawn_mock};
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn model_list(f: &Fixture) -> Vec<Value> {
    let response = f
        .app()
        .oneshot(
            Request::builder()
                .uri("/models")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("models route");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("models body");
    serde_json::from_slice::<Value>(&bytes).expect("models JSON")["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn custom_model_fixture(f: &Fixture, model_id: &str, row: Value) -> String {
    let node = "openai-compatible-chat-c03";
    f.exec(
        "INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES(?1,'openai-compatible','C03','{\"prefix\":\"c03\",\"apiType\":\"chat\",\"baseUrl\":\"https://c03.example.com/v1\"}','2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')",
        vec![node.into()],
    );
    f.insert_conn(node, "conn-c03-model", 1, r#"{"apiKey":"key"}"#);
    f.exec(
        "INSERT INTO kv(scope,key,value) VALUES('customModels',?1,?2)",
        vec![
            format!("{node}|{model_id}|llm"),
            row.to_string(),
        ],
    );
    format!("c03/{model_id}")
}

fn find_model<'a>(entries: &'a [Value], id: &str) -> &'a Value {
    entries
        .iter()
        .find(|entry| entry["id"] == id)
        .unwrap_or_else(|| panic!("model {id} was not published"))
}

// go: internal/handlers/chat/count_tokens_test.go::TestEstimateAnthropicTokensScoresAnthropicBodies
#[tokio::test]
async fn anthropic_count_tokens_matches_all_go_cases() {
    let f = fixture();
    let cases = [
        ("system string", r#"{"model":"claude","system":"You are terse.","messages":[{"role":"user","content":"hi"}]}"#, 4),
        ("system array", r#"{"model":"claude","system":[{"type":"text","text":"You are terse."},{"type":"text","text":"Be precise."}],"messages":[{"role":"user","content":[{"type":"text","text":"hello"},{"type":"image","source":{"type":"base64","data":"AAAA"}}]}]}"#, 22),
        ("tool result history", r#"{"model":"claude","messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"output"},{"type":"text","text":"answer"}]}]}"#, 3),
        ("system and tools", r#"{"model":"claude","system":[{"type":"text","text":"sys"}],"messages":[{"role":"user","content":"hi"}],"tools":[{"name":"get_weather","description":"weather"}]}"#, 13),
        ("body-length fallback", r#"{"model":"claude","messages":[]}"#, 8),
        ("invalid JSON", r#"{"model":"claude","#, 0),
    ];
    for (name, body, expected) in cases {
        let response = f
            .app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/messages/count_tokens")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .expect("count request"),
            )
            .await
            .expect("count route");
        assert_eq!(response.status(), axum::http::StatusCode::OK, "{name}");
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("count response body");
        let result: Value = serde_json::from_slice(&bytes).expect("count JSON");
        assert_eq!(result["input_tokens"], expected, "{name}");
    }
}

// go: internal/handlers/chat/custom_model_limits_test.go::TestCustomModelDeclaredLimitsPublishedVerbatim

#[tokio::test]
async fn custom_model_declared_limits_are_published_verbatim() {
    let f = fixture();
    let id = custom_model_fixture(
        &f,
        "declared-limits",
        json!({"providerAlias":"openai-compatible-chat-c03","id":"declared-limits","type":"llm","name":"declared-limits","contextWindow":1_000_000,"maxOutput":32_000}),
    );
    let entries = model_list(&f).await;
    let model = find_model(&entries, &id);
    assert_eq!(model["context_length"], 1_000_000);
    assert_eq!(model["max_completion_tokens"], 32_000);
    assert_eq!(model["capabilities"]["contextWindow"], 1_000_000);
    assert_eq!(model["capabilities"]["maxOutput"], 32_000);

    let response = f
        .app()
        .oneshot(
            Request::builder()
                .uri(format!("/models/info?id={id}"))
                .body(Body::empty())
                .expect("model info request"),
        )
        .await
        .expect("model info route");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("model info body");
    let info: Value = serde_json::from_slice(&bytes).expect("model info JSON");
    assert_eq!(info["context_length"], 1_000_000);
    assert_eq!(info["max_output_tokens"], 32_000);
}

// go: internal/handlers/chat/custom_model_limits_test.go::TestCustomModelWithoutLimitsKeepsTableFallback

#[tokio::test]
async fn custom_model_without_limits_uses_table_fallback() {
    let f = fixture();
    let id = custom_model_fixture(
        &f,
        "plain-c03-model",
        json!({"providerAlias":"openai-compatible-chat-c03","id":"plain-c03-model","type":"llm","name":"plain-c03-model"}),
    );
    let (context, output) = busbar_providers::caps::get_model_token_limits("plain-c03-model");
    let entries = model_list(&f).await;
    let model = find_model(&entries, &id);
    assert_eq!(model["context_length"], context);
    assert_eq!(model["max_completion_tokens"], output);
}

// go: internal/handlers/chat/custom_model_limits_test.go::TestCustomModelPartialLimitFillsOnlyTheGap

#[tokio::test]
async fn custom_model_partial_limit_only_overrides_declared_dimension() {
    let f = fixture();
    let id = custom_model_fixture(
        &f,
        "half-declared-c03",
        json!({"providerAlias":"openai-compatible-chat-c03","id":"half-declared-c03","type":"llm","name":"half-declared-c03","contextWindow":512_000}),
    );
    let (_, output) = busbar_providers::caps::get_model_token_limits("half-declared-c03");
    let entries = model_list(&f).await;
    let model = find_model(&entries, &id);
    assert_eq!(model["context_length"], 512_000);
    assert_eq!(model["max_completion_tokens"], output);
}

// go: internal/handlers/chat/custom_model_limits_test.go::TestBuiltinModelTopLevelLimitsMatchCapabilities

#[tokio::test]
async fn builtin_model_top_level_limits_match_capabilities() {
    let f = fixture();
    f.insert_conn("claude", "conn-c03-claude", 1, r#"{"accessToken":"token"}"#);
    let entries = model_list(&f).await;
    let model = find_model(&entries, "cc/claude-opus-5-5");
    assert_eq!(model["capabilities"]["contextWindow"], 1_000_000);
    assert_eq!(model["capabilities"]["maxOutput"], 128_000);
    assert_eq!(model["context_length"], model["capabilities"]["contextWindow"]);
    assert_eq!(model["max_completion_tokens"], model["capabilities"]["maxOutput"]);
}

// go: internal/handlers/chat/credits_gate_test.go::TestComboLock400CreditsNeedStructuredCode
#[tokio::test]
async fn combo_400_credit_lock_requires_structured_code() {
    for (index, (name, status, body, expected_locked)) in [
        ("400 prose echo", 400, r#"{"error":{"message":"Unknown parameter: 'insufficient_quota'","type":"invalid_request_error"}}"#, false),
        ("400 structured code", 400, r#"{"error":{"code":"insufficient_quota","message":"You exceeded your current quota"}}"#, true),
        ("402 prose balance", 402, r#"{"error":{"message":"Your credit balance is too low to access the API"}}"#, true),
    ].into_iter().enumerate() {
        let upstream = spawn_mock(move |_, _| Reply::json(status, body)).await;
        let f = fixture();
        let connection_id = format!("pool-c03-credit-{index}");
        let model = format!("deepseek-chat-c03-credit-{index}");
        let sibling_model = format!("deepseek-reasoner-c03-credit-{index}");
        f.upstream_conn("deepseek", &connection_id, 1, &upstream.url);
        let member = format!("deepseek/{model}");
        let sibling = format!("deepseek/{sibling_model}");
        let combo = format!("pool-c03-credit-{index}");
        f.combo(&combo, &[&member, &sibling], "fallback");

        let _ = call(&f.app(), "/chat/completions", &chat(&combo)).await;
        let locked = f.repo.is_connection_model_locked(&connection_id, &model).expect("model lock");
        let cooldown = busbar_db::repo::connection_cooldown_until(&f.connection_data(&connection_id));
        assert_eq!(locked, expected_locked, "{name}");
        assert_eq!(cooldown.is_some(), expected_locked, "{name}");
        assert_eq!(upstream.hits(), if expected_locked { 1 } else { 2 }, "{name}");
    }
}


// go: internal/handlers/chat/credits_gate_test.go::TestComboLock400CreditsLeaveAccountCooldownUnset
#[tokio::test]
async fn a_400_credit_phrase_without_code_does_not_set_account_cooldown() {
    let upstream = spawn_mock(|_, _| {
        Reply::json(400, r#"{"error":{"message":"quota exceeded for this request"}}"#)
    }).await;
    let f = fixture();
    let connection_id = "pool-c03-credit-phrase";
    let model = "deepseek-chat-c03-credit-phrase";
    f.upstream_conn("deepseek", connection_id, 1, &upstream.url);
    let member = format!("deepseek/{model}");
    f.combo("pool-c03-credit-phrase", &[&member], "fallback");

    let _ = call(&f.app(), "/chat/completions", &chat("pool-c03-credit-phrase")).await;
    assert!(
        busbar_db::repo::connection_cooldown_until(&f.connection_data(connection_id)).is_none(),
        "rateLimitedUntil set for a 400 that only echoed request text"
    );
    assert!(
        !f.repo.is_connection_model_locked(connection_id, model).expect("model lock"),
        "request text must not lock account model"
    );
}


// go: internal/handlers/chat/fallback_test.go::TestTryForwardWithConnection_Success
#[tokio::test]
async fn try_forward_with_connection_success_reaches_upstream() {
    let upstream = spawn_mock(|_, _| Reply::ok("forwarded successfully")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "pool-c03-forward-success", 1, &upstream.url);

    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("deepseek/deepseek-chat"),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert!(body.contains("forwarded successfully"), "{body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/fallback_test.go::TestTryForwardWithConnection_NoAPIKey
#[tokio::test]
async fn try_forward_without_api_key_returns_unauthorized() {
    use busbar_chat::attempt::{AttemptRequest, ExecutorAttempt, ModelAttempt};
    let f = fixture();
    f.insert_conn("deepseek", "pool-c03-forward-no-key", 1, "{}");
    let attempt = ExecutorAttempt::new(
        f.repo.get_provider_connection_by_id("pool-c03-forward-no-key").expect("read connection").expect("connection"),
    );
    let error = ModelAttempt::attempt(&attempt, AttemptRequest {
        model: "deepseek-chat".into(),
        body: serde_json::json!({}),
        stream: false,
        client_format: busbar_core::ClientFormat::Chat,
    })
    .await
    .err()
    .expect("expected error when API key missing");
    match error {
        busbar_core::Error::Upstream { status, .. } => assert_eq!(status, 401),
        other => panic!("expected an upstream error, got {other:?}"),
    }
}

// go: internal/handlers/chat/extra_body_test.go::TestMergeExtraBody
#[tokio::test]
async fn merge_extra_body_matches_every_go_table_row() {
    let cases = [
        ("operator override", r#"{"model":"m","temperature":0.2}"#, r#"{"temperature":0.9,"top_k":3}"#, r#"{"model":"m","temperature":0.9,"top_k":3}"#),
        // The client's own `provider` steer is consumed by the gateway's provider-preference stage before
        // the merge (Go removes it too); what the row pins here is that the extras' legacy `provider` and
        // `plugins` never reach the wire.
        ("provider legacy", r#"{"model":"m","provider":{"sort":"price"}}"#, r#"{"provider":{"order":["b"]},"plugins":[{"id":"web"}],"top_k":1}"#, r#"{"model":"m","top_k":1}"#),
        ("reasoning replaced", r#"{"model":"m","reasoning":{"effort":"high","exclude":true}}"#, r#"{"reasoning":{"max_tokens":100}}"#, r#"{"model":"m","reasoning":{"max_tokens":100}}"#),
        ("invalid dropped", r#"{"model":"m"}"#, r#"{"temperature":"hot","top_k":2}"#, r#"{"model":"m","top_k":2}"#),
        ("reasoning conflict", r#"{"model":"m"}"#, r#"{"reasoning":{"max_tokens":9},"reasoning_effort":"low","top_k":2}"#, r#"{"model":"m","top_k":2}"#),
        ("arrays replaced", r#"{"model":"m","stop":["a","b"]}"#, r#"{"stop":["c"]}"#, r#"{"model":"m","stop":["c"]}"#),
        ("disallowed extra keys", r#"{"model":"m","stream":true}"#, r#"{"model":"evil","stream":false,"tools":[],"Temperature":1,"top_k":5}"#, r#"{"model":"m","stream":true,"top_k":5}"#),
        ("large integer", r#"{"model":"m","seed":12345678901234567}"#, r#"{"top_p":1}"#, r#"{"model":"m","seed":12345678901234567,"top_p":1}"#),
    ];
    for (name, body, extra, expected) in cases {
        let upstream = spawn_mock(|_, _| Reply::ok("merged")).await;
        let f = fixture();
        let connection_id = format!("pool-c03-merge-{}", upstream.url.rsplit(':').next().unwrap_or_default());
        f.upstream_conn("openrouter", &connection_id, 1, &upstream.url);
        f.exec(
            "INSERT INTO kv(scope,key,value) VALUES('customModels','openrouter|m|llm',?1)",
            vec![json!({"providerAlias":"openrouter","id":"m","type":"llm","name":"m","extraBody":serde_json::from_str::<Value>(extra).expect("extra body JSON")}).to_string()],
        );
        let mut request: Value = serde_json::from_str(body).expect("client request");
        request["model"] = json!("openrouter/m");
        request["messages"] = json!([{"role":"user","content":"hi"}]);
        let (status, _, response) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{name}: {response}");
        let mut expected: Value = serde_json::from_str(expected).expect("expected JSON");
        expected["model"] = json!("m");
        expected["messages"] = request["messages"].clone();
        assert_eq!(upstream.bodies.lock()[0], expected, "{name}");
    }
}

// go: internal/handlers/chat/extra_body_test.go::TestApplyCustomExtraBodyGate
#[tokio::test]
async fn custom_extra_body_gate_matches_all_go_rows() {
    let cases = [
        ("canonical", "openrouter", "vendor/m:free", Some(7)),
        ("alias", "or", "vendor/m:free", Some(7)),
        ("sibling", "openai", "vendor/m:free", None),
        ("missing", "openrouter", "vendor/other", None),
    ];
    for (name, provider, model, expected_top_k) in cases {
        let upstream = spawn_mock(|_, _| Reply::ok("gate")).await;
        let f = fixture();
        // The alias row dials the same OpenRouter account the canonical one does.
        let account = if provider == "or" { "openrouter" } else { provider };
        f.upstream_conn(account, "pool-c03-extra-gate", 1, &upstream.url);
        f.exec(
            "INSERT INTO kv(scope,key,value) VALUES('customModels','openrouter|vendor/m:free|llm',?1)",
            vec![json!({"providerAlias":"openrouter","id":"vendor/m:free","type":"llm","name":"m","extraBody":{"top_k":7}}).to_string()],
        );
        let request = json!({"model":format!("{provider}/{model}"),"messages":[{"role":"user","content":"hi"}]});
        let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status, axum::http::StatusCode::OK, "{name}: {body}");
        assert_eq!(upstream.hits(), 1, "{name}");
        let forwarded = upstream.bodies.lock()[0].clone();
        assert_eq!(forwarded.get("top_k").and_then(Value::as_i64), expected_top_k, "{name}");
        assert_eq!(forwarded["model"], model, "{name}");
    }
}

// go: internal/handlers/chat/custom_model_limits_test.go::TestCustomModelDeclaredLimitsSurviveNonBooleanCaps

#[tokio::test]
async fn custom_model_limits_survive_non_boolean_capability_members() {
    let f = fixture();
    let id = custom_model_fixture(
        &f,
        "mixed-caps-c03",
        json!({"providerAlias":"openai-compatible-chat-c03","id":"mixed-caps-c03","type":"llm","name":"mixed-caps-c03","caps":{"vision":true,"reasoning":true,"thinkingFormat":"effort"},"contextWindow":1_048_576,"maxOutput":65_536}),
    );
    let entries = model_list(&f).await;
    let model = find_model(&entries, &id);
    assert_eq!(model["context_length"], 1_048_576);
    assert_eq!(model["max_completion_tokens"], 65_536);
    assert_eq!(model["capabilities"]["contextWindow"], 1_048_576);
    assert_eq!(model["capabilities"]["maxOutput"], 65_536);
    assert_eq!(model["capabilities"]["vision"], true);
    assert_eq!(model["capabilities"]["reasoning"], true);
}

// go: internal/handlers/chat/custom_json_test.go::TestCustomJSON_NoAuthConnectionServesWithoutKey

#[tokio::test]
async fn custom_json_connection_without_auth_serves_request() {
    let upstream = spawn_mock(|_, _| Reply::json(200, r#"{"answer":"pong"}"#)).await;
    let f = fixture();
    let provider = "openai-compatible-custom-json-c03";
    let data = json!({
        "apiKey":"",
        "baseUrl":upstream.url,
        "allowPrivateNetworking":true,
        "providerSpecificData": {
            "apiType":"custom-json",
            "baseUrl":upstream.url,
            "prefix":"custom",
            "customJson":{"authType":"none","responsePath":"answer"}
        }
    });
    f.insert_conn(provider, "conn-c03-noauth", 1, &data.to_string());
    let (status, _, body) = common::call(
        &f.app(),
        "/chat/completions",
        &json!({"model":format!("{provider}/custom-model"),"messages":[{"role":"user","content":"ping"}]}),
    ).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert!(body.contains(r#""content":"pong""#), "{body}");
    assert_eq!(upstream.hits(), 1);
}

// go: internal/handlers/chat/expiry_first_test.go::TestComboExpiryFirst_DrivesWiringEndToEnd
#[tokio::test]
async fn expiry_first_combo_dispatches_the_soonest_reset_member_first() {
    let first_hit = std::sync::Arc::new(parking_lot::Mutex::new(String::new()));
    let (oa_hit, ds_hit) = (first_hit.clone(), first_hit.clone());
    let oa = spawn_mock(move |_, _| {
        let mut first = oa_hit.lock();
        if first.is_empty() {
            first.push_str("openai");
        }
        Reply::ok("from openai")
    }).await;
    let ds = spawn_mock(move |_, _| {
        let mut first = ds_hit.lock();
        if first.is_empty() {
            first.push_str("deepseek");
        }
        Reply::ok("from deepseek")
    }).await;
    let f = fixture();
    // Equal leftover; openai's weekly cap resets 8 days out, deepseek's 2 days.
    let oa_reset = common::iso_in(chrono::Duration::hours(192));
    let ds_reset = common::iso_in(chrono::Duration::hours(48));
    for (provider, id, priority, url, reset) in [
        ("openai", "c03-expiry-oa", 1, &oa.url, &oa_reset),
        ("deepseek", "c03-expiry-ds", 2, &ds.url, &ds_reset),
    ] {
        f.insert_conn(
            provider,
            id,
            priority,
            &json!({"apiKey":"sk-test","baseUrl":url,"allowPrivateNetworking":true,"quotas":{"weekly":{"remainingPercentage":50,"resetAt":reset}}}).to_string(),
        );
    }
    // openai is listed FIRST, but expiry-first must dispatch deepseek first.
    f.combo("c03-expiry-first", &["openai/gpt-4o", "deepseek/deepseek-chat"], "expiry-first");
    f.raw_settings(r#"{"comboStrategies":{"c03-expiry-first":{"strategy":"expiry-first"}}}"#);
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("c03-expiry-first")).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(*first_hit.lock(), "deepseek");
    assert!(body.contains("from deepseek"), "{body}");
}

// go: internal/handlers/chat/custom_json_test.go::TestCustomJSON_ComboResponseTimeoutDoesNotReplay
#[tokio::test]
async fn custom_json_combo_member_is_exempt_from_the_response_timeout() {
    for stream in [false, true] {
        let business = spawn_mock(|_, _| Reply::json(200, r#"{"answer":"business done"}"#).after(std::time::Duration::from_millis(300))).await;
        let next = spawn_mock(|_, _| Reply::ok("replayed")).await;
        let f = fixture();
        let provider = "openai-compatible-custom-json-c03-timeout";
        f.insert_conn(
            provider,
            "c03-timeout-biz",
            1,
            &json!({
                "apiKey":"key",
                "allowPrivateNetworking":true,
                "providerSpecificData": {
                    "apiType":"custom-json",
                    "baseUrl":format!("{}/run", business.url),
                    "prefix":"custom",
                    "customJson":{"responsePath":"answer"}
                }
            }).to_string(),
        );
        f.upstream_conn("openai", "c03-timeout-next", 2, &next.url);
        let member = format!("{provider}/custom-model");
        f.combo("c03-biz-combo", &[&member, "openai/gpt-4o"], "fallback");
        f.raw_settings(r#"{"comboStrategies":{"c03-biz-combo":{"strategy":"fallback","firstTokenTimeoutMs":50}}}"#);

        let mut request = chat("c03-biz-combo");
        request["messages"] = json!([{"role":"user","content":"pay invoice"}]);
        request["stream"] = json!(stream);
        let (status, _, body) = call(&f.app(), "/chat/completions", &request).await;
        assert_eq!(status, axum::http::StatusCode::OK, "stream={stream}: {body}");
        assert!(body.contains("business done"), "stream={stream}: {body}");
        assert_eq!((business.hits(), next.hits()), (1, 0), "stream={stream}: business and next-member calls");
    }
}

#[tokio::test]
async fn undecodable_client_bodies_are_refused_before_any_extra_body_merge() {
    let upstream = spawn_mock(|_, _| Reply::ok("never")).await;
    let f = fixture();
    f.upstream_conn("openrouter", "pool-c03-undecodable", 1, &upstream.url);
    for (name, bytes) in [
        ("not an object", b"[1]".to_vec()),
        ("invalid utf-8", [br#"{"model":"openrouter/vendor/m:free","x":""#.as_slice(), &[0xff], br#""}"#.as_slice()].concat()),
    ] {
        let response = f
            .app()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/chat/completions")
                    .header("content-type", "application/json")
                    .body(Body::from(bytes))
                    .expect("request"),
            )
            .await
            .expect("route");
        assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST, "{name}");
    }
    assert_eq!(upstream.hits(), 0);
}
