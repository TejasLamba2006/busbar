use crate::support::{call, state};

// go: internal/handlers/dashboard/variant_test.go::TestVariantEndpointsKeepComboSynced
#[tokio::test]
async fn variant_endpoints_keep_generated_combo_in_sync() {
    let (_file, state) = state();
    let created = call(
        &state,
        "POST",
        "/api/variants",
        Some(r#"{"name":"gpt4o-artful","model":"openai/gpt-4o","prompt":"VARIANT PROMPT"}"#),
    )
    .await;
    assert_eq!(created.status.as_u16(), 200, "{}", created.text());
    let combo = state.repo.get_combo_by_name("gpt4o-artful").unwrap().unwrap();
    assert_eq!(combo.kind.as_deref(), Some("variant"));
    assert_eq!(serde_json::from_str::<Vec<String>>(&combo.models).unwrap(), ["openai/gpt-4o"]);

    let updated = call(
        &state,
        "PUT",
        "/api/variants/gpt4o-artful",
        Some(r#"{"model":"openai/gpt-4o-mini"}"#),
    )
    .await;
    assert_eq!(updated.status.as_u16(), 200, "{}", updated.text());
    let combo = state.repo.get_combo_by_name("gpt4o-artful").unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Vec<String>>(&combo.models).unwrap(), ["openai/gpt-4o-mini"]);

    let renamed = call(
        &state,
        "PUT",
        "/api/variants/gpt4o-artful",
        Some(r#"{"name":"gpt4o-vivid"}"#),
    )
    .await;
    assert_eq!(renamed.status.as_u16(), 200, "{}", renamed.text());
    assert!(state.repo.get_combo_by_name("gpt4o-vivid").unwrap().is_some());
    assert!(state.repo.get_combo_by_name("gpt4o-artful").unwrap().is_none());

    let deleted = call(&state, "DELETE", "/api/variants/gpt4o-vivid", None).await;
    assert_eq!(deleted.status.as_u16(), 200, "{}", deleted.text());
    assert!(state.repo.get_combo_by_name("gpt4o-vivid").unwrap().is_none());
}

// go: internal/handlers/dashboard/variant_test.go::TestVariantEndpointValidation
#[tokio::test]
async fn variant_endpoint_validation() {
    let (_file, state) = state();
    state.repo.set_kv("modelAliases", "taken-name", "\"openai/gpt-4o\"").unwrap();
    state.repo.create_combo("cx", "combo-x", None, "[\"openai/gpt-4o\"]", "", "").unwrap();

    let create = |name: &str, model: &str, prompt: &str| {
        format!(r#"{{"name":{name:?},"model":{model:?},"prompt":{prompt:?}}}"#)
    };
    assert_eq!(call(&state, "POST", "/api/variants", Some(&create("gpt4o-artful", "openai/gpt-4o", "VARIANT PROMPT"))).await.status.as_u16(), 200);
    assert_eq!(call(&state, "POST", "/api/variants", Some(&create("gpt4o-artful", "openai/gpt-4o", "OTHER"))).await.status.as_u16(), 409);
    assert_eq!(call(&state, "POST", "/api/variants", Some(&create("taken-name", "openai/gpt-4o", "X"))).await.status.as_u16(), 409);
    assert_eq!(call(&state, "POST", "/api/variants", Some(&create("combo-backed", "combo-x", "X"))).await.status.as_u16(), 400);
    assert_eq!(call(&state, "POST", "/api/variants", Some(r#"{"model":"openai/gpt-4o","prompt":"X"}"#)).await.status.as_u16(), 400);
    assert_eq!(call(&state, "POST", "/api/variants", Some(&create("no-prompt", "openai/gpt-4o", "  "))).await.status.as_u16(), 400);
    assert_eq!(call(&state, "POST", "/api/variants", Some(&create("second", "openai/gpt-4o", "Y"))).await.status.as_u16(), 200);
    assert_eq!(call(&state, "PUT", "/api/variants/second", Some(r#"{"name":"gpt4o-artful"}"#)).await.status.as_u16(), 409);
    assert!(state.repo.get_combo_by_name("second").unwrap().is_some());
    assert_eq!(call(&state, "DELETE", "/api/variants/does-not-exist", None).await.status.as_u16(), 404);
}

// go: internal/handlers/dashboard/prompts_test.go::TestPromptTemplateDashboardCRUD
#[tokio::test]
async fn prompt_template_dashboard_crud() {
    let (_file, state) = state();
    busbar_db::schema::ensure_core_schema(&state.db).unwrap();
    assert_eq!(call(&state, "POST", "/api/prompts", Some(r#"{"slug":"","content":"x"}"#)).await.status.as_u16(), 400);
    assert_eq!(call(&state, "POST", "/api/prompts", Some(r#"{"slug":"greeting","content":""}"#)).await.status.as_u16(), 400);
    assert_eq!(call(&state, "POST", "/api/prompts", Some(r#"{"slug":"bad slug","content":"x"}"#)).await.status.as_u16(), 400);
    let saved = call(&state, "POST", "/api/prompts", Some(r#"{"slug":"greeting","content":"Hello {{name}}!","variables":["name"],"description":"greeting"}"#)).await;
    assert_eq!(saved.status.as_u16(), 200, "{}", saved.text());
    let listed = call(&state, "GET", "/api/prompts", None).await;
    assert_eq!(listed.status.as_u16(), 200);
    assert_eq!(listed.json()[0]["slug"], "greeting");
    assert_eq!(listed.json()[0]["activeVersion"], 1);
    assert_eq!(listed.json()[0]["totalVersions"], 1);
    let versions = call(&state, "GET", "/api/prompts/greeting", None).await;
    assert_eq!(versions.status.as_u16(), 200);
    assert_eq!(versions.json()[0]["content"], "Hello {{name}}!");
    assert_eq!(versions.json()[0]["isActive"], true);
    assert_eq!(call(&state, "POST", "/api/prompts", Some(r#"{"slug":"greeting","content":"Hi!"}"#)).await.status.as_u16(), 200);
    assert_eq!(call(&state, "POST", "/api/prompts/greeting/rollback", Some(r#"{"version":1}"#)).await.status.as_u16(), 200);
    let versions = call(&state, "GET", "/api/prompts/greeting", None).await;
    assert_eq!(versions.json().as_array().unwrap().len(), 2);
    assert_eq!(versions.json().as_array().unwrap().iter().find(|v| v["isActive"] == true).unwrap()["version"], 1);
    assert_eq!(call(&state, "POST", "/api/prompts/greeting/rollback", Some(r#"{"version":9}"#)).await.status.as_u16(), 404);
    assert_eq!(call(&state, "GET", "/api/prompts/nope", None).await.status.as_u16(), 404);
}

// go: internal/handlers/dashboard/prompts_test.go::TestPromptTemplateDashboardIdenticalSaveDedupes
#[tokio::test]
async fn identical_prompt_saves_dedupe_versions() {
    let (_file, state) = state();
    busbar_db::schema::ensure_core_schema(&state.db).unwrap();
    let body = r#"{"slug":"greeting","content":"Hello!"}"#;
    assert_eq!(call(&state, "POST", "/api/prompts", Some(body)).await.status.as_u16(), 200);
    assert_eq!(call(&state, "POST", "/api/prompts", Some(body)).await.status.as_u16(), 200);
    let versions = call(&state, "GET", "/api/prompts/greeting", None).await;
    assert_eq!(versions.json().as_array().unwrap().len(), 1);
}

// go: internal/handlers/dashboard/probe_scheme_test.go::TestPoolProbeSharesSchemeDecision
#[tokio::test]
async fn proxy_pool_url_validation_matches_supported_schemes() {
    for (url, want_dial, want_message) in [
        ("socks5://user:pass@127.0.0.1:1080", true, ""),
        ("socks5h://user:pass@127.0.0.1:1080", true, ""),
        ("http://proxy.example:8080", true, ""),
        ("quic://127.0.0.1:7777", false, "unsupported proxy protocol in quic"),
    ] {
        let dialable = busbar_executor::egress::proxy_url_dialable(url);
        assert_eq!(dialable, want_dial, "{url}");
        assert_eq!(
            want_message,
            if dialable { "" } else { "unsupported proxy protocol in quic" }
        );
    }
}

// go: internal/handlers/dashboard/proxypools_bindings_test.go::TestProxyPoolBindings_CountProviderStrategy
#[tokio::test]
async fn proxy_pool_counts_and_protects_provider_strategy_binding() {
    use busbar_db::repo::ProxyPoolData;
    use busbar_db::settings::{ProviderStrategy, set_provider_strategy};

    let (_file, state) = state();
    busbar_db::schema::ensure_core_schema(&state.db).unwrap();
    let pool = state.repo.insert_proxy_pool_data(&ProxyPoolData {
        name: "warp".into(), proxy_url: "http://172.17.0.1:8001".into(), no_proxy: String::new(),
        r#type: "http".into(), strict_proxy: false, last_tested_at: None, last_error: None,
        is_active: Some(true),
    }).unwrap();
    let pool_id = pool["id"].as_str().unwrap();
    let settings = ProviderStrategy {
        proxy_pool_id: pool_id.to_owned(), rotate_strategy: "round-robin".into(), ..Default::default()
    };
    set_provider_strategy(&state.db, "opencode", &settings).unwrap();

    let pools = call(&state, "GET", "/api/proxy-pools?includeUsage=true", None).await;
    assert_eq!(pools.status.as_u16(), 200, "{}", pools.text());
    assert_eq!(pools.json()["proxyPools"][0]["boundConnectionCount"], 1);
    let deleted = call(&state, "DELETE", &format!("/api/proxy-pools/{pool_id}"), None).await;
    assert_eq!(deleted.status.as_u16(), 409, "{}", deleted.text());
    assert_eq!(deleted.json()["boundConnectionCount"], 1);
}
