use busbar_db::repo::{CreateApiKeyParams, Repo};
use busbar_db::{Db, schema};
use serde_json::{Map, Value};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = TempDir::new().expect("temp dir");
    let db = Db::open(dir.path().join("dashboard.sqlite")).expect("database");
    schema::ensure_core_schema(&db).expect("schema");
    (dir, Repo::new(db))
}

fn scalar(repo: &Repo, sql: &str, id: &str) -> String {
    repo.db()
        .with(|conn| {
            conn.query_row(sql, [id], |row| {
                row.get::<_, String>(0)
                    .or_else(|_| row.get::<_, i64>(0).map(|value| value.to_string()))
            })
            .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read field")
}

#[test]
fn test_provider_connections_crud() {
    let (_dir, repo) = setup();
    repo.create_provider_connection(
        "conn-1",
        "openai",
        "apikey",
        "OpenAI Prod",
        Some(1),
        &Map::from_iter([("apiKey".into(), Value::String("sk-1".into()))]),
    )
    .expect("seed connection");
    let data = Map::from_iter([("apiKey".into(), Value::String("sk-2".into()))]);
    repo.update_provider_connection("conn-1", "OpenAI Updated", Some(5), false, &data)
        .expect("update");
    repo.db()
        .with(|conn| {
            let row: (String, i64, i64, String) = conn
                .query_row(
                    "SELECT name, priority, isActive, data FROM providerConnections WHERE id=?",
                    ["conn-1"],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            assert_eq!(
                row,
                ("OpenAI Updated".into(), 5, 0, r#"{"apiKey":"sk-2"}"#.into())
            );
            Ok(())
        })
        .expect("updated connection");
    repo.set_connection_active("conn-1", true)
        .expect("activate");
    assert_eq!(
        scalar(
            &repo,
            "SELECT isActive FROM providerConnections WHERE id=?",
            "conn-1"
        ),
        "1"
    );
    repo.set_connection_active("conn-1", false)
        .expect("deactivate");
    assert_eq!(
        scalar(
            &repo,
            "SELECT isActive FROM providerConnections WHERE id=?",
            "conn-1"
        ),
        "0"
    );
    repo.set_connection_priority("conn-1", 42)
        .expect("priority");
    assert_eq!(
        scalar(
            &repo,
            "SELECT priority FROM providerConnections WHERE id=?",
            "conn-1"
        ),
        "42"
    );
    repo.delete_provider_connection("conn-1").expect("delete");
    assert!(
        repo.get_provider_connection_by_id("conn-1")
            .expect("deleted lookup")
            .is_none()
    );
}

#[test]
fn test_combos_crud() {
    let (_dir, repo) = setup();
    repo.create_combo(
        "combo-1",
        "fast-models",
        Some("chat"),
        r#"["openai/gpt-4o-mini"]"#,
        "fallback",
        "",
    )
    .expect("create combo");
    repo.db()
        .with(|conn| {
            let row: (String, String, String) = conn
                .query_row(
                    "SELECT name, kind, models FROM combos WHERE id=?",
                    ["combo-1"],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            assert_eq!(
                row,
                (
                    "fast-models".into(),
                    "chat".into(),
                    r#"["openai/gpt-4o-mini"]"#.into()
                )
            );
            Ok(())
        })
        .expect("created combo");
    repo.update_combo(
        "combo-1",
        "fast-models-v2",
        Some("chat"),
        r#"["openai/gpt-4o","anthropic/claude-3-5-sonnet"]"#,
        "round-robin",
        "",
    )
    .expect("update combo");
    let updated = repo
        .get_combo_by_id("combo-1")
        .expect("read updated")
        .expect("combo");
    assert_eq!(updated.name, "fast-models-v2");
    assert_eq!(
        updated.models,
        r#"["openai/gpt-4o","anthropic/claude-3-5-sonnet"]"#
    );
    repo.delete_combo("combo-1").expect("delete combo");
    assert!(
        repo.get_combo_by_id("combo-1")
            .expect("deleted combo")
            .is_none()
    );
}

#[test]
fn test_api_keys_crud() {
    let (_dir, repo) = setup();
    assert!(repo.get_api_keys().expect("empty keys").is_empty());
    for (id, key, name, machine) in [
        ("key-1", "sk-key-1", "Key One", Some("machine-a")),
        ("key-2", "sk-key-2", "Key Two", None),
    ] {
        repo.create_api_key(CreateApiKeyParams {
            id: id.into(),
            key: key.into(),
            name: Some(name.into()),
            machine_id: machine.map(str::to_owned),
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("create key");
    }
    repo.db()
        .with(|conn| {
            conn.execute(
                "UPDATE apiKeys SET createdAt=? WHERE id=?",
                ("2026-01-01T00:00:00Z", "key-1"),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            conn.execute(
                "UPDATE apiKeys SET createdAt=? WHERE id=?",
                ("2026-01-02T00:00:00Z", "key-2"),
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("set deterministic order");
    let keys = repo.get_api_keys().expect("list keys");
    assert_eq!(
        keys.iter().map(|key| key.id.as_str()).collect::<Vec<_>>(),
        ["key-2", "key-1"]
    );
    assert!(keys.iter().all(|key| key.is_active == 1));
    repo.set_api_key_status("key-1", false)
        .expect("deactivate key");
    assert_eq!(
        scalar(&repo, "SELECT isActive FROM apiKeys WHERE id=?", "key-1"),
        "0"
    );
    repo.delete_api_key("key-1").expect("delete key");
    let keys = repo.get_api_keys().expect("list after delete");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].id, "key-2");
}

#[test]
fn test_kv_crud() {
    let (_dir, repo) = setup();
    repo.set_kv("disabledModels", "openai", r#"["gpt-3.5-turbo"]"#)
        .expect("set openai");
    repo.set_kv("disabledModels", "anthropic", r#"["claude-2"]"#)
        .expect("set anthropic");
    repo.set_kv("customModels", "gemini", r#"{"id":"custom-1"}"#)
        .expect("set other scope");
    let mut disabled = repo.get_kv_scope("disabledModels").expect("get scope");
    assert_eq!(disabled.len(), 2);
    assert_eq!(disabled["openai"], r#"["gpt-3.5-turbo"]"#);
    assert_eq!(disabled["anthropic"], r#"["claude-2"]"#);
    repo.set_kv(
        "disabledModels",
        "openai",
        r#"["gpt-3.5-turbo","gpt-4-0314"]"#,
    )
    .expect("upsert");
    disabled = repo.get_kv_scope("disabledModels").expect("read upsert");
    assert_eq!(disabled["openai"], r#"["gpt-3.5-turbo","gpt-4-0314"]"#);
    repo.delete_kv("disabledModels", "openai")
        .expect("delete key");
    disabled = repo.get_kv_scope("disabledModels").expect("read remaining");
    assert_eq!(disabled.len(), 1);
    assert_eq!(disabled["anthropic"], r#"["claude-2"]"#);
}

#[test]
fn test_settings_raw() {
    let (_dir, repo) = setup();
    assert!(
        repo.get_settings_raw()
            .expect("initial raw settings")
            .is_empty()
    );
    let mut initial = Map::new();
    initial.insert("password".into(), Value::String("hashed_pwd".into()));
    initial.insert("requireApiKey".into(), Value::Bool(true));
    initial.insert("rtkEnabled".into(), Value::Bool(true));
    repo.update_settings_raw(&initial).expect("initial insert");
    let mut updates = Map::new();
    updates.insert("rtkEnabled".into(), Value::Bool(false));
    updates.insert("cavemanEnabled".into(), Value::Bool(true));
    updates.insert("capacityAdapter".into(), Value::String("cloud".into()));
    repo.update_settings_raw(&updates).expect("merge update");
    let raw = repo.get_settings_raw().expect("read merged");
    assert_eq!(raw["password"], "hashed_pwd");
    assert_eq!(raw["requireApiKey"], true);
    assert_eq!(raw["rtkEnabled"], false);
    assert_eq!(raw["cavemanEnabled"], true);
    assert_eq!(raw["capacityAdapter"], "cloud");
}
