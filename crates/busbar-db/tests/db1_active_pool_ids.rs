use busbar_db::{
    Db,
    repo::{ProxyPoolData, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-pools.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn pool(repo: &Repo, name: &str, url: &str, active: Option<bool>) -> String {
    repo.insert_proxy_pool_data(&ProxyPoolData {
        name: name.into(),
        proxy_url: url.into(),
        no_proxy: String::new(),
        r#type: "http".into(),
        strict_proxy: false,
        last_tested_at: None,
        last_error: None,
        is_active: active,
    })
    .expect("insert pool")["id"]
        .as_str()
        .expect("pool id")
        .to_owned()
}

// go: internal/db/proxyPools_activeids_test.go::TestActivePoolIDs_AreScopedToTheirRepo
#[test]
fn active_pool_ids_are_scoped_to_their_repo() {
    let (_first_dir, repo_a) = setup();
    let (_second_dir, repo_b) = setup();
    let id_a = pool(&repo_a, "a", "http://127.0.0.1:8001", None);
    assert!(repo_b.active_pool_ids().expect("B starts empty").is_empty());
    assert_eq!(&*repo_a.active_pool_ids().expect("A pool"), std::slice::from_ref(&id_a));
    let id_b = pool(&repo_b, "b", "http://127.0.0.1:8002", None);
    assert_eq!(&*repo_b.active_pool_ids().expect("B pool"), &[id_b]);
    assert_eq!(&*repo_a.active_pool_ids().expect("A unchanged"), std::slice::from_ref(&id_a));
}

// go: internal/db/proxyPools_activeids_test.go::TestActivePoolIDs_DropsDeactivatedAndDeletedPools
#[test]
fn active_pool_ids_drop_deactivated_and_deleted() {
    let (_dir, repo) = setup();
    let keep = pool(&repo, "keep", "http://127.0.0.1:8001", None);
    let deactivate = pool(&repo, "deactivate", "http://127.0.0.1:8002", None);
    let delete = pool(&repo, "delete", "http://127.0.0.1:8003", None);
    let initial = repo.active_pool_ids().expect("initial pools");
    assert_eq!(initial.len(), 3);
    let mut inactive_data = serde_json::Map::new();
    inactive_data.insert("name".into(), serde_json::json!("deactivate"));
    inactive_data.insert(
        "proxyUrl".into(),
        serde_json::json!("http://127.0.0.1:8002"),
    );
    repo.update_proxy_pool(&deactivate, &inactive_data, Some(false))
        .expect("deactivate");
    assert_eq!(repo.active_pool_ids().expect("after deactivate").len(), 2);
    repo.delete_proxy_pool(&delete).expect("delete");
    assert_eq!(&*repo.active_pool_ids().expect("after delete"), &[keep]);
}

// go: internal/db/proxyPools_activeids_test.go::TestActivePoolIDs_SkipPoolsWithoutURL
#[test]
fn active_pool_ids_skip_empty_url() {
    let (_dir, repo) = setup();
    let usable = pool(&repo, "usable", "http://127.0.0.1:8001", None);
    repo.db().with(|conn| conn.execute("INSERT INTO proxyPools(id,isActive,testStatus,data,createdAt,updatedAt) VALUES('empty-pool',1,'unknown','{\"name\":\"empty\",\"proxyUrl\":\"\"}','2026-01-01','2026-01-01')", []).map_err(|error| busbar_db::Error::Db(error.to_string())).map(|_| ())).expect("seed unusable pool");
    assert_eq!(&*repo.active_pool_ids().expect("active pools"), &[usable]);
}

// go: internal/db/proxyPools_activeids_test.go::TestActivePoolIDs_EmptyWhenAllInactive
#[test]
fn active_pool_ids_empty_when_all_inactive() {
    let (_dir, repo) = setup();
    let id = pool(&repo, "only", "http://127.0.0.1:8001", None);
    let mut data = serde_json::Map::new();
    data.insert("name".into(), serde_json::json!("only"));
    data.insert(
        "proxyUrl".into(),
        serde_json::json!("http://127.0.0.1:8001"),
    );
    repo.update_proxy_pool(&id, &data, Some(false))
        .expect("deactivate");
    assert!(repo.active_pool_ids().expect("no active pools").is_empty());
}
