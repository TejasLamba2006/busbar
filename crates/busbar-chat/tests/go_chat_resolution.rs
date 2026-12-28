use std::collections::HashMap;
use std::sync::Arc;

use busbar_chat::{ChatState, combo::strategy::ComboState, resolution::resolve_model};
use busbar_db::{
    Db,
    repo::{Obj, Repo},
    schema::ensure_core_schema,
};
use serde_json::json;
use tempfile::NamedTempFile;

// go: internal/handlers/chat/resolution_test.go::TestNewChatHandler_DefaultsAllOff
#[test]
fn chat_state_token_savers_default_off() {
    let (_file, state, _) = fixture();
    assert!(!state.token_saver.rtk_enabled());
    assert!(!state.token_saver.caveman_enabled());
    assert!(!state.token_saver.ponytail_enabled());
}

// go: internal/handlers/chat/resolution_test.go::TestNewChatHandler_WithConfig
#[test]
fn chat_state_accepts_custom_token_saver_config() {
    let (_file, mut state, _) = fixture();
    state.token_saver = busbar_tokensaver::TokenSaverConfig::new(true, true, false);
    assert!(state.token_saver.rtk_enabled());
    assert!(state.token_saver.caveman_enabled());
    assert!(!state.token_saver.ponytail_enabled());
}

// go: internal/handlers/chat/resolution_test.go::TestNewChatHandler_NilConfigIsAllOff
#[test]
fn default_token_saver_config_is_all_off() {
    let (_file, state, _) = fixture();
    assert!(!state.token_saver.rtk_enabled());
}

// go: internal/handlers/chat/combo_test.go::TestApplyComboStrategy_capacity
// go: internal/handlers/chat/combo_test.go::TestApplyComboStrategy_fallback
// go: internal/handlers/chat/combo_test.go::TestApplyComboStrategy_singleModel
// go: internal/handlers/chat/combo_test.go::TestApplyComboStrategy_empty
#[test]
fn unchanged_combo_strategies_preserve_model_order_and_empty_input() {
    let state = ComboState::default();
    let models = ["gpt-4", "claude-3", "gemini-pro"].map(str::to_owned);
    for strategy in ["capacity", "fallback"] {
        assert_eq!(
            state.order(strategy, &models, "combo", 1, true, "", &HashMap::new()),
            models
        );
    }
    let single = ["gpt-4".to_owned()];
    assert_eq!(
        state.order("capacity", &single, "", 1, true, "", &HashMap::new()),
        single
    );
    assert!(
        state
            .order("round-robin", &[], "", 1, true, "", &HashMap::new())
            .is_empty()
    );
}

#[test]
fn round_robin_rotation_is_scoped_to_combo() {
    let state = ComboState::default();
    let models = ["a", "b", "c"].map(str::to_owned);
    assert_eq!(
        state.order(
            "round-robin",
            &models,
            "combo1",
            1,
            true,
            "",
            &HashMap::new()
        ),
        models
    );
    assert_eq!(
        state.order(
            "round-robin",
            &models,
            "combo1",
            1,
            true,
            "",
            &HashMap::new()
        ),
        ["b", "c", "a"]
    );
    assert_eq!(
        state.order(
            "round-robin",
            &models,
            "combo2",
            1,
            true,
            "",
            &HashMap::new()
        ),
        models
    );
    assert_eq!(
        state.order(
            "round-robin",
            &models,
            "combo1",
            1,
            true,
            "",
            &HashMap::new()
        ),
        ["c", "a", "b"]
    );
}

// go: internal/handlers/chat/combo_test.go::TestApplyComboStrategy_stickyBackwardCompat
#[test]
fn sticky_strategy_holds_then_rotates_at_limit() {
    let state = ComboState::default();
    let models = ["a", "b", "c"].map(str::to_owned);
    for _ in 0..3 {
        assert_eq!(
            state.order("sticky", &models, "combo", 3, true, "", &HashMap::new())[0],
            "a"
        );
    }
    assert_eq!(
        state.order("sticky", &models, "combo", 3, true, "", &HashMap::new())[0],
        "b"
    );
}

fn fixture() -> (NamedTempFile, ChatState, Arc<Repo>) {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let state = ChatState::new(db, repo.clone());
    (file, state, repo)
}

fn combo(repo: &Repo, id: &str, name: &str, models: &[&str]) {
    repo.create_combo(
        id,
        name,
        Some("fallback"),
        &serde_json::to_string(models).expect("combo JSON"),
        "",
        "fallback",
    )
    .expect("create combo");
}

fn alias(repo: &Repo, name: &str, model: &str) {
    repo.db()
        .with(|conn| {
            conn.execute(
                "INSERT INTO kv(scope, key, value) VALUES('modelAliases', ?1, ?2)",
                (name, serde_json::to_string(model).expect("alias JSON")),
            )
            .expect("insert model alias");
            Ok(())
        })
        .expect("create alias");
}

fn connection(repo: &Repo, id: &str, provider: &str, name: &str) {
    let mut data = Obj::new();
    data.insert("apiKey".into(), json!("test-key"));
    repo.create_provider_connection(id, provider, "apikey", name, Some(1), &data)
        .expect("create connection");
}

// go: internal/handlers/chat/chat_test.go::TestResolveModel_ProviderSlashModel
#[test]
fn resolves_provider_slash_model() {
    let (_file, state, _repo) = fixture();
    let target = resolve_model(&state, "deepseek/deepseek-chat").expect("resolve");
    assert_eq!(target.provider, "deepseek");
    assert_eq!(target.model, "deepseek-chat");
}

// go: internal/handlers/chat/chat_test.go::TestResolveModel_AliasResolution
#[test]
fn resolves_model_alias() {
    let (_file, state, repo) = fixture();
    alias(&repo, "fast-model", "deepseek/deepseek-chat");
    let target = resolve_model(&state, "fast-model").expect("resolve alias");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
}

/// Busbar `getModelInfo`: an exact alias wins although its name looks like `provider/model`.
#[test]
fn an_alias_written_like_provider_and_model_is_followed() {
    let (_file, state, repo) = fixture();
    alias(&repo, "anthropic/claude-x", "deepseek/deepseek-chat");
    alias(&repo, "vendor/", "deepseek/deepseek-chat");
    alias(&repo, "a/one", "b/two");
    alias(&repo, "b/two", "a/one");
    for name in ["anthropic/claude-x", "vendor/"] {
        let target = resolve_model(&state, name).expect("resolve alias");
        assert_eq!((target.provider.as_str(), target.model.as_str()), ("deepseek", "deepseek-chat"), "{name}");
    }
    // Two aliases naming each other end at a literal name instead of failing.
    assert!(resolve_model(&state, "a/one").is_ok());
}

// go: internal/handlers/chat/chat_test.go::TestResolveModel_ComboResolution
#[test]
fn resolves_combo_to_first_leaf() {
    let (_file, state, repo) = fixture();
    combo(&repo, "combo", "my-combo", &["deepseek/deepseek-chat"]);
    let target = resolve_model(&state, "my-combo").expect("resolve combo");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
    assert_eq!(target.combo_models, ["deepseek/deepseek-chat"]);
}

// go: internal/handlers/chat/chat_test.go::TestResolveModel_ProviderAlias
#[test]
fn resolves_provider_alias() {
    let (_file, state, _repo) = fixture();
    let target = resolve_model(&state, "ds/deepseek-chat").expect("resolve provider alias");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
}

// go: internal/handlers/chat/chat_test.go::TestResolveModel_EmptyModel
#[test]
fn rejects_empty_model() {
    let (_file, state, _repo) = fixture();
    assert!(resolve_model(&state, "").is_err());
}

// go: internal/handlers/chat/resolution_test.go::TestResolvePrefixProvider_UnknownPrefixReturnsNil
#[test]
fn unknown_provider_prefix_falls_through_to_regular_resolution() {
    let (_file, state, _repo) = fixture();
    let target = resolve_model(&state, "zzz-unknown/model")
        .expect("unknown prefix still resolves as explicit provider");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("zzz-unknown", "model")
    );
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_UnresolvableReturnsError
#[test]
fn unresolvable_bare_model_errors_without_common_connections() {
    let (_file, state, _repo) = fixture();
    assert!(resolve_model(&state, "gemini-unknown-model").is_err());
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_WebComboBareProviderNames
#[test]
fn web_combo_bare_provider_names_are_normalized() {
    let (_file, state, repo) = fixture();
    combo(
        repo.as_ref(),
        "search",
        "my-search-combo",
        &["exa", "serper", "tavily"],
    );
    repo.db()
        .with(|conn| {
            conn.execute("UPDATE combos SET kind='webSearch' WHERE id='search'", [])
                .expect("set search kind");
            Ok(())
        })
        .expect("set web search kind");
    let search = resolve_model(&state, "my-search-combo").expect("web search combo");
    assert_eq!(
        search.combo_models,
        ["exa/search", "serper/search", "tavily/search"]
    );

    combo(
        repo.as_ref(),
        "fetch",
        "my-fetch-combo",
        &["exa", "firecrawl"],
    );
    repo.db()
        .with(|conn| {
            conn.execute("UPDATE combos SET kind='webFetch' WHERE id='fetch'", [])
                .expect("set fetch kind");
            Ok(())
        })
        .expect("set web fetch kind");
    let fetch = resolve_model(&state, "my-fetch-combo").expect("web fetch combo");
    assert_eq!(fetch.combo_models, ["exa/fetch", "firecrawl/fetch"]);
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_CommonProviderFallback
#[test]
fn resolves_bare_model_through_common_provider_connection() {
    let (_file, state, repo) = fixture();
    connection(&repo, "deepseek-conn", "deepseek", "DeepSeek");
    let target = resolve_model(&state, "deepseek-chat").expect("common-provider fallback");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_ComboWithNestedComboName
#[test]
fn resolves_combo_with_nested_combo_name_to_flat_leaves() {
    let (_file, state, repo) = fixture();
    combo(&repo, "inner", "inner-only", &["deepseek/deepseek-chat"]);
    combo(
        &repo,
        "outer",
        "combo-wombo",
        &["inner-only", "deepseek/deepseek-chat"],
    );
    let target = resolve_model(&state, "combo-wombo").expect("nested combo");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
    assert_eq!(target.combo_models, ["deepseek/deepseek-chat"]);
}

// go: internal/handlers/chat/resolution_test.go::TestFlattenComboModels_ExpandsNested
#[test]
fn expands_nested_combo_models() {
    let (_file, state, repo) = fixture();
    combo(
        &repo,
        "inner",
        "free-tier",
        &["opencode/ling-3.0-flash-free", "gemini/gemini-3.5-flash"],
    );
    combo(&repo, "outer", "outer", &["free-tier", "openai/gpt-4"]);
    let target = resolve_model(&state, "outer").expect("resolve nested combo");
    assert_eq!(
        target.combo_models,
        [
            "opencode/ling-3.0-flash-free",
            "gemini/gemini-3.5-flash",
            "openai/gpt-4"
        ]
    );
}

// go: internal/handlers/chat/resolution_test.go::TestFlattenComboModels_DeeplyNested
#[test]
fn expands_deeply_nested_combo_models() {
    let (_file, state, repo) = fixture();
    combo(
        &repo,
        "base",
        "base-combo",
        &[
            "antigravity/gemini-3.7-flash-high",
            "antigravity/gemini-pro-agent",
        ],
    );
    combo(
        &repo,
        "middle",
        "mid-combo",
        &["base-combo", "opencode/deepseek-v4-flash-free"],
    );
    combo(
        &repo,
        "outer",
        "super-combo",
        &["mid-combo", "openai/gpt-4o"],
    );
    let target = resolve_model(&state, "super-combo").expect("deep nested combo");
    assert_eq!(
        target.combo_models,
        [
            "antigravity/gemini-3.7-flash-high",
            "antigravity/gemini-pro-agent",
            "opencode/deepseek-v4-flash-free",
            "openai/gpt-4o"
        ]
    );
}

// go: internal/handlers/chat/resolution_test.go::TestFlattenComboModels_DedupesConsecutive
#[test]
fn deduplicates_consecutive_nested_combo_leaves() {
    let (_file, state, repo) = fixture();
    combo(&repo, "inner", "inner-only", &["deepseek/deepseek-chat"]);
    combo(
        &repo,
        "outer",
        "outer",
        &["inner-only", "deepseek/deepseek-chat"],
    );
    let target = resolve_model(&state, "outer").expect("resolve duplicate combo");
    assert_eq!(target.combo_models, ["deepseek/deepseek-chat"]);
}

// go: internal/handlers/chat/resolution_test.go::TestFlattenComboModels_Cycle
#[test]
fn rejects_combo_cycle_without_concrete_models() {
    let (_file, state, repo) = fixture();
    combo(&repo, "a", "combo-a", &["combo-b"]);
    combo(&repo, "b", "combo-b", &["combo-a"]);
    assert!(resolve_model(&state, "combo-a").is_err());
}

// go: internal/handlers/chat/resolution_test.go::TestFlattenComboModels_GracefulCycleRecovery
#[test]
fn retains_concrete_leaf_while_recovering_combo_cycle() {
    let (_file, state, repo) = fixture();
    combo(
        &repo,
        "self",
        "combo-self",
        &["combo-self", "antigravity/gemini-3.7-flash"],
    );
    let target = resolve_model(&state, "combo-self").expect("recover self-cycle");
    assert_eq!(target.combo_models, ["antigravity/gemini-3.7-flash"]);
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModelEntry_ValidProviderSlashModel
#[test]
fn model_entry_provider_slash_resolves() {
    let (_file, state, _repo) = fixture();
    let target = resolve_model(&state, "deepseek/deepseek-chat").expect("model entry");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModelEntry_NoSlashReturnsNil
#[test]
fn unknown_bare_model_is_not_treated_as_combo_or_provider() {
    let (_file, state, _repo) = fixture();
    assert!(resolve_model(&state, "no-such-combo-name").is_err());
}

// go: internal/handlers/chat/codex_slug_routing_test.go::TestCodexOnlyModelSlug
#[test]
fn codex_only_slug_matches_expected_models() {
    let (_file, state, _repo) = fixture();
    for (model, expected) in [
        ("gpt-5.6-terra", true),
        ("gpt-5.4-mini", true),
        ("gpt-5.5", false),
        ("gpt-6.1-sol", true),
        ("gpt-6-astra", true),
        ("gpt-6-sol[1m]", true),
        ("gpt-daybreak-blue-latest", true),
        ("gpt-reserve", true),
        ("gpt-4o", false),
        ("gpt-4-turbo", false),
        ("gpt-3.5-turbo", false),
        ("gpt-4.1-mini", false),
        ("gpt-5", false),
        ("gpt-6", false),
        ("claude-sonnet-5", false),
        ("", false),
        ("   ", false),
    ] {
        let got = resolve_model(&state, model).is_ok_and(|target| target.provider == "codex");
        assert_eq!(got, expected, "{model}");
    }
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_BareCodexAutoReview
#[test]
fn resolves_bare_codex_model() {
    let (_file, state, _repo) = fixture();
    let target = resolve_model(&state, "codex-auto-review").expect("codex model");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("codex", "codex-auto-review")
    );
}

// go: internal/handlers/chat/codex_slug_routing_test.go::TestResolveModel_BareCodexSlugWithoutRepo
#[test]
fn bare_codex_slugs_resolve_without_catalog_match() {
    let (_file, state, _repo) = fixture();
    for model in [
        "gpt-5.6-terra",
        "gpt-6-astra",
        "gpt-6.3-astra",
        "gpt-reserve",
    ] {
        let target = resolve_model(&state, model).expect("bare Codex slug");
        assert_eq!(target.provider, "codex", "{model}");
        assert_eq!(target.model, model, "{model}");
    }
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_StandardPrefixes
#[test]
fn resolves_standard_provider_prefixes() {
    let (_file, state, _repo) = fixture();
    for (input, provider, model) in [
        ("oc/space-bunny-free", "opencode", "space-bunny-free"),
        (
            "ag/gemini-3.8-flash-high",
            "antigravity",
            "gemini-3.8-flash-high",
        ),
        (
            "antigravity/gemini-3.8-flash",
            "antigravity",
            "gemini-3.8-flash",
        ),
    ] {
        let target = resolve_model(&state, input).expect("standard prefix");
        assert_eq!(
            (target.provider.as_str(), target.model.as_str()),
            (provider, model)
        );
    }
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_StrictProviderIsolation
#[test]
fn keeps_explicit_provider_isolated() {
    let (_file, state, _repo) = fixture();
    let target =
        resolve_model(&state, "ag/muse-spark-1.3-contributor-free").expect("antigravity model");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("antigravity", "muse-spark-1.3-contributor-free")
    );
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_ComboWinsOverCodexSlugInference
#[test]
fn combo_precedes_codex_slug_inference() {
    let (_file, state, repo) = fixture();
    for id in ["gpt-5.2-codex", "gpt-5.3-codex"] {
        combo(&repo, &format!("cursor-{id}"), id, &[&format!("cu/{id}")]);
        let target = resolve_model(&state, id).expect("combo slug");
        assert_eq!(target.provider, "cursor");
        assert_eq!(target.combo_models, [format!("cu/{id}")]);
    }
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_CodexSlugStillResolvesWithoutCombo
#[test]
fn codex_slug_resolves_without_combo() {
    let (_file, state, _repo) = fixture();
    let target = resolve_model(&state, "gpt-5.3-codex").expect("codex slug");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("codex", "gpt-5.3-codex")
    );
    assert!(target.combo_models.is_empty());
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModelEntry_NestedCombo
#[test]
fn nested_combo_is_resolvable_as_outer_target() {
    let (_file, state, repo) = fixture();
    combo(
        repo.as_ref(),
        "inner",
        "inner-combo",
        &["deepseek/deepseek-chat"],
    );
    combo(
        repo.as_ref(),
        "outer",
        "free-tier",
        &["inner-combo", "deepseek/deepseek-chat"],
    );
    let target = resolve_model(&state, "free-tier").expect("nested combo entry");
    assert_eq!(target.provider, "deepseek");
    assert_eq!(target.combo_models, ["deepseek/deepseek-chat"]);
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModelEntry_AliasResolved
#[test]
fn aliased_provider_prefix_resolves_as_model_entry() {
    let (_file, state, _repo) = fixture();
    let target = resolve_model(&state, "ds/deepseek-chat").expect("aliased provider entry");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
}

// go: internal/handlers/chat/resolution_test.go::TestResolvePrefixProvider_ResolvesConnection
#[test]
fn custom_node_prefix_pins_first_active_connection() {
    let (_file, state, repo) = fixture();
    let mut node = Obj::new();
    node.insert("prefix".into(), json!("bn"));
    repo.create_provider_node(
        "openai-compatible-chat-bn",
        Some("openai-compatible"),
        Some("Bun Node"),
        &node,
    )
    .expect("provider node");
    connection(repo.as_ref(), "conn-bn", "openai-compatible-chat-bn", "Bun");
    let target = resolve_model(&state, "bn/claude-sonnet-4.5").expect("custom node prefix");
    assert_eq!(target.provider, "openai-compatible-chat-bn");
    assert_eq!(target.connection_id, "conn-bn");
    assert_eq!(target.model, "claude-sonnet-4.5");
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_CustomPrefixShadowing_BuiltinAlias
#[test]
fn custom_prefix_takes_precedence_over_builtin_provider_alias() {
    let (_file, state, repo) = fixture();
    let mut node = Obj::new();
    node.insert("prefix".into(), json!("oa"));
    repo.create_provider_node(
        "openai-compatible-chat-f494",
        Some("openai-compatible"),
        Some("Custom OA"),
        &node,
    )
    .expect("provider node");
    connection(
        repo.as_ref(),
        "conn-custom-oa",
        "openai-compatible-chat-f494",
        "Custom OA Conn",
    );
    let target = resolve_model(&state, "oa/deepseek-v4-flash").expect("custom alias prefix");
    assert_eq!(target.provider, "openai-compatible-chat-f494");
    assert_eq!(target.connection_id, "conn-custom-oa");
    assert_eq!(target.model, "deepseek-v4-flash");
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_CustomPrefix_NoConnections_ReportsNodeID
#[test]
fn custom_prefix_without_connection_keeps_custom_node_id() {
    let (_file, state, repo) = fixture();
    let mut node = Obj::new();
    node.insert("prefix".into(), json!("oa"));
    repo.create_provider_node(
        "openai-compatible-chat-f494",
        Some("openai-compatible"),
        Some("Custom OA"),
        &node,
    )
    .expect("provider node");
    let target = resolve_model(&state, "oa/deepseek-v4-flash").expect("custom alias prefix");
    assert_eq!(target.provider, "openai-compatible-chat-f494");
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModelEntry_ConnectionNameAndIDPrefix
#[test]
fn connection_name_and_id_prefix_resolve_to_connection() {
    let (_file, state, repo) = fixture();
    connection(
        repo.as_ref(),
        "conn-mistral-vibe",
        "mistral",
        "Mistral Vibe",
    );
    connection(repo.as_ref(), "conn-mistral-api", "mistral", "Mistral API");
    for (prefix, expected_id) in [
        ("Mistral Vibe", "conn-mistral-vibe"),
        ("mistral-vibe", "conn-mistral-vibe"),
        ("conn-mistral-vibe", "conn-mistral-vibe"),
        ("Mistral API", "conn-mistral-api"),
        ("mistral-api", "conn-mistral-api"),
    ] {
        let target = resolve_model(&state, &format!("{prefix}/codestral-latest"))
            .expect("connection prefix");
        assert_eq!(target.provider, "mistral");
        assert_eq!(target.model, "codestral-latest");
        assert_eq!(target.connection_id, expected_id);
    }
    assert_eq!(
        resolve_model(&state, "mistral/codestral-latest")
            .expect("provider prefix")
            .connection_id,
        ""
    );
}

// go: internal/handlers/chat/resolution_test.go::TestResolveModel_BareClaudeFallbackToOAuth
#[test]
fn bare_claude_uses_active_oauth_provider_only_when_needed() {
    let (_file, state, repo) = fixture();
    let target =
        resolve_model(&state, "claude-sonnet-5-5").expect("bare Claude without connections");
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("anthropic", "claude-sonnet-5-5")
    );
    connection(&repo, "claude-oauth", "claude", "Claude OAuth");
    let target = resolve_model(&state, "claude-sonnet-5-5").expect("Claude OAuth connection");
    assert_eq!(target.provider, "claude");
    connection(&repo, "anthropic-api", "anthropic", "Anthropic API");
    let target = resolve_model(&state, "claude-sonnet-5-5").expect("Anthropic connection");
    assert_eq!(target.provider, "anthropic");
    let explicit = resolve_model(&state, "anthropic/claude-sonnet-5-5").expect("explicit provider");
    assert_eq!(explicit.provider, "anthropic");
}
