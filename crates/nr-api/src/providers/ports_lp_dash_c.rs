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
