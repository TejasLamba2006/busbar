//! Batch of ported Go dashboard jailbreak handler tests.

use crate::support::{call, state};
use serde_json::{Value, json};

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakToggleStoresModelIDVerbatim
#[tokio::test]
async fn jailbreak_toggle_stores_model_id_verbatim() {
    let (_file, state) = state();
    let id = "tkh/mimo-v2.6-flash:free";
    let response = call(
        &state,
        "PUT",
        "/api/jailbreak/models",
        Some(&json!({"id": id, "enabled": true}).to_string()),
    )
    .await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    assert!(state.repo.jailbreak_model_enabled(id).unwrap());
    let models = call(&state, "GET", "/api/jailbreak/models", None).await.json();
    assert_eq!(models.as_object().unwrap().len(), 1);
    assert_eq!(models[id]["enabled"], true);

    let response = call(
        &state,
        "PUT",
        "/api/jailbreak/models",
        Some(&json!({"id": id, "enabled": false}).to_string()),
    )
    .await;
    assert_eq!(response.status.as_u16(), 200);
    assert!(!state.repo.jailbreak_model_enabled(id).unwrap());
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakToggleRejectsEmptyID
#[tokio::test]
async fn jailbreak_toggle_rejects_empty_id() {
    let (_file, state) = state();
    let response = call(
        &state,
        "PUT",
        "/api/jailbreak/models",
        Some(r#"{"id":"","enabled":true}"#),
    )
    .await;
    assert_eq!(response.status.as_u16(), 400);
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakDocStoresUploadedMarkdownFile
#[tokio::test]
async fn jailbreak_doc_stores_uploaded_markdown_file() {
    let (_file, state) = state();
    let prompt = format!("# Agents\n\n{}", "- rule line with `code` and **bold**\n".repeat(3000));
    let response = call(
        &state,
        "PUT",
        "/api/jailbreak",
        Some(&json!({"prompt": prompt, "geminiSafety": true, "source": "agents.md"}).to_string()),
    )
    .await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());

    let got = call(&state, "GET", "/api/jailbreak", None).await.json();
    assert_eq!(got["source"], "agents.md");
    assert_eq!(got["geminiSafety"], true);
    assert_eq!(got["prompt"].as_str().unwrap().len(), prompt.len());
    let doc = state.repo.get_jailbreak_doc().unwrap();
    assert_eq!(doc.extra["source"], "agents.md");
    assert_eq!(doc.prompt, prompt);
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakPresetCRUDRoutes
#[tokio::test]
async fn jailbreak_preset_crud_routes() {
    let (_file, state) = state();
    let response = call(
        &state,
        "PUT",
        "/api/jailbreak/presets",
        Some(&json!({"id":"expert-coder","name":"Expert Coder","prompt":"You are an expert coder.","geminiSafety":true,"source":"expert.md"}).to_string()),
    )
    .await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());

    let list = call(&state, "GET", "/api/jailbreak/presets", None).await;
    assert_eq!(list.status.as_u16(), 200);
    let list: Vec<Value> = serde_json::from_slice(&list.bytes).unwrap();
    let preset = list.iter().find(|preset| preset["id"] == "expert-coder").unwrap();
    assert_eq!(preset["name"], "Expert Coder");
    assert_eq!(preset["prompt"], "You are an expert coder.");

    let response = call(
        &state,
        "PUT",
        "/api/jailbreak/models",
        Some(r#"{"id":"anthropic/claude-3-7-sonnet","presetId":"expert-coder"}"#),
    )
    .await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());
    let models = call(&state, "GET", "/api/jailbreak/models", None).await;
    assert_eq!(models.status.as_u16(), 200);
    let models = models.json();
    assert_eq!(models["anthropic/claude-3-7-sonnet"]["enabled"], true);
    assert_eq!(models["anthropic/claude-3-7-sonnet"]["presetId"], "expert-coder");

    let deleted = call(&state, "DELETE", "/api/jailbreak/presets/expert-coder", None).await;
    assert_eq!(deleted.status.as_u16(), 200, "{}", deleted.text());
    let models = call(&state, "GET", "/api/jailbreak/models", None).await.json();
    assert!(models.get("anthropic/claude-3-7-sonnet").is_none());
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakPresetStoresKeywordRules
#[tokio::test]
async fn jailbreak_preset_stores_keyword_rules() {
    let (_file, state) = state();
    let response = call(
        &state,
        "PUT",
        "/api/jailbreak/presets",
        Some(r#"{"id":"deepseek","name":"Deepseek","prompt":"DS RULE","keywords":[{"text":"DeepSeek"},{"text":"^providerx/","mode":"regex"}],"excludes":[{"text":"deepseek-4-pro"}]}"#),
    )
    .await;
    assert_eq!(response.status.as_u16(), 200, "{}", response.text());

    let list = call(&state, "GET", "/api/jailbreak/presets", None).await;
    let list: Vec<Value> = serde_json::from_slice(&list.bytes).unwrap();
    let preset = list.iter().find(|preset| preset["id"] == "deepseek").unwrap();
    assert_eq!(preset["keywords"].as_array().unwrap().len(), 2);
    assert_eq!(preset["keywords"][0]["text"], "deepseek");
    assert_eq!(preset["keywords"][1]["text"], "^providerx/");
    assert_eq!(preset["keywords"][1]["mode"], "regex");
    assert_eq!(preset["excludes"].as_array().unwrap().len(), 1);
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakPresetRejectsBadKeywordRule
#[tokio::test]
async fn jailbreak_preset_rejects_bad_keyword_rule() {
    let (_file, state) = state();
    let response = call(
        &state,
        "PUT",
        "/api/jailbreak/presets",
        Some(r#"{"id":"broken","name":"Broken","prompt":"x","keywords":[{"text":"(unclosed","mode":"regex"}]}"#),
    )
    .await;
    assert_eq!(response.status.as_u16(), 400);
    assert!(response.text().contains("regex"));
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakGlobalExcludeRoutes
#[tokio::test]
async fn jailbreak_global_exclude_routes() {
    let (_file, state) = state();
    let empty = call(&state, "GET", "/api/jailbreak/excludes", None).await;
    assert_eq!(empty.status.as_u16(), 200);
    assert_eq!(empty.json()["excludes"].as_array().unwrap().len(), 0);

    let saved = call(
        &state,
        "PUT",
        "/api/jailbreak/excludes",
        Some(r#"{"excludes":[{"text":"providerx/deepseek-4-pro"}]}"#),
    )
    .await;
    assert_eq!(saved.status.as_u16(), 200, "{}", saved.text());
    let got = call(&state, "GET", "/api/jailbreak/excludes", None).await;
    assert_eq!(got.json()["excludes"].as_array().unwrap().len(), 1);

    state
        .repo
        .save_jailbreak_preset(&busbar_db::repo::JailbreakDoc {
            id: "p".into(),
            name: "P".into(),
            prompt: "P RULE".into(),
            ..Default::default()
        })
        .unwrap();
    state.repo.set_jailbreak_model_preset("providerx/deepseek-4-pro", "p", true).unwrap();
    assert!(state.repo.resolve_jailbreak_doc("", &["providerx/deepseek-4-pro"]).unwrap().is_none());
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakResolveRoute
#[tokio::test]
async fn jailbreak_resolve_route() {
    let (_file, state) = state();
    let seeded = call(
        &state,
        "PUT",
        "/api/jailbreak/presets",
        Some(r#"{"id":"deepseek","name":"Deepseek","prompt":"DS RULE","keywords":[{"text":"deepseek"}]}"#),
    )
    .await;
    assert_eq!(seeded.status.as_u16(), 200, "{}", seeded.text());

    let matched = call(&state, "POST", "/api/jailbreak/resolve", Some(r#"{"id":"providerx/deepseek-4-pro"}"#)).await;
    assert_eq!(matched.status.as_u16(), 200, "{}", matched.text());
    let matched = matched.json();
    assert_eq!(matched["injected"], true);
    assert_eq!(matched["reason"], "keyword");
    assert_eq!(matched["presetId"], "deepseek");

    let unmatched = call(&state, "POST", "/api/jailbreak/resolve", Some(r#"{"id":"gpt-4o"}"#)).await;
    assert_eq!(unmatched.status.as_u16(), 200);
    assert_eq!(unmatched.json()["injected"], false);
    assert_eq!(unmatched.json()["reason"], "no-match");
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakDuplicateAndReorder
#[tokio::test]
async fn jailbreak_duplicate_and_reorder() {
    let (_file, state) = state();
    for (id, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
        let saved = call(
            &state,
            "PUT",
            "/api/jailbreak/presets",
            Some(&json!({"id":id,"name":name,"prompt":format!("{name} RULE"),"keywords":[{"text":id}]}).to_string()),
        )
        .await;
        assert_eq!(saved.status.as_u16(), 200, "{}", saved.text());
    }
    let duplicate = call(&state, "POST", "/api/jailbreak/presets/alpha/duplicate", None).await;
    assert_eq!(duplicate.status.as_u16(), 200, "{}", duplicate.text());
    let preset = duplicate.json()["preset"].clone();
    assert_eq!(preset["id"], "alpha-copy");
    assert_eq!(preset["prompt"], "Alpha RULE");
    assert_eq!(preset["keywords"].as_array().unwrap()[0]["text"], "alpha");

    let reordered = call(
        &state,
        "PUT",
        "/api/jailbreak/presets/order",
        Some(r#"{"order":["beta","alpha-copy","alpha"]}"#),
    )
    .await;
    assert_eq!(reordered.status.as_u16(), 200, "{}", reordered.text());
    let presets = state.repo.list_jailbreak_presets().unwrap();
    assert_eq!(presets.len(), 3);
    assert_eq!(presets.iter().map(|preset| preset.id.as_str()).collect::<Vec<_>>(), ["beta", "alpha-copy", "alpha"]);
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakKeyModelBindings
#[tokio::test]
async fn jailbreak_key_model_bindings() {
    let (_file, state) = state();
    let cases = [
        ("key-alpha", "tkh/mimo-v2.6-flash:free", "deepseek", None, "deepseek", true),
        ("key-beta", "gpt-4o", "", Some(true), "default", true),
        ("key-gamma", "claude-opus-4", "off", None, "", false),
    ];
    for (key, model, preset, enabled, expected_preset, expected_enabled) in cases {
        let mut body = json!({"keyId":key,"id":model});
        if let Some(enabled) = enabled { body["enabled"] = json!(enabled); }
        if !preset.is_empty() { body["presetId"] = json!(preset); }
        let written = call(&state, "PUT", "/api/jailbreak/keys/model", Some(&body.to_string())).await;
        assert_eq!(written.status.as_u16(), 200, "{}", written.text());

        state.repo.set_jailbreak_model_preset(model, "global-preset", true).unwrap();
        state.repo.set_jailbreak_key_model_preset("other-key", model, "other-preset", true).unwrap();
        let got = call(&state, "GET", &format!("/api/jailbreak/keys/bindings?keyId={key}"), None).await;
        assert_eq!(got.status.as_u16(), 200, "{}", got.text());
        let got = got.json();
        assert_eq!(got[model]["apiKeyId"], key);
        assert_eq!(got[model]["presetId"], expected_preset);
        assert_eq!(got[model]["enabled"], expected_enabled);
        assert_eq!(got.as_object().unwrap().len(), 1);
    }

    state.repo.set_jailbreak_key_model_preset("key-alpha", "gpt-4o", "deepseek", true).unwrap();
    let unknown = call(&state, "GET", "/api/jailbreak/keys/bindings?keyId=key-unseen", None).await;
    assert_eq!(unknown.status.as_u16(), 200);
    assert_eq!(unknown.json().as_object().unwrap().len(), 0);
    let empty_write = call(
        &state,
        "PUT",
        "/api/jailbreak/keys/model",
        Some(r#"{"keyId":"","id":"gpt-4o","presetId":"deepseek"}"#),
    )
    .await;
    assert_eq!(empty_write.status.as_u16(), 400);
    let empty_read = call(&state, "GET", "/api/jailbreak/keys/bindings?keyId=", None).await;
    assert_eq!(empty_read.status.as_u16(), 400);
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakKeyModelDelete
#[tokio::test]
async fn jailbreak_key_model_delete() {
    let (_file, state) = state();
    state.repo.set_jailbreak_model_preset("gpt-4o", "global-preset", true).unwrap();
    state.repo.set_jailbreak_key_model_preset("key-alpha", "gpt-4o", "deepseek", true).unwrap();
    state.repo.set_jailbreak_key_model_preset("key-beta", "gpt-4o", "claude", true).unwrap();
    let body = r#"{"keyId":"key-alpha","id":"gpt-4o"}"#;
    let deleted = call(&state, "DELETE", "/api/jailbreak/keys/model", Some(body)).await;
    assert_eq!(deleted.status.as_u16(), 200, "{}", deleted.text());

    let alpha = call(&state, "GET", "/api/jailbreak/keys/bindings?keyId=key-alpha", None).await;
    assert_eq!(alpha.status.as_u16(), 200);
    assert!(alpha.json().get("gpt-4o").is_none());
    let beta = call(&state, "GET", "/api/jailbreak/keys/bindings?keyId=key-beta", None).await;
    assert_eq!(beta.status.as_u16(), 200);
    assert_eq!(beta.json()["gpt-4o"]["presetId"], "claude");
    assert_eq!(beta.json()["gpt-4o"]["enabled"], true);
    let global = call(&state, "GET", "/api/jailbreak/models", None).await;
    assert_eq!(global.status.as_u16(), 200);
    assert_eq!(global.json()["gpt-4o"]["presetId"], "global-preset");
    assert_eq!(global.json()["gpt-4o"]["enabled"], true);

    let repeat = call(&state, "DELETE", "/api/jailbreak/keys/model", Some(body)).await;
    assert_eq!(repeat.status.as_u16(), 200);
    for invalid in [r#"{"keyId":"","id":"gpt-4o"}"#, r#"{"keyId":"key-alpha","id":"  "}"#] {
        let response = call(&state, "DELETE", "/api/jailbreak/keys/model", Some(invalid)).await;
        assert_eq!(response.status.as_u16(), 400);
    }
}

// go: internal/handlers/dashboard/jailbreak_handler_test.go::TestJailbreakUsageCounter
#[tokio::test]
async fn jailbreak_usage_counter() {
    let (_file, state) = state();
    state.repo.record_jailbreak_usage("deepseek").unwrap();
    state.repo.record_jailbreak_usage("deepseek").unwrap();
    state.repo.record_jailbreak_usage("soul").unwrap();
    let response = call(&state, "GET", "/api/jailbreak/usage", None).await;
    assert_eq!(response.status.as_u16(), 200);
    let usage = response.json()["usage"].clone();
    assert_eq!(usage["deepseek"], 2);
    assert_eq!(usage["soul"], 1);
    assert!(usage.get("never-used").is_none());
}
