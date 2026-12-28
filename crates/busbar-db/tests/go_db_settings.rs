use busbar_db::{
    Db, schema,
    settings::{self, ComboStrategy, ProviderStrategy, parse_settings},
};
use serde_json::{Map, Value, json};
use std::sync::Arc;
use tempfile::TempDir;

fn setup() -> (TempDir, Db) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("settings.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, db)
}

fn map(value: Value) -> Map<String, Value> {
    value.as_object().expect("object").clone()
}

#[test]
// go: internal/db/settings_test.go::TestGetSettingsReflectsAWrite
fn test_get_settings_reflects_a_write() {
    let (_dir, db) = setup();
    settings::update_settings_raw(
        &db,
        &map(json!({"providerThinking":{"deepseek":{"mode":"off"}}})),
    )
    .expect("seed settings");
    assert_eq!(
        settings::get_settings(&db).expect("read").provider_thinking["deepseek"].mode,
        "off"
    );
    settings::update_settings_raw(
        &db,
        &map(json!({"providerThinking":{"deepseek":{"mode":"high"}}})),
    )
    .expect("repo-like write");
    assert_eq!(
        settings::get_settings(&db)
            .expect("read updated")
            .provider_thinking["deepseek"]
            .mode,
        "high"
    );
    settings::write_settings(
        &db,
        &map(json!({"providerThinking":{"deepseek":{"mode":"auto"}}})),
    )
    .expect("direct write");
    assert_eq!(
        settings::get_settings(&db)
            .expect("read direct update")
            .provider_thinking["deepseek"]
            .mode,
        "auto"
    );
}

#[test]
// go: internal/db/settings_test.go::TestGetSettingsCloneDoesNotShareMaps
fn test_get_settings_clone_does_not_share_maps() {
    let (_dir, db) = setup();
    settings::write_settings(
        &db,
        &map(json!({"providerThinking":{"deepseek":{"mode":"off"}}})),
    )
    .expect("seed");
    let mut first = settings::get_settings(&db).expect("read first");
    first.provider_thinking.insert(
        "deepseek".into(),
        settings::ProviderThinking { mode: "on".into() },
    );
    assert_eq!(
        settings::get_settings(&db)
            .expect("read second")
            .provider_thinking["deepseek"]
            .mode,
        "off"
    );
}

#[test]
// go: internal/db/settings_test.go::TestGetSettingsCloneDoesNotShareProviderOverrideHeaders
fn test_get_settings_clone_does_not_share_provider_override_headers() {
    let (_dir, db) = setup();
    settings::write_settings(
        &db,
        &map(json!({"providerOverrides":{"deepseek":{"headers":{"X-Test":"one"}}}})),
    )
    .expect("seed");
    let mut first = settings::get_settings(&db).expect("read first");
    first
        .provider_overrides
        .get_mut("deepseek")
        .expect("override")
        .headers
        .insert("X-Test".into(), "poisoned".into());
    assert_eq!(
        settings::get_settings(&db)
            .expect("read second")
            .provider_overrides["deepseek"]
            .headers["X-Test"],
        "one"
    );
}

#[test]
// go: internal/db/settings_test.go::TestUpdateSettingsRawRefusesAnUnreadableRow
fn test_update_settings_raw_refuses_an_unreadable_row() {
    let (_dir, db) = setup();
    let broken = r#"{"password":"hash","#;
    db.with(|conn| {
        conn.execute("UPDATE settings SET data=? WHERE id=1", [broken])
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
    })
    .expect("corrupt settings row");
    assert!(settings::update_settings_raw(&db, &map(json!({"rtkEnabled":true}))).is_err());
    let raw = db
        .with(|conn| {
            conn.query_row("SELECT data FROM settings WHERE id=1", [], |row| {
                row.get::<_, String>(0)
            })
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read stored row");
    assert_eq!(raw, broken);
}

#[test]
// go: internal/db/settings_test.go::TestConcurrentSettingsWritesDoNotLoseKeys
fn test_concurrent_settings_writes_do_not_lose_keys() {
    let (_dir, db) = setup();
    let db = Arc::new(db);
    std::thread::scope(|scope| {
        for index in 0..8 {
            let db = Arc::clone(&db);
            scope.spawn(move || {
                settings::update_settings_raw(&db, &map(json!({format!("key{index}"): index})))
                    .expect("patch settings")
            });
        }
    });
    let raw = settings::get_settings_raw(&db).expect("read settings");
    for index in 0..8 {
        assert_eq!(raw.get(&format!("key{index}")), Some(&Value::from(index)));
    }
}

#[test]
// go: internal/db/settings_test.go::TestSetComboAndProviderStrategy_PreservesExistingSettings
fn test_set_combo_and_provider_strategy_preserves_existing_settings() {
    let (_dir, db) = setup();
    settings::update_settings_raw(
        &db,
        &map(json!({"password":"secret-hashed","rtkEnabled":true})),
    )
    .expect("seed settings");
    settings::set_combo_strategy(
        &db,
        "my-combo",
        &ComboStrategy {
            strategy: "round-robin".into(),
            sticky_limit: 3,
            judge_model: "openai/gpt-4o".into(),
            ..Default::default()
        },
    )
    .expect("set combo");
    settings::set_provider_strategy(
        &db,
        "anthropic",
        &ProviderStrategy {
            rotate_strategy: "round-robin".into(),
            sticky_limit: 2,
            proxy_pool_id: "pool-a".into(),
            ..Default::default()
        },
    )
    .expect("set provider");
    let raw = settings::get_settings_raw(&db).expect("read raw settings");
    assert_eq!(raw["password"], "secret-hashed");
    assert_eq!(raw["rtkEnabled"], true);
    let parsed = settings::get_settings(&db).expect("read settings");
    assert_eq!(parsed.combo_strategies["my-combo"].strategy, "round-robin");
    assert_eq!(parsed.combo_strategies["my-combo"].sticky_limit, 3);
    assert_eq!(
        parsed.provider_strategies["anthropic"].rotate_strategy,
        "round-robin"
    );
    assert_eq!(parsed.provider_strategies["anthropic"].sticky_limit, 2);
}

#[test]
// go: internal/db/settings_test.go::TestSetComboStrategy_WindowModeRoundTrips
fn test_set_combo_strategy_window_mode_round_trips() {
    let (_dir, db) = setup();
    settings::set_combo_strategy(
        &db,
        "my-combo",
        &ComboStrategy {
            strategy: "fallback".into(),
            context_window_mode: "max".into(),
            context_window: 1_000_000,
            ..Default::default()
        },
    )
    .expect("set combo strategy");
    let parsed = settings::get_settings(&db).expect("read settings");
    assert_eq!(
        parsed.combo_strategies["my-combo"].context_window_mode,
        "max"
    );
    assert_eq!(
        parsed.combo_strategies["my-combo"].context_window,
        1_000_000
    );
    settings::set_combo_strategy(
        &db,
        "my-combo",
        &ComboStrategy {
            strategy: "round-robin".into(),
            ..Default::default()
        },
    )
    .expect("partial overwrite");
    let parsed = settings::get_settings(&db).expect("read partial overwrite");
    assert_eq!(parsed.combo_strategies["my-combo"].strategy, "round-robin");
    assert_eq!(
        parsed.combo_strategies["my-combo"].context_window_mode,
        "max"
    );
    assert_eq!(
        parsed.combo_strategies["my-combo"].context_window,
        1_000_000
    );
}

#[test]
// go: internal/db/settings_test.go::TestComboStrategies_WindowModeParsing
fn test_combo_strategies_window_mode_parsing() {
    let parsed = parse_settings(r#"{"comboStrategies":{"valid-max":{"contextWindowMode":"max","contextWindow":1000000},"valid-min":{"contextWindowMode":"min"},"valid-custom":{"contextWindowMode":"custom","contextWindow":2000000},"invalid-mode":{"contextWindowMode":"bogus","contextWindow":1000000},"invalid-window":{"contextWindowMode":"custom","contextWindow":-5}}}"#).expect("parse");
    assert_eq!(
        parsed.combo_strategies["valid-max"].context_window_mode,
        "max"
    );
    assert_eq!(
        parsed.combo_strategies["valid-max"].context_window,
        1_000_000
    );
    assert_eq!(
        parsed.combo_strategies["valid-min"].context_window_mode,
        "min"
    );
    assert_eq!(
        parsed.combo_strategies["valid-custom"].context_window_mode,
        "custom"
    );
    assert_eq!(
        parsed.combo_strategies["valid-custom"].context_window,
        2_000_000
    );
    assert_eq!(
        parsed.combo_strategies["invalid-mode"].context_window_mode,
        ""
    );
    assert_eq!(
        parsed.combo_strategies["invalid-mode"].context_window,
        1_000_000
    );
    assert_eq!(parsed.combo_strategies["invalid-window"].context_window, 0);
}

#[test]
// go: internal/db/settings_test.go::TestSettings_ADHD
fn test_settings_adhd() {
    let (_dir, db) = setup();
    let defaults = settings::default_settings();
    assert!(!defaults.adhd_enabled);
    assert_eq!(defaults.adhd_level, "full");
    settings::update_settings_raw(&db, &map(json!({"adhdEnabled":true,"adhdLevel":"lite"})))
        .expect("write ADHD settings");
    let parsed = settings::get_settings(&db).expect("read ADHD settings");
    assert!(parsed.adhd_enabled);
    assert_eq!(parsed.adhd_level, "lite");
}

#[test]
// go: internal/db/settings_test.go::TestGetSettings_ObservabilityAndRetention
fn test_get_settings_observability_and_retention() {
    let raw = parse_settings(r#"{"enableObservability":true,"observabilityMode":"errors_only","retentionDays":14,"maxRequestRecords":2500}"#).expect("parse settings");
    assert!(raw.enable_observability);
    assert_eq!(raw.observability_mode, "errors_only");
    assert_eq!(raw.retention_days, 14);
    assert_eq!(raw.max_request_records, 2500);
}

#[test]
// go: internal/db/settings_test.go::TestParseSettings_CompactAndPromptCacheFlags
fn test_parse_settings_compact_and_prompt_cache_flags() {
    for (raw, compact, prompt, semantic) in [
        ("{}", false, false, false),
        (r#"{"compactEnabled":true}"#, true, false, false),
        (r#"{"promptCacheEnabled":true}"#, false, true, false),
        (
            r#"{"compactEnabled":true,"promptCacheEnabled":true}"#,
            true,
            true,
            false,
        ),
        (r#"{"compactEnabled":"yes"}"#, false, false, false),
        (r#"{"semanticCacheEnabled":true}"#, false, false, true),
    ] {
        let parsed = parse_settings(raw).expect("parse settings");
        assert_eq!(parsed.compact_enabled, compact, "{raw}");
        assert_eq!(parsed.prompt_cache_enabled, prompt, "{raw}");
        assert_eq!(parsed.semantic_cache_enabled, semantic, "{raw}");
    }
}

#[test]
// go: internal/db/settings_test.go::TestDefaultSettings_NewSaversStartOff
fn test_default_settings_new_savers_start_off() {
    let defaults = settings::default_settings();
    assert!(!defaults.compact_enabled);
    assert!(!defaults.prompt_cache_enabled);
}

#[test]
// go: internal/db/settings_test.go::TestBudgetCallsCappedAtParse
fn test_budget_calls_capped_at_parse() {
    let parsed = parse_settings(r#"{"comboStrategies":{"within-cap":{"budgetCalls":1000000},"above-cap":{"budgetCalls":1000001},"wrapped":{"budgetCalls":9223372036854775808},"fractional":{"budgetCalls":10.5},"zero":{"budgetCalls":0},"negative":{"budgetCalls":-5}}}"#).expect("parse settings");
    for (combo, expected) in [
        ("within-cap", 1_000_000),
        ("above-cap", 0),
        ("wrapped", 0),
        ("fractional", 0),
        ("zero", 0),
        ("negative", 0),
    ] {
        assert_eq!(
            parsed.combo_strategies[combo].budget_calls, expected,
            "{combo}"
        );
        assert!(parsed.combo_strategies[combo].budget_calls >= 0, "{combo}");
    }
}

#[test]
// go: internal/db/settings_test.go::TestSettings_HeadroomAutostart
fn test_settings_headroom_autostart() {
    let parsed = parse_settings(r#"{"headroomEnabled":true,"headroomAutostart":true}"#)
        .expect("parse settings");
    assert!(parsed.headroom_enabled);
    assert!(parsed.headroom_autostart);
}

#[test]
// go: internal/db/settings_test.go::TestParseSettings_ClaudeCacheTTL
fn test_parse_settings_claude_cache_ttl() {
    for (raw, expected) in [
        ("{}", ""),
        (r#"{"claudeCacheTtl":"1h"}"#, "1h"),
        (r#"{"claudeCacheTtl":"5m"}"#, "5m"),
        (r#"{"claudeCacheTtl":"bogus"}"#, ""),
        (r#"{"claudeCacheTtl":42}"#, ""),
    ] {
        assert_eq!(
            parse_settings(raw).expect("parse").claude_cache_ttl,
            expected,
            "{raw}"
        );
    }
}
