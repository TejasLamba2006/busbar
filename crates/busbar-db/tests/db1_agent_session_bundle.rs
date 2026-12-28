use busbar_db::{
    Db,
    repo::{
        AgentSessionFilter, AgentSessionTokens, AgentSessionUpsert, Repo, agent_session_row_id,
    },
    schema,
    usage::{UsageBundleWrite, UsageHistoryWrite},
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-agent-sessions.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn bundle(session: AgentSessionUpsert) -> UsageBundleWrite {
    UsageBundleWrite {
        history: UsageHistoryWrite {
            provider: "openai".into(),
            model: "gpt-probe".into(),
            connection_id: "conn-1".into(),
            api_key: "sk-****upst".into(),
            client_key: session.client_key.clone(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: 100,
            completion_tokens: 50,
            cost: 0.01,
            status: "success".into(),
            tokens: r#"{"prompt_tokens":100}"#.into(),
            meta: r#"{"provider":"openai"}"#.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn write(repo: &Repo, session: &AgentSessionUpsert) {
    repo.write_usage_bundle_with_session(&bundle(session.clone()), Some(session))
        .expect("write usage bundle");
}

fn count(repo: &Repo) -> i64 {
    repo.db()
        .with(|conn| {
            conn.query_row("SELECT COUNT(*) FROM agent_sessions", [], |row| row.get(0))
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count sessions")
}

// go: internal/db/agent_sessions_test.go::TestAgentSessionBundleUpsertsSameRow
#[test]
fn agent_session_bundle_upserts_same_row() {
    let (_dir, repo) = setup();
    let first = AgentSessionUpsert {
        client_key: "sk-****wxyz".into(),
        client_session_id: "sess-1".into(),
        provider: "openai".into(),
        model: "gpt-probe".into(),
        connection_id: "conn-1".into(),
        cost: 0.01,
        success: true,
        tokens: AgentSessionTokens {
            input: 100,
            output: 50,
            cache_read: 10,
            cache_creation: 5,
            reasoning: 8,
        },
    };
    write(&repo, &first);
    let second = AgentSessionUpsert {
        provider: "anthropic".into(),
        model: "claude-probe".into(),
        connection_id: "conn-2".into(),
        cost: 0.02,
        tokens: AgentSessionTokens {
            input: 200,
            output: 70,
            reasoning: 12,
            ..Default::default()
        },
        ..first.clone()
    };
    write(&repo, &second);
    assert_eq!(count(&repo), 1);
    let (rows, total) = repo
        .list_agent_sessions(&AgentSessionFilter {
            client_key: first.client_key.clone(),
            ..Default::default()
        })
        .expect("list");
    assert_eq!(total, 1);
    let row = &rows[0];
    assert_eq!(
        (
            row.request_count,
            row.error_count,
            row.tokens_input,
            row.tokens_output,
            row.tokens_cache_read,
            row.tokens_cache_creation,
            row.tokens_reasoning
        ),
        (2, 0, 300, 120, 10, 5, 20)
    );
    assert!((row.cost - 0.03).abs() < 0.001);
    assert_eq!(
        (row.last_provider.as_deref(), row.last_model.as_deref()),
        (Some("anthropic"), Some("claude-probe"))
    );
}

// go: internal/db/agent_sessions_test.go::TestAgentSessionIdleWindowJoinsKeySession
#[test]
fn agent_session_idle_window_joins_key_session() {
    let (_dir, repo) = setup();
    let anonymous = AgentSessionUpsert {
        client_key: "sk-****aaaa".into(),
        success: true,
        ..Default::default()
    };
    write(&repo, &anonymous);
    write(&repo, &anonymous);
    assert_eq!(count(&repo), 1);
    let id: String = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT id FROM agent_sessions WHERE client_key='sk-****aaaa'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read anonymous ID");
    repo.db()
        .with(|conn| {
            conn.execute(
                "UPDATE agent_sessions SET last_seen_at='2000-01-01T00:00:00Z' WHERE id=?",
                [&id],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("backdate anonymous session");
    write(&repo, &anonymous);
    assert_eq!(count(&repo), 2);
    let (rows, _) = repo
        .list_agent_sessions(&AgentSessionFilter {
            client_key: anonymous.client_key.clone(),
            ..Default::default()
        })
        .expect("read anonymous rows");
    assert!(rows.iter().all(|row| row.client_session_id.is_none()));
    assert!(rows.iter().any(|row| row.request_count == 2));
}

// go: internal/db/agent_sessions_test.go::TestAgentSessionExplicitIDDoesNotJoinAnonymous
#[test]
fn agent_session_explicit_id_does_not_join_anonymous() {
    let (_dir, repo) = setup();
    let anonymous = AgentSessionUpsert {
        client_key: "sk-****bbbb".into(),
        success: true,
        ..Default::default()
    };
    write(&repo, &anonymous);
    let explicit = AgentSessionUpsert {
        client_session_id: "sess-explicit".into(),
        ..anonymous.clone()
    };
    write(&repo, &explicit);
    assert_eq!(count(&repo), 2);
    let (rows, total) = repo
        .list_agent_sessions(&AgentSessionFilter {
            client_key: explicit.client_key.clone(),
            ..Default::default()
        })
        .expect("list");
    assert_eq!(total, 2);
    let explicit_row = rows
        .iter()
        .find(|row| row.id == agent_session_row_id(&explicit.client_key, "sess-explicit"))
        .expect("explicit row");
    assert_eq!(explicit_row.request_count, 1);
}

// go: internal/db/agent_sessions_test.go::TestAgentSessionKeysAreIsolated
#[test]
fn agent_session_keys_are_isolated() {
    let (_dir, repo) = setup();
    for client_key in ["sk-****cccc", "sk-****dddd"] {
        write(
            &repo,
            &AgentSessionUpsert {
                client_key: client_key.into(),
                client_session_id: "shared-sess".into(),
                success: true,
                ..Default::default()
            },
        );
    }
    assert_eq!(count(&repo), 2);
    assert_eq!(agent_session_row_id("sk-****cccc", "shared-sess").len(), 35);
    assert!(agent_session_row_id("k", "s").starts_with("as_"));
}

// go: internal/db/agent_sessions_test.go::TestListAgentSessionsPagesAndSorts
#[test]
fn list_agent_sessions_pages_and_sorts() {
    let (_dir, repo) = setup();
    for (suffix, cost) in [('a', 1.0), ('b', 2.0), ('c', 3.0)] {
        write(
            &repo,
            &AgentSessionUpsert {
                client_key: "sk-****page".into(),
                client_session_id: format!("sess-{suffix}"),
                success: true,
                cost,
                ..Default::default()
            },
        );
    }
    let (rows, total) = repo
        .list_agent_sessions(&AgentSessionFilter {
            client_key: "sk-****page".into(),
            sort: "cost".into(),
            order: "desc".into(),
            limit: 2,
            ..Default::default()
        })
        .expect("list sorted page");
    assert_eq!(total, 3);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].client_session_id.as_deref(), Some("sess-c"));
    let (other_rows, other_total) = repo
        .list_agent_sessions(&AgentSessionFilter {
            client_key: "sk-****other".into(),
            limit: 20,
            ..Default::default()
        })
        .expect("filter another key");
    assert!(other_rows.is_empty());
    assert_eq!(other_total, 0);
}
