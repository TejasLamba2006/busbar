use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Value, json};

use crate::admin::test_support::{call, test_state};

#[tokio::test]
async fn connection_status_http_surface_matches_filters() {
    let (_file, state) = test_state();
    let timestamp = |offset| {
        (Utc::now() + Duration::hours(offset)).to_rfc3339_opts(SecondsFormat::Secs, true)
    };
    let live = timestamp(1);
    let expired = timestamp(-1);
    for (id, active, data) in [
        ("expired-lock", true, json!({"testStatus":"unavailable", "modelLock_gpt-5":expired})),
        ("rate-limited", true, json!({"testStatus":"unavailable", "rateLimitedUntil":live, "lastError":{"message":"Rate limit reached", "status":429}})),
        ("quota-exhausted", true, json!({"testStatus":"unavailable", "lastError":"credit insufficient balance: balance=0"})),
        ("dead-login", true, json!({"testStatus":"unavailable", "lastError":{"message":"invalid api key", "status":401}})),
        ("switched-off", false, json!({"testStatus":"active"})),
        ("healthy", true, json!({"testStatus":"active"})),
    ] {
        state.repo.create_provider_connection(
            id,
            "codex",
            "oauth",
            id,
            None,
            data.as_object().expect("connection data object"),
        ).expect("create connection");
        if !active {
            state.repo.set_connection_active(id, false).expect("disable connection");
        }
    }
    async fn get(state: &crate::ApiState, path: &str) -> Value {
        let (status, value) = call(state, "GET", path, None).await;
        assert_eq!(status, 200, "{value}");
        value
    }

    let (_, rows) = call(&state, "GET", "/api/connections", None).await;
    let rows = rows.as_array().unwrap();
    for (id, effective, active, variant) in [
        ("expired-lock", "active", true, "success"),
        ("rate-limited", "rate_limited", false, "warn"),
        ("quota-exhausted", "quota_exhausted", false, "error"),
        ("dead-login", "unavailable", false, "error"),
        ("switched-off", "disabled", false, "default"),
        ("healthy", "active", true, "success"),
    ] {
        let row = rows.iter().find(|row| row["id"] == id).unwrap();
        assert_eq!(row["effectiveStatus"], effective, "{id}");
        assert_eq!(row["isEffectivelyActive"], active, "{id}");
        assert_eq!(row["statusVariant"], variant, "{id}");
    }
    for (filter, expected) in [
        ("active", ["expired-lock", "healthy"].as_slice()),
        ("inactive", ["dead-login", "quota-exhausted", "rate-limited", "switched-off"].as_slice()),
        ("error", ["dead-login", "quota-exhausted"].as_slice()),
    ] {
        let body = get(&state, &format!("/api/providers/client?accountStatus={filter}")).await;
        let mut got = body["connections"].as_array().unwrap().iter()
            .map(|row| row["id"].as_str().unwrap()).collect::<Vec<_>>();
        got.sort_unstable();
        assert_eq!(got, expected, "accountStatus={filter}");
    }
}
