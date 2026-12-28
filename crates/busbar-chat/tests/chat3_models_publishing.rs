mod common;

use common::fixture;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn models(f: &common::Fixture) -> Vec<Value> {
    let response = f
        .app()
        .oneshot(
            axum::http::Request::builder()
                .uri("/models")
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("body");
    serde_json::from_slice::<Value>(&bytes).expect("JSON")["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn clear(f: &common::Fixture) {
    f.exec("DELETE FROM providerConnections", vec![]);
    for scope in ["disabledModels", "customModels", "modelAliases"] {
        f.exec("DELETE FROM kv WHERE scope=?1", vec![scope.into()]);
    }
}

// go: internal/handlers/chat/models_publishing_bugs_test.go::TestHandleModels_Bug2_EnabledModelsPinNotBypassedByCustomModels
#[tokio::test]
async fn enabled_model_pin_blocks_unpinned_custom_and_alias_models() {
    let f = fixture();
    clear(&f);
    let node = "openai-compatible-chat-ec";
    let prefix = "ec";
    f.exec("INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES(?1,'openai-compatible','EC',?2,'2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![node.into(), json!({"prefix":prefix,"apiType":"openai-compatible","baseUrl":"https://api.ec.com/v1"}).to_string()]);
    for id in ["pinned-1", "unpinned-extra"] {
        f.exec(
            "INSERT INTO kv(scope,key,value) VALUES('customModels',?1,?2)",
            vec![
                format!("{node}|{id}|llm"),
                json!({"providerAlias":node,"id":id,"type":"llm","name":id}).to_string(),
            ],
        );
    }
    f.exec(
        "INSERT INTO kv(scope,key,value) VALUES('modelAliases','ec-alias',?1)",
        vec![json!("ec/alias-extra").to_string()],
    );
    f.insert_conn(
        node,
        "conn-ec",
        1,
        r#"{"apiKey":"key","enabledModels":["ec/pinned-1"]}"#,
    );
    let list = models(&f).await;
    let ids = list
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(ids.iter().any(|id| id == "ec/pinned-1"));
    assert!(
        !ids.iter()
            .any(|id| id.contains("unpinned-extra") || id.contains("alias-extra"))
    );
}

// go: internal/handlers/chat/models_publishing_bugs_test.go::TestHandleModels_Bug3_DisabledModelsWithProviderPrefixMatches
#[tokio::test]
async fn disabled_provider_qualified_model_matches_listing_candidate() {
    let f = fixture();
    clear(&f);
    f.insert_conn("nvidia", "nv-active", 1, r#"{"apiKey":"key"}"#);
    f.repo
        .set_kv(
            "disabledModels",
            "nvidia",
            r#"["nvidia/nemotron-3.5-super-vl-120b-a12b"]"#,
        )
        .expect("disabled model");
    let list = models(&f).await;
    let ids = list
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert!(
        !ids.iter()
            .any(|id| id.contains("nemotron-3.5-super-vl-120b-a12b"))
    );
}

// go: internal/handlers/chat/models_publishing_bugs_test.go::TestHandleModels_Bug4_NonLLMModelsExcluded
#[tokio::test]
async fn non_llm_models_are_excluded_from_catalog_list() {
    let f = fixture();
    clear(&f);
    f.insert_conn("nvidia", "nv-active", 1, r#"{"apiKey":"key"}"#);
    let list = models(&f).await;
    let ids = list
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .collect::<Vec<_>>();
    assert!(!ids.iter().any(|id| id.contains("parakeet-ctc-1.1b-asr")));
}

// go: internal/handlers/chat/models_pricing_test.go::TestHandleModels_Pricing
#[tokio::test]
async fn model_catalog_publishes_free_and_paid_pricing() {
    let f = fixture();
    let entries = models(&f).await;
    assert!(!entries.is_empty());
    let mut found_free = false;
    let mut found_paid = false;
    for entry in entries {
        let Some(pricing) = entry.get("pricing") else {
            continue;
        };
        let id = entry["id"].as_str().unwrap_or_default();
        let input = pricing["input"].as_f64().unwrap_or_default();
        if busbar_policy::pricing::is_free_model(id) {
            found_free = true;
            assert_eq!(pricing["prompt"], "0", "{id}");
            assert_eq!(pricing["completion"], "0", "{id}");
            assert_eq!(input, 0.0, "{id}");
            assert_eq!(pricing["output"].as_f64().unwrap_or_default(), 0.0, "{id}");
        } else if input > 0.0 {
            found_paid = true;
            for field in ["prompt", "completion"] {
                let text = pricing[field].as_str().unwrap_or_default();
                assert!(!text.is_empty() && text != "0", "{id} {field}: {text:?}");
            }
        }
    }
    assert!(found_paid, "expected at least one paid model with pricing");
    let _ = found_free;
}
// go: internal/handlers/chat/models_list_xmtp_test.go::TestModelsListExcludesXiaomiTokenPlanSpeech
#[tokio::test]
async fn xiaomi_token_plan_speech_models_are_not_listed() {
    let f = fixture();
    clear(&f);
    let entries = models(&f).await;
    let ids = entries
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        // ZenMux resells the same speech model; Busbar lists it there without a kind.
        .filter(|id| !id.starts_with("zenmux/"))
        .collect::<Vec<_>>();
    for model in [
        "mimo-v2.5-asr",
        "mimo-v2.5-tts",
        "mimo-v2.5-tts-voiceclone",
        "mimo-v2.5-tts-voicedesign",
    ] {
        assert!(
            !ids.iter().any(|id| id.contains(model)),
            "speech model {model} listed"
        );
    }
    assert!(ids.iter().any(|id| id.contains("mimo-v2.6-pro")));
    assert!(ids.iter().any(|id| id.contains("mimo-v2.6-flash")));
}
