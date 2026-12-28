use busbar_db::{
    Db,
    repo::{Obj, Repo},
    schema,
};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temporary DB directory");
    let db = Db::open(dir.path().join("db1-reconnect.sqlite")).expect("open DB");
    schema::ensure_core_schema(&db).expect("core schema");
    (dir, Repo::new(db))
}

fn fields(pairs: &[(&str, &str)]) -> Obj {
    pairs
        .iter()
        .map(|(key, value)| {
            (
                (*key).to_owned(),
                serde_json::Value::String((*value).to_owned()),
            )
        })
        .collect()
}

fn seed(repo: &Repo, id: &str, email: &str, data: &str) {
    let mut data: serde_json::Value = serde_json::from_str(data).expect("connection JSON");
    data["email"] = email.into();
    repo.create_provider_connection(
        id,
        "claude",
        "oauth",
        id,
        Some(1),
        &data.as_object().expect("connection object").clone(),
    )
    .expect("seed connection");
}

// go: internal/db/reconnect_merge_test.go::TestMergeReconnectOAuthData_RotatesAndPreserves
#[test]
fn merge_reconnect_oauth_rotates_and_preserves() {
    let (_dir, repo) = setup();
    seed(
        &repo,
        "conn",
        "person@example.test",
        r#"{"apiKey":"old-api","accessToken":"old-access","refreshToken":"old-refresh","idToken":"old-id","expiresAt":"old-exp","extra":"keep"}"#,
    );
    repo.merge_reconnect_oauth_data(
        "conn",
        "claude",
        "oauth",
        "person@example.test",
        &fields(&[
            ("accessToken", "new-access"),
            ("refreshToken", "new-refresh"),
            ("expiresAt", "new-exp"),
        ]),
    )
    .expect("merge tokens");
    let connection = repo
        .get_provider_connection_by_id("conn")
        .expect("read")
        .expect("connection");
    let data: serde_json::Value = serde_json::from_str(&connection.data).expect("decode");
    assert_eq!(data["apiKey"], "old-api");
    assert_eq!(data["accessToken"], "new-access");
    assert_eq!(data["refreshToken"], "new-refresh");
    assert_eq!(data["idToken"], "old-id");
    assert_eq!(data["expiresAt"], "new-exp");
    assert_eq!(data["extra"], "keep");
}

// go: internal/db/reconnect_merge_test.go::TestMergeReconnectOAuthData_OperatorEditDuringFlowSurvives
#[test]
fn merge_reconnect_oauth_preserves_operator_edit() {
    let (_dir, repo) = setup();
    seed(
        &repo,
        "conn",
        "person@example.test",
        r#"{"apiKey":"old","email":"person@example.test","note":"before"}"#,
    );
    repo.replace_provider_connection_payload(
        "conn",
        "conn",
        r#"{"apiKey":"operator-edited","email":"person@example.test","note":"after"}"#,
    )
    .expect("operator edit");
    let result = repo.merge_reconnect_oauth_data(
        "conn",
        "claude",
        "oauth",
        "person@example.test",
        &fields(&[("accessToken", "new")]),
    );
    result.expect("merge refresh over the operator's latest payload");
    let data: serde_json::Value = serde_json::from_str(
        &repo
            .get_provider_connection_by_id("conn")
            .expect("read")
            .expect("connection")
            .data,
    )
    .expect("decode");
    assert_eq!(data["apiKey"], "operator-edited");
    assert_eq!(data["note"], "after");
    assert_eq!(data["accessToken"], "new");
}

// go: internal/db/reconnect_merge_test.go::TestMergeReconnectOAuthData_RejectsIdentityDriftWithoutWrite
#[test]
fn merge_reconnect_oauth_rejects_identity_drift() {
    let (_dir, repo) = setup();
    seed(
        &repo,
        "conn",
        "before@example.test",
        r#"{"apiKey":"old","email":"before@example.test"}"#,
    );
    assert!(
        repo.merge_reconnect_oauth_data(
            "conn",
            "claude",
            "oauth",
            "different@example.test",
            &fields(&[("accessToken", "new")])
        )
        .is_err()
    );
    let data: serde_json::Value = serde_json::from_str(
        &repo
            .get_provider_connection_by_id("conn")
            .expect("read")
            .expect("connection")
            .data,
    )
    .expect("decode");
    assert!(data.get("accessToken").is_none());
}

// go: internal/db/reconnect_merge_test.go::TestMergeReconnectOAuthData_Vaultless
#[test]
fn merge_reconnect_oauth_vaultless() {
    let (_dir, repo) = setup();
    seed(
        &repo,
        "conn",
        "person@example.test",
        r#"{"email":"person@example.test","extra":true}"#,
    );
    repo.merge_reconnect_oauth_data(
        "conn",
        "claude",
        "oauth",
        "person@example.test",
        &fields(&[
            ("accessToken", "new-access"),
            ("refreshToken", "new-refresh"),
        ]),
    )
    .expect("merge without vault");
    let data: serde_json::Value = serde_json::from_str(
        &repo
            .get_provider_connection_by_id("conn")
            .expect("read")
            .expect("connection")
            .data,
    )
    .expect("decode");
    assert_eq!(data["accessToken"], "new-access");
    assert_eq!(data["refreshToken"], "new-refresh");
    assert_eq!(data["extra"], true);
}
