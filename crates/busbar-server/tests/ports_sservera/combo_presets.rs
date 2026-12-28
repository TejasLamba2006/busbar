//! `/api/combos/presets`: preview, create, idempotence and routability.
use busbar_providers::models::provider_models_for;
use serde_json::{Value, json};

use crate::common::*;

const CLAUDE_ALIAS_PRESET_COUNT: usize = 6;

fn registry_len(alias: &str) -> usize {
    provider_models_for(alias).map_or(0, <[String]>::len)
}

fn expected_claude_presets() -> usize {
    registry_len("cc") + CLAUDE_ALIAS_PRESET_COUNT
}

async fn preview(env: &Env, source: &str) -> Value {
    let res = env.get(&format!("/api/combos/presets?source={source}")).await;
    res.assert_status(200);
    res.json()
}

fn items(preview: &Value) -> Vec<Value> {
    preview["items"].as_array().cloned().unwrap_or_default()
}

fn item_names(items: &[Value]) -> Vec<String> {
    items
        .iter()
        .map(|i| i["name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn names_of(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|list| list.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

async fn stored_models(env: &Env) -> std::collections::HashMap<String, String> {
    let res = env.get("/api/combos").await;
    res.assert_status(200);
    res.json()
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|c| {
            (
                c["name"].as_str().unwrap_or_default().to_owned(),
                c["models"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

// go: internal/integration/combo_presets_test.go::TestComboPresetsPreviewFlagsExisting
#[tokio::test]
async fn combo_presets_preview_flags_existing() {
    let env = Env::new();
    env.add_combo("combo-sonnet", "sonnet", &["cc/claude-sonnet-5"]);
    let got = preview(&env, "claude").await;
    let list = items(&got);
    assert_eq!(list.len(), expected_claude_presets(), "names = {:?}", item_names(&list));
    assert_eq!(got["toSkip"], 1, "only the seeded sonnet combo exists");
    assert_eq!(got["toCreate"], list.len() - 1);
    let sonnet = list
        .iter()
        .find(|i| i["name"] == "sonnet")
        .unwrap_or_else(|| panic!("presets have no sonnet item; names = {:?}", item_names(&list)));
    assert_eq!(sonnet["exists"], true, "sonnet is not flagged exists");
    for item in list.iter().filter(|i| i["name"] != "sonnet") {
        assert_eq!(item["exists"], false, "item {} flagged exists but was not seeded", item["name"]);
    }
}

// go: internal/integration/combo_presets_test.go::TestComboPresetsCreateThenNoop
#[tokio::test]
async fn combo_presets_create_then_noop() {
    let env = Env::new();
    env.add_combo("combo-sonnet", "sonnet", &["cc/claude-sonnet-5"]);
    let want_total = expected_claude_presets();

    let first = env.post("/api/combos/presets", &json!({"source": "claude"})).await;
    first.assert_status(200);
    let created = first.json();
    assert_eq!(created["createdCount"], want_total - 1, "created {created}");
    assert_eq!(names_of(&created["created"]).len(), want_total - 1);
    assert_eq!(created["skippedCount"], 1, "{created}");
    assert!(names_of(&created["skipped"]).contains(&"sonnet".to_owned()), "skipped {created}");

    let stored = preview(&env, "claude").await;
    assert_eq!(stored["toCreate"], 0, "{stored}");
    assert_eq!(stored["toSkip"], want_total, "{stored}");

    let second = env.post("/api/combos/presets", &json!({"source": "claude"})).await;
    second.assert_status(200);
    let again = second.json();
    assert_eq!(again["createdCount"], 0, "second POST created combos: {again}");
    assert_eq!(again["skippedCount"], want_total, "{again}");
}

// go: internal/integration/combo_presets_test.go::TestComboPresetsCreatedComboIsRoutable
#[tokio::test]
async fn combo_presets_created_combo_is_routable() {
    let env = Env::new();
    env.post("/api/combos/presets", &json!({"source": "claude"}))
        .await
        .assert_status(200);
    let stored = stored_models(&env).await;
    let opusplan = stored.get("opusplan").unwrap_or_else(|| panic!("created combos have no opusplan entry"));
    assert_eq!(opusplan, r#"["cc/claude-opus-5"]"#);
}

// go: internal/integration/combo_presets_test.go::TestComboPresetsCursorSeedsRegistryModels
#[tokio::test]
async fn combo_presets_cursor_seeds_registry_models() {
    let env = Env::new();
    let got = items(&preview(&env, "cursor").await);
    for (name, model) in [
        ("default", "cu/default"),
        ("claude-4.5-opus", "cu/claude-4.5-opus"),
        ("gpt-5.2-codex", "cu/gpt-5.2-codex"),
        ("gpt-5.3-codex", "cu/gpt-5.3-codex"),
    ] {
        let item = got
            .iter()
            .find(|i| i["name"] == name)
            .unwrap_or_else(|| panic!("cursor presets have no {name:?} item; names = {:?}", item_names(&got)));
        assert_eq!(names_of(&item["models"]), [model], "preset {name:?}");
    }
}

// go: internal/integration/combo_presets_test.go::TestComboPresetsCursorCreateStoresSeededModels
#[tokio::test]
async fn combo_presets_cursor_create_stores_seeded_models() {
    let env = Env::new();
    env.post("/api/combos/presets", &json!({"source": "cursor"}))
        .await
        .assert_status(200);
    let stored = stored_models(&env).await;
    for (name, models) in [
        ("default", r#"["cu/default"]"#),
        ("gpt-5.2-codex", r#"["cu/gpt-5.2-codex"]"#),
        ("gpt-5.3-codex", r#"["cu/gpt-5.3-codex"]"#),
    ] {
        let got = stored
            .get(name)
            .unwrap_or_else(|| panic!("created cursor combos have no {name:?} entry"));
        assert_eq!(got, models, "combo {name:?}");
    }
}

// go: internal/integration/combo_presets_test.go::TestComboPresetsRejectUnknownSource
#[tokio::test]
async fn combo_presets_reject_unknown_source() {
    let env = Env::new();
    for path in ["/api/combos/presets?source=unknown", "/api/combos/presets?source="] {
        let res = env.get(path).await;
        assert_eq!(res.status, 400, "GET {path}: {}", res.trunc());
    }
    let post = env.post("/api/combos/presets", &json!({"source": "unknown"})).await;
    assert_eq!(post.status, 400, "POST unknown source: {}", post.trunc());
}

// go: internal/integration/combo_presets_test.go::TestComboPresetsCursorFallsBackToRegistry
#[tokio::test]
async fn combo_presets_cursor_falls_back_to_registry() {
    let env = Env::new();
    let got = items(&preview(&env, "cursor").await);
    let want = registry_len("cu");
    assert_ne!(want, 0, "the cu registry row is empty; the fallback cannot be exercised");
    assert_eq!(got.len(), want, "cursor presets");
    assert!(got.iter().any(|i| i["name"] == "default"), "names = {:?}", item_names(&got));
}
