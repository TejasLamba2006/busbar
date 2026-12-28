use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
use busbar_chat::ChatState;
use busbar_chat::lanes::acp::resolve_acp_credentials;
use busbar_chat::resolution::resolve_model;
use busbar_chat::usage_log::{LogContext, UsageLogInfo};
use busbar_core::Usage;
use busbar_db::repo::Repo;
use busbar_db::schema::ensure_core_schema;
use busbar_db::{Db, SqlExt};
use serde_json::{Map, Value, json};
use tempfile::NamedTempFile;

fn fixture() -> (NamedTempFile, ChatState, Arc<Repo>) {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    let state = ChatState::new(db, repo.clone());
    (file, state, repo)
}

fn object(value: Value) -> Map<String, Value> {
    let Value::Object(map) = value else {
        panic!("object")
    };
    map
}

fn rfc3339_in(delta: chrono::Duration) -> String {
    (chrono::Utc::now() + delta).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// go: internal/handlers/chat/agent_session_usage_test.go::TestLogUsageRecordsAgentSessionFromContext
#[test]
fn log_usage_records_agent_session_from_context() {
    let (_file, state, _repo) = fixture();
    let info = UsageLogInfo {
        provider: "openai".into(),
        model: "gpt-test".into(),
        connection_id: "conn-1".into(),
        endpoint: "/v1/chat/completions".into(),
        ..UsageLogInfo::default()
    };
    let caller = "sk-livekey000000000000000000";
    let ctx = LogContext {
        caller_key: caller.into(),
        session_id: "sess-e2e".into(),
        ..LogContext::default()
    };
    let usage = Usage {
        prompt_tokens: 120,
        completion_tokens: 30,
        ..Usage::default()
    };
    state.log_usage(
        &ctx,
        &info,
        &usage,
        42,
        br#"{"model":"gpt-test","messages":[]}"#,
        "",
        0,
    );
    assert!(state.usage_writer.flush(Duration::from_secs(5)));

    let (client_key, session_id, requests): (String, String, i64) = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT client_key, client_session_id, request_count FROM agent_sessions",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .db()
        })
        .expect("read agent session");
    assert_eq!(
        session_id, "sess-e2e",
        "client_session_id comes from the request context"
    );
    assert_eq!(requests, 1);
    assert_eq!(
        client_key,
        busbar_chat::usage_log::mask_api_key(caller),
        "client_key is the masked caller key"
    );

    // A second turn under the same session id aggregates into the same row.
    let ctx = LogContext {
        session_id: "sess-e2e".into(),
        ..LogContext::default()
    };
    let usage = Usage {
        prompt_tokens: 10,
        completion_tokens: 5,
        ..Usage::default()
    };
    state.log_usage(
        &ctx,
        &info,
        &usage,
        20,
        br#"{"model":"gpt-test","messages":[]}"#,
        "",
        0,
    );
    assert!(state.usage_writer.flush(Duration::from_secs(5)));
    let total: i64 = state
        .db
        .with(|c| {
            c.query_row("SELECT SUM(request_count) FROM agent_sessions", [], |r| {
                r.get(0)
            })
            .db()
        })
        .expect("sum");
    assert_eq!(total, 2, "aggregated request_count");
}

// go: internal/handlers/chat/agent_session_usage_test.go::TestLogUsageWithoutSessionStillAggregates
#[test]
fn log_usage_without_session_still_aggregates() {
    let (_file, state, _repo) = fixture();
    let info = UsageLogInfo {
        provider: "openai".into(),
        model: "gpt-test".into(),
        connection_id: "conn-1".into(),
        endpoint: "/v1/chat/completions".into(),
        ..UsageLogInfo::default()
    };
    for _ in 0..2 {
        let usage = Usage {
            prompt_tokens: 7,
            completion_tokens: 3,
            ..Usage::default()
        };
        state.log_usage(
            &LogContext::default(),
            &info,
            &usage,
            15,
            br#"{"model":"gpt-test","messages":[]}"#,
            "",
            0,
        );
    }
    assert!(state.usage_writer.flush(Duration::from_secs(5)));
    let (rows, requests): (i64, i64) = state
        .db
        .with(|c| {
            c.query_row(
                "SELECT COUNT(*), COALESCE(SUM(request_count), 0) FROM agent_sessions",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .db()
        })
        .expect("read sessions");
    assert_eq!(
        (rows, requests),
        (1, 2),
        "the second request joins the idle-window session"
    );
}

fn create_connection(repo: &Repo, id: &str, provider: &str, name: &str, data: Value) {
    repo.create_provider_connection(id, provider, "oauth", name, None, &object(data))
        .expect("create connection");
}

/// Rotates every grant to a fixed pair, recording which provider it was asked about.
struct Rotating {
    provider: &'static str,
    access: &'static str,
    refresh: &'static str,
}

#[async_trait]
impl TokenRefresher for Rotating {
    async fn refresh(
        &self,
        provider: &str,
        _connection: &Map<String, Value>,
    ) -> Result<RefreshedToken, busbar_core::Error> {
        assert_eq!(
            provider, self.provider,
            "refreshed through the wrong provider's refresher"
        );
        Ok(RefreshedToken {
            access_token: self.access.into(),
            refresh_token: Some(self.refresh.into()),
            expires_at: Some(chrono::Utc::now().timestamp() + 3600),
            extra: Map::new(),
        })
    }
}

// go: internal/handlers/chat/agy_acp_credentials_test.go::TestResolveACPCredentialsCopyMode
#[tokio::test]
async fn resolve_acp_credentials_copy_mode() {
    let (_file, state, _repo) = fixture();
    let data = object(
        json!({"accessToken": "copied-access", "refreshToken": "copied-refresh", "expiresAt": rfc3339_in(chrono::Duration::hours(1))}),
    );
    let creds = resolve_acp_credentials(&state, &data, "conn-self")
        .await
        .expect("copy mode");
    assert_eq!(
        (creds.access_token.as_str(), creds.refresh_token.as_str()),
        ("copied-access", "copied-refresh")
    );
    assert!(creds.expires_at.is_some());
}

// go: internal/handlers/chat/agy_acp_credentials_test.go::TestResolveACPCredentialsFromStoredRow
#[tokio::test]
async fn resolve_acp_credentials_from_stored_row() {
    let (_file, state, repo) = fixture();
    create_connection(
        &repo,
        "agcpy-own",
        "agy-acp",
        "own",
        json!({"accessToken": "stored-access", "refreshToken": "stored-refresh", "expiresAt": rfc3339_in(chrono::Duration::hours(1)), "apiKey": "stored-access"}),
    );
    // Exactly what the request path hands down: the connection data minus refreshToken.
    let request_path = object(json!({"apiKey": "stored-access", "accessToken": "stored-access"}));
    let creds = resolve_acp_credentials(&state, &request_path, "agcpy-own")
        .await
        .expect("stored-row copy mode");
    assert_eq!(
        (creds.access_token.as_str(), creds.refresh_token.as_str()),
        ("stored-access", "stored-refresh")
    );
    assert!(creds.expires_at.is_some());
}

// go: internal/handlers/chat/agy_acp_credentials_test.go::TestResolveACPCredentialsNoTokensAnywhere
#[tokio::test]
async fn resolve_acp_credentials_no_tokens_anywhere() {
    let (_file, state, _repo) = fixture();
    let result = resolve_acp_credentials(
        &state,
        &object(json!({"accessToken": "only-access"})),
        "conn-x",
    )
    .await;
    assert!(
        result.is_err(),
        "expected an error when no refresh token exists anywhere"
    );
}

// go: internal/handlers/chat/agy_acp_credentials_test.go::TestResolveACPCredentialsReferenceMode
#[tokio::test]
async fn resolve_acp_credentials_reference_mode() {
    let (_file, state, repo) = fixture();
    create_connection(
        &repo,
        "ag-source",
        "antigravity",
        "source",
        json!({"accessToken": "source-access", "refreshToken": "source-refresh", "expiresAt": rfc3339_in(chrono::Duration::hours(1)), "apiKey": "source-access"}),
    );
    // The source token is unexpired, so no refresh is attempted (the default refresher refuses).
    let data = object(json!({"sourceConnection": "ag-source"}));
    let creds = resolve_acp_credentials(&state, &data, "agcpy-1")
        .await
        .expect("reference mode");
    assert_eq!(
        (creds.access_token.as_str(), creds.refresh_token.as_str()),
        ("source-access", "source-refresh")
    );
    assert!(creds.expires_at.is_some());
}

// go: internal/handlers/chat/agy_acp_credentials_test.go::TestResolveACPCredentialsWrongProvider
#[tokio::test]
async fn resolve_acp_credentials_wrong_provider() {
    let (_file, state, repo) = fixture();
    create_connection(
        &repo,
        "other",
        "openai",
        "other",
        json!({"accessToken": "a", "refreshToken": "r"}),
    );
    let result = resolve_acp_credentials(
        &state,
        &object(json!({"sourceConnection": "other"})),
        "agcpy-2",
    )
    .await;
    assert!(
        result.is_err(),
        "expected an error for a non-antigravity source"
    );
}

// go: internal/handlers/chat/agy_acp_credentials_test.go::TestResolveACPCredentialsReferenceModeRefreshesAndReturnsRotatedGrant
#[tokio::test]
async fn resolve_acp_credentials_reference_mode_refreshes_and_returns_rotated_grant() {
    let (_file, state, repo) = fixture();
    let state = state.with_token_refresher(Arc::new(Rotating {
        provider: "antigravity",
        access: "rotated-src-at",
        refresh: "rotated-src-rt",
    }));
    create_connection(
        &repo,
        "ag-source",
        "antigravity",
        "source",
        json!({"accessToken": "expired-src-at", "refreshToken": "initial-src-rt", "expiresAt": rfc3339_in(chrono::Duration::hours(-1)), "apiKey": "expired-src-at"}),
    );
    let data = object(json!({"sourceConnection": "ag-source"}));
    let creds = resolve_acp_credentials(&state, &data, "agcpy-ref")
        .await
        .expect("reference refresh");
    assert_eq!(creds.access_token, "rotated-src-at");
    assert_eq!(
        creds.refresh_token, "rotated-src-rt",
        "the stale single-use grant must not be returned"
    );
    assert!(creds.expires_at.expect("expiry") > chrono::Utc::now() + chrono::Duration::minutes(30));
}

// go: internal/handlers/chat/agy_acp_credentials_test.go::TestResolveACPCredentialsOwnRowRefreshesWhenExpired
#[tokio::test]
async fn resolve_acp_credentials_own_row_refreshes_when_expired() {
    let (_file, state, repo) = fixture();
    let state = state.with_token_refresher(Arc::new(Rotating {
        provider: "agy-acp",
        access: "rotated-own-at",
        refresh: "rotated-own-rt",
    }));
    create_connection(
        &repo,
        "agcpy-exp",
        "agy-acp",
        "own-expired",
        json!({"accessToken": "expired-own-at", "refreshToken": "initial-own-rt", "expiresAt": rfc3339_in(chrono::Duration::hours(-1)), "apiKey": "expired-own-at"}),
    );
    let request_path = object(json!({"apiKey": "expired-own-at", "accessToken": "expired-own-at"}));
    let creds = resolve_acp_credentials(&state, &request_path, "agcpy-exp")
        .await
        .expect("own-row refresh");
    assert_eq!(creds.access_token, "rotated-own-at");
    assert_eq!(creds.refresh_token, "rotated-own-rt");
    assert!(creds.expires_at.expect("expiry") > chrono::Utc::now() + chrono::Duration::minutes(30));
    // The rotated grant is persisted, so the next turn does not replay the spent refresh token.
    let stored = repo
        .get_provider_connection_by_id("agcpy-exp")
        .expect("read")
        .expect("row")
        .data;
    assert!(
        stored.contains("rotated-own-rt"),
        "rotated grant not written back: {stored}"
    );
}

fn set_alias(repo: &Repo, name: &str, model: &str) {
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

// go: internal/handlers/chat/alias_precedence_test.go::TestResolveModel_ComboOutranksModelAlias
#[test]
fn resolve_model_combo_outranks_model_alias() {
    let (_file, state, repo) = fixture();
    repo.create_combo(
        "combo-free",
        "free-tier",
        Some("fallback"),
        r#"["deepseek/deepseek-chat"]"#,
        "",
        "fallback",
    )
    .expect("combo");
    set_alias(&repo, "free-tier", "oc/some-other-model");
    let target = resolve_model(&state, "free-tier").expect("resolve");
    assert!(
        !target.combo_models.is_empty(),
        "resolved to a single model {}/{}, want the combo: the alias hijacked the combo's name",
        target.provider,
        target.model
    );
    assert_eq!(target.combo_models[0], "deepseek/deepseek-chat");
}

// go: internal/handlers/chat/alias_precedence_test.go::TestResolveModel_AliasStillResolvesWithoutACombo
#[test]
fn resolve_model_alias_still_resolves_without_a_combo() {
    let (_file, state, repo) = fixture();
    set_alias(&repo, "my-chat", "deepseek/deepseek-chat");
    let target = resolve_model(&state, "my-chat").expect("resolve");
    assert!(
        target.combo_models.is_empty(),
        "resolved to a combo {:?}",
        target.combo_models
    );
    assert_eq!(
        (target.provider.as_str(), target.model.as_str()),
        ("deepseek", "deepseek-chat")
    );
}
