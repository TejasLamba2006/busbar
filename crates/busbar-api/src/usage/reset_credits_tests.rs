use std::time::Duration;

use axum::http::StatusCode;
use chrono::Utc;
use busbar_chat::codexquota::Endpoints as CodexEndpoints;
use serde_json::{Value, json};

use super::{
    live::{
        Endpoints,
        testutil::{Mock, Reply, serve},
    },
    quota::UsageRuntime,
    reset_credits::{consume_claude, consume_codex, list_claude, list_codex},
    test_support::{body_json, runtime, seed, state},
};

/// Points the wham endpoints at `base` (`/credits`, `/credits/consume`).
fn codex_runtime(base: &str) -> UsageRuntime {
    runtime(
        Endpoints {
            codex: CodexEndpoints {
                reset_credits: format!("{base}/credits"),
                consume_reset_credits: format!("{base}/credits/consume"),
                ..CodexEndpoints::default()
            },
            ..Endpoints::default()
        },
        Duration::ZERO,
    )
}

fn codex_data(token: &str, account: &str) -> Value {
    json!({"accessToken": token, "providerSpecificData": {"chatgptAccountId": account}})
}

fn claude_data(token: &str, org: &str) -> Value {
    json!({"accessToken": token, "providerSpecificData": {"organizationUuid": org}})
}

async fn codex_upstream(consume_status: u16, consume_body: &'static str) -> Mock {
    serve(move |seen| {
        if seen.path == "/credits/consume" {
            Reply::with_body(consume_status, consume_body)
        } else {
            Reply::json(r#"{"credits":[{"credit_id":"c1"}]}"#)
        }
    })
    .await
}

// go: internal/handlers/dashboard/usage_codex_reset_test.go::TestCodexResetCreditListRoute
#[tokio::test]
async fn codex_reset_credit_list_route() {
    let (_dir, state) = state();
    let mock = serve(|_| {
        Reply::json(
            r#"{"credits":[{"credit_id":"c1","title":"Weekly reset"}],"available_count":1}"#,
        )
    })
    .await;
    seed(
        &state,
        "codex-1",
        "codex",
        "oauth",
        &codex_data("tok-1", "acct-1"),
    );
    let (status, body) =
        body_json(list_codex(&state, &codex_runtime(&mock.url), "codex-1").await).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["credits"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["credits"][0]["selectionToken"], "c1");
    assert_eq!(body["availableCount"], 1);
    // The wham endpoint scopes credits per Codex account.
    assert_eq!(mock.calls()[0].header("chatgpt-account-id"), "acct-1");
}

// go: internal/handlers/dashboard/usage_codex_reset_test.go::TestCodexResetCreditConsumeRoute
#[tokio::test]
async fn codex_reset_credit_consume_route() {
    let (_dir, state) = state();
    let mock = codex_upstream(200, r#"{"outcome":"reset"}"#).await;
    seed(
        &state,
        "codex-route-1",
        "codex",
        "oauth",
        &codex_data("tok-1", "acct-1"),
    );
    busbar_chat::codex_quota_block::block_codex_connection_until(
        "codex-route-1",
        Utc::now() + chrono::Duration::hours(1),
    );
    state
        .repo
        .lock_connection_model("codex-route-1", "gpt-6.1-sol", 3600, 1)
        .unwrap();
    assert!(
        busbar_chat::codex_quota_block::is_codex_connection_exhausted("codex-route-1"),
        "precondition: blocked in quota cache"
    );

    let payload = json!({"selectionToken": "c1", "idempotencyKey": "idem-1"}).to_string();
    let (status, body) = body_json(
        consume_codex(
            &state,
            &codex_runtime(&mock.url),
            "codex-route-1",
            Some(payload.as_bytes()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !busbar_chat::codex_quota_block::is_codex_connection_exhausted("codex-route-1"),
        "consume must unblock the quota cache"
    );
    assert!(
        !state
            .repo
            .is_connection_model_locked("codex-route-1", "gpt-6.1-sol")
            .unwrap(),
        "consume must clear the model lock"
    );
    assert_eq!(body["outcome"], "reset");
    let consumed = mock.calls_to("/credits/consume")[0].json();
    assert_eq!(
        (
            consumed["credit_id"].as_str(),
            consumed["redeem_request_id"].as_str()
        ),
        (Some("c1"), Some("idem-1"))
    );
}

// go: internal/handlers/dashboard/usage_codex_reset_test.go::TestCodexResetCreditConsumeDoesNotUnlockOtherConnections
#[tokio::test]
async fn codex_reset_credit_consume_does_not_unlock_other_connections() {
    let (_dir, state) = state();
    let mock = codex_upstream(200, r#"{"outcome":"reset"}"#).await;
    seed(
        &state,
        "codex-sib-1",
        "codex",
        "oauth",
        &codex_data("tok-1", "acct-1"),
    );
    seed(
        &state,
        "codex-sib-2",
        "codex",
        "oauth",
        &codex_data("tok-2", "acct-2"),
    );
    for id in ["codex-sib-1", "codex-sib-2"] {
        state
            .repo
            .lock_connection_model(id, "gpt-6.1-sol", 3600, 1)
            .unwrap();
        busbar_chat::codex_quota_block::block_codex_connection_until(
            id,
            Utc::now() + chrono::Duration::hours(1),
        );
    }
    let payload = json!({"selectionToken": "c1", "idempotencyKey": "idem-1"}).to_string();
    let (status, body) = body_json(
        consume_codex(
            &state,
            &codex_runtime(&mock.url),
            "codex-sib-1",
            Some(payload.as_bytes()),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !state
            .repo
            .is_connection_model_locked("codex-sib-1", "gpt-6.1-sol")
            .unwrap()
    );
    assert!(!busbar_chat::codex_quota_block::is_codex_connection_exhausted(
        "codex-sib-1"
    ));
    assert!(
        state
            .repo
            .is_connection_model_locked("codex-sib-2", "gpt-6.1-sol")
            .unwrap(),
        "sibling model lock must remain"
    );
    assert!(
        busbar_chat::codex_quota_block::is_codex_connection_exhausted("codex-sib-2"),
        "sibling quota block must remain"
    );
}

// go: internal/handlers/dashboard/usage_codex_reset_test.go::TestCodexResetCreditConsumeSurfacesTypedRefusal
#[tokio::test]
async fn codex_reset_credit_consume_surfaces_typed_refusal() {
    let (_dir, state) = state();
    let mock = codex_upstream(409, r#"{"outcome":"no_credit"}"#).await;
    seed(
        &state,
        "codex-1",
        "codex",
        "oauth",
        &codex_data("tok-1", "acct-1"),
    );
    let (status, body) = body_json(
        consume_codex(
            &state,
            &codex_runtime(&mock.url),
            "codex-1",
            Some(br#"{"selectionToken":"c1"}"#),
        )
        .await,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        body["code"], "no_credit",
        "body should carry the typed code: {body}"
    );
}

// go: internal/handlers/dashboard/usage_codex_reset_test.go::TestCodexResetCreditRejectsWrongConnectionShape
#[tokio::test]
async fn codex_reset_credit_rejects_wrong_connection_shape() {
    for (provider, auth_type, words) in
        [("openai", "apikey", "Codex"), ("codex", "apikey", "OAuth")]
    {
        let (_dir, state) = state();
        seed(
            &state,
            "conn-x",
            provider,
            auth_type,
            &json!({"apiKey": "sk-x"}),
        );
        let (status, body) =
            body_json(list_codex(&state, &UsageRuntime::default(), "conn-x").await).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{provider}/{auth_type}: {body}"
        );
        assert!(
            body.to_string().contains(words),
            "body should explain why: {body}"
        );
    }
}

// go: internal/handlers/dashboard/usage_codex_reset_test.go::TestCodexResetCreditRejectsMissingConnection
#[tokio::test]
async fn codex_reset_credit_rejects_missing_connection() {
    let (_dir, state) = state();
    let (status, body) =
        body_json(list_codex(&state, &UsageRuntime::default(), "nope").await).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

// go: internal/handlers/dashboard/usage_codex_reset_test.go::TestCodexResetCreditUpstreamAuthFailureIsNotA401
#[tokio::test]
async fn codex_reset_credit_upstream_auth_failure_is_not_a_401() {
    for upstream in [401_u16, 403] {
        let (_dir, state) = state();
        let mock = serve(move |_| Reply::status(upstream)).await;
        seed(
            &state,
            "codex-1",
            "codex",
            "oauth",
            &codex_data("stale", "acct-1"),
        );
        let (status, body) =
            body_json(list_codex(&state, &codex_runtime(&mock.url), "codex-1").await).await;
        assert_ne!(
            status,
            StatusCode::UNAUTHORIZED,
            "upstream {upstream} surfaced as 401; the client would log the user out: {body}"
        );
        assert_eq!(
            status,
            StatusCode::FAILED_DEPENDENCY,
            "upstream {upstream}: {body}"
        );
    }
}

/// Cloudflare replaces the body of a 502 or 504, so the reason must travel under another status.
#[tokio::test]
async fn a_refused_claude_reset_list_says_why() {
    for (upstream, words) in [(429_u16, "limiting usage checks"), (401, "refused this login"), (503, "status 503")] {
        let (_dir, state) = state();
        let mock = serve(move |_| Reply::status(upstream)).await;
        let mut endpoints = Endpoints::default();
        endpoints.claude.usage = mock.url.clone();
        seed(&state, "claude-1", "claude", "oauth", &claude_data("tok-1", "org-123"));
        let (status, body) =
            body_json(list_claude(&state, &runtime(endpoints, Duration::ZERO), "claude-1").await).await;
        assert_eq!(status, StatusCode::FAILED_DEPENDENCY, "upstream {upstream}: {body}");
        assert!(body["error"].as_str().is_some_and(|error| error.contains(words)), "upstream {upstream}: {body}");
    }
}

// go: internal/handlers/dashboard/usage_claude_reset_test.go::TestClaudeResetCreditListRoute
#[tokio::test]
async fn claude_reset_credit_list_route() {
    let (_dir, state) = state();
    let mock = serve(|_| {
        Reply::json(
            r#"{"five_hour":{"utilization":0.0},"seven_day":{"utilization":16.0},"cedar_ember":{"eligible":true,"at_limit":false,
            "grants":[{"id":"launch-fable-1","label":"Fable Launch Reset","type":"full","resets_left":1,"usable_now":true,
            "starts_at":"2026-11-09T18:00:00Z","ends_at":"2026-11-17T08:00:00Z","clears":["five_hour","seven_day"]}]}}"#,
        )
    })
    .await;
    let mut endpoints = Endpoints::default();
    endpoints.claude.usage = mock.url.clone();
    seed(
        &state,
        "claude-1",
        "claude",
        "oauth",
        &claude_data("tok-1", "org-123"),
    );
    let (status, body) =
        body_json(list_claude(&state, &runtime(endpoints, Duration::ZERO), "claude-1").await).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["availableCount"], 1);
    assert_eq!(body["credits"].as_array().map(Vec::len), Some(1));
    assert_eq!(body["credits"][0]["selectionToken"], "launch-fable-1");
    assert_eq!(
        body["credits"][0]["description"],
        "Clears: five_hour, seven_day"
    );
}

// go: internal/handlers/dashboard/usage_claude_reset_test.go::TestClaudeResetCreditConsumeRoute
#[tokio::test]
async fn claude_reset_credit_consume_route() {
    let (_dir, state) = state();
    let mock =
        serve(|_| Reply::json(r#"{"result":"reset","resets_left":0,"cleared":["five_hour"]}"#))
            .await;
    let mut endpoints = Endpoints::default();
    endpoints.claude.profile = format!("{}/api/oauth/profile", mock.url);
    endpoints.claude_reset_claim = mock.url.clone();
    let rt = runtime(endpoints, Duration::ZERO);
    seed(
        &state,
        "claude-1",
        "claude",
        "oauth",
        &claude_data("tok-1", "org-test-uuid"),
    );

    let payload = br#"{"selectionToken":"launch-fable-1","idempotencyKey":"idem-123"}"#;
    let (status, body) =
        body_json(consume_claude(&state, &rt, "claude-1", Some(payload)).await).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let call = &mock.calls()[0];
    assert_eq!(
        call.path,
        "/api/organizations/org-test-uuid/reset_rate_limits"
    );
    let sent = call.json();
    assert_eq!(
        (sent["grant_id"].as_str(), sent["program"].as_str()),
        (Some("launch-fable-1"), Some("cedar_ember"))
    );

    seed(&state, "wrong-prov", "openai", "apikey", &json!({}));
    let (status, _) =
        body_json(consume_claude(&state, &rt, "wrong-prov", Some(payload)).await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_clients_account_is_on_by_the_clients_switch() {
    let (_dir, state) = state();
    let mock = serve(|_| Reply::json(r#"{"credits":[]}"#)).await;
    let mut data = codex_data("tok-1", "acct-1");
    data["providerSpecificData"]["ownerKeyId"] = json!("client-key");
    data["providerSpecificData"]["clientActive"] = json!(true);
    seed(&state, "codex-own", "codex", "oauth", &data);
    state
        .repo
        .db()
        .with(|conn| {
            conn.execute("UPDATE providerConnections SET isActive=0", [])
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("switch the row off");
    let (status, body) =
        body_json(list_codex(&state, &codex_runtime(&mock.url), "codex-own").await).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

// The token can rotate while the organization lookup is waiting on the provider.
#[tokio::test]
async fn claude_organization_lookup_keeps_a_token_rotated_meanwhile() {
    let (_dir, state) = state();
    let repo = state.repo.clone();
    let mock = serve(move |request| {
        if request.path.ends_with("/profile") {
            let rotated = json!({"accessToken": "tok-2"});
            repo.update_connection_data("claude-rotates", rotated.as_object().unwrap())
                .unwrap();
        }
        Reply::json(r#"{"organization":{"uuid":"org-9"}}"#)
    })
    .await;
    let mut endpoints = Endpoints::default();
    endpoints.claude.profile = format!("{}/profile", mock.url);
    endpoints.claude.usage = mock.url.clone();
    seed(&state, "claude-rotates", "claude", "oauth", &json!({"accessToken": "tok-1"}));
    list_claude(&state, &runtime(endpoints, Duration::ZERO), "claude-rotates").await;
    let row = state.repo.get_provider_connection_by_id("claude-rotates").unwrap().unwrap();
    let data: serde_json::Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["accessToken"], "tok-2");
    assert_eq!(data["providerSpecificData"]["organizationUuid"], "org-9");
}
