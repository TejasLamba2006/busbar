use std::collections::BTreeSet;

use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Value, json};

use super::{call, exec_sql, seed_conn, set_data, test_state};
use crate::providers::usage_eligible::{USAGE_APIKEY_PROVIDERS, USAGE_SUPPORTED_PROVIDERS};

fn seed_providers_client(state: &crate::ApiState) {
    for (id, provider, auth_type, name, key) in [
        ("c-codex", "codex", "oauth", "Codex Work", "secret-codex"),
        ("c-kimi", "kimi", "apikey", "Kimi Key", "secret-kimi"),
        ("c-openai", "openai", "apikey", "OpenAI", "secret-openai"), // not usage-eligible
        (
            "c-long",
            "trae",
            "oauth",
            "abcdefghijklmnopqrstuvwxyz0123456789ABCD",
            "secret-trae",
        ),
    ] {
        seed_conn(state, id, provider, auth_type, name, key);
    }
}

async fn get_providers_client(state: &crate::ApiState, query: &str) -> Value {
    let (status, body) = call(state, "GET", &format!("/api/providers/client{query}"), None).await;
    assert_eq!(status, 200, "{body}");
    body
}

fn conns(out: &Value) -> Vec<Value> {
    out["connections"].as_array().cloned().unwrap_or_default()
}

fn conn_ids(out: &Value) -> Vec<String> {
    let mut ids: Vec<String> = conns(out)
        .iter()
        .map(|c| c["id"].as_str().unwrap_or_default().to_owned())
        .collect();
    ids.sort();
    ids
}

fn rfc3339(offset: Duration) -> String {
    (Utc::now() + offset).to_rfc3339_opts(SecondsFormat::Secs, true)
}

// go: internal/handlers/dashboard/providers_client_test.go::TestProvidersClientPagination
#[tokio::test]
async fn providers_client_pagination() {
    let (_f, state) = test_state();
    seed_providers_client(&state);
    let out = get_providers_client(&state, "").await;
    let list = conns(&out);
    assert_eq!(
        list.len(),
        3,
        "expected 3 eligible connections (openai excluded)"
    );
    assert_eq!(out["pagination"]["total"], 3);
    assert_eq!(out["pagination"]["totalPages"], 1);
    assert_eq!(out["totals"]["eligibleConnections"], 3);
    assert_eq!(out["providerOptions"].as_array().unwrap().len(), 3);
    for c in &list {
        if c["provider"] == "trae" {
            assert_eq!(c["name"], "abcdefghij***");
        }
        if c["id"] == "c-kimi" {
            assert_eq!(c["authType"], "apikey");
        }
    }
    assert!(
        !out.to_string().contains("secret-"),
        "response leaks secrets"
    );
}

// go: internal/handlers/dashboard/providers_client_test.go::TestProvidersClientFilters
#[tokio::test]
async fn providers_client_filters() {
    let (_f, state) = test_state();
    seed_providers_client(&state);
    exec_sql(
        &state,
        "UPDATE providerConnections SET isActive = 0 WHERE id = 'c-kimi'",
    );
    assert_eq!(
        conns(&get_providers_client(&state, "?provider=kimi").await).len(),
        1
    );
    assert_eq!(
        conn_ids(&get_providers_client(&state, "?accountStatus=inactive").await),
        ["c-kimi"]
    );
    assert_eq!(
        conns(&get_providers_client(&state, "?accountStatus=active").await).len(),
        2
    );
}

// go: internal/handlers/dashboard/providers_client_test.go::TestProvidersClientPaging
#[tokio::test]
async fn providers_client_paging() {
    let (_f, state) = test_state();
    seed_providers_client(&state);
    let out = get_providers_client(&state, "?pageSize=2&page=2").await;
    assert_eq!(conns(&out).len(), 1);
    assert_eq!(
        out["pagination"],
        json!({"page": 2, "pageSize": 2, "total": 3, "totalPages": 2})
    );
    let out = get_providers_client(&state, "?pageSize=2&page=99").await;
    assert_eq!(
        conns(&out).len(),
        1,
        "an out-of-range page clamps to the last page"
    );
}

// go: internal/handlers/dashboard/providers_client_test.go::TestProvidersClientProviderSort
#[tokio::test]
async fn providers_client_provider_sort() {
    let (_f, state) = test_state();
    seed_providers_client(&state);
    let out = get_providers_client(&state, "?sort=provider").await;
    let providers: Vec<Value> = conns(&out).iter().map(|c| c["provider"].clone()).collect();
    assert_eq!(providers, ["codex", "kimi", "trae"]);
}

// go: internal/handlers/dashboard/providers_client_test.go::TestSanitizeProviderConnection_LastErrorString
#[tokio::test]
async fn sanitize_provider_connection_last_error_string() {
    let (_f, state) = test_state();
    seed_conn(
        &state,
        "c-err",
        "codex",
        "oauth",
        "Codex Err",
        "secret-codex",
    );
    state
        .repo
        .lock_connection_rate_limit(
            "c-err",
            &rfc3339(Duration::minutes(1)),
            429,
            "Rate limit reached",
            1,
        )
        .unwrap();
    let out = get_providers_client(&state, "?provider=codex").await;
    let first = conns(&out)
        .into_iter()
        .next()
        .expect("expected codex connection");
    assert_eq!(first["lastError"], "Rate limit reached");
}

// go: internal/handlers/dashboard/providers_client_test.go::TestHiddenProvidersStayOutOfTheQuotaList
#[tokio::test]
async fn hidden_providers_stay_out_of_the_quota_list() {
    let (_f, state) = test_state();
    for (id, provider, auth_type) in [
        ("c-claude", "claude", "oauth"),
        ("c-deepseek", "deepseek", "apikey"),
        ("c-mmf", "mmf", "apikey"),
    ] {
        seed_conn(
            &state,
            id,
            provider,
            auth_type,
            id,
            &format!("sk-{provider}"),
        );
    }
    let out = get_providers_client(&state, "").await;
    let opts: Vec<String> = out["providerOptions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o.as_str().map(str::to_owned))
        .collect();
    assert!(
        !opts.contains(&"mmf".to_owned()),
        "hidden provider mmf reached the quota provider list: {opts:?}"
    );
    assert_eq!(
        opts.len(),
        2,
        "providerOptions = {opts:?}, want the two visible providers only"
    );
}

// go: internal/handlers/dashboard/providers_client_test.go::TestProvidersClientIncludesAGYACP
#[tokio::test]
async fn providers_client_includes_agyacp() {
    let (_f, state) = test_state();
    seed_conn(
        &state,
        "agcpy-1",
        "agy-acp",
        "oauth",
        "Antigravity CLI",
        "sk-agcpy",
    );
    let out = get_providers_client(&state, "").await;
    assert!(
        out["providerOptions"]
            .as_array()
            .unwrap()
            .contains(&json!("agy-acp")),
        "{out}"
    );
    assert!(
        conns(&out)
            .iter()
            .any(|c| c["id"] == "agcpy-1" && c["provider"] == "agy-acp"),
        "{out}"
    );
    assert_eq!(out["totals"]["eligibleConnections"], 1);
}

// go: internal/handlers/dashboard/providers_client_test.go::TestProvidersClientFilters_CooldownAndStatus
#[tokio::test]
async fn providers_client_filters_cooldown_and_status() {
    let (_f, state) = test_state();
    for id in [
        "c-unlocked",
        "c-expired",
        "c-locked",
        "c-ratelimited",
        "c-exhausted",
    ] {
        seed_conn(&state, id, "codex", "oauth", id, &format!("secret-{id}"));
    }
    state
        .repo
        .lock_connection_model("c-unlocked", "gpt-5", 3600, 1)
        .unwrap();
    state
        .repo
        .unlock_connection_model("c-unlocked", "gpt-5")
        .unwrap();
    state
        .repo
        .lock_connection_model("c-expired", "gpt-5", -3600, 1)
        .unwrap();
    state
        .repo
        .lock_connection_model("c-locked", "gpt-5", 3600, 1)
        .unwrap();
    state
        .repo
        .lock_connection_rate_limit(
            "c-ratelimited",
            &rfc3339(Duration::hours(1)),
            429,
            "Rate limit reached",
            1,
        )
        .unwrap();
    set_data(
        &state,
        "c-exhausted",
        &json!({"testStatus": "unavailable", "lastError": "credit insufficient balance: balance=0"}),
    );

    let active = get_providers_client(&state, "?accountStatus=active").await;
    for c in conns(&active) {
        assert_eq!(c["effectiveStatus"], "active", "{c}");
        assert_eq!(c["isEffectivelyActive"], true, "{c}");
    }
    assert_eq!(conn_ids(&active), ["c-expired", "c-unlocked"]);
    let inactive = get_providers_client(&state, "?accountStatus=inactive").await;
    assert_eq!(
        conn_ids(&inactive),
        ["c-exhausted", "c-locked", "c-ratelimited"]
    );
}

// go: internal/handlers/dashboard/providers_client_status_filter_test.go::TestProvidersClientFilters_ErrorAndCooldown
#[tokio::test]
async fn providers_client_filters_error_and_cooldown() {
    let (_f, state) = test_state();
    let ids = [
        "c-ok",
        "c-authfail",
        "c-quota",
        "c-ratelimit",
        "c-oauthlocked",
        "c-accountlocked",
        "c-modellocked",
        "c-lapsed",
    ];
    for id in ids {
        seed_conn(&state, id, "codex", "oauth", id, &format!("secret-{id}"));
    }
    for (id, data) in [
        (
            "c-authfail",
            json!({"testStatus": "unavailable", "lastError": {"message": "invalid api key", "status": 401}}),
        ),
        (
            "c-quota",
            json!({"testStatus": "unavailable", "lastError": "credit insufficient balance: balance=0"}),
        ),
        (
            "c-oauthlocked",
            json!({"oauthLockedUntil": rfc3339(Duration::hours(1))}),
        ),
        (
            "c-accountlocked",
            json!({"accountLockedUntil": rfc3339(Duration::hours(1))}),
        ),
        (
            "c-lapsed",
            json!({"rateLimitedUntil": rfc3339(Duration::hours(-1))}),
        ),
    ] {
        set_data(&state, id, &data);
    }
    state
        .repo
        .lock_connection_rate_limit(
            "c-ratelimit",
            &rfc3339(Duration::hours(1)),
            429,
            "Rate limit reached",
            1,
        )
        .unwrap();
    state
        .repo
        .lock_connection_model("c-modellocked", "gpt-5", 3600, 1)
        .unwrap();

    let all: BTreeSet<String> = ids.iter().map(|id| (*id).to_owned()).collect();
    for (query, want) in [
        (
            "?accountStatus=error",
            vec!["c-authfail", "c-modellocked", "c-quota"],
        ),
        (
            "?accountStatus=cooldown",
            vec!["c-accountlocked", "c-oauthlocked", "c-ratelimit"],
        ),
        (
            "?accountStatus=all",
            all.iter().map(String::as_str).collect(),
        ),
        (
            "?accountStatus=bogus",
            all.iter().map(String::as_str).collect(),
        ),
    ] {
        assert_eq!(
            conn_ids(&get_providers_client(&state, query).await),
            want,
            "{query}"
        );
    }
}

// go: internal/handlers/dashboard/usage_clinepass_test.go::TestClinePassUsageEligibility
#[test]
fn cline_pass_usage_eligibility() {
    assert!(
        USAGE_SUPPORTED_PROVIDERS.contains(&"clinepass"),
        "clinepass missing from usageSupportedProviders"
    );
    assert!(
        USAGE_APIKEY_PROVIDERS.contains(&"clinepass"),
        "its key reads the same endpoint"
    );
}
