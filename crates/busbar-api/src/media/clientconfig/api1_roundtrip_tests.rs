use super::*;
use serde_json::Value;

fn options(home: &std::path::Path) -> Options {
    Options {
        home: home.to_string_lossy().into_owned(),
        base_url: "http://localhost:20130".into(),
        api_key: "sk-test-123".into(),
        model: "cc/claude-sonnet-5-5".into(),
        ..Options::default()
    }
}

fn seed(path: &std::path::Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

#[test]
// go: internal/clientconfig/opencode_droid_test.go::TestOpenCodeResetKeepsForeignKey
fn opencode_reset_preserves_foreign_model_and_agent_model() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::OpenCode.paths(&opts).unwrap().remove(0);
    seed(
        &target.path,
        r#"{"model":"anthropic/claude","agent":{"explorer":{"model":"anthropic/claude"}}}"#,
    );
    Tool::OpenCode.reset(&opts).unwrap();
    let config: Value = serde_json::from_slice(&std::fs::read(target.path).unwrap()).unwrap();
    assert_eq!(config["model"], "anthropic/claude");
    assert_eq!(config["agent"]["explorer"]["model"], "anthropic/claude");
}

#[test]
// go: internal/clientconfig/crush_pi_omp_test.go::TestOmpKeepsFileWithOtherKeys
fn omp_reset_keeps_foreign_keys_and_file() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::Omp.paths(&opts).unwrap().remove(0);
    seed(&target.path, "theme: dark\nproviders:\n  \"busbar\":\n    baseUrl: http://old\n");
    Tool::Omp.apply(&opts).unwrap();
    Tool::Omp.reset(&opts).unwrap();
    let reset = std::fs::read_to_string(&target.path).unwrap();
    assert!(reset.contains("theme: dark"));
    assert!(!reset.contains("busbar"));
    assert!(target.path.exists());
}



#[test]
// go: internal/clientconfig/crush_pi_omp_test.go::TestCrushRoundTrip
fn crush_apply_reset_preserves_foreign_provider_and_config() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "m".into();
    let target = Tool::Crush.paths(&opts).unwrap().remove(0);
    seed(&target.path, r#"{"$schema":"x","providers":{"other":{"type":"y"}}}"#);
    Tool::Crush.apply(&opts).unwrap();
    let configured = std::fs::read_to_string(&target.path).unwrap();
    for expected in ["openai-compat", "http://localhost:20130/v1", "sk-test-123", "128000", "other"] {
        assert!(configured.contains(expected), "missing {expected}: {configured}");
    }
    Tool::Crush.reset(&opts).unwrap();
    let reset = std::fs::read_to_string(&target.path).unwrap();
    assert!(!reset.contains("busbar"));
    assert!(reset.contains("other"));
    assert!(target.path.exists());
}

#[test]
// go: internal/clientconfig/crush_pi_omp_test.go::TestPiMergeKeepsForeignFields
fn pi_apply_merges_provider_fields_and_preserves_existing_user_values() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "m".into();
    let target = Tool::Pi.paths(&opts).unwrap().remove(0);
    seed(&target.path, r#"{"providers":{"busbar":{"userField":"keep-me"}}}"#);
    Tool::Pi.apply(&opts).unwrap();
    let configured = std::fs::read_to_string(&target.path).unwrap();
    for expected in ["keep-me", "http://localhost:20130/v1", "sk-test-123", "openai-completions", "128000"] {
        assert!(configured.contains(expected), "missing {expected}: {configured}");
    }
}

#[test]
// go: internal/clientconfig/crush_pi_omp_test.go::TestOmpDeletesEmptyFileOnReset
fn omp_reset_removes_file_when_it_contains_only_our_provider() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::Omp.paths(&opts).unwrap().remove(0);
    seed(&target.path, "providers:\n  \"busbar\":\n    baseUrl: http://old\n");
    Tool::Omp.apply(&opts).unwrap();
    assert!(std::fs::read_to_string(&target.path).unwrap().contains("http://localhost:20130/v1"));
    Tool::Omp.reset(&opts).unwrap();
    assert!(!target.path.exists());
}


#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeRoundTrip
fn claude_round_trip_preserves_foreign_settings() {
    let home = tempfile::tempdir().unwrap();
    let options = options(home.path());
    let target = Tool::Claude.paths(&options).unwrap().remove(0);
    let original = "{\n  // my own note\n  \"theme\": \"dark\",\n  \"env\": {\n    \"ANTHROPIC_MODEL\": \"keep-me\",\n    \"HTTP_PROXY\": \"http://proxy.local:8080\"\n  }\n}\n";
    seed(&target.path, original);
    assert!(Tool::Claude.apply(&options).unwrap().changed);
    let after = std::fs::read_to_string(&target.path).unwrap();
    for expected in [
        "// my own note",
        "\"theme\": \"dark\"",
        "\"ANTHROPIC_MODEL\": \"keep-me\"",
        "\"HTTP_PROXY\": \"http://proxy.local:8080\"",
        "\"ANTHROPIC_BASE_URL\": \"http://localhost:20130/v1\"",
        "\"ANTHROPIC_AUTH_TOKEN\": \"sk-test-123\"",
        "\"hasCompletedOnboarding\": true",
    ] {
        assert!(after.contains(expected), "missing {expected}:\n{after}");
    }
    Tool::Claude.reset(&options).unwrap();
    let reset = std::fs::read_to_string(target.path).unwrap();
    for removed in CLAUDE_ENV_KEYS {
        assert!(!reset.contains(removed), "kept {removed}");
    }
    for kept in [
        "// my own note",
        "\"theme\": \"dark\"",
        "\"ANTHROPIC_MODEL\": \"keep-me\"",
        "\"HTTP_PROXY\": \"http://proxy.local:8080\"",
        "\"hasCompletedOnboarding\": true",
    ] {
        assert!(reset.contains(kept), "lost {kept}:\n{reset}");
    }
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeTierPrecedence
fn claude_tiers_use_precedence_and_leave_existing_unselected_values() {
    for (tiers, server_tiers, expected, absent) in [
        (
            BTreeMap::from([("opus".to_owned(), "from-flag".to_owned())]),
            BTreeMap::from([("opus".to_owned(), "from-server".to_owned())]),
            vec![("ANTHROPIC_DEFAULT_OPUS_MODEL", "from-flag")],
            vec![],
        ),
        (
            BTreeMap::new(),
            BTreeMap::from([("sonnet".to_owned(), "from-server".to_owned())]),
            vec![("ANTHROPIC_DEFAULT_SONNET_MODEL", "from-server")],
            vec![],
        ),
        (
            BTreeMap::new(),
            BTreeMap::from([("haiku".to_owned(), "   ".to_owned())]),
            vec![],
            vec![("ANTHROPIC_DEFAULT_HAIKU_MODEL", "user-set")],
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut opts = options(home.path());
        opts.tiers = tiers;
        opts.server_tiers = server_tiers;
        let target = Tool::Claude.paths(&opts).unwrap().remove(0);
        seed(
            &target.path,
            "{\"env\":{\"ANTHROPIC_DEFAULT_HAIKU_MODEL\":\"user-set\"}}\n",
        );
        Tool::Claude.apply(&opts).unwrap();
        let contents = std::fs::read_to_string(target.path).unwrap();
        for (key, value) in expected {
            assert!(
                contents.contains(&format!("\"{key}\": \"{value}\"")),
                "missing {key}={value}: {contents}"
            );
        }
        for (key, value) in absent {
            assert!(
                contents.contains(&format!("\"{key}\":\"{value}\"")),
                "lost preexisting {key}: {contents}"
            );
        }
    }
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeApplyIsIdempotent
fn claude_apply_is_idempotent() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::Claude.paths(&opts).unwrap().remove(0);
    assert!(Tool::Claude.apply(&opts).unwrap().changed);
    let before = std::fs::read_to_string(&target.path).unwrap();
    let second = Tool::Claude.apply(&opts).unwrap();
    assert!(!second.changed && second.backups.is_empty());
    assert_eq!(std::fs::read_to_string(target.path).unwrap(), before);
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeRefusesMalformedFile
fn claude_refuses_malformed_file_without_mutation() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::Claude.paths(&opts).unwrap().remove(0);
    let broken = "{\"env\": {\"A\": ";
    seed(&target.path, broken);
    assert!(Tool::Claude.apply(&opts).is_err());
    assert_eq!(std::fs::read_to_string(target.path).unwrap(), broken);
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeReset_RemovesModelAndAutoCompactWindow
fn claude_reset_removes_model_and_compact_window() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "m".into();
    opts.auto_compact_window = "200000".into();
    let target = Tool::Claude.paths(&opts).unwrap().remove(0);
    Tool::Claude.apply(&opts).unwrap();
    Tool::Claude.reset(&opts).unwrap();
    let content = std::fs::read_to_string(target.path).unwrap();
    assert!(!content.contains("\"model\""));
    assert!(!content.contains("autoCompactWindow"));
    assert!(!content.contains("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeApply_ClearingModelPreservesForeignModel
fn claude_clearing_model_preserves_foreign_model() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    let target = Tool::Claude.paths(&opts).unwrap().remove(0);
    seed(
        &target.path,
        "{\"env\":{\"ANTHROPIC_BASE_URL\":\"https://foreign.example/api\"},\"model\":\"foreign/model\"}\n",
    );
    opts.model.clear();
    Tool::Claude.apply(&opts).unwrap();
    let contents = std::fs::read_to_string(target.path).unwrap();
    assert!(contents.contains("foreign/model"));
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeApply_ClearingModelDeletesWhenPointingAtGateway
fn claude_clearing_model_deletes_gateway_model() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    let target = Tool::Claude.paths(&opts).unwrap().remove(0);
    seed(
        &target.path,
        "{\"env\":{\"ANTHROPIC_BASE_URL\":\"http://localhost:20130/v1\"},\"model\":\"busbar/model\"}\n",
    );
    opts.model.clear();
    Tool::Claude.apply(&opts).unwrap();
    assert!(
        !std::fs::read_to_string(target.path)
            .unwrap()
            .contains("busbar/model")
    );
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeReset_PreservesCustomModelWhenNotPointingAtUs
fn claude_reset_preserves_unmanaged_custom_model() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::Claude.paths(&opts).unwrap().remove(0);
    seed(&target.path, "{\n\t\t\"model\": \"user-custom-model\",\n\t\t\"theme\": \"dark\"\n\t}");

    Tool::Claude.reset(&Options { home: home.path().to_string_lossy().into_owned(), ..Options::default() }).unwrap();
    let reset = std::fs::read_to_string(target.path).unwrap();
    assert!(reset.contains(r#""model": "user-custom-model""#));
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeReset_PreservesCustomModelWithForeignBaseURL
fn claude_reset_preserves_custom_model_for_each_foreign_base_url() {
    for base_url in [
        "https://api.anthropic.com",
        "https://api.anthropic.com/v1",
        "http://localhost:8080/v1",
        "https://my-other-proxy.com",
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut opts = options(home.path());
        opts.base_url = "http://127.0.0.1:20130".into();
        let target = Tool::Claude.paths(&opts).unwrap().remove(0);
        seed(
            &target.path,
            &format!("{{\n\t\t\"model\": \"user-custom-model\",\n\t\t\"env\": {{\n\t\t\t\"ANTHROPIC_BASE_URL\": \"{base_url}\"\n\t\t}}\n\t}}"),
        );

        Tool::Claude.reset(&opts).unwrap();
        let reset = std::fs::read_to_string(target.path).unwrap();
        assert!(reset.contains(r#""model": "user-custom-model""#), "{base_url}: {reset}");
    }
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeReset_RemovesModelWhenPointingAtGateway
fn claude_reset_removes_model_for_each_gateway_base_url() {
    for base_url in [
        "http://127.0.0.1:20130/v1",
        "http://127.0.0.1:20130",
        "http://localhost:20130/v1",
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut opts = options(home.path());
        opts.base_url = "http://127.0.0.1:20130".into();
        let target = Tool::Claude.paths(&opts).unwrap().remove(0);
        seed(
            &target.path,
            &format!(r#"{{"model":"gateway-model","env":{{"ANTHROPIC_BASE_URL":"{base_url}"}}}}"#),
        );

        Tool::Claude.reset(&opts).unwrap();
        let reset = std::fs::read_to_string(target.path).unwrap();
        assert!(!reset.contains(r#""model""#), "{base_url}: {reset}");
    }
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeReset_DecisiveKnownBaseURL
fn claude_reset_does_not_infer_gateway_from_foreign_url_port() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.base_url = "http://127.0.0.1:20999".into();
    let target = Tool::Claude.paths(&opts).unwrap().remove(0);
    seed(
        &target.path,
        "{\n\t\t\"model\": \"keep-this-foreign-model\",\n\t\t\"env\": {\n\t\t\t\"ANTHROPIC_BASE_URL\": \"http://foreign-site.com:20130/v1\"\n\t\t}\n\t}",
    );

    Tool::Claude.reset(&opts).unwrap();
    let reset = std::fs::read_to_string(target.path).unwrap();
    assert!(reset.contains(r#""model": "keep-this-foreign-model""#));
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeUnpinnedSonnetDefaults
fn claude_unpinned_sonnet_defaults_and_respects_both_pins_and_existing_values() {
    // Go applies with Home, BaseURL and APIKey only: no model, so the default can only come from the tier.
    let bare = |home: &std::path::Path| Options { model: String::new(), ..options(home) };
    let home = tempfile::tempdir().unwrap();
    let opts = bare(home.path());
    Tool::Claude.apply(&opts).unwrap();
    let defaulted = std::fs::read_to_string(Tool::Claude.paths(&opts).unwrap()[0].path.clone()).unwrap();
    assert!(defaulted.contains(r#""ANTHROPIC_DEFAULT_SONNET_MODEL": "cc/claude-sonnet-5-5""#));

    for (flag_tier, server_tier, expected) in [
        (Some("cc/from-flag"), None, "cc/from-flag"),
        (None, Some("cc/claude-sonnet-4-6"), "cc/claude-sonnet-4-6"),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut opts = bare(home.path());
        if let Some(model) = flag_tier {
            opts.tiers.insert("sonnet".into(), model.into());
        }
        if let Some(model) = server_tier {
            opts.server_tiers.insert("sonnet".into(), model.into());
        }
        Tool::Claude.apply(&opts).unwrap();
        let content = std::fs::read_to_string(Tool::Claude.paths(&opts).unwrap()[0].path.clone()).unwrap();
        assert!(content.contains(&format!(r#""ANTHROPIC_DEFAULT_SONNET_MODEL": "{expected}""#)));
        assert!(!content.contains("cc/claude-sonnet-5-5"));
    }

    let home = tempfile::tempdir().unwrap();
    let opts = bare(home.path());
    let target = Tool::Claude.paths(&opts).unwrap().remove(0);
    seed(&target.path, "{\"env\": {\"ANTHROPIC_DEFAULT_SONNET_MODEL\": \"my-own\"}}\n");
    Tool::Claude.apply(&opts).unwrap();
    let content = std::fs::read_to_string(target.path).unwrap();
    assert!(content.contains(r#""ANTHROPIC_DEFAULT_SONNET_MODEL": "my-own""#));
    assert!(!content.contains("cc/claude-sonnet-5-5"));
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeApply_GuardsExistingAuthToken
fn claude_apply_preserves_existing_auth_tokens_and_updates_missing_tokens() {
    let env_seed = |url: &str, token: &str| {
        format!("{{\n\t\"env\": {{\n\t\t\"ANTHROPIC_BASE_URL\": \"{url}\",\n\t\t\"ANTHROPIC_AUTH_TOKEN\": \"{token}\"\n\t}}\n}}")
    };
    for (name, seed_text, api_key, want_token, want_also) in [
        (
            "an operator token survives a managed write",
            Some(env_seed("https://api.anthropic.com/v1", "operator-direct-key")),
            "router-issued-key",
            "operator-direct-key",
            vec![r#""ANTHROPIC_BASE_URL": "http://127.0.0.1:20130/v1""#],
        ),
        (
            "an earlier router token survives a later managed write",
            Some(env_seed("http://127.0.0.1:20130/v1", "earlier-key")),
            "router-issued-key",
            "earlier-key",
            vec![],
        ),
        (
            "an empty token counts as absent",
            Some(env_seed("http://127.0.0.1:20130/v1", "")),
            "router-issued-key",
            "router-issued-key",
            vec![],
        ),
        (
            "an absent token gains the router key on connect",
            Some(r#"{"env": {"ANTHROPIC_BASE_URL": "https://api.anthropic.com/v1"}}"#.to_owned()),
            "router-issued-key",
            "router-issued-key",
            vec![],
        ),
        ("no file at all still writes the router key", None, "router-issued-key", "router-issued-key", vec![]),
        ("no key in options writes no token", None, "", "", vec![]),
    ] {
        let home = tempfile::tempdir().unwrap();
        let opts = Options {
            model: String::new(),
            base_url: "http://127.0.0.1:20130".into(),
            api_key: api_key.into(),
            ..options(home.path())
        };
        let target = Tool::Claude.paths(&opts).unwrap().remove(0);
        if let Some(text) = &seed_text {
            seed(&target.path, text);
        }

        Tool::Claude.apply(&opts).unwrap();
        let after = std::fs::read_to_string(target.path).unwrap();
        if want_token.is_empty() {
            assert!(!after.contains("ANTHROPIC_AUTH_TOKEN"), "{name}: no key in options, yet a token was written:\n{after}");
            continue;
        }
        assert!(
            after.contains(&format!(r#""ANTHROPIC_AUTH_TOKEN": "{want_token}""#)),
            "{name}: token {want_token:?} did not survive the managed write:\n{after}"
        );
        for also in want_also {
            assert!(after.contains(also), "{name}: missing {also} (the guard must only narrow the token edit):\n{after}");
        }
    }
}

#[test]
// go: internal/clientconfig/codex_test.go::TestCodexRoundTrip
fn codex_round_trip_preserves_foreign_config_and_removes_router_settings() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "cc/claude-sonnet-5-5".into();
    opts.api_key = "sk-codex-1".into();
    let target = Tool::Codex.paths(&opts).unwrap().remove(0);
    let original = "# my codex config\nmodel = \"gpt-5\"\napproval_policy = \"on-request\"\n\n[agents]\nmax_threads = 4\n";
    seed(&target.path, original);

    assert!(Tool::Codex.apply(&opts).unwrap().changed);
    let configured = std::fs::read_to_string(&target.path).unwrap();
    for expected in [
        "# my codex config", "approval_policy = \"on-request\"", "max_threads = 4",
        "model = \"cc/claude-sonnet-5-5\"", "model_provider = \"busbar\"",
        "[model_providers.busbar]", "name = \"Busbar\"", "base_url = \"http://localhost:20130/v1\"",
        "wire_api = \"responses\"", "Authorization = \"Bearer sk-codex-1\"",
    ] {
        assert!(configured.contains(expected), "missing {expected}: {configured}");
    }
    assert_eq!(configured.matches("Authorization").count(), 1);

    Tool::Codex.reset(&Options { home: home.path().to_string_lossy().into_owned(), ..Options::default() }).unwrap();
    let reset = std::fs::read_to_string(target.path).unwrap();
    assert!(!reset.contains("busbar"), "{reset}");
    assert!(!reset.contains("model = \"cc/claude-sonnet-5-5\""));
    assert!(!reset.contains("model_provider = \"busbar\""));
    for preserved in ["# my codex config", "approval_policy = \"on-request\"", "max_threads = 4"] {
        assert!(reset.contains(preserved), "lost {preserved}: {reset}");
    }
}

#[test]
// go: internal/clientconfig/codex_test.go::TestCodexResetKeepsForeignProvider
fn codex_reset_preserves_foreign_provider_and_model() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::Codex.paths(&opts).unwrap().remove(0);
    seed(&target.path, "model = \"gpt-5\"\nmodel_provider = \"openai\"\n");

    Tool::Codex.reset(&opts).unwrap();
    let reset = std::fs::read_to_string(target.path).unwrap();
    assert!(reset.contains("model = \"gpt-5\""), "{reset}");
    assert!(reset.contains("model_provider = \"openai\""), "{reset}");
}

#[test]
// go: internal/clientconfig/claude_test.go::TestClaudeCurrent_DoesNotLeakApiKey
fn claude_current_reports_key_presence_without_secret() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    Tool::Claude.apply(&opts).unwrap();
    let current = Tool::Claude.current(&opts).unwrap();
    assert_eq!(current["hasApiKey"], true);
    assert!(current.to_string().find("sk-test-123").is_none());
}

#[test]
// go: internal/clientconfig/codex_test.go::TestCodexApplyIsIdempotent
fn codex_apply_is_idempotent() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    assert!(Tool::Codex.apply(&opts).unwrap().changed);
    assert!(!Tool::Codex.apply(&opts).unwrap().changed);
}

#[test]
// go: internal/clientconfig/codex_test.go::TestCodexApplyDropsLegacySubagentKey
fn codex_apply_drops_legacy_subagent_key() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::Codex.paths(&opts).unwrap().remove(0);
    seed(&target.path, "[agents]\nsubagent = \"legacy\"\n");
    Tool::Codex.apply(&opts).unwrap();
    assert!(
        !std::fs::read_to_string(target.path)
            .unwrap()
            .contains("subagent")
    );
}

#[test]
// go: internal/clientconfig/codex_test.go::TestCodexRefusesMalformedFile
fn codex_refuses_malformed_file_without_mutation() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::Codex.paths(&opts).unwrap().remove(0);
    let broken = "model = \n[[[";
    seed(&target.path, broken);
    assert!(Tool::Codex.apply(&opts).is_err());
    assert_eq!(std::fs::read_to_string(target.path).unwrap(), broken);
}

#[test]
// go: internal/clientconfig/opencode_droid_test.go::TestOpenCodeRoundTrip
fn opencode_round_trip_preserves_schema_and_removes_gateway_config() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "cc/claude-sonnet-5-5".into();
    let target = Tool::OpenCode.paths(&opts).unwrap().remove(0);
    seed(
        &target.path,
        "{\n  // my providers\n  \"$schema\": \"https://opencode.ai/config.json\",\n  \"provider\": {\"other\": {}}\n}\n",
    );
    Tool::OpenCode.apply(&opts).unwrap();
    let content = std::fs::read_to_string(&target.path).unwrap();
    assert!(content.contains("busbar/cc/claude-sonnet-5-5"));
    assert!(!content.contains("busbar/busbar/"));
    Tool::OpenCode.reset(&opts).unwrap();
    let reset = std::fs::read_to_string(target.path).unwrap();
    assert!(!reset.contains("busbar"));
    assert!(
        reset.contains("// my providers") && reset.contains("$schema") && reset.contains("other")
    );
}

#[test]
// go: internal/clientconfig/opencode_droid_test.go::TestDroidApplyReindexes
fn droid_apply_reindexes_foreign_models_after_ours() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    let target = Tool::Droid.paths(&opts).unwrap().remove(0);
    seed(
        &target.path,
        r#"{"customModels":[{"id":"foreign","index":8}]}"#,
    );
    Tool::Droid.apply(&opts).unwrap();
    let content: Value =
        serde_json::from_str(&std::fs::read_to_string(target.path).unwrap()).unwrap();
    assert_eq!(content["customModels"][0]["index"], 0);
    assert_eq!(content["customModels"][1]["id"], "foreign");
    assert_eq!(content["customModels"][1]["index"], 1);
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestCodexWritesLimitKeysAsIntegers
fn codex_writes_limit_values_as_integers() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "glm/glm-5.3".into();
    opts.model_limits.insert(
        opts.model.clone(),
        ModelLimits {
            context_window: 1_000_000,
            max_output: 128_000,
        },
    );
    Tool::Codex.apply(&opts).unwrap();
    let content =
        std::fs::read_to_string(Tool::Codex.paths(&opts).unwrap()[0].path.clone()).unwrap();
    for expected in [
        "model_context_window = 1000000",
        "model_auto_compact_token_limit = 900000",
        "model_max_output_tokens = 128000",
    ] {
        assert!(content.contains(expected), "missing {expected}: {content}");
    }
    Tool::Codex.reset(&opts).unwrap();
    let reset = std::fs::read_to_string(Tool::Codex.paths(&opts).unwrap()[0].path.clone()).unwrap();
    assert!(
        !reset.contains("model_context_window")
            && !reset.contains("model_auto_compact_token_limit")
            && !reset.contains("model_max_output_tokens")
    );
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestCodexReplacesExistingLimitKey
fn codex_replaces_existing_limit_keys() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "m".into();
    opts.model_limits.insert(
        "m".into(),
        ModelLimits {
            context_window: 400_000,
            max_output: 0,
        },
    );
    let target = Tool::Codex.paths(&opts).unwrap().remove(0);
    seed(
        &target.path,
        "model_context_window = 5\nmodel_auto_compact_token_limit = 4\n",
    );
    Tool::Codex.apply(&opts).unwrap();
    let content = std::fs::read_to_string(target.path).unwrap();
    assert!(
        content.contains("model_context_window = 400000")
            && content.contains("model_auto_compact_token_limit = 360000")
    );
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestClaudeAutoCompactWindowClampsToCLIBounds
fn claude_auto_compact_window_clamps_to_cli_bounds() {
    for (window, expected) in [
        (2_000_000, 1_000_000),
        (64_000, 100_000),
        (262_000, 262_000),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut opts = options(home.path());
        opts.model = "m".into();
        opts.model_limits.insert(
            "m".into(),
            ModelLimits {
                context_window: window,
                max_output: 0,
            },
        );
        Tool::Claude.apply(&opts).unwrap();
        let content =
            std::fs::read_to_string(Tool::Claude.paths(&opts).unwrap()[0].path.clone()).unwrap();
        assert!(
            content.contains(&format!(
                "\"CLAUDE_CODE_AUTO_COMPACT_WINDOW\": \"{expected}\""
            )),
            "wanted {expected}: {content}"
        );
    }
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestCodexWithoutLimitsWritesNoLimitKeys
fn codex_without_limits_omits_limit_keys() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "unpublished".into();
    Tool::Codex.apply(&opts).unwrap();
    let path = Tool::Codex.paths(&opts).unwrap().remove(0).path;
    let content = std::fs::read_to_string(path).unwrap();
    assert!(!content.contains("model_context_window"));
    assert!(!content.contains("model_auto_compact_token_limit"));
    assert!(!content.contains("model_max_output_tokens"));
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestOpenCodeWithoutLimitsKeepsBareModelEntry
fn opencode_without_limits_keeps_bare_model() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    Tool::OpenCode.apply(&opts).unwrap();
    let path = Tool::OpenCode.paths(&opts).unwrap().remove(0).path;
    let config: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(
        config["provider"]["busbar"]["models"][&opts.model]["name"],
        opts.model
    );
    assert!(config["provider"]["busbar"]["models"][&opts.model]["limit"].is_null());
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestClaudeWithoutLimitsWritesNoAutoCompactWindow
fn claude_without_limits_writes_no_auto_compact_window() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    Tool::Claude.apply(&opts).unwrap();
    let content =
        std::fs::read_to_string(Tool::Claude.paths(&opts).unwrap()[0].path.clone()).unwrap();
    assert!(!content.contains("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestOpenCodeWritesModelLimit
fn opencode_writes_resolved_model_limits() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "glm/glm-5.3".into();
    opts.model_limits.insert(
        opts.model.clone(),
        ModelLimits {
            context_window: 200_000,
            max_output: 32_000,
        },
    );
    let target = Tool::OpenCode.paths(&opts).unwrap().remove(0);
    seed(
        &target.path,
        "{\"$schema\":\"https://opencode.ai/config.json\"}\n",
    );
    Tool::OpenCode.apply(&opts).unwrap();
    let content = std::fs::read_to_string(target.path).unwrap();
    assert!(content.contains("\"limit\": {\"context\": 200000, \"output\": 32000}"));
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestCrushAndPiPreferResolvedLimits
fn crush_and_pi_use_resolved_model_limits() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "glm/glm-5.3".into();
    opts.model_limits.insert(
        opts.model.clone(),
        ModelLimits {
            context_window: 200_000,
            max_output: 32_000,
        },
    );
    Tool::Crush.apply(&opts).unwrap();
    let crush = std::fs::read_to_string(Tool::Crush.paths(&opts).unwrap()[0].path.clone()).unwrap();
    assert!(crush.contains("\"context_window\": 200000"));
    Tool::Pi.apply(&opts).unwrap();
    let pi = std::fs::read_to_string(Tool::Pi.paths(&opts).unwrap()[0].path.clone()).unwrap();
    assert!(pi.contains("\"contextWindow\": 200000") && pi.contains("\"maxTokens\": 32000"));
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestOmpWritesModelLimitsEntry
fn omp_writes_resolved_model_limits() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.model = "glm/glm-5.3".into();
    opts.model_limits.insert(
        opts.model.clone(),
        ModelLimits {
            context_window: 200_000,
            max_output: 32_000,
        },
    );
    Tool::Omp.apply(&opts).unwrap();
    let contents =
        std::fs::read_to_string(Tool::Omp.paths(&opts).unwrap()[0].path.clone()).unwrap();
    assert!(contents.contains("contextWindow: 200000") && contents.contains("maxTokens: 32000"));
}

#[test]
// go: internal/clientconfig/model_limits_test.go::TestOmpWithoutLimitsFallsBackToDefaults
fn omp_without_limits_falls_back_to_default_capacities() {
    let home = tempfile::tempdir().unwrap();
    let opts = options(home.path());
    Tool::Omp.apply(&opts).unwrap();
    let contents =
        std::fs::read_to_string(Tool::Omp.paths(&opts).unwrap()[0].path.clone()).unwrap();
    assert!(contents.contains("contextWindow: 128000") && contents.contains("maxTokens: 16384"));
}

/// A user who configured a tool with a 9Router build: the old entry is seen, replaced on apply and
/// removed on reset, so there are never two.
#[test]
fn an_old_9router_entry_is_replaced_and_reset() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = Options { home: home.path().to_string_lossy().into_owned(), ..Options::default() };
    opts.base_url = "http://localhost:20128".into();
    opts.model = "cc/claude-sonnet-5-5".into();
    opts.api_key = "sk-new".into();
    let opencode = Tool::OpenCode.paths(&opts).unwrap().remove(0);
    let old = r#"{"provider":{"9router":{"options":{"baseURL":"http://localhost:20128/v1"}},"mine":{}},"model":"9router/cc/old"}"#;
    seed(&opencode.path, old);
    let droid = Tool::Droid.paths(&opts).unwrap().remove(0);
    seed(&droid.path, r#"{"customModels":[{"id":"custom:9Router-0","model":"old"},{"id":"custom:mine","model":"m"}]}"#);
    let codex = Tool::Codex.paths(&opts).unwrap().remove(0);
    seed(&codex.path, "model_provider = \"9router\"\n\n[model_providers.9router]\nbase_url = \"http://localhost:20128/v1\"\n");

    assert!(Tool::OpenCode.current(&opts).unwrap()["baseUrl"].is_string());
    for tool in [Tool::OpenCode, Tool::Droid, Tool::Codex] {
        tool.apply(&opts).unwrap();
        let written = std::fs::read_to_string(&tool.paths(&opts).unwrap()[0].path).unwrap();
        assert!(!written.contains("9router") && !written.contains("9Router"), "{written}");
        assert!(written.contains("busbar") || written.contains("Busbar"), "{written}");
    }

    seed(&opencode.path, old);
    Tool::OpenCode.reset(&opts).unwrap();
    let reset = std::fs::read_to_string(&opencode.path).unwrap();
    assert!(!reset.contains("9router") && reset.contains("mine"), "{reset}");
}
