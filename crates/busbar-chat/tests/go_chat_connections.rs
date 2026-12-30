mod common;

use std::collections::HashSet;

use chrono::Duration;
use common::{Fixture, conn, cooldown_data, fixture, iso_in};
use busbar_chat::connections::*;
use busbar_chat::routing_tags::*;
use busbar_db::repo::ProviderConnection;
use busbar_db::settings::{ProviderStrategy, SettingsData};
use serde_json::{Value, json};

fn ctx() -> SelectCtx {
    SelectCtx::default()
}

fn pick(
    f: &Fixture,
    provider: &str,
    pinned: &str,
    exclude: &[&str],
    model: &str,
) -> Result<Selected, SelectError> {
    let exclude = exclude
        .iter()
        .map(|id| (*id).to_owned())
        .collect::<Vec<_>>();
    f.state
        .get_best_connection(provider, pinned, &exclude, model, &ctx())
}

fn picked_id(f: &Fixture, provider: &str, model: &str) -> String {
    pick(f, provider, "", &[], model)
        .expect("selection")
        .conn
        .id
}

// go: internal/handlers/chat/connection_cooldown_test.go::TestGetBestConnection_SkipsAccountInCooldown
#[test]
fn get_best_connection_skips_account_in_cooldown() {
    let f = fixture();
    f.deepseek(
        "conn-cooling",
        1,
        &cooldown_data(Some(&iso_in(Duration::minutes(10)))),
    );
    f.deepseek("conn-healthy", 2, &cooldown_data(None));
    assert_eq!(picked_id(&f, "deepseek", "deepseek-chat"), "conn-healthy");
}

// go: internal/handlers/chat/connection_cooldown_test.go::TestGetBestConnection_ExpiredCooldownIsStillEligible
#[test]
fn get_best_connection_expired_cooldown_is_still_eligible() {
    let f = fixture();
    f.deepseek(
        "conn-recovered",
        1,
        &cooldown_data(Some(&iso_in(Duration::hours(-1)))),
    );
    assert_eq!(picked_id(&f, "deepseek", "deepseek-chat"), "conn-recovered");
}

// go: internal/handlers/chat/connection_cooldown_test.go::TestGetBestConnection_CooldownAppliesWithoutModel
#[test]
fn get_best_connection_cooldown_applies_without_model() {
    let f = fixture();
    f.deepseek(
        "conn-cooling",
        1,
        &cooldown_data(Some(&iso_in(Duration::minutes(5)))),
    );
    assert!(
        pick(&f, "deepseek", "", &[], "").is_err(),
        "a model-less request still selected an account in cooldown"
    );
}

// go: internal/handlers/chat/connection_cooldown_test.go::TestGetBestConnection_AllInCooldownReportsEarliestReset
#[test]
fn get_best_connection_all_in_cooldown_reports_earliest_reset() {
    let f = fixture();
    let sooner = iso_in(Duration::minutes(2));
    f.deepseek(
        "conn-later",
        1,
        &cooldown_data(Some(&iso_in(Duration::minutes(10)))),
    );
    f.deepseek("conn-sooner", 2, &cooldown_data(Some(&sooner)));
    let error =
        pick(&f, "deepseek", "", &[], "deepseek-chat").expect_err("every account is cooling");
    assert!(
        error.0.contains("cooldown") && error.0.contains(&sooner),
        "{error}"
    );
}

// go: internal/handlers/chat/connection_cooldown_test.go::TestGetBestConnection_PinnedInCooldownFallsThrough
#[test]
fn get_best_connection_pinned_in_cooldown_falls_through() {
    let f = fixture();
    f.deepseek(
        "conn-cooling",
        1,
        &cooldown_data(Some(&iso_in(Duration::minutes(10)))),
    );
    f.deepseek("conn-healthy", 2, &cooldown_data(None));
    assert_eq!(
        pick(&f, "deepseek", "conn-cooling", &[], "deepseek-chat")
            .expect("selection")
            .conn
            .id,
        "conn-healthy"
    );
}

// go: internal/handlers/chat/connection_cooldown_test.go::TestGetBestConnection_MalformedCooldownDoesNotBlockSelection
#[test]
fn get_best_connection_malformed_cooldown_does_not_block_selection() {
    let f = fixture();
    f.deepseek(
        "conn-garbage",
        1,
        r#"{"apiKey":"sk-x","rateLimitedUntil":"soon"}"#,
    );
    assert_eq!(picked_id(&f, "deepseek", "deepseek-chat"), "conn-garbage");
}

fn connections_of(f: &Fixture) -> Vec<ProviderConnection> {
    f.repo
        .get_provider_connections("deepseek", true)
        .expect("connections")
}

fn forcing() -> SettingsData {
    SettingsData {
        force_fallback: true,
        ..SettingsData::default()
    }
}

// go: internal/handlers/chat/force_fallback_test.go::TestForceMinCooldownConnection_PicksSoonestToReset
#[test]
fn force_min_cooldown_connection_picks_soonest_to_reset() {
    let f = fixture();
    let two = iso_in(Duration::minutes(2));
    f.deepseek(
        "conn-later",
        1,
        &cooldown_data(Some(&iso_in(Duration::minutes(10)))),
    );
    f.deepseek("conn-sooner", 2, &cooldown_data(Some(&two)));
    let conns = connections_of(&f);
    assert!(
        force_min_cooldown_connection(&conns, &HashSet::new(), "deepseek-chat", None, Some(""))
            .is_none()
    );
    let settings = forcing();
    let (forced, until) = force_min_cooldown_connection(
        &conns,
        &HashSet::new(),
        "deepseek-chat",
        Some(&settings),
        None,
    )
    .expect("a forced account");
    assert_eq!(forced.id, "conn-sooner");
    let want = chrono::DateTime::parse_from_rfc3339(&two)
        .expect("two minutes")
        .with_timezone(&chrono::Utc);
    assert!((until - want).num_seconds().abs() <= 1, "{until} vs {want}");
}

// go: internal/handlers/chat/force_fallback_test.go::TestForceMinCooldownConnection_SkipsExcluded
#[test]
fn force_min_cooldown_connection_skips_excluded() {
    let f = fixture();
    f.deepseek(
        "conn-excluded",
        1,
        &cooldown_data(Some(&iso_in(Duration::minutes(2)))),
    );
    f.deepseek(
        "conn-later",
        2,
        &cooldown_data(Some(&iso_in(Duration::minutes(10)))),
    );
    let conns = connections_of(&f);
    let settings = forcing();
    let excluded: HashSet<String> = ["conn-excluded".to_owned()].into();
    let (forced, _) =
        force_min_cooldown_connection(&conns, &excluded, "deepseek-chat", Some(&settings), None)
            .expect("remaining cooling account");
    assert_eq!(forced.id, "conn-later");
    let all: HashSet<String> = ["conn-excluded".to_owned(), "conn-later".to_owned()].into();
    assert!(
        force_min_cooldown_connection(&conns, &all, "deepseek-chat", Some(&settings), None)
            .is_none()
    );
}

// go: internal/handlers/chat/force_fallback_test.go::TestGetBestConnection_ForceFallbackServesCoolingAccount
#[test]
fn get_best_connection_force_fallback_serves_cooling_account() {
    let f = fixture();
    f.deepseek(
        "conn-later",
        1,
        &cooldown_data(Some(&iso_in(Duration::minutes(10)))),
    );
    f.deepseek(
        "conn-sooner",
        2,
        &cooldown_data(Some(&iso_in(Duration::minutes(2)))),
    );
    f.raw_settings(r#"{"forceFallback":true}"#);
    let selected = pick(&f, "deepseek", "", &[], "deepseek-chat").expect("force fallback on");
    assert_eq!(selected.conn.id, "conn-sooner");
    assert_eq!(
        selected.data.api_key, "sk-test-deepseek-key",
        "a forced account must still carry its data"
    );
}

// go: internal/handlers/chat/force_fallback_test.go::TestGetBestConnection_ForceFallbackEnvOverride
#[test]
fn get_best_connection_force_fallback_env_override() {
    let f = fixture();
    f.deepseek(
        "conn-cooling",
        1,
        &cooldown_data(Some(&iso_in(Duration::minutes(2)))),
    );
    let with_env = SelectCtx {
        force_fallback_env: Some("true".into()),
        ..SelectCtx::default()
    };
    let selected = f
        .state
        .get_best_connection("deepseek", "", &[], "deepseek-chat", &with_env)
        .expect("env override");
    assert_eq!(selected.conn.id, "conn-cooling");
}

// go: internal/handlers/chat/force_fallback_test.go::TestGetBestConnection_ForceFallbackOffKeepsFailing
#[test]
fn get_best_connection_force_fallback_off_keeps_failing() {
    let f = fixture();
    let two = iso_in(Duration::minutes(2));
    f.deepseek("conn-cooling", 1, &cooldown_data(Some(&two)));
    let off = SelectCtx {
        force_fallback_env: Some(String::new()),
        ..SelectCtx::default()
    };
    let error = f
        .state
        .get_best_connection("deepseek", "", &[], "deepseek-chat", &off)
        .expect_err("off keeps failing");
    assert!(
        error.0.contains("cooldown") && error.0.contains(&two),
        "{error}"
    );
}

// go: internal/handlers/chat/force_fallback_test.go::TestGetBestConnection_ForceFallbackIgnoresModelLocks
#[test]
fn get_best_connection_force_fallback_ignores_model_locks() {
    let f = fixture();
    f.deepseek(
        "conn-locked",
        1,
        &cooldown_data(Some(&iso_in(Duration::minutes(2)))),
    );
    f.raw_settings(r#"{"forceFallback":true}"#);
    f.repo
        .lock_connection_model("conn-locked", "deepseek-chat", 300, 1)
        .expect("lock");
    assert!(
        pick(&f, "deepseek", "", &[], "deepseek-chat").is_err(),
        "a model-locked account must stay out"
    );
}

// go: internal/handlers/chat/force_fallback_test.go::TestForceMinCooldownConnection_SkipsReauthRequired
#[test]
fn force_min_cooldown_connection_skips_reauth_required() {
    let f = fixture();
    let two = iso_in(Duration::minutes(2));
    f.deepseek(
        "conn-dead",
        1,
        &json!({"apiKey": "sk-test-deepseek-key", "rateLimitedUntil": two, "oauthLockedUntil": two, "testStatus": "reauth_required"}).to_string(),
    );
    f.raw_settings(r#"{"forceFallback":true}"#);
    let conns = connections_of(&f);
    let settings = forcing();
    assert!(
        force_min_cooldown_connection(
            &conns,
            &HashSet::new(),
            "deepseek-chat",
            Some(&settings),
            None
        )
        .is_none()
    );
    assert!(
        pick(&f, "deepseek", "", &[], "deepseek-chat").is_err(),
        "a reauth_required account must not be resurrected"
    );
}

fn qoder(f: &Fixture, provider: &str, id: &str, expires: Option<&str>, extra: Value) {
    let mut data = json!({"accessToken": format!("tok-{id}"), "refreshToken": format!("rt-{id}"), "providerSpecificData": extra});
    if let Some(expires) = expires {
        data["expiresAt"] = json!(expires);
    }
    f.exec(
        "INSERT INTO providerConnections (id, provider, authType, name, priority, isActive, data, createdAt, updatedAt) VALUES (?, ?, 'oauth', ?, 1, 1, ?, '2026-07-18T00:00:00Z', '2026-07-18T00:00:00Z')",
        vec![id.into(), provider.into(), id.into(), data.to_string()],
    );
}

// go: internal/handlers/chat/connections_qoder_expiry_test.go::TestQoderExpiredConnectionSkippedOnUse
#[test]
fn qoder_expired_connection_skipped_on_use() {
    let f = fixture();
    qoder(
        &f,
        "qoder",
        "qoder-expired",
        Some(&iso_in(Duration::hours(-1))),
        json!({"userId": "u"}),
    );
    assert!(pick(&f, "qoder", "", &[], "qoder-model").is_err());
}

// go: internal/handlers/chat/connections_qoder_expiry_test.go::TestQoderExpiredConnectionSkippedInFavorOfLive
#[test]
fn qoder_expired_connection_skipped_in_favor_of_live() {
    let f = fixture();
    qoder(
        &f,
        "qoder",
        "qoder-expired",
        Some(&iso_in(Duration::hours(-1))),
        json!({"userId": "u"}),
    );
    qoder(
        &f,
        "qoder",
        "qoder-live",
        Some(&iso_in(Duration::hours(1))),
        json!({"userId": "u"}),
    );
    assert_eq!(picked_id(&f, "qoder", "qoder-model"), "qoder-live");
}

// go: internal/handlers/chat/connections_qoder_expiry_test.go::TestQoderNullExpiryConnectionStillUsable
#[test]
fn qoder_null_expiry_connection_still_usable() {
    let f = fixture();
    qoder(&f, "qoder", "qoder-legacy", None, json!({"userId": "u"}));
    assert_eq!(picked_id(&f, "qoder", "qoder-model"), "qoder-legacy");
}

// go: internal/handlers/chat/connections_qoder_expiry_test.go::TestQoderTeamExpiredConnectionSkippedOnUse
#[test]
fn qoder_team_expired_connection_skipped_on_use() {
    let f = fixture();
    qoder(
        &f,
        "qoder-team",
        "qoder-team-expired",
        Some(&iso_in(Duration::hours(-1))),
        json!({"orgId": "org-1"}),
    );
    assert!(pick(&f, "qoder-team", "", &[], "qoder-team-model").is_err());
}

// go: internal/handlers/chat/connections_qoder_expiry_test.go::TestQoderTeamLiveConnectionSelected
#[test]
fn qoder_team_live_connection_selected() {
    let f = fixture();
    qoder(
        &f,
        "qoder-team",
        "qoder-team-live",
        Some(&iso_in(Duration::hours(1))),
        json!({"orgId": "org-1"}),
    );
    assert_eq!(
        picked_id(&f, "qoder-team", "qoder-team-model"),
        "qoder-team-live"
    );
}

// go: internal/handlers/chat/routing_tags_test.go::TestNormalizeRoutingTags
#[test]
fn normalize_routing_tags_cases() {
    let cases: Vec<(&str, Option<Value>, Vec<&str>)> = vec![
        (
            "string with spaces and empties",
            Some(json!("Eu, cheap,,  ")),
            vec!["eu", "cheap"],
        ),
        (
            "array drops non-strings",
            Some(json!(["EU", 5, null, " eu "])),
            vec!["eu"],
        ),
        (
            "array dedupes in first-seen order",
            Some(json!(["b", "a", "B", "a"])),
            vec!["b", "a"],
        ),
        ("number is absent", Some(json!(5.0)), vec![]),
        ("object is absent", Some(json!({"a": 1})), vec![]),
        ("nil is absent", None, vec![]),
        ("array of only non-strings", Some(json!([1, 2])), vec![]),
    ];
    for (name, value, want) in cases {
        assert_eq!(normalize_routing_tags(value.as_ref()), want, "{name}");
    }
}

// go: internal/handlers/chat/routing_tags_test.go::TestNormalizeRoutingTagMatchMode
#[test]
fn normalize_routing_tag_match_mode_cases() {
    let cases: Vec<(&str, Option<Value>, &str)> = vec![
        ("all", Some(json!("all")), "all"),
        ("padded ALL", Some(json!("  ALL ")), "all"),
        ("any", Some(json!("any")), "any"),
        ("unknown word degrades to any", Some(json!("every")), "any"),
        ("number degrades to any", Some(json!(5.0)), "any"),
        ("nil degrades to any", None, "any"),
    ];
    for (name, value, want) in cases {
        assert_eq!(
            normalize_routing_tag_match_mode(value.as_ref()),
            want,
            "{name}"
        );
    }
}

// go: internal/handlers/chat/routing_tags_test.go::TestResolveRequestRoutingTags
#[test]
fn resolve_request_routing_tags_cases() {
    let cases: Vec<(&str, &str, Vec<&str>, &str)> = vec![
        (
            "string tags, default mode",
            r#"{"metadata":{"tags":"Eu,cheap"}}"#,
            vec!["eu", "cheap"],
            "any",
        ),
        (
            "array tags",
            r#"{"metadata":{"tags":["EU","cheap"]}}"#,
            vec!["eu", "cheap"],
            "any",
        ),
        (
            "snake match mode",
            r#"{"metadata":{"tags":"eu","tag_match_mode":"all"}}"#,
            vec!["eu"],
            "all",
        ),
        (
            "camel match mode",
            r#"{"metadata":{"tags":"eu","tagMatchMode":"ALL"}}"#,
            vec!["eu"],
            "all",
        ),
        (
            "null snake falls back to camel",
            r#"{"metadata":{"tags":"eu","tag_match_mode":null,"tagMatchMode":"all"}}"#,
            vec!["eu"],
            "all",
        ),
        (
            "non-string snake does not fall back",
            r#"{"metadata":{"tags":"eu","tag_match_mode":5,"tagMatchMode":"all"}}"#,
            vec!["eu"],
            "any",
        ),
        (
            "metadata without tags",
            r#"{"metadata":{"user_id":"u1"}}"#,
            vec![],
            "any",
        ),
        ("no metadata", r#"{"model":"m"}"#, vec![], "any"),
        ("non-object metadata", r#"{"metadata":"x"}"#, vec![], "any"),
    ];
    for (name, body, tags, mode) in cases {
        let got = resolve_request_routing_tags(&serde_json::from_str(body).unwrap());
        assert_eq!(
            (got.tags.clone(), got.match_mode.as_str()),
            (tags.iter().map(|t| t.to_string()).collect::<Vec<_>>(), mode),
            "{name}"
        );
        assert_eq!(got.armed(), !tags.is_empty(), "{name}");
    }
}

// go: internal/handlers/chat/routing_tags_test.go::TestConnectionRoutingTags
#[test]
fn connection_routing_tags_cases() {
    let with_data = |data: &str| {
        let mut c = conn("c1");
        c.data = data.into();
        c
    };
    let cases = [
        (
            "tags in providerSpecificData",
            r#"{"apiKey":"k","providerSpecificData":{"tags":["EU","cheap"]}}"#,
            vec!["eu", "cheap"],
        ),
        ("no tags member", r#"{"apiKey":"k"}"#, vec![]),
        (
            "no providerSpecificData",
            r#"{"apiKey":"k","tags":"eu"}"#,
            vec![],
        ),
        ("unparseable blob", "{not json", vec![]),
    ];
    for (name, data, want) in cases {
        assert_eq!(
            connection_routing_tags(Some(&with_data(data))),
            want,
            "{name}"
        );
    }
    assert!(connection_routing_tags(None).is_empty());
}

// go: internal/handlers/chat/routing_tags_test.go::TestMatchesRoutingTags
#[test]
fn matches_routing_tags_cases() {
    let v = |tags: &[&str]| tags.iter().map(|t| t.to_string()).collect::<Vec<_>>();
    let cases = [
        (
            "untagged request matches everything",
            v(&["eu"]),
            v(&[]),
            "any",
            true,
        ),
        (
            "untagged connection excluded from tagged request",
            v(&[]),
            v(&["eu"]),
            "any",
            false,
        ),
        (
            "any: one shared tag",
            v(&["us", "eu"]),
            v(&["eu", "jp"]),
            "any",
            true,
        ),
        (
            "any: no shared tag",
            v(&["us"]),
            v(&["eu", "jp"]),
            "any",
            false,
        ),
        (
            "all: connection covers the request",
            v(&["eu", "us", "cheap"]),
            v(&["eu", "cheap"]),
            "all",
            true,
        ),
        (
            "all: connection misses one tag",
            v(&["eu"]),
            v(&["eu", "cheap"]),
            "all",
            false,
        ),
        ("empty mode reads as any", v(&["eu"]), v(&["eu"]), "", true),
    ];
    for (name, conn_tags, request_tags, mode, want) in cases {
        assert_eq!(
            matches_routing_tags(&conn_tags, &request_tags, mode),
            want,
            "{name}"
        );
    }
}

fn tagged(f: &Fixture, id: &str, tags: &[&str]) {
    f.deepseek(
        id,
        1,
        &json!({"apiKey": format!("key-{id}"), "providerSpecificData": {"tags": tags}}).to_string(),
    );
}

// go: internal/handlers/chat/routing_tags_test.go::TestRoutingTagsRefuseWhenNoConnectionMatches
#[test]
fn routing_tags_refuse_when_no_connection_matches() {
    let f = fixture();
    tagged(&f, "conn-eu", &["eu"]);
    let steer =
        resolve_request_routing_tags(&json!({"metadata":{"tags":"jp","tag_match_mode":"all"}}));
    let selection = SelectCtx {
        routing_tags: steer,
        ..SelectCtx::default()
    };
    assert!(
        f.state
            .get_best_connection("deepseek", "", &[], "deepseek-chat", &selection)
            .is_err()
    );
}

// go: internal/handlers/chat/routing_tags_test.go::TestRoutingTagsUntaggedRequestKeepsWholePool
#[test]
fn routing_tags_untagged_request_keeps_whole_pool() {
    let f = fixture();
    tagged(&f, "conn-eu", &["eu"]);
    pick(&f, "deepseek", "", &[], "deepseek-chat")
        .expect("an untagged request must keep every connection");
}

fn row_with_data(id: &str, data: &str) -> ProviderConnection {
    let mut c = conn(id);
    c.data = data.into();
    c
}

// go: internal/handlers/chat/strict_model_test.go::TestFilterConnectionsForModel_Conditions
#[test]
fn filter_connections_for_model_conditions() {
    let all = vec![
        row_with_data("c1", r#"{"assignedModel":"gpt-4o"}"#),
        row_with_data("c2", r#"{"freebuffModel":"o3-mini"}"#),
        row_with_data(
            "c3",
            r#"{"providerSpecificData":{"assignedModel":"gpt-4o"}}"#,
        ),
        row_with_data(
            "c4",
            r#"{"providerSpecificData":{"freebuffModel":"claude-3-5-sonnet"}}"#,
        ),
        row_with_data("c5", r#"{"apiKey":"sk-none"}"#),
        row_with_data("c6", "{invalid-json}"),
    ];
    let ids = |conns: Vec<ProviderConnection>| conns.into_iter().map(|c| c.id).collect::<Vec<_>>();
    assert_eq!(
        filter_connections_for_model("openai", all.clone(), "gpt-4o", None).len(),
        all.len()
    );
    let empty = SettingsData::default();
    assert_eq!(
        filter_connections_for_model("openai", all.clone(), "gpt-4o", Some(&empty)).len(),
        all.len()
    );
    let mut settings = SettingsData::default();
    settings.provider_strategies.insert(
        "openai".into(),
        ProviderStrategy {
            strict_model_assignment: true,
            ..Default::default()
        },
    );
    assert_eq!(
        filter_connections_for_model("openai", all.clone(), "", Some(&settings)).len(),
        all.len()
    );
    assert_eq!(
        filter_connections_for_model("anthropic", all.clone(), "gpt-4o", Some(&settings)).len(),
        all.len()
    );
    settings
        .provider_strategies
        .insert("openai".into(), ProviderStrategy::default());
    assert_eq!(
        filter_connections_for_model("openai", all.clone(), "gpt-4o", Some(&settings)).len(),
        all.len()
    );
    settings.provider_strategies.insert(
        "openai".into(),
        ProviderStrategy {
            strict_model_assignment: true,
            ..Default::default()
        },
    );
    assert_eq!(
        ids(filter_connections_for_model(
            "openai",
            all.clone(),
            "gpt-4o",
            Some(&settings)
        )),
        ["c1", "c3"]
    );
    assert_eq!(
        ids(filter_connections_for_model(
            "openai",
            all.clone(),
            "o3-mini",
            Some(&settings)
        )),
        ["c2"]
    );
    assert_eq!(
        ids(filter_connections_for_model(
            "openai",
            all.clone(),
            "claude-3-5-sonnet",
            Some(&settings)
        )),
        ["c4"]
    );
    assert!(
        filter_connections_for_model("openai", all, "nonexistent-model", Some(&settings))
            .is_empty()
    );
}

// go: internal/handlers/chat/strict_model_test.go::TestGetBestConnection_StrictAssignmentIntegration
#[test]
fn get_best_connection_strict_assignment_integration() {
    let f = fixture();
    f.insert_conn(
        "test-strict",
        "conn-a",
        10,
        r#"{"apiKey":"key-a","assignedModel":"model-a"}"#,
    );
    f.insert_conn(
        "test-strict",
        "conn-b",
        5,
        r#"{"apiKey":"key-b","providerSpecificData":{"assignedModel":"model-b"}}"#,
    );
    f.insert_conn("test-strict", "conn-unassigned", 1, r#"{"apiKey":"key-unassigned"}"#);
    f.raw_settings(r#"{"providerStrategies":{"test-strict":{"strictModelAssignment":true}}}"#);
    assert_eq!(picked_id(&f, "test-strict", "model-a"), "conn-a");
    assert_eq!(picked_id(&f, "test-strict", "model-b"), "conn-b");
    let error = pick(&f, "test-strict", "", &[], "unassigned-model").expect_err("unassigned model");
    assert!(error.0.contains("no connection assigned to model unassigned-model for provider test-strict under strict assignment"), "{error}");
    let error = pick(&f, "test-strict", "", &[], "model-c").expect_err("unassigned connection is not a strict assignment");
    assert!(error.0.contains("no connection assigned to model model-c for provider test-strict under strict assignment"), "{error}");
    f.raw_settings(r#"{"providerStrategies":{"test-strict":{"strictModelAssignment":false}}}"#);
    assert_eq!(picked_id(&f, "test-strict", "model-c"), "conn-unassigned");
}

fn bypass_data(ignore: bool) -> String {
    let mut data =
        json!({"apiKey": "sk-test-deepseek-key", "rateLimitedUntil": iso_in(Duration::hours(1))});
    if ignore {
        data["ignoreRateLimit"] = json!(true);
    }
    data.to_string()
}

// go: internal/handlers/chat/rate_limit_bypass_test.go::TestGetBestConnection_IgnoreRateLimitBypassesAccountCooldown
#[test]
fn get_best_connection_ignore_rate_limit_bypasses_account_cooldown() {
    let f = fixture();
    f.deepseek("conn-flagged", 1, &bypass_data(true));
    f.deepseek("conn-plain", 2, &bypass_data(false));
    assert_eq!(picked_id(&f, "deepseek", "deepseek-chat"), "conn-flagged");
}

// go: internal/handlers/chat/rate_limit_bypass_test.go::TestIgnoredAccountPark_ReportsTheRiddenOutWindow
#[test]
fn ignored_account_park_reports_the_ridden_out_window() {
    let f = fixture();
    f.deepseek("conn-flagged", 1, &bypass_data(true));
    let selected = pick(&f, "deepseek", "", &[], "deepseek-chat").expect("selection");
    let ride = ignored_account_park(&selected.conn, chrono::Utc::now())
        .expect("the parked window the connection rides out");
    assert!(ride > chrono::Utc::now(), "{ride}");
}

// go: internal/handlers/chat/rate_limit_bypass_test.go::TestPinnedConnectionIneligible_FlaggedKeepsReauthAndBanParks
#[test]
fn pinned_connection_ineligible_flagged_keeps_reauth_and_ban_parks() {
    let quota = iso_in(Duration::hours(1));
    let reauth = iso_in(Duration::hours(2));
    let ban = iso_in(Duration::hours(3));
    let cases = [
        (
            "flagged with a live reauth park",
            format!(
                r#"{{"apiKey":"sk-x","rateLimitedUntil":"{quota}","oauthLockedUntil":"{reauth}","ignoreRateLimit":true}}"#
            ),
            true,
        ),
        (
            "flagged with a live account-ban lockout",
            format!(
                r#"{{"apiKey":"sk-x","rateLimitedUntil":"{quota}","accountLockedUntil":"{ban}","ignoreRateLimit":true}}"#
            ),
            true,
        ),
        (
            "unflagged with a live reauth park",
            format!(
                r#"{{"apiKey":"sk-x","rateLimitedUntil":"{quota}","oauthLockedUntil":"{reauth}"}}"#
            ),
            true,
        ),
        (
            "flagged with only the quota cooldown",
            format!(r#"{{"apiKey":"sk-x","rateLimitedUntil":"{quota}","ignoreRateLimit":true}}"#),
            false,
        ),
        (
            "unflagged with only the quota cooldown",
            format!(r#"{{"apiKey":"sk-x","rateLimitedUntil":"{quota}"}}"#),
            true,
        ),
    ];
    let f = fixture();
    for (name, data, want) in cases {
        let mut row = row_with_data("conn-flagged", &data);
        row.provider = "deepseek".into();
        let (ineligible, reason) =
            f.state
                .pinned_connection_ineligible(&row, &[], "deepseek-chat", &ctx(), None);
        assert_eq!(ineligible, want, "{name}: {reason}");
    }
}

fn rotating(strategy: &str, sticky: i64) -> ProviderStrategy {
    ProviderStrategy {
        rotate_strategy: strategy.into(),
        sticky_limit: sticky,
        ..Default::default()
    }
}

fn heads(
    f: &Fixture,
    conns: &mut [ProviderConnection],
    strategy: &ProviderStrategy,
    calls: usize,
) -> Vec<String> {
    (0..calls)
        .map(|_| {
            f.state.apply_connection_strategy(conns, strategy)[0]
                .id
                .clone()
        })
        .collect()
}

// go: internal/handlers/chat/connection_strategy_test.go::TestApplyConnectionStrategy_RoundRobin
#[test]
fn apply_connection_strategy_round_robin() {
    let f = fixture();
    let mut conns = vec![conn("conn-1"), conn("conn-2"), conn("conn-3")];
    assert_eq!(
        heads(&f, &mut conns, &rotating("round-robin", 0), 4),
        ["conn-1", "conn-2", "conn-3", "conn-1"]
    );
}

// go: internal/handlers/chat/connection_strategy_test.go::TestApplyConnectionStrategy_Sticky
#[test]
fn apply_connection_strategy_sticky() {
    let f = fixture();
    let mut conns = vec![conn("conn-1"), conn("conn-2")];
    assert_eq!(
        heads(&f, &mut conns, &rotating("sticky", 3), 7),
        [
            "conn-1", "conn-1", "conn-1", "conn-2", "conn-2", "conn-2", "conn-1"
        ]
    );
}

// go: internal/handlers/chat/connection_strategy_test.go::TestGetBestConnection_WithRoundRobinStrategy
#[test]
fn get_best_connection_with_round_robin_strategy() {
    let f = fixture();
    for (i, id) in ["conn-ag-1", "conn-ag-2", "conn-ag-3"]
        .into_iter()
        .enumerate()
    {
        f.insert_conn("antigravity", id, i as i64 + 1, &json!({"apiKey": format!("tok-{}", i + 1), "baseUrl": format!("https://mock.example.com/{}", i + 1)}).to_string());
    }
    f.raw_settings(r#"{"providerStrategies":{"antigravity":{"rotateStrategy":"round-robin"}}}"#);
    let got = (0..4)
        .map(|_| picked_id(&f, "antigravity", ""))
        .collect::<Vec<_>>();
    assert_eq!(got, ["conn-ag-1", "conn-ag-2", "conn-ag-3", "conn-ag-1"]);
}

// go: internal/handlers/chat/connection_strategy_test.go::TestGetBestConnection_DashboardFallbackStrategyKey
#[test]
fn get_best_connection_dashboard_fallback_strategy_key() {
    let f = fixture();
    f.deepseek(
        "conn-ds-1",
        1,
        r#"{"apiKey":"sk-1","baseUrl":"https://mock.example.com/1"}"#,
    );
    f.deepseek(
        "conn-ds-2",
        2,
        r#"{"apiKey":"sk-2","baseUrl":"https://mock.example.com/2"}"#,
    );
    f.raw_settings(r#"{"providerStrategies":{"deepseek":{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":2}}}"#);
    let got = (0..3)
        .map(|_| picked_id(&f, "deepseek", ""))
        .collect::<Vec<_>>();
    assert_eq!(got, ["conn-ds-1", "conn-ds-1", "conn-ds-2"]);
}

// go: internal/handlers/chat/connection_strategy_test.go::TestGetBestConnection_GlobalFallbackStrategy
#[test]
fn get_best_connection_global_fallback_strategy() {
    let f = fixture();
    f.deepseek(
        "conn-ds-1",
        1,
        r#"{"apiKey":"sk-1","baseUrl":"https://mock.example.com/1"}"#,
    );
    f.deepseek(
        "conn-ds-2",
        2,
        r#"{"apiKey":"sk-2","baseUrl":"https://mock.example.com/2"}"#,
    );
    f.raw_settings(r#"{"fallbackStrategy":"round-robin","stickyRoundRobinLimit":1}"#);
    let got = (0..3)
        .map(|_| picked_id(&f, "deepseek", ""))
        .collect::<Vec<_>>();
    assert_eq!(got, ["conn-ds-1", "conn-ds-2", "conn-ds-1"]);
}

// go: internal/handlers/chat/leastbusy_test.go::TestLeastBusyIsAStrategy
#[test]
fn least_busy_is_a_strategy() {
    let f = fixture();
    f.state.balancer.least_busy.note_pick("a");
    for name in ["least-busy", "leastbusy"] {
        let mut conns = vec![conn("a"), conn("b")];
        let got = f
            .state
            .apply_connection_strategy(&mut conns, &rotating(name, 0));
        assert_eq!(got[0].id, "b", "{name}");
    }
}
