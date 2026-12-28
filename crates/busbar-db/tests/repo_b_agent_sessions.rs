use busbar_db::{
    Db,
    repo::{
        AgentSessionFilter, AgentSessionTokens, AgentSessionUpsert, Repo, agent_session_row_id,
    },
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("agent-sessions.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

#[allow(clippy::too_many_arguments)] // one argument per seeded column keeps each fixture row on one line
fn put(
    repo: &Repo,
    key: &str,
    session_id: &str,
    provider: &str,
    model: &str,
    cost: f64,
    success: bool,
    tokens: AgentSessionTokens,
) {
    repo.upsert_agent_session(&AgentSessionUpsert {
        client_key: key.into(),
        client_session_id: session_id.into(),
        provider: provider.into(),
        model: model.into(),
        cost,
        success,
        tokens,
        ..Default::default()
    })
    .expect("upsert session");
}

fn count(repo: &Repo) -> i64 {
    repo.db()
        .with(|conn| {
            conn.query_row("SELECT COUNT(*) FROM agent_sessions", [], |row| row.get(0))
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count sessions")
}

#[test]
fn test_agent_session_bundle_upserts_same_row() {
    let (_dir, repo) = setup();
    put(
        &repo,
        "sk-****wxyz",
        "sess-1",
        "openai",
        "gpt-probe",
        0.01,
        true,
        AgentSessionTokens {
            input: 100,
            output: 50,
            cache_read: 10,
            cache_creation: 5,
            reasoning: 8,
        },
    );
    put(
        &repo,
        "sk-****wxyz",
        "sess-1",
        "anthropic",
        "claude-probe",
        0.02,
        true,
        AgentSessionTokens {
            input: 200,
            output: 70,
            reasoning: 12,
            ..Default::default()
        },
    );
    assert_eq!(count(&repo), 1);
    let (rows, total) = repo
        .list_agent_sessions(&AgentSessionFilter {
            client_key: "sk-****wxyz".into(),
            ..Default::default()
        })
        .expect("list session");
    assert_eq!(total, 1);
    assert_eq!((rows[0].request_count, rows[0].error_count), (2, 0));
    assert_eq!(
        (
            rows[0].tokens_input,
            rows[0].tokens_output,
            rows[0].tokens_cache_read,
            rows[0].tokens_cache_creation,
            rows[0].tokens_reasoning
        ),
        (300, 120, 10, 5, 20)
    );
    assert!((rows[0].cost - 0.03).abs() < 0.001);
    assert_eq!(rows[0].last_provider.as_deref(), Some("anthropic"));
    assert_eq!(rows[0].last_model.as_deref(), Some("claude-probe"));
}

#[test]
fn test_agent_session_idle_window_joins_key_session() {
    let (_dir, repo) = setup();
    put(
        &repo,
        "anon-key",
        "",
        "",
        "",
        0.0,
        true,
        AgentSessionTokens::default(),
    );
    put(
        &repo,
        "anon-key",
        "",
        "",
        "",
        0.0,
        true,
        AgentSessionTokens::default(),
    );
    assert_eq!(count(&repo), 1);
    let anon_id: String = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT id FROM agent_sessions WHERE client_key='anon-key'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read anonymous session id");
    repo.db()
        .with(|conn| {
            conn.execute(
                "UPDATE agent_sessions SET last_seen_at='2000-01-01T00:00:00Z' WHERE id=?",
                [&anon_id],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
            .map(|_| ())
        })
        .expect("backdate anonymous session");
    put(
        &repo,
        "anon-key",
        "",
        "",
        "",
        0.0,
        true,
        AgentSessionTokens::default(),
    );
    assert_eq!(count(&repo), 2);
    let joined: Option<String> = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT client_session_id FROM agent_sessions WHERE id=?",
                [&anon_id],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read anonymous id field");
    assert!(joined.is_none());
}

#[test]
fn test_agent_session_explicit_id_does_not_join_anonymous() {
    let (_dir, repo) = setup();
    put(
        &repo,
        "key-b",
        "",
        "",
        "",
        0.0,
        true,
        AgentSessionTokens::default(),
    );
    put(
        &repo,
        "key-b",
        "sess-explicit",
        "",
        "",
        0.0,
        true,
        AgentSessionTokens::default(),
    );
    assert_eq!(count(&repo), 2);
    let (rows, _) = repo
        .list_agent_sessions(&AgentSessionFilter {
            client_key: "key-b".into(),
            ..Default::default()
        })
        .expect("list sessions");
    let explicit = rows
        .iter()
        .find(|row| row.id == agent_session_row_id("key-b", "sess-explicit"))
        .expect("explicit session row");
    assert_eq!(explicit.request_count, 1);
}

#[test]
fn test_agent_session_keys_are_isolated() {
    let (_dir, repo) = setup();
    put(
        &repo,
        "key-c",
        "shared-sess",
        "",
        "",
        0.0,
        true,
        AgentSessionTokens::default(),
    );
    put(
        &repo,
        "key-d",
        "shared-sess",
        "",
        "",
        0.0,
        true,
        AgentSessionTokens::default(),
    );
    assert_eq!(count(&repo), 2);
    assert_eq!(agent_session_row_id("key-c", "shared-sess").len(), 35);
    assert!(agent_session_row_id("k", "s").starts_with("as_"));
}

#[test]
fn test_list_agent_sessions_pages_and_sorts() {
    let (_dir, repo) = setup();
    for (session, cost) in [("sess-a", 1.0), ("sess-b", 2.0), ("sess-c", 3.0)] {
        put(
            &repo,
            "page-key",
            session,
            "",
            "",
            cost,
            true,
            AgentSessionTokens::default(),
        );
    }
    let filter = AgentSessionFilter {
        client_key: "page-key".into(),
        sort: "cost".into(),
        order: "desc".into(),
        limit: 2,
        offset: 0,
    };
    let (rows, total) = repo.list_agent_sessions(&filter).expect("page sessions");
    assert_eq!(total, 3);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].client_session_id.as_deref(), Some("sess-c"));
    let (other, total) = repo
        .list_agent_sessions(&AgentSessionFilter {
            client_key: "other-key".into(),
            limit: 20,
            ..Default::default()
        })
        .expect("filter other key");
    assert_eq!(total, 0);
    assert!(other.is_empty());
}
