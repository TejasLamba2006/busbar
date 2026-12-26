//! Ports of `hermes_yaml_test.go`.

use super::*;

// go: internal/handlers/media/hermes_yaml_test.go::TestUpsertModelBlock_ReplacesScalarSentinel
#[test]
fn upsert_model_replaces_scalar_sentinel() {
    let got = upsert_model(
        "model: \"\"\ntelemetry: false\n",
        &build_model("p/m", "http://127.0.0.1:20130/v1"),
    );
    assert!(!got.contains("model: \"\""), "sentinel survived:\n{got}");
    let top_level = got
        .split('\n')
        .enumerate()
        .filter(|(i, line)| *i == 0 || line.starts_with("model:"))
        .count();
    assert_eq!(top_level, 1, "want exactly one top-level model key:\n{got}");
    assert!(
        got.contains("telemetry: false"),
        "unrelated key dropped:\n{got}"
    );
}

// go: internal/handlers/media/hermes_yaml_test.go::TestUpsertModelBlock_PreservesForeignKeysAndOrder
#[test]
fn upsert_model_preserves_foreign_keys() {
    let input = "# my notes\nprovider_cache: 5\nmodel:\n  default: \"old/m\"\n  provider: \"custom\"\nother: keep\n";
    let got = upsert_model(input, &build_model("new/m", "http://127.0.0.1:20130/v1"));
    for want in [
        "# my notes",
        "provider_cache: 5",
        "other: keep",
        "default: \"new/m\"",
    ] {
        assert!(got.contains(want), "lost {want:?}:\n{got}");
    }
    assert!(!got.contains("old/m"), "old model survived:\n{got}");
}

// go: internal/handlers/media/hermes_yaml_test.go::TestUpsertModelBlock_AppendsWhenAbsent
#[test]
fn upsert_model_prepends_when_absent() {
    let got = upsert_model("telemetry: false\n", &build_model("p/m", "http://x/v1"));
    assert!(
        got.starts_with("model:"),
        "block should be prepended:\n{got}"
    );
    assert!(
        got.contains("telemetry: false"),
        "existing content lost:\n{got}"
    );
}

// go: internal/handlers/media/hermes_yaml_test.go::TestParseHermesModelBlock_DoesNotMatchModelAliases
#[test]
fn parse_model_ignores_model_aliases() {
    assert_eq!(parse_model("model_aliases:\n  m: \"x\"\n"), None);
}

// go: internal/handlers/media/hermes_yaml_test.go::TestParseHermesModelBlock_ScalarSentinelIsUnset
#[test]
fn parse_model_scalar_sentinel_is_unset() {
    assert_eq!(parse_model("model: \"\"\n"), None);
}

// go: internal/handlers/media/hermes_yaml_test.go::TestRemoveModelBlock_ClearsSentinel
#[test]
fn remove_model_clears_sentinel() {
    let got = remove_model("model: \"\"\nother: keep\n");
    assert!(!got.contains("model"), "sentinel survived removal: {got:?}");
    assert!(
        got.contains("other: keep"),
        "unrelated key removed: {got:?}"
    );
}

fn role_model(roles: &[(String, Block)], name: &str) -> Option<String> {
    roles
        .iter()
        .find(|(role, _)| role == name)
        .and_then(|(_, block)| block.model.clone())
}

// go: internal/handlers/media/hermes_yaml_test.go::TestAuxRoles_UpsertCreatesSectionAndKeepsSiblings
#[test]
fn aux_roles_upsert_creates_section_and_keeps_siblings() {
    let yaml = upsert_auxiliary(
        "",
        "compression",
        &build_role("compression", "p/m", "http://x/v1"),
    );
    assert!(
        yaml.starts_with("auxiliary:"),
        "section not created: {yaml:?}"
    );
    let yaml = upsert_auxiliary(&yaml, "review", &build_role("review", "p/r", "http://y/v1"));
    let roles = parse_auxiliary(&yaml);
    assert_eq!(roles.len(), 2, "{roles:?}");
    assert_eq!(role_model(&roles, "compression").as_deref(), Some("p/m"));
    assert_eq!(role_model(&roles, "review").as_deref(), Some("p/r"));
}

// go: internal/handlers/media/hermes_yaml_test.go::TestRemoveHermesAuxRole_DropsSectionWhenEmpty
#[test]
fn remove_aux_role_drops_section_when_empty() {
    let yaml = upsert_auxiliary(
        "telemetry: false\n",
        "compression",
        &build_role("compression", "p/m", "http://x/v1"),
    );
    let got = remove_auxiliary(&yaml, "compression");
    assert!(
        !got.contains("auxiliary:"),
        "empty section survived: {got:?}"
    );
    assert!(
        got.contains("telemetry: false"),
        "unrelated key removed: {got:?}"
    );
}

// go: internal/handlers/media/hermes_yaml_test.go::TestRemoveHermesAuxRole_KeepsSiblings
#[test]
fn remove_aux_role_keeps_siblings() {
    let yaml = upsert_auxiliary(
        "",
        "compression",
        &build_role("compression", "p/m", "http://x/v1"),
    );
    let yaml = upsert_auxiliary(&yaml, "review", &build_role("review", "p/r", "http://y/v1"));
    let roles = parse_auxiliary(&remove_auxiliary(&yaml, "compression"));
    assert!(
        roles.iter().all(|(role, _)| role != "compression"),
        "{roles:?}"
    );
    assert!(roles.iter().any(|(role, _)| role == "review"), "{roles:?}");
}

// go: internal/handlers/media/hermes_yaml_test.go::TestUpsertEnvVar_ReplacesOnlyThatLine
#[test]
fn upsert_env_replaces_only_that_line() {
    let got = upsert_env(
        "TELEGRAM_BOT_TOKEN=abc\nOPENAI_API_KEY=old\nOTHER=1\n",
        "OPENAI_API_KEY",
        "new",
    );
    assert!(
        got.contains("OPENAI_API_KEY=new\n"),
        "key not updated: {got:?}"
    );
    assert!(!got.contains("old"), "old value survived: {got:?}");
    for want in ["TELEGRAM_BOT_TOKEN=abc", "OTHER=1"] {
        assert!(got.contains(want), "lost {want:?}: {got:?}");
    }
}

// go: internal/handlers/media/hermes_yaml_test.go::TestUpsertEnvVar_AppendsWithoutNewline
#[test]
fn upsert_env_appends_without_newline() {
    assert_eq!(
        upsert_env("A=1", "OPENAI_API_KEY", "k"),
        "A=1\nOPENAI_API_KEY=k\n"
    );
}

// go: internal/handlers/media/hermes_yaml_test.go::TestHas9RouterConfig_OnlyLocalCustomEndpoints
#[test]
fn has_9router_config_only_local_custom_endpoints() {
    let cases: [(&str, Option<&str>, Option<&str>, bool); 6] = [
        (
            "local custom",
            Some("custom"),
            Some("http://127.0.0.1:20130/v1"),
            true,
        ),
        (
            "localhost custom",
            Some("custom"),
            Some("http://localhost:20130/v1"),
            true,
        ),
        (
            "tunnel custom reads false",
            Some("custom"),
            Some("https://abc.trycloudflare.com/v1"),
            false,
        ),
        (
            "foreign provider",
            Some("openrouter"),
            Some("http://127.0.0.1:20130/v1"),
            false,
        ),
        ("no endpoint", Some("custom"), None, false),
        ("nil block fields", None, None, false),
    ];
    for (name, provider, base_url, want) in cases {
        assert_eq!(is_local_config(provider, base_url), want, "{name}");
    }
}

// go: internal/handlers/media/hermes_yaml_test.go::TestIsCustomBlock
#[test]
fn is_custom_block() {
    assert!(!is_custom(None), "nil provider is not a custom block");
    assert!(!is_custom(Some("openai")), "openai is not a custom block");
    assert!(is_custom(Some("custom")), "custom must be recognised");
}
