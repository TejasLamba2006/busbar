use busbar_db::{
    Db,
    repo::{Obj, Repo},
    schema,
};
use serde_json::{Value, json};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-reorder.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn seed(repo: &Repo, provider: &str, ids: &[&str], priorities: &[Option<i64>]) {
    for (index, id) in ids.iter().enumerate() {
        repo.create_provider_connection(id, provider, "apikey", id, priorities[index], &Obj::new())
            .expect("create connection");
    }
}

fn order(repo: &Repo, provider: &str) -> Vec<String> {
    repo.get_provider_connections(provider, false)
        .expect("read connections")
        .into_iter()
        .map(|connection| connection.id)
        .collect()
}

// go: internal/db/connection_reorder_test.go::TestReorderProviderConnections_Conditions
#[test]
fn reorder_provider_connections_conditions() {
    for (priorities, move_id, direction, expected) in [
        (
            vec![Some(1), Some(2), Some(3)],
            "b",
            -1,
            vec!["b", "a", "c"],
        ),
        (vec![Some(1), Some(2), Some(3)], "a", 1, vec!["b", "a", "c"]),
        (vec![Some(1), Some(2), Some(3)], "c", 1, vec!["a", "b", "c"]),
        (
            vec![Some(1), Some(2), Some(3)],
            "a",
            -1,
            vec!["a", "b", "c"],
        ),
        (
            vec![Some(10), Some(20), Some(90)],
            "c",
            -1,
            vec!["a", "c", "b"],
        ),
        (vec![Some(1), Some(1), Some(3)], "a", 1, vec!["b", "a", "c"]),
        (vec![Some(1), None, Some(3)], "c", -1, vec!["c", "a", "b"]),
    ] {
        let (_dir, repo) = setup();
        let has_null_priority = priorities.iter().any(Option::is_none);
        let seeded_priorities = priorities
            .iter()
            .map(|priority| Some(priority.unwrap_or(4)))
            .collect::<Vec<_>>();
        seed(&repo, "reorder", &["a", "b", "c"], &seeded_priorities);
        if has_null_priority {
            repo.db()
                .with(|conn| {
                    conn.execute(
                        "UPDATE providerConnections SET priority=NULL WHERE id='b'",
                        [],
                    )
                    .map_err(|error| busbar_db::Error::Db(error.to_string()))
                    .map(|_| ())
                })
                .expect("seed null priority");
        }
        repo.reorder_provider_connections("reorder", move_id, direction)
            .expect("reorder pool");
        assert_eq!(order(&repo, "reorder"), expected);
        let connections = repo
            .get_provider_connections("reorder", false)
            .expect("ranked connections");
        assert!(
            connections
                .iter()
                .enumerate()
                .all(|(i, c)| c.priority == Some((i + 1) as i64))
        );
    }
}

// go: internal/db/connection_reorder_test.go::TestReorderProviderConnections_RejectsForeignConnection
#[test]
fn reorder_provider_connections_rejects_foreign() {
    let (_dir, repo) = setup();
    seed(&repo, "provider-a", &["a", "b"], &[Some(1), Some(2)]);
    assert!(
        repo.reorder_provider_connections("provider-a", "missing", -1)
            .is_err()
    );
}

// go: internal/db/connection_reorder_test.go::TestReorderProviderConnections_LeavesOtherProvidersAlone
#[test]
fn reorder_provider_connections_leaves_other_providers_alone() {
    let (_dir, repo) = setup();
    seed(&repo, "provider-a", &["a1", "a2"], &[Some(1), Some(2)]);
    seed(&repo, "provider-b", &["b1", "b2"], &[Some(1), Some(2)]);
    repo.reorder_provider_connections("provider-a", "a2", -1)
        .expect("reorder provider A");
    assert_eq!(order(&repo, "provider-b"), ["b1", "b2"]);
}

// go: internal/db/connection_reorder_test.go::TestUpdateProviderConnection_PreservesNullPriority
#[test]
fn update_provider_connection_preserves_null_priority() {
    let (_dir, repo) = setup();
    seed(&repo, "null-priority", &["a", "b"], &[None, Some(2)]);
    repo.update_provider_connection("a", "renamed", None, true, &Obj::new())
        .expect("full update");
    let connection = repo
        .get_provider_connection_by_id("a")
        .expect("read")
        .expect("row");
    assert!(connection.priority.is_none());
    assert_eq!(connection.name.as_deref(), Some("renamed"));
}

// go: internal/db/connection_reorder_test.go::TestUpdateProviderConnection_WritesExplicitPriority
#[test]
fn update_provider_connection_writes_explicit_priority() {
    let (_dir, repo) = setup();
    seed(&repo, "explicit-priority", &["a", "b"], &[Some(1), Some(2)]);
    repo.update_provider_connection("a", "renamed", Some(9), true, &Obj::new())
        .expect("full update");
    assert_eq!(
        repo.get_provider_connection_by_id("a")
            .expect("read")
            .expect("row")
            .priority,
        Some(9)
    );
}

// go: internal/db/connection_reorder_test.go::TestUpdateConnectionData_LeavesOtherColumnsAlone
#[test]
fn update_connection_data_leaves_other_columns_alone() {
    let (_dir, repo) = setup();
    seed(&repo, "data-only", &["a"], &[Some(1)]);
    repo.set_connection_active("a", false)
        .expect("disable connection");
    repo.set_connection_priority("a", 3).expect("set priority");
    let mut data = Obj::new();
    data.insert("apiKey".into(), json!("sk-new"));
    repo.update_connection_data("a", &data)
        .expect("replace data only");
    let connection = repo
        .get_provider_connection_by_id("a")
        .expect("read")
        .expect("row");
    assert_eq!(connection.is_active, 0);
    assert_eq!(connection.priority, Some(3));
    let decoded: Value = serde_json::from_str(&connection.data).expect("connection data");
    assert_eq!(decoded["apiKey"], "sk-new");
}
