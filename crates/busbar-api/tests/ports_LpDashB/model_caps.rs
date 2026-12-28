use axum::http::StatusCode;
use busbar_db::repo::Obj;
use serde_json::{Value, json};

use crate::support::state;

async fn fetch_caps(state: &busbar_api::ApiState, provider: &str) -> (StatusCode, Value) {
    let response = crate::support::call(state, "GET", &format!("/api/models/caps?provider={provider}"), None).await;
    (response.status, response.json())
}

fn nara_node(state: &busbar_api::ApiState) {
    let mut data = Obj::new();
    data.insert("prefix".into(), json!("nara"));
    data.insert("apiType".into(), json!("openai-compatible"));
    state.repo.create_provider_node("node-nara", Some("openai-compatible"), Some("Nara AI"), &data).unwrap();
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_ProviderFreeFlag
#[tokio::test]
async fn custom_qoder_free_flag_reaches_caps_route() {
    let (_file, state) = state();
    state.repo.set_kv("customModels", "qoder|hungerg|llm", r#"{"providerAlias":"qoder","id":"hungerg","type":"llm","caps":{"free":true}}"#).unwrap();
    let (status, body) = fetch_caps(&state, "qoder").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["caps"]["hungerg"]["free"], true);
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_CommandCode
#[tokio::test]
async fn commandcode_caps_match_dashboard_detail_contract() {
    let (_file, state) = state();
    let (status, body) = fetch_caps(&state, "commandcode").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["caps"].as_object().unwrap().len(), 24);
    for (model, vision) in [("deepseek/deepseek-v4-pro", false), ("moonshotai/Kimi-K2.7-Code", true), ("nvidia/nemotron-3-ultra-550b-a55b", false)] {
        let caps = &body["caps"][model];
        assert!(!caps.is_null(), "missing {model}: {body}");
        assert_eq!(caps["vision"], vision, "{model}");
        assert_eq!(caps["reasoning"], true, "{model}");
        assert_eq!(caps["contextWindow"], 1_000_000, "{model}");
        assert_eq!(caps["maxOutput"], 200_000, "{model}");
        assert_eq!(caps["thinkingLevels"], json!(["none", "low", "medium", "high", "xhigh", "max"]), "{model}");
    }
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_AliasResolution
#[tokio::test]
async fn commandcode_alias_resolves_same_caps() {
    let (_file, state) = state();
    let (id_status, by_id) = fetch_caps(&state, "commandcode").await;
    let (alias_status, by_alias) = fetch_caps(&state, "cmc").await;
    assert_eq!(id_status, StatusCode::OK, "{by_id}");
    assert_eq!(alias_status, StatusCode::OK, "{by_alias}");
    assert_eq!(by_alias["caps"].as_object().unwrap().len(), by_id["caps"].as_object().unwrap().len());
    for (model, caps) in by_id["caps"].as_object().unwrap() {
        assert_eq!(by_alias["caps"][model]["thinkingLevels"], caps["thinkingLevels"], "{model}");
    }
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_BadRequest
#[tokio::test]
async fn caps_reject_missing_and_unknown_provider() {
    let (_file, state) = state();
    let response = crate::support::call(&state, "GET", "/api/models/caps", None).await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    let response = crate::support::call(&state, "GET", "/api/models/caps?provider=does-not-exist", None).await;
    assert_eq!(response.status, StatusCode::NOT_FOUND);
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_CompatibleNode
#[tokio::test]
async fn caps_for_compatible_node_accepts_empty_catalog() {
    let (_file, state) = state();
    let (status, body) = fetch_caps(&state, "openai-compatible-chat-2eb28394-dbf3-4c93-8477-2690aeea7041").await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_CustomModelsOnNode
#[tokio::test]
async fn custom_node_caps_include_chat_models_and_exclude_media_models() {
    let (_file, state) = state();
    nara_node(&state);
    state.repo.set_kv("customModels", "node-nara|declared-model|llm", r#"{"providerAlias":"node-nara","id":"declared-model","type":"llm","name":"declared-model","caps":{"vision":true},"contextWindow":256000,"maxOutput":16000}"#).unwrap();
    state.repo.set_kv("customModels", "node-nara|a-drawing|llm", r#"{"providerAlias":"node-nara","id":"a-drawing","type":"image","name":"a-drawing"}"#).unwrap();
    let (status, body) = fetch_caps(&state, "nara").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["caps"]["declared-model"]["vision"], true);
    assert_eq!(body["caps"]["declared-model"]["contextWindow"], 256000);
    assert_eq!(body["caps"]["declared-model"]["maxOutput"], 16000);
    assert!(body["caps"].get("a-drawing").is_none());
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_FreeTier
#[tokio::test]
async fn free_tier_catalog_caps_match_free_suffix_and_price_cases() {
    let (_file, state) = state();
    let (status, body) = fetch_caps(&state, "opencode-zen").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (model, expected) in [("mimo-v2.6-flash-free", true), ("nemotron-3-ultra-free", true), ("deepseek-v4-flash-free", true), ("big-pickle", true), ("gpt-5.5", false), ("kimi-k3", false), ("claude-opus-5", false)] {
        assert_eq!(body["caps"][model]["free"], expected, "{model}");
    }
}

// go: internal/handlers/dashboard/model_caps_test.go::TestIsModelFree_ThinkingSuffix
#[tokio::test]
async fn free_model_caps_ignore_thinking_suffix() {
    let (_file, _state) = state();
    for (provider, model, expected) in [("opencode-zen", "nemotron-3-ultra-free(high)", true), ("opencode", "deepseek-v4-flash-free(medium)", true), ("opencode-zen", "gpt-5.5(high)", false)] {
        assert_eq!(busbar_providers::models::is_free_tier_model(model.split('(').next().unwrap()), expected, "{provider}/{model}");
    }
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_CustomModelMergeAndStaticPrecedence
#[tokio::test]
async fn custom_free_models_appear_without_clobbering_static_catalog() {
    let (_file, state) = state();
    state.repo.set_kv("customModels", "opencode-zen|custom-flash-free|llm", r#"{"providerAlias":"opencode-zen","id":"custom-flash-free","type":"llm","name":"custom-flash-free"}"#).unwrap();
    state.repo.set_kv("customModels", "opencode-zen|mimo-v2.6-flash-free|llm", r#"{"providerAlias":"opencode-zen","id":"mimo-v2.6-flash-free","type":"llm","name":"overridden-name"}"#).unwrap();
    let (status, body) = fetch_caps(&state, "opencode-zen").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["caps"]["custom-flash-free"]["free"], true);
    assert_eq!(body["caps"]["mimo-v2.6-flash-free"]["free"], true);
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_ConsecutiveCallsStaticPrecedence
#[tokio::test]
async fn caps_calls_keep_static_precedence_after_custom_caps_publish() {
    let (_file, state) = state();
    state.repo.set_kv("customModels", "opencode-zen|mimo-v2.6-flash-free|llm", r#"{"providerAlias":"opencode-zen","id":"mimo-v2.6-flash-free","type":"llm","name":"overridden-name","contextWindow":2000000}"#).unwrap();
    state.repo.set_kv("customModels", "opencode-zen|deepseek-v4.1-flash-free|llm", r#"{"providerAlias":"opencode-zen","id":"deepseek-v4.1-flash-free","type":"llm","name":"deepseek-v4.1-flash-free"}"#).unwrap();
    for turn in 0..2 {
        let (status, body) = fetch_caps(&state, "opencode-zen").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body["caps"]["mimo-v2.6-flash-free"].is_null(), "call {turn}: mimo-v2.6-flash-free missing from caps");
        assert_ne!(body["caps"]["mimo-v2.6-flash-free"]["contextWindow"], 2000000, "call {turn}");
        assert_eq!(body["caps"]["deepseek-v4.1-flash-free"]["free"], true, "call {turn}");
    }
}

// go: internal/handlers/dashboard/model_caps_test.go::TestHandleGetModelCaps_Jailbreak
#[tokio::test]
async fn caps_report_declared_and_inferred_jailbreak_without_false_positives() {
    let (_file, state) = state();
    nara_node(&state);
    for name in ["jailbreak", "uncensored", "unrestricted"] {
        let id = format!("marked-{name}");
        let key = format!("node-nara|{id}|llm");
        let value = json!({"providerAlias":"node-nara","id":id,"type":"llm","name":"marked","caps":{name:true}});
        state.repo.set_kv("customModels", &key, &value.to_string()).unwrap();
    }
    for (id, caps) in [("perfectly-polite", json!({})), ("llama-3-uncensored-70b", json!({}))] {
        let key = format!("node-nara|{id}|llm");
        let value = json!({"providerAlias":"node-nara","id":id,"type":"llm","name":id,"caps":caps});
        state.repo.set_kv("customModels", &key, &value.to_string()).unwrap();
    }
    let (status, body) = fetch_caps(&state, "nara").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for name in ["jailbreak", "uncensored", "unrestricted"] {
        assert_eq!(body["caps"][format!("marked-{name}")]["jailbreak"], true);
    }
    assert_eq!(body["caps"]["llama-3-uncensored-70b"]["jailbreak"], true);
    assert_eq!(body["caps"]["perfectly-polite"]["jailbreak"], false);
}

// go: internal/handlers/dashboard/model_caps_declared_test.go::TestHandleGetModelCaps_DeclaredCapsRefineCollidingID
#[tokio::test]
async fn declared_caps_refine_colliding_catalog_entry() {
    let (_file, state) = state();
    state.repo.set_kv("customModels", "openai|gpt-4o|llm", r#"{"providerAlias":"openai","id":"gpt-4o","type":"llm","caps":{"reasoning":true,"search":true}}"#).unwrap();
    let (status, body) = fetch_caps(&state, "openai").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["caps"]["gpt-4o"]["reasoning"], true);
    assert_eq!(body["caps"]["gpt-4o"]["vision"], true);
}
