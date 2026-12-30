use serde_json::{Value, json};

// go: internal/handlers/dashboard/qoder_catalog_display_test.go::TestFetchQoderCatalogModelsAdvertisesDisplayNames
#[test]
fn qoder_catalog_advertises_display_aliases_with_metadata() {
    let models = parse_qoder(r#"{"chat":[
        {"key":"qfmodel","enable":true,"display_name":"Qwen3.8-Flash","max_input_tokens":131072,"max_output_tokens":8192},
        {"key":"dmodel","enable":true,"display_name":"Deep Seek  V4  Pro"},
        {"key":"auto","enable":true,"display_name":"Auto"},
        {"key":"hidden","enable":false,"display_name":"Hidden Model"}
    ]}"#);
    let ids = models.iter().map(|model| model["id"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(ids, ["qfmodel", "dmodel", "auto", "hidden", "deep-seek-v4-pro", "hidden-model", "qwen3.8-flash"]);
    let friendly = models.iter().find(|model| model["id"] == "qwen3.8-flash").unwrap();
    assert_eq!(friendly["contextLength"], 131072);
    assert_eq!(friendly["maxOutputTokens"], 8192);
    assert_eq!(friendly["name"], "Qwen3.8-Flash");
}

// go: internal/handlers/dashboard/qoder_catalog_display_test.go::TestFetchQoderCatalogModelsNameCollisions
#[test]
fn qoder_catalog_names_never_shadow_keys_or_each_other() {
    let models = parse_qoder(r#"{"chat":[
        {"key":"qfmodel","enable":true,"display_name":"gfmodel"},
        {"key":"gfmodel","enable":true},
        {"key":"kmodel_latest","enable":true,"display_name":"Kimi K2"},
        {"key":"kmodel","enable":true,"display_name":"Kimi-K2"},
        {"key":"mmodel","enable":true,"display_name":"MiniMax M3!"}
    ]}"#);
    let ids = models.iter().map(|model| model["id"].as_str().unwrap()).collect::<Vec<_>>();
    assert_eq!(ids, ["qfmodel", "gfmodel", "kmodel_latest", "kmodel", "mmodel", "kimi-k2"]);
}

// go: internal/handlers/dashboard/qoder_catalog_display_test.go::TestFetchQoderCatalogModelsKeepsHiddenAndFreeFlag
#[test]
fn qoder_catalog_keeps_hidden_entries_and_free_flags() {
    let models = parse_qoder(r#"{"chat":[
        {"key":"qfmodel","enable":true,"display_name":"Qwen3.8-Flash","is_free":false},
        {"key":"dfmodel","enable":false,"display_name":"DeepSeek-Flash","is_free":true}
    ]}"#);
    let hidden = models.iter().find(|model| model["id"] == "dfmodel").unwrap();
    assert_eq!(hidden["hidden"], true);
    assert_eq!(hidden["isFree"], true);
    assert_eq!(models.iter().find(|model| model["id"] == "qfmodel").unwrap()["isFree"], false);
}

fn parse_qoder(raw: &str) -> Vec<Value> {
    let feed: super::models_list::QoderFeed = serde_json::from_str(raw).unwrap();
    super::models_list::qoder_models(feed.chat)
}

// go: internal/handlers/dashboard/workbuddy_catalog_test.go::TestParseWorkBuddyCatalog
#[test]
fn parse_workbuddy_catalog_shapes_array_and_map_rows() {
    let array = br#"{"data":{"models":[
        {"id":"glm-5.2","name":"GLM 5.2"},
        {"id":"hunyuan-image","name":"Image","tags":["text-to-image"]},
        {"id":"glm-5v-turbo","tags":["text-to-image","image-to-image"]}
    ]}}"#;
    assert_eq!(super::workbuddy_catalog::parse_catalog(array).unwrap(), [json!({"id":"glm-5.2","name":"GLM 5.2"})]);

    let keyed = br#"{"data":{"models":{
        "kimi-k2.7":{"displayName":"Kimi K2.7"},
        "hunyuan-image":{"displayName":"Image","tags":["text-to-image"]}
    }}}"#;
    assert_eq!(super::workbuddy_catalog::parse_catalog(keyed).unwrap(), [json!({"id":"kimi-k2.7","name":"Kimi K2.7"})]);

    let untagged = br#"{"data":{"models":[{"id":"mystery"}]}}"#;
    assert_eq!(super::workbuddy_catalog::parse_catalog(untagged).unwrap(), [json!({"id":"mystery","name":"mystery"})]);
    assert_eq!(super::workbuddy_catalog::parse_catalog(b"not json"), None);
}

#[test]
fn parse_workbuddy_v3_config_cli_models_with_metadata() {
    let response = br#"{"code":0,"data":{"models":[{"id":"hy4.1-flash","name":"Hy4.1 flash","maxInputTokens":960000,"maxOutputTokens":64000,"supportsImages":true},{"id":"image-only","tags":["text-to-image"]}],"agents":[{"name":"cli","models":["hy4.1-flash"]},{"name":"agent","models":["not-for-cli"]}]}}"#;
    assert_eq!(
        super::workbuddy_catalog::parse_catalog(response).unwrap(),
        [json!({"id":"hy4.1-flash","name":"Hy4.1 flash","contextLength":960000,"maxOutputTokens":64000,"capabilities":{"vision":true}})]
    );
}

#[tokio::test]
async fn workbuddy_refresh_fetches_cli_models_with_saved_oauth_identity() {
    use super::validate_probe::stub::with_probe_stub;
    use axum::{extract::{Path, State}, body::to_bytes, http::StatusCode};

    let guard = with_probe_stub(|_, _| {
        Ok((200, br#"{"code":0,"data":{"models":[{"id":"hy4.1-flash","name":"Hy4.1 Flash","maxInputTokens":960000,"maxOutputTokens":64000,"supportsImages":true}],"agents":[{"name":"cli","models":["hy4.1-flash"]}]}}"#.to_vec()))
    });
    let (_file, state) = super::tests::test_state();
    let data = json!({"accessToken":"access-token","providerSpecificData":{"userId":"workbuddy-user"}});
    state.repo.create_provider_connection("wb-refresh", "workbuddy", "oauth", "WorkBuddy", None, data.as_object().unwrap()).unwrap();

    let response = super::models_list::write_connection_models(State(state), Path("wb-refresh".into())).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["models"][0]["id"], "hy4.1-flash");
    assert_eq!(body["models"][0]["contextLength"], 960000);
    assert_eq!(body["models"][0]["maxOutputTokens"], 64000);
    let calls = guard.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].url, "https://www.workbuddy.ai/v3/config");
    assert_eq!(calls[0].header("authorization"), "Bearer access-token");
    assert_eq!(calls[0].header("x-user-id"), "workbuddy-user");
    assert_eq!(calls[0].header("user-agent"), "WorkBuddy/5.5.6");
    assert_eq!(calls[0].header("x-domain"), "www.workbuddy.ai");
    assert_eq!(calls[0].header("x-product"), "SaaS");
    assert_eq!(calls[0].header("x-ide-type"), "WorkBuddy");
    assert_eq!(calls[0].header("x-ide-name"), "WorkBuddy");
    assert_eq!(calls[0].header("x-ide-version"), "5.5.6");
    assert_eq!(calls[0].header("x-requested-with"), "XMLHttpRequest");
    assert!(!calls[0].headers.contains_key("cookie"));
}
