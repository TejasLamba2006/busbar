mod common;

use common::{Fixture, fixture};
use serde_json::{Value, json};
use tower::ServiceExt;

async fn models(f: &Fixture, query: &str) -> Vec<Value> {
    let app = f.app();
    let response = app
        .oneshot(
            axum::http::Request::builder()
                .uri(format!("/models{query}"))
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("models body");
    serde_json::from_slice::<Value>(&bytes).expect("models JSON")["data"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn ids(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|entry| entry["id"].as_str().map(str::to_owned))
        .collect()
}

fn add_custom(f: &Fixture, alias: &str, id: &str, kind: &str) {
    f.exec(
        "INSERT INTO kv(scope,key,value) VALUES('customModels',?1,?2)",
        vec![
            format!("{alias}|{id}|{kind}"),
            json!({"providerAlias":alias,"id":id,"type":kind,"name":id}).to_string(),
        ],
    );
}

fn add_codex(f: &Fixture, id: &str, active: bool, extra: Value) {
    f.exec(
        "INSERT INTO providerConnections(id,provider,authType,name,priority,isActive,data,createdAt,updatedAt) VALUES(?1,'codex','oauth','Codex',1,?2,?3,'2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')",
        vec![
            id.to_owned(),
            i64::from(active).to_string(),
            json!({"prefix":"cx","apiKey":"test", "providerSpecificData":extra}).to_string(),
        ],
    );
}

fn clear_connections_and_customs(f: &Fixture) {
    f.exec("DELETE FROM providerConnections", vec![]);
    f.exec("DELETE FROM kv WHERE scope='customModels'", vec![]);
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_CustomOnlyWhenConnected
#[tokio::test]
async fn custom_models_list_only_for_connected_provider() {
    let f = fixture();
    clear_connections_and_customs(&f);
    add_codex(&f, "codex-on", true, json!({}));
    add_custom(&f, "cx", "my-custom", "llm");
    add_custom(&f, "nvidia", "ghost-model", "llm");
    let ids = ids(&models(&f, "").await);
    assert!(ids.iter().any(|id| id == "cx/my-custom"));
    assert!(
        !ids.iter()
            .any(|id| id.starts_with("nvidia/") || id.starts_with("nv/"))
    );
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_CustomHiddenWhenProviderInactive
#[tokio::test]
async fn custom_model_hidden_when_only_provider_connection_inactive() {
    let f = fixture();
    clear_connections_and_customs(&f);
    add_codex(&f, "codex-off", false, json!({}));
    add_custom(&f, "cx", "inactive-custom", "llm");
    assert!(
        !ids(&models(&f, "").await)
            .iter()
            .any(|id| id.starts_with("cx/"))
    );
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_DisabledCustomExcluded
#[tokio::test]
async fn disabled_custom_model_is_not_published() {
    let f = fixture();
    clear_connections_and_customs(&f);
    add_codex(&f, "codex-on", true, json!({}));
    add_custom(&f, "cx", "disabled-custom", "llm");
    f.repo
        .set_kv("disabledModels", "cx", r#"["disabled-custom"]"#)
        .expect("disabled model");
    assert!(!ids(&models(&f, "").await).iter().any(|id| id == "cx/disabled-custom"));
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_DisabledBuiltinExcluded
#[tokio::test]
async fn disabled_builtin_uses_exact_model_membership() {
    let f = fixture();
    clear_connections_and_customs(&f);
    add_codex(&f, "codex-on", true, json!({}));
    f.repo
        .set_kv("disabledModels", "cx", r#"["gpt-6-astra"]"#)
        .expect("disabled model");
    let ids = ids(&models(&f, "").await);
    assert!(!ids.iter().any(|id| id == "cx/gpt-6-astra"));
    assert!(ids.iter().any(|id| id == "cx/gpt-6-astra[1m]"));
    assert!(ids.iter().any(|id| id == "cx/gpt-5.6-sol"));
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_ActiveRowWinsOverInactiveDuplicate
#[tokio::test]
async fn active_duplicate_keeps_provider_models_visible() {
    let f = fixture();
    clear_connections_and_customs(&f);
    add_codex(&f, "codex-on", true, json!({}));
    add_codex(&f, "codex-off", false, json!({}));
    add_custom(&f, "cx", "custom-on", "llm");
    assert!(ids(&models(&f, "").await).iter().any(|id| id == "cx/custom-on"));
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_AllRowsInactiveHidesProvider
#[tokio::test]
async fn provider_with_only_inactive_rows_is_hidden() {
    let f = fixture();
    clear_connections_and_customs(&f);
    add_codex(&f, "codex-off1", false, json!({}));
    add_codex(&f, "codex-off2", false, json!({}));
    add_custom(&f, "cx", "custom-off", "llm");
    assert!(
        !ids(&models(&f, "").await)
            .iter()
            .any(|id| id.starts_with("cx/"))
    );
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_EnabledModelsOverrideCatalog
#[tokio::test]
async fn enabled_models_replace_static_catalog() {
    let f = fixture();
    clear_connections_and_customs(&f);
    add_codex(
        &f,
        "codex-enabled",
        true,
        json!({"enabledModels":["gpt-6-astra"]}),
    );
    let ids = ids(&models(&f, "").await);
    assert!(ids.iter().any(|id| id == "cx/gpt-6-astra"));
    assert!(!ids.iter().any(|id| id == "cx/gpt-5.6-sol"));
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_AliasTargetMergedIntoProvider
#[tokio::test]
async fn alias_target_is_published_under_provider() {
    let f = fixture();
    clear_connections_and_customs(&f);
    f.insert_conn("claude", "claude-on", 1, r#"{"apiKey":"key"}"#);
    f.exec(
        "INSERT INTO kv(scope,key,value) VALUES('modelAliases','my-claude',?1)",
        vec![json!("cc/my-claude-alias").to_string()],
    );
    let ids = ids(&models(&f, "").await);
    assert!(ids.iter().any(|id| id == "cc/my-claude-alias"));
    assert!(!ids.iter().any(|id| id == "my-claude"));
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_ComboOwnedByCombo
#[tokio::test]
async fn combos_precede_provider_models_and_are_combo_owned() {
    let f = fixture();
    f.combo(
        "available",
        &["deepseek/deepseek-chat", "groq/llama-3-70b"],
        "fallback",
    );
    let entries = models(&f, "").await;
    let combo = entries
        .iter()
        .position(|entry| entry["id"] == "available")
        .expect("combo listed");
    let first_provider = entries
        .iter()
        .position(|entry| entry["owned_by"] != "combo");
    assert_eq!(entries[combo]["owned_by"], "combo");
    assert!(first_provider.is_none_or(|provider| combo < provider));
    assert!(entries[combo].get("capabilities").is_some());
}

// go: internal/handlers/chat/models_available_test.go::TestHandleModels_MediaKindModelsExcluded
#[tokio::test]
async fn media_kind_catalog_models_are_excluded() {
    let f = fixture();
    clear_connections_and_customs(&f);
    f.insert_conn("nvidia", "nvidia-on", 1, r#"{"apiKey":"nvapi-test"}"#);
    let ids = ids(&models(&f, "").await);
    for media in ["fastpitch", "tacotron2", "nvclip"] {
        assert!(
            !ids.iter().any(|id| id.contains(media)),
            "media model {media} listed"
        );
    }
    assert!(ids.iter().any(|id| id == "nvidia/minimaxai/minimax-m3"));
}

// go: internal/handlers/chat/models_list_scope_test.go::TestModelsListModeFromQuery
#[test]
fn model_list_mode_query_flags_match_go() {
    use busbar_chat::model_list::ModelListMode;
    for (query, expected) in [
        ("", ModelListMode::All),
        ("?connected=1", ModelListMode::Connected),
        ("?connected=true", ModelListMode::Connected),
        ("?connected=yes", ModelListMode::Connected),
        ("?connected=0", ModelListMode::All),
        ("?all=1", ModelListMode::Catalog),
        ("?all=yes", ModelListMode::Catalog),
        ("?connected=0&all=1", ModelListMode::Catalog),
    ] {
        assert!(
            std::mem::discriminant(&ModelListMode::from_query(&format!("/models{query}")))
                == std::mem::discriminant(&expected),
            "query {query}"
        );
    }
}

// go: internal/handlers/chat/models_list_scope_test.go::TestHandleModels_DefaultModePreservesUpstreamCatalog
#[tokio::test]
async fn default_mode_preserves_static_catalog_on_fresh_install() {
    let f = fixture();
    let entries = models(&f, "").await;
    assert!(!entries.is_empty());
    assert!(ids(&entries).iter().any(|id| id.starts_with("kr/")));
}

// go: internal/handlers/chat/models_list_scope_test.go::TestHandleModels_ConnectedModeFreshInstall
#[tokio::test]
async fn connected_mode_fresh_install_lists_only_noauth_models() {
    let f = fixture();
    let all = models(&f, "").await;
    let connected = models(&f, "?connected=1").await;
    assert!(!connected.is_empty());
    assert!(connected.len() < all.len());
    for entry in &connected {
        let Some(id) = entry["id"].as_str() else {
            continue;
        };
        let prefix = id.split('/').next().unwrap_or(id);
        assert!(
            busbar_providers::registry::get(busbar_providers::registry::resolve_alias(prefix))
                .is_some_and(|cfg| cfg.no_auth),
            "non-noauth model {id}"
        );
    }
    assert!(ids(&connected).iter().any(|id| id.starts_with("oc/")));
}

// go: internal/handlers/chat/models_list_scope_test.go::TestHandleModels_ConnectedModeIncludesActiveConnections
#[tokio::test]
async fn connected_mode_lists_connected_models_without_leaking_other_providers() {
    let f = fixture();
    f.insert_conn("kiro", "kiro-active", 1, r#"{"apiKey":"token"}"#);
    let entries = models(&f, "?connected=1").await;
    let ids = ids(&entries);
    assert!(ids.iter().any(|id| id.starts_with("kr/")));
    assert!(
        !ids.iter()
            .any(|id| id.starts_with("nvidia/") || id.starts_with("nv/"))
    );
}

// go: internal/handlers/chat/models_list_scope_test.go::TestHandleModels_ConnectedModeExcludesInactiveConnections
#[tokio::test]
async fn connected_mode_excludes_inactive_connection_models() {
    let f = fixture();
    f.exec("INSERT INTO providerConnections(id,provider,authType,name,priority,isActive,data,createdAt,updatedAt) VALUES('kiro-off','kiro','oauth','Kiro',1,0,'{\"apiKey\":\"token\"}','2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![]);
    let entries = models(&f, "?connected=1").await;
    assert!(!ids(&entries).iter().any(|id| id.starts_with("kr/")));
    assert!(
        entries
            .iter()
            .any(|entry| entry["id"].as_str().is_some_and(|id| id.starts_with("oc/")))
    );
}

// go: internal/handlers/chat/models_list_scope_test.go::TestHandleModels_ConnectedModeKeepsNoAuthAlongsideConnections
#[tokio::test]
async fn connected_mode_keeps_noauth_catalog_with_connections() {
    let f = fixture();
    f.insert_conn("kiro", "kiro-active", 1, r#"{"apiKey":"token"}"#);
    let ids = ids(&models(&f, "?connected=1").await);
    assert!(ids.iter().any(|id| id.starts_with("kr/")));
    assert!(ids.iter().any(|id| id.starts_with("oc/")));
}

// go: internal/handlers/chat/models_list_scope_test.go::TestHandleModels_ConnectedModeConnectionOwnsItsCatalog
#[tokio::test]
async fn connected_catalog_is_limited_to_connection_enabled_models() {
    let f = fixture();
    f.insert_conn(
        "codex",
        "codex-pinned",
        1,
        r#"{"apiKey":"token","providerSpecificData":{"enabledModels":["gpt-6-astra"]}}"#,
    );
    let ids = ids(&models(&f, "?connected=1").await);
    assert!(ids.iter().any(|id| id == "cx/gpt-6-astra"));
    assert!(!ids.iter().any(|id| id == "cx/gpt-5.6-sol"));
}

// go: internal/handlers/chat/models_list_scope_test.go::TestHandleModels_AllModeForcesCatalogWithConnections
#[tokio::test]
async fn all_mode_forces_catalog_even_with_connections() {
    let f = fixture();
    f.insert_conn("kiro", "kiro-active", 1, r#"{"apiKey":"token"}"#);
    let default = models(&f, "").await;
    let all = models(&f, "?all=1").await;
    assert!(
        ids(&all)
            .iter()
            .any(|id| id.starts_with("nvidia/") || id.starts_with("nv/"))
    );
    assert!(all.len() > default.len());
}

// go: internal/handlers/chat/models_list_scope_test.go::TestHandleModels_ConnectedModeKeepsConnectedCustomModels
#[tokio::test]
async fn connected_mode_keeps_custom_models_for_connected_provider() {
    let f = fixture();
    clear_connections_and_customs(&f);
    add_codex(&f, "codex-active", true, json!({}));
    add_custom(&f, "cx", "custom-connected", "llm");
    add_custom(&f, "nvidia", "custom-orphan", "llm");
    let ids = ids(&models(&f, "?connected=1").await);
    assert!(ids.iter().any(|id| id == "cx/custom-connected"));
    assert!(!ids.iter().any(|id| id == "nv/custom-orphan" || id == "nvidia/custom-orphan"));
}

// go: internal/handlers/chat/models_list_scope_test.go::TestHandleModels_DisabledModelsStillWin
#[tokio::test]
async fn disabled_models_are_filtered_in_each_listing_mode() {
    let f = fixture();
    clear_connections_and_customs(&f);
    add_codex(&f, "codex-active", true, json!({}));
    f.repo
        .set_kv("disabledModels", "cx", r#"["gpt-6-astra"]"#)
        .expect("disabled model");
    for query in ["", "?connected=1", "?all=1"] {
        assert!(!ids(&models(&f, query).await).iter().any(|id| id == "cx/gpt-6-astra"), "query {query}");
    }
}

// go: internal/handlers/chat/models_list_combo_disabled_test.go::TestHandleModels_DisabledCombo
#[tokio::test]
async fn disabled_combo_is_not_published() {
    let f = fixture();
    f.combo("combo-keep", &["ds/deepseek-chat"], "llm");
    f.combo("combo-hide", &["ds/deepseek-reasoner"], "llm");
    f.repo
        .set_kv("disabledModels", "combos", r#"["combo-hide"]"#)
        .expect("disabled combos");
    let ids = ids(&models(&f, "").await);
    assert!(ids.iter().any(|id| id == "combo-keep"));
    assert!(!ids.iter().any(|id| id == "combo-hide"));
}

// go: internal/handlers/chat/models_list_compatible_disabled_test.go::TestHandleModels_CompatibleNodeDisabledModels
#[tokio::test]
async fn compatible_node_disabled_by_node_id() {
    compatible_node_disabled("openai-compatible-chat-vsllm", "vsllm", true).await;
}

// go: internal/handlers/chat/models_list_compatible_disabled_test.go::TestHandleModels_CompatibleNodeDisabledByPrefix
#[tokio::test]
async fn compatible_node_disabled_by_prefix() {
    compatible_node_disabled("openai-compatible-chat-nara", "nara", false).await;
}

async fn compatible_node_disabled(node: &str, prefix: &str, disabled_by_node: bool) {
    let f = fixture();
    f.exec("DELETE FROM providerConnections", vec![]);
    for scope in ["disabledModels", "customModels"] {
        f.exec("DELETE FROM kv WHERE scope=?1", vec![scope.into()]);
    }
    f.exec("INSERT INTO providerNodes(id,type,name,data,createdAt,updatedAt) VALUES(?1,'openai-compatible','Node',?2,'2026-07-18T00:00:00Z','2026-07-18T00:00:00Z')", vec![node.into(), json!({"prefix":prefix,"apiType":"openai-compatible","baseUrl":"https://example.com/v1"}).to_string()]);
    for id in ["keep-me", "hide-me"] {
        f.exec(
            "INSERT INTO kv(scope,key,value) VALUES('customModels',?1,?2)",
            vec![
                format!("{node}|{id}|llm"),
                json!({"providerAlias":node,"id":id,"type":"llm","name":id}).to_string(),
            ],
        );
    }
    let key = if disabled_by_node { node } else { prefix };
    f.repo
        .set_kv("disabledModels", key, r#"["hide-me"]"#)
        .expect("disabled model");
    f.insert_conn(
        node,
        "compatible-conn",
        1,
        &json!({"apiKey":"key","prefix":prefix}).to_string(),
    );
    let entries = models(&f, "").await;
    let keep_id = format!("{prefix}/keep-me");
    let hidden_id = format!("{prefix}/hide-me");
    let internal_id = format!("{node}/keep-me");
    assert!(entries.iter().any(|entry| entry["id"] == keep_id));
    assert!(!entries.iter().any(|entry| entry["id"] == hidden_id));
    assert!(!entries.iter().any(|entry| entry["id"] == internal_id));
}

// go: internal/handlers/chat/models_perf_test.go::TestHandleModels_DataModelsIdentical
#[tokio::test]
async fn model_response_data_and_models_are_identical() {
    let f = fixture();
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
    let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).expect("models JSON");
    assert!(!value["data"].as_array().expect("data").is_empty());
    assert_eq!(value["data"], value["models"]);
}

// go: internal/handlers/chat/models_perf_test.go::TestHandleModels_StableKeyOrder
#[tokio::test]
async fn model_list_response_order_is_stable() {
    let f = fixture();
    let mut first = None;
    for _ in 0..25 {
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
        let bytes = axum::body::to_bytes(response.into_body(), 32 << 20)
            .await
            .expect("body");
        let current = String::from_utf8(bytes.to_vec()).expect("UTF-8");
        if let Some(expected) = &first {
            assert_eq!(&current, expected);
        } else {
            first = Some(current);
        }
    }
}

// go: internal/handlers/chat/models_list_scope_test.go::TestCodexAstraCatalog
#[tokio::test]
async fn codex_astra_catalog_limits_and_thinking_levels() {
    let f = fixture();
    let entries = models(&f, "?all=1").await;
    for (id, window) in [
        ("cx/gpt-6.3-astra", 272000),
        ("cx/gpt-6.3-astra[1m]", 872000),
    ] {
        let entry = entries
            .iter()
            .find(|entry| entry["id"] == id)
            .expect("Astra catalog entry");
        assert_eq!(entry["context_length"], window);
        assert_eq!(
            entry["thinking_levels"],
            json!(["low", "medium", "high", "xhigh", "max", "persistent"])
        );
    }
    assert!(!ids(&entries).iter().any(|id| id == "cx/gpt-daybreak-blue-latest"));
}
