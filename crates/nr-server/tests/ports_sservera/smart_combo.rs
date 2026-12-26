//! Smart-combo rules through the router, including custom models keyed by node id.
use axum::http::Method;
use serde_json::{Value, json};

use crate::common::*;
use crate::util::*;

async fn preview(env: &Env, combo: &str, rules: Value) -> Res {
    env.post(
        &format!("/api/combos/{combo}/smart/preview"),
        &json!({"matchRules": rules}),
    )
    .await
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| items.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

async fn cutad_env() -> (Env, Upstream) {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    prefixed_node(&env, &up, "node-cutad", "conn-cutad", "cutad", "CutadAI");
    custom_model(&env, "node-cutad", "deepseek-v4-flash", json!({}));
    (env, up)
}

// go: internal/integration/smart_combo_routes_test.go::TestSmartComboRulesAreReachableThroughTheRouter
#[tokio::test]
async fn smart_combo_rules_are_reachable_through_the_router() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    prefixed_node(&env, &up, "node-nara", "conn-nara", "nara", "Nara AI");
    custom_model(&env, "nara", "deepseek-v4", json!({}));
    env.add_combo("combo-ds", "ds-all", &[]);

    let res = preview(&env, "combo-ds", json!([{"pattern": "nara/deepseek*", "mode": "glob"}])).await;
    res.assert_status(200);
    let dry = res.json();
    assert_eq!(strings(&dry["added"]), ["nara/deepseek-v4"], "preview: {dry}");
    let rules = dry["rules"].as_array().expect("rules");
    assert!(rules.len() == 1 && rules[0]["applied"] == 1, "preview rules = {dry}");

    let stored = env.repo.get_combo_rules("combo-ds").expect("rules");
    assert!(stored.is_empty() || stored == "[]", "the preview wrote rules: {stored:?}");

    env.repo
        .set_combo_rules(
            "combo-ds",
            r#"[{"id":"r1","pattern":"nara/deepseek*","mode":"glob","effect":"include","enabled":true,"maxMembers":20,"allKinds":false,"resolved":[]}]"#,
        )
        .expect("store rules");
    let reconcile = env.req(Method::POST, "/api/combos/reconcile").send().await;
    reconcile.assert_status(200);
    assert_eq!(reconcile.json()["reconciled"], 1, "{}", reconcile.trunc());

    let res = env.get("/api/combos").await;
    res.assert_status(200);
    let combos = res.json();
    let combo = combos
        .as_array()
        .and_then(|rows| rows.iter().find(|c| c["id"] == "combo-ds"))
        .unwrap_or_else(|| panic!("combo-ds is absent from GET /api/combos: {}", res.trunc()));
    assert!(
        !combo["matchRules"].as_str().unwrap_or_default().is_empty(),
        "the combo must carry its rules so the editor can show them"
    );
    assert_eq!(strings(&combo["autoMembers"]), ["nara/deepseek-v4"], "autoMembers");
}

// go: internal/integration/smart_combo_nodeid_test.go::TestSmartRulesMatchCustomModelsKeyedByNodeID
#[tokio::test]
async fn smart_rules_match_custom_models_keyed_by_node_id() {
    let (env, _up) = cutad_env().await;
    env.add_combo("combo-ds", "ds-all", &[]);
    let cases = [
        ("deepseek*", "glob"),
        ("deepseek", "keyword"),
        ("cutad/deepseek-v4-flash", "glob"),
        ("re:^cutad/deepseek-v4-flash$", "regex"),
    ];
    for (pattern, mode) in cases {
        let res = preview(&env, "combo-ds", json!([{"pattern": pattern, "mode": mode}])).await;
        res.assert_status(200);
        let out = res.json();
        let rules = out["rules"].as_array().cloned().unwrap_or_default();
        assert!(
            out["candidates"] == 1
                && strings(&out["added"]) == ["cutad/deepseek-v4-flash"]
                && rules.len() == 1
                && rules[0]["matched"] == 1
                && rules[0]["applied"] == 1,
            "{mode} {pattern:?}: want the one model, got {out}"
        );
    }
    let stored = env.repo.get_combo_rules("combo-ds").expect("rules");
    assert!(stored.is_empty() || stored == "[]", "the preview wrote rules: {stored:?}");

    env.post(
        "/api/combos",
        &json!({
            "id": "combo-save", "name": "ds-save", "models": [],
            "matchRules": [{"pattern": "deepseek*", "mode": "glob"}],
        }),
    )
    .await
    .assert_status(200);
    let combo = env
        .repo
        .get_combo_by_id("combo-save")
        .expect("combo")
        .expect("combo-save was not stored");
    let members: Vec<String> = serde_json::from_str(&combo.models).expect("combo models");
    assert_eq!(members, ["cutad/deepseek-v4-flash"]);
}

// go: internal/integration/smart_combo_nodeid_test.go::TestSmartRulesKeepNodeIDSpelledMember
#[tokio::test]
async fn smart_rules_keep_node_id_spelled_member() {
    let (env, _up) = cutad_env().await;
    env.add_combo("combo-ds", "ds-all", &["node-cutad/deepseek-v4-flash"]);
    env.repo
        .set_combo_rules(
            "combo-ds",
            r#"[{"id":"r1","pattern":"deepseek*","mode":"glob","effect":"include","enabled":true,"maxMembers":20,"allKinds":false,"resolved":["node-cutad/deepseek-v4-flash"]}]"#,
        )
        .expect("store rules");
    let res = env.req(Method::POST, "/api/combos/reconcile").send().await;
    res.assert_status(200);
    let applied = res.json();
    assert_eq!(applied["reconciled"], 0, "the node-id member must survive: {applied}");
    assert!(strings(&applied["removed"]).is_empty(), "nothing may be pruned: {applied}");
}

// go: internal/integration/smart_combo_nodeid_test.go::TestSmartRulesMatchAlternateSpellings
#[tokio::test]
async fn smart_rules_match_alternate_spellings() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &up, "sk-ds").await;
    prefixed_node(&env, &up, "node-cutad", "conn-cutad", "cutad", "CutadAI");
    custom_model(&env, "node-cutad", "deepseek-v4-flash", json!({}));
    env.add_combo("combo-alt", "alt-spellings", &[]);
    let cases = [
        ("provider id glob", "deepseek/*", "glob", "ds/deepseek-chat"),
        ("provider id regex", "re:^deepseek/.*$", "regex", "ds/deepseek-chat"),
        ("provider id keyword", "deepseek/", "keyword", "ds/deepseek-chat"),
        ("node id glob", "node-cutad/deepseek*", "glob", "cutad/deepseek-v4-flash"),
        ("node id regex", "re:^node-cutad/deepseek-v4-flash$", "regex", "cutad/deepseek-v4-flash"),
        ("node id keyword", "node-cutad/", "keyword", "cutad/deepseek-v4-flash"),
    ];
    for (name, pattern, mode, want) in cases {
        let res = preview(&env, "combo-alt", json!([{"pattern": pattern, "mode": mode}])).await;
        res.assert_status(200);
        let out = res.json();
        let rules = out["rules"].as_array().cloned().unwrap_or_default();
        assert!(
            rules.len() == 1
                && rules[0]["matched"].as_i64().unwrap_or(0) >= 1
                && rules[0]["applied"].as_i64().unwrap_or(0) >= 1,
            "{name} {pattern:?}: matched/applied = {out}, want at least one under the alternate spelling"
        );
        assert!(
            strings(&out["added"]).iter().any(|m| m == want),
            "{name} {pattern:?}: added = {out}, want it to contain {want:?}"
        );
    }
    let res = preview(
        &env,
        "combo-alt",
        json!([
            {"pattern": "*", "mode": "glob"},
            {"pattern": "deepseek/*", "mode": "glob", "effect": "exclude"},
        ]),
    )
    .await;
    res.assert_status(200);
    let models = strings(&res.json()["models"]);
    assert!(
        models.iter().all(|m| !m.starts_with("ds/")),
        "models = {models:?}, want the provider-id-spelled exclude to have removed the ds/ members"
    );
}

// go: internal/integration/smart_combo_nodeid_test.go::TestSmartRulesExcludedHoldsUnderEverySpelling
#[tokio::test]
async fn smart_rules_excluded_holds_under_every_spelling() {
    let (env, _up) = cutad_env().await;
    env.add_combo("combo-excl", "excl", &[]);
    let res = preview(
        &env,
        "combo-excl",
        json!([{
            "pattern": "cutad/*", "mode": "glob",
            "resolved": ["cutad/deepseek-v4-flash"],
            "excluded": ["node-cutad/deepseek-v4-flash"],
        }]),
    )
    .await;
    res.assert_status(200);
    let out = res.json();
    assert!(strings(&out["models"]).is_empty(), "want the node-id-spelled removal to hold: {out}");
    assert_eq!(out["rules"][0]["matched"], 0, "{out}");
    assert_eq!(out["rules"][0]["applied"], 0, "{out}");
}

// go: internal/integration/smart_combo_nodeid_test.go::TestSmartRulesCapKeepsExistingMembers
#[tokio::test]
async fn smart_rules_cap_keeps_existing_members() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    prefixed_node(&env, &up, "node-cap", "conn-cap", "cap", "CapAI");
    for model in ["aaa", "mmm", "zzz"] {
        custom_model(&env, "node-cap", model, json!({}));
    }
    env.add_combo("combo-cap", "cap", &["cap/mmm"]);
    let res = preview(
        &env,
        "combo-cap",
        json!([{"pattern": "cap/*", "mode": "glob", "maxMembers": 2}]),
    )
    .await;
    res.assert_status(200);
    let out = res.json();
    assert_eq!(out["rules"][0]["capped"], true, "want Capped reported: {out}");
    assert_eq!(
        strings(&out["models"]),
        ["cap/mmm", "cap/aaa"],
        "want the existing member kept plus the first filler: {out}"
    );
}

// go: internal/integration/smart_combo_nodeid_test.go::TestSmartRulesSegmentNegation
#[tokio::test]
async fn smart_rules_segment_negation() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-ds", "deepseek", "DeepSeek", &up, "sk-ds").await;
    prefixed_node(&env, &up, "node-ken", "conn-ken", "kenari", "KenariAI");
    custom_model(&env, "node-ken", "kenari-chat", json!({}));
    env.add_combo("combo-neg", "neg", &[]);
    let res = preview(&env, "combo-neg", json!([{"pattern": "*!deepseek*", "mode": "glob"}])).await;
    res.assert_status(200);
    let out = res.json();
    assert_eq!(out["rules"][0]["matched"], 1, "only the kenari model: {out}");
    assert_eq!(out["rules"][0]["applied"], 1, "{out}");
    assert_eq!(strings(&out["models"]), ["kenari/kenari-chat"], "{out}");

    let refused = preview(&env, "combo-neg", json!([{"pattern": "!deepseek*", "mode": "glob"}])).await;
    assert_eq!(refused.status, 400, "a leading negation must be refused: {}", refused.trunc());
}

// go: internal/integration/smart_combo_nodeid_test.go::TestSmartRulesLoadMergesWithoutDroppingPins
#[tokio::test]
async fn smart_rules_load_merges_without_dropping_pins() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    prefixed_node(&env, &up, "node-cutad", "conn-cutad", "cutad", "CutadAI");
    for model in ["deepseek-v4-flash", "glm-5"] {
        custom_model(&env, "node-cutad", model, json!({}));
    }
    env.add_combo("combo-load", "load", &["ds/pinned", "cutad/old-model"]);
    let body = json!({"matchRules": [{"pattern": "cutad/*", "mode": "glob"}]});
    let res = env.post("/api/combos/combo-load/smart/load", &body).await;
    res.assert_status(200);
    let out = res.json();
    assert_eq!(out["changed"], true, "want the membership written: {out}");
    let want = ["ds/pinned", "cutad/old-model", "cutad/deepseek-v4-flash", "cutad/glm-5"];
    assert_eq!(strings(&out["models"]), want, "pin kept, matches added: {out}");
    let added = strings(&out["added"]);
    assert!(
        added.iter().any(|m| m == "cutad/deepseek-v4-flash") && added.iter().any(|m| m == "cutad/glm-5"),
        "added = {added:?}, want both matches"
    );
    assert!(strings(&out["removed"]).is_empty(), "nothing removed: {out}");
    let stored = env.repo.get_combo_rules("combo-load").expect("rules");
    assert!(!stored.is_empty() && stored != "[]", "want the rule list persisted: {stored:?}");

    let again = env.post("/api/combos/combo-load/smart/load", &body).await;
    again.assert_status(200);
    let out2 = again.json();
    assert_ne!(out2["changed"], true, "a second load with the same rules must report no change");
    assert_eq!(out2["models"], out["models"], "models must be unchanged");
}

// go: internal/integration/smart_combo_nodeid_test.go::TestComboRespectStoredOrder
#[tokio::test]
async fn combo_respect_stored_order() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-a", "deepseek", "A", &up, "sk-x").await;
    env.add_connection("conn-b", "openrouter", "B", &up, "sk-x").await;
    env.add_combo("combo-order", "order", &["ds/deepseek-chat", "oc/gpt-4o"]);
    let updates = json!({"comboStrategies": {"order": {"strategy": "round-robin", "respectStoredOrder": true}}});
    env.repo
        .update_settings_raw(updates.as_object().expect("updates"))
        .expect("set strategy");
    for i in 1..=2 {
        let res = env
            .post(
                "/chat/completions",
                &json!({"model": "order", "messages": [{"role": "user", "content": "hi"}]}),
            )
            .await;
        res.assert_status(200);
        assert_eq!(
            up.last().model(),
            "deepseek-chat",
            "request {i} must use the stored order's first member"
        );
    }
}

// go: internal/integration/smart_combo_nodeid_test.go::TestModelMetaPublishesBothSpellings
#[tokio::test]
async fn model_meta_publishes_both_spellings() {
    let (env, _up) = cutad_env().await;
    custom_model(
        &env,
        "node-cutad",
        "deepseek-v4-flash",
        json!({"contextWindow": 131072, "caps": {"vision": true, "reasoning": true}}),
    );
    sql_exec(
        &env,
        "INSERT INTO requestDetails (id, timestamp, provider, model, connectionId, status, data) VALUES ('req-meta-1', '2026-10-06T01:00:00Z', 'node-cutad', 'deepseek-v4-flash', 'conn-cutad', 'success', ?)",
        &[&r#"{"latency":{"ttft":250,"total":900}}"#],
    );
    let res = env.get("/api/models/meta").await;
    res.assert_status(200);
    let out = res.json();
    let by_node = &out["meta"]["node-cutad|deepseek-v4-flash"];
    assert!(by_node.is_object(), "node-id key missing from {out}");
    assert!(
        by_node["ttftMs"] == 250 && by_node["totalMs"] == 900 && by_node["samples"] == 1,
        "latency = {by_node}, want ttft 250 / total 900 / 1 sample"
    );
    assert_eq!(by_node["contextWindow"], 131072, "want the operator's value");
    assert_eq!(by_node["kind"], "llm");
    assert!(by_node["vision"] == true && by_node["reasoning"] == true, "caps = {by_node}");
    let by_prefix = &out["meta"]["cutad|deepseek-v4-flash"];
    assert!(by_prefix.is_object(), "prefix key missing from {out}");
    assert!(
        by_prefix["ttftMs"] == by_node["ttftMs"]
            && by_prefix["contextWindow"] == by_node["contextWindow"]
            && by_prefix["vision"] == by_node["vision"],
        "prefix entry = {by_prefix}, want the same numbers as the node-id entry"
    );
}
