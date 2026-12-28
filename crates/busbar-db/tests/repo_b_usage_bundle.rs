use busbar_db::{
    Db,
    repo::Repo,
    schema,
    usage::{RequestDetailWrite, UsageBundleWrite, UsageHistoryWrite},
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("usage-bundle.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn history(model: &str) -> UsageHistoryWrite {
    UsageHistoryWrite {
        provider: "openai-compatible-chat-bench".into(),
        model: model.into(),
        connection_id: "conn-1".into(),
        api_key: "sk-****abcd".into(),
        client_key: "sk-****wxyz".into(),
        endpoint: "/v1/chat/completions".into(),
        prompt_tokens: 12000,
        completion_tokens: 3500,
        cost: 0.021,
        status: "success".into(),
        tokens: r#"{"prompt_tokens":12000}"#.into(),
        meta: r#"{"provider":"x"}"#.into(),
        ..Default::default()
    }
}

fn count(repo: &Repo, sql: &str, param: &str) -> i64 {
    repo.db()
        .with(|conn| {
            conn.query_row(sql, [param], |row| row.get(0))
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("count rows")
}

#[test]
fn test_write_usage_bundle_lands_both_rows_together() {
    let (_dir, repo) = setup();
    repo.write_usage_bundle(&UsageBundleWrite {
        history: history("gpt-probe"),
        detail: Some(RequestDetailWrite {
            id: "req-1".into(),
            data: br#"{"model":"gpt-probe"}"#.to_vec(),
        }),
        ..Default::default()
    })
    .expect("write bundle");
    assert_eq!(
        count(
            &repo,
            "SELECT COUNT(*) FROM usageHistory WHERE model=?",
            "gpt-probe"
        ),
        1
    );
    assert_eq!(
        count(
            &repo,
            "SELECT COUNT(*) FROM requestDetails WHERE id=?",
            "req-1"
        ),
        1
    );
    let client_key: String = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT clientKey FROM usageHistory WHERE model='gpt-probe'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read attribution");
    assert_eq!(client_key, "sk-****wxyz");
}

#[test]
fn test_write_usage_bundle_without_a_detail_writes_only_history() {
    let (_dir, repo) = setup();
    repo.write_usage_bundle(&UsageBundleWrite {
        history: UsageHistoryWrite {
            provider: "p".into(),
            model: "m-no-detail".into(),
            status: "success".into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .expect("write history-only bundle");
    assert_eq!(
        count(
            &repo,
            "SELECT COUNT(*) FROM requestDetails WHERE model=?",
            "m-no-detail"
        ),
        0
    );
    assert_eq!(
        count(
            &repo,
            "SELECT COUNT(*) FROM usageHistory WHERE model=?",
            "m-no-detail"
        ),
        1
    );
}

#[test]
fn test_write_usage_bundle_rolls_back_on_failure() {
    let (_dir, repo) = setup();
    repo.db().with(|conn| {
        conn.execute_batch("DROP TABLE requestDetails; CREATE VIEW requestDetails AS SELECT NULL AS id,NULL AS timestamp,NULL AS provider,NULL AS model,NULL AS connectionId,NULL AS status,NULL AS data WHERE 0;")
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
    }).expect("replace details table with non-writable view");
    let result = repo.write_usage_bundle(&UsageBundleWrite {
        history: UsageHistoryWrite {
            provider: "p".into(),
            model: "m-rollback".into(),
            status: "success".into(),
            ..Default::default()
        },
        detail: Some(RequestDetailWrite {
            id: "req-rollback".into(),
            data: b"{}".to_vec(),
        }),
        ..Default::default()
    });
    assert!(result.is_err());
    assert_eq!(
        count(
            &repo,
            "SELECT COUNT(*) FROM usageHistory WHERE model=?",
            "m-rollback"
        ),
        0
    );
}

#[test]
fn test_write_usage_bundle_stores_text_not_blob() {
    let (_dir, repo) = setup();
    let payload = br#"{"model":"gpt-probe","tokens":{"prompt_tokens":12000}}"#;
    repo.write_usage_bundle(&UsageBundleWrite {
        history: UsageHistoryWrite {
            provider: "p".into(),
            model: "gpt-probe".into(),
            status: "success".into(),
            ..Default::default()
        },
        detail: Some(RequestDetailWrite {
            id: "req-blob".into(),
            data: payload.to_vec(),
        }),
        ..Default::default()
    })
    .expect("write detail bundle");
    let storage_type: String = repo
        .db()
        .with(|conn| {
            conn.query_row(
                "SELECT typeof(data) FROM requestDetails WHERE id='req-blob'",
                [],
                |row| row.get(0),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read storage type");
    assert_eq!(storage_type, "text");
    assert_eq!(
        count(
            &repo,
            "SELECT COUNT(*) FROM requestDetails WHERE data=?",
            std::str::from_utf8(payload).expect("payload is UTF-8")
        ),
        1
    );
    let saved = repo
        .get_request_detail_by_id("req-blob")
        .expect("read detail")
        .expect("detail row");
    assert_eq!(saved.as_bytes(), payload);
}
