use busbar_db::{
    Db,
    repo::Repo,
    schema,
    settings::{self, ComboStrategy, DEFAULT_FIRST_TOKEN_GRACE_MS},
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-combo.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

// go: internal/db/combo_timeout_test.go::TestComboResponseTimeoutSettings
#[test]
fn combo_response_timeout_settings() {
    let (_dir, repo) = setup();
    let updates = serde_json::json!({"comboStrategies": {
        "enabled": {"firstTokenTimeoutMs": 1500, "strategy": "smart", "judgeModel": "judge", "smartPolicy": "strict"},
        "disabled": {"firstTokenTimeoutMs": 0}, "negative": {"firstTokenTimeoutMs": -1},
        "fractional": {"firstTokenTimeoutMs": 1.5}, "overflow": {"firstTokenTimeoutMs": 9223372036855_i64},
        "absent": {"strategy": "fallback"}
    }});
    settings::update_settings_raw(repo.db(), updates.as_object().expect("settings object"))
        .expect("seed strategy settings");
    let parsed = settings::get_settings(repo.db()).expect("read settings");
    assert_eq!(
        parsed.combo_strategies["enabled"].first_token_timeout_ms,
        1500
    );
    for name in ["disabled", "negative", "fractional", "overflow", "absent"] {
        assert_eq!(parsed.combo_strategies[name].first_token_timeout_ms, 0);
    }
    settings::set_combo_strategy(
        repo.db(),
        "enabled",
        &ComboStrategy {
            strategy: "fallback".into(),
            ..Default::default()
        },
    )
    .expect("update strategy");
    let updated = settings::get_settings(repo.db()).expect("read updated settings");
    let enabled = &updated.combo_strategies["enabled"];
    assert_eq!(enabled.first_token_timeout_ms, 1500);
    assert_eq!(enabled.judge_model, "judge");
    assert_eq!(enabled.smart_policy, "strict");
    assert_eq!(updated.combo_strategies["absent"].first_token_timeout_ms, 0);
}

// go: internal/db/combo_timeout_test.go::TestComboTimeoutGraceSettings
#[test]
fn combo_timeout_grace_settings() {
    let (_dir, repo) = setup();
    let updates = serde_json::json!({"comboStrategies": {
        "custom": {"firstTokenTimeoutMs": 1000, "firstTokenGraceMs": 90000},
        "zero": {"firstTokenTimeoutMs": 1000, "firstTokenGraceMs": 0},
        "absent": {"firstTokenTimeoutMs": 1000}, "negative": {"firstTokenTimeoutMs": 1000, "firstTokenGraceMs": -5},
        "fractional": {"firstTokenTimeoutMs": 1000, "firstTokenGraceMs": 1.5}
    }});
    settings::update_settings_raw(repo.db(), updates.as_object().expect("settings object"))
        .expect("seed grace settings");
    let parsed = settings::get_settings(repo.db()).expect("read settings");
    for (name, expected) in [
        ("custom", 90000),
        ("zero", 0),
        ("absent", DEFAULT_FIRST_TOKEN_GRACE_MS),
        ("negative", DEFAULT_FIRST_TOKEN_GRACE_MS),
        ("fractional", DEFAULT_FIRST_TOKEN_GRACE_MS),
    ] {
        assert_eq!(parsed.combo_strategies[name].first_token_grace(), expected);
    }
    assert_eq!(DEFAULT_FIRST_TOKEN_GRACE_MS, 300000);
}

// go: internal/db/combos_fallback_codes_test.go::TestComboFallbackCodesRoundTrip
#[test]
fn combo_fallback_codes_round_trip() {
    let (_dir, repo) = setup();
    repo.create_combo(
        "c-fb-1",
        "c-fb-1",
        None,
        r#"["openai/gpt-4o"]"#,
        "fallback",
        "",
    )
    .expect("create combo");
    repo.create_combo(
        "c-fb-2",
        "c-fb-2",
        None,
        r#"["openai/gpt-4o"]"#,
        "fallback",
        "",
    )
    .expect("create combo");
    assert_eq!(
        repo.combo_fallback_status_codes_by_name("c-fb-2")
            .expect("read default"),
        ""
    );
    repo.set_combo_fallback_codes("c-fb-1", "[400,429]")
        .expect("set codes");
    assert_eq!(
        repo.combo_fallback_status_codes_by_name("c-fb-1")
            .expect("read codes"),
        "[400,429]"
    );
    repo.set_combo_fallback_codes("c-fb-1", "")
        .expect("clear codes");
    assert_eq!(
        repo.combo_fallback_status_codes_by_name("c-fb-1")
            .expect("read cleared"),
        ""
    );
    assert_eq!(
        repo.combo_fallback_status_codes_by_name("missing")
            .expect("missing combo"),
        ""
    );
}

// go: internal/db/combos_fallback_codes_test.go::TestComboFallbackCodesRunsOnBothEngines
#[test]
fn combo_fallback_codes_runs_on_both_engines() {
    let (_dir, repo) = setup();
    repo.create_combo(
        "c-fb-both",
        "c-fb-both",
        None,
        r#"["openai/gpt-4o"]"#,
        "fallback",
        "",
    )
    .expect("create combo");
    repo.set_combo_fallback_codes("c-fb-both", "[400]")
        .expect("set codes");
    assert_eq!(
        repo.combo_fallback_status_codes_by_name("c-fb-both")
            .expect("read codes"),
        "[400]"
    );
}

// go: internal/db/combos_prune_test.go::TestPruneComboModels
#[test]
fn prune_combo_models() {
    let (_dir, repo) = setup();
    for (id, models) in [
        (
            "plain",
            r#"["openai/gpt-4o","ag/claude-sonnet-4-6","opencode/gpt-4o"]"#,
        ),
        (
            "weighted",
            r#"[{"model":"openai/gpt-4o","weight":3},{"model":"groq/llama-3.3-70b","weight":1}]"#,
        ),
        ("all", r#"["openai/gpt-4o"]"#),
        ("untouched", r#"["ag/claude-sonnet-4-6","opencode/gpt-4o"]"#),
    ] {
        repo.db().with(|conn| conn.execute("INSERT INTO combos(id,name,kind,models,createdAt,updatedAt) VALUES(?,?,'fallback',?,'2026-01-01T00:00:00Z','2026-01-01T00:00:00Z')", rusqlite::params![id,id,models]).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed combo");
    }
    assert_eq!(
        repo.prune_combo_models(|model| model == "openai/gpt-4o")
            .expect("prune"),
        3
    );
    assert_eq!(
        repo.get_combo_by_id("plain")
            .expect("get")
            .expect("plain")
            .models,
        r#"["ag/claude-sonnet-4-6","opencode/gpt-4o"]"#
    );
    assert_eq!(
        repo.get_combo_by_id("weighted")
            .expect("get")
            .expect("weighted")
            .models,
        r#"[{"model":"groq/llama-3.3-70b","weight":1}]"#
    );
    assert_eq!(
        repo.get_combo_by_id("all")
            .expect("get")
            .expect("all")
            .models,
        "[]"
    );
    let untouched = repo
        .get_combo_by_id("untouched")
        .expect("get")
        .expect("untouched");
    assert_eq!(untouched.updated_at, "2026-01-01T00:00:00Z");
    assert_eq!(
        untouched.models,
        r#"["ag/claude-sonnet-4-6","opencode/gpt-4o"]"#
    );
}
#[test]
fn delete_provider_node_prunes_combo_entries_atomically() {
    let (_dir, repo) = setup();
    let node_a: serde_json::Map<String, serde_json::Value> = serde_json::from_value(serde_json::json!({"prefix":"amd","apiType":"openai-compatible","baseUrl":"https://amd.test"})).expect("node data");
    repo.create_provider_node("node-a", Some("openai-compatible"), Some("Node A"), &node_a)
        .expect("create node A");
    let node_b: serde_json::Map<String, serde_json::Value> =
        serde_json::from_value(serde_json::json!({"prefix":"other"})).expect("node data");
    repo.create_provider_node("node-b", Some("openai-compatible"), Some("Node B"), &node_b)
        .expect("create node B");
    repo.db().with(|conn| conn.execute("INSERT INTO combos(id,name,kind,models,createdAt,updatedAt) VALUES('c1','c1','fallback','[\"amd/m1\",\"node-a/m2\",\"other/m1\",\"ag/claude\"]','2026-01-01','2026-01-01')", []).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed combo");
    repo.delete_provider_node("node-a").expect("delete node A");
    assert_eq!(
        repo.get_combo_by_id("c1")
            .expect("read combo")
            .expect("combo")
            .models,
        r#"["other/m1","ag/claude"]"#
    );
}
