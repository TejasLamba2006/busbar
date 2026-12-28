use std::sync::Arc;

use busbar_chat::access_policy::*;
use busbar_chat::lanes::access::candidates;
use busbar_db::repo::{CreateApiKeyParams, MODEL_ACCESS_DENY_ALL, Plan, Repo};
use busbar_db::{Db, SqlExt, schema::ensure_core_schema};
use serde_json::json;
use tempfile::NamedTempFile;

struct Fixture {
    _file: NamedTempFile,
    db: Db,
    repo: Arc<Repo>,
}

fn fixture() -> Fixture {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    Fixture {
        _file: file,
        db,
        repo,
    }
}

fn new_key(repo: &Repo, id: &str) -> KeyRef {
    repo.create_api_key(CreateApiKeyParams {
        id: id.into(),
        key: format!("probe-{id}"),
        name: Some(format!("probe {id}")),
        machine_id: None,
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .expect("create key");
    KeyRef {
        id: id.into(),
        plan_id: None,
    }
}

fn plan(id: &str, models: &[&str]) -> Plan {
    serde_json::from_value(json!({"id": id, "name": id, "allowedModels": models})).expect("plan")
}

fn exec(db: &Db, sql: &'static str) {
    db.with(|c| c.execute_batch(sql).db()).expect(sql);
}

fn gate(repo: &Repo, memos: &RequestMemos, key: &KeyRef, model: &str) -> Result<(), AccessError> {
    check_model_access(repo, memos, Some(key), model, &candidates(model, None))
}

// go: internal/handlers/chat/allowed_models_memo_test.go::TestAllowedModelsForRequestReadsOncePerKey
#[test]
fn allowed_models_for_request_reads_once_per_key() {
    let f = fixture();
    let key = new_key(&f.repo, "probe-memo-key");
    let memos = RequestMemos::default().install();
    let first = allowed_models_for_request(&f.repo, &memos, Some(&key)).expect("first read");
    f.repo
        .set_allowed_models(&key.id, &["changed-model".into()])
        .expect("change policy");
    for _ in 0..3 {
        let again = allowed_models_for_request(&f.repo, &memos, Some(&key)).expect("memoized read");
        assert_eq!(
            again.len(),
            first.len(),
            "the memo answered {again:?} after the rows changed"
        );
    }
    let other = new_key(&f.repo, "probe-memo-key-2");
    f.repo
        .set_allowed_models(&other.id, &["other-model".into()])
        .expect("other policy");
    let second =
        allowed_models_for_request(&f.repo, &memos, Some(&other)).expect("second key read");
    assert_eq!(*second, vec!["other-model".to_owned()]);
}

// go: internal/handlers/chat/allowed_models_memo_test.go::TestAllowedModelsForRequestWithoutAHolderReadsEveryTime
#[test]
fn allowed_models_for_request_without_a_holder_reads_every_time() {
    let f = fixture();
    let key = new_key(&f.repo, "probe-nomemo-key");
    f.repo
        .set_allowed_models(&key.id, &["changed-model".into()])
        .expect("policy");
    let memos = RequestMemos::default();
    for _ in 0..3 {
        let got = allowed_models_for_request(&f.repo, &memos, Some(&key)).expect("read");
        assert_eq!(*got, vec!["changed-model".to_owned()]);
    }
}

// go: internal/handlers/chat/allowed_models_memo_test.go::TestAllowedModelsForRequestMemoizesFailClosed
#[test]
fn allowed_models_for_request_memoizes_fail_closed() {
    let f = fixture();
    let key = new_key(&f.repo, "probe-failclosed");
    let holder = RequestAllowedModels::new();
    holder.seat(&key.id, Err(PolicyUnavailable));
    let memos = RequestMemos {
        allowed_models: Some(holder),
    };
    assert!(allowed_models_for_request(&f.repo, &memos, Some(&key)).is_err());
    assert!(allowed_models_for_request(&f.repo, &memos, Some(&key)).is_err());
    let fresh = allowed_models_for_request(&f.repo, &RequestMemos::default(), Some(&key))
        .expect("fresh read");
    assert!(
        fresh.is_empty(),
        "the failure came from the memo, not the rows"
    );
}

// go: internal/handlers/chat/allowed_models_memo_test.go::TestAllowedModelsForRequestHandlesNoKey
#[test]
fn allowed_models_for_request_handles_no_key() {
    let f = fixture();
    for memos in [RequestMemos::default().install(), RequestMemos::default()] {
        assert!(
            allowed_models_for_request(&f.repo, &memos, None)
                .expect("nil key")
                .is_empty()
        );
        let empty = KeyRef::default();
        assert!(
            allowed_models_for_request(&f.repo, &memos, Some(&empty))
                .expect("empty key")
                .is_empty()
        );
    }
}

// go: internal/handlers/chat/allowed_models_memo_test.go::TestWithRequestMemosInstallsTheAllowlistHolder
#[test]
fn with_request_memos_installs_the_allowlist_holder() {
    let installed = RequestMemos::default().install();
    let holder = installed.allowed_models.clone().expect("holder installed");
    holder.seat("seeded", Ok(vec!["m".into()]));
    let reinstalled = installed.install();
    assert_eq!(
        reinstalled.allowed_models.expect("holder kept").len(),
        1,
        "re-installing dropped the holder"
    );
}

// go: internal/handlers/chat/allowed_models_memo_test.go::TestEnforceModelAccessReadsTheAllowlistOnceAcrossManyModels
#[test]
fn enforce_model_access_reads_the_allowlist_once_across_many_models() {
    let f = fixture();
    let key = new_key(&f.repo, "probe-e2e-id");
    f.repo
        .set_allowed_models(&key.id, &["mock-model".into()])
        .expect("policy");
    let memos = RequestMemos::default().install();
    for _ in 0..3 {
        gate(&f.repo, &memos, &key, "mock-model").expect("check");
    }
    f.repo
        .set_allowed_models(&key.id, &["other-model".into()])
        .expect("change policy");
    for _ in 0..3 {
        gate(&f.repo, &memos, &key, "mock-model").expect("check after the change");
    }
    assert!(matches!(
        gate(&f.repo, &RequestMemos::default(), &key, "mock-model"),
        Err(AccessError::NotAllowed(_))
    ));
}

fn key_on_plan(id: &str, plan_id: &str) -> KeyRef {
    KeyRef {
        id: id.into(),
        plan_id: Some(plan_id.into()),
    }
}

fn denied(result: Result<(), AccessError>) -> bool {
    matches!(result, Err(AccessError::NotAllowed(_)))
}

fn unavailable(result: Result<(), AccessError>) -> bool {
    matches!(result, Err(AccessError::Unavailable(_)))
}

// go: internal/handlers/chat/plan_failclosed_test.go::TestModelAccess_PlanReadFailureFailsClosed
#[test]
fn model_access_plan_read_failure_fails_closed() {
    let f = fixture();
    let memos = RequestMemos::default();
    f.repo.set_allowed_models("k-plan", &[]).expect("own rows");
    f.repo
        .create_plan(&plan("plan-restrictive", &["gpt-4o"]))
        .expect("plan");
    let key = key_on_plan("k-plan", "plan-restrictive");
    gate(&f.repo, &memos, &key, "gpt-4o").expect("plan model must be allowed");
    assert!(denied(gate(&f.repo, &memos, &key, "claude-opus-4")));
    exec(&f.db, "ALTER TABLE plans DROP COLUMN allowed_models");
    assert!(unavailable(gate(&f.repo, &memos, &key, "gpt-4o")));
}

// go: internal/handlers/chat/plan_failclosed_test.go::TestModelAccess_PlanJoinFailureFailsClosed
#[test]
fn model_access_plan_join_failure_fails_closed() {
    let f = fixture();
    new_key(&f.repo, "k-join");
    f.repo.set_allowed_models("k-join", &[]).expect("own rows");
    f.repo
        .create_plan(&plan("plan-join", &["gpt-4o"]))
        .expect("plan");
    f.repo
        .set_api_key_plan("k-join", "plan-join")
        .expect("assign plan");
    assert!(
        !allowed_model_patterns(&f.repo, "k-join").is_empty(),
        "a key on a plan must have an allowlist"
    );
    exec(&f.db, "ALTER TABLE plans DROP COLUMN allowed_models");
    assert_eq!(
        allowed_model_patterns(&f.repo, "k-join"),
        vec![MODEL_ACCESS_DENY_ALL.to_owned()]
    );
}

// go: internal/handlers/chat/plan_failclosed_test.go::TestModelAccess_DeletedPlanIsNotAFailure
#[test]
fn model_access_deleted_plan_is_not_a_failure() {
    let f = fixture();
    let memos = RequestMemos::default();
    f.repo
        .set_allowed_models("k-gone", &["gpt-4o".into()])
        .expect("own rows");
    f.repo
        .create_plan(&plan("plan-gone", &["claude-opus-4"]))
        .expect("plan");
    f.repo.delete_plan("plan-gone").expect("delete plan");
    let key = key_on_plan("k-gone", "plan-gone");
    gate(&f.repo, &memos, &key, "gpt-4o").expect("own rows must still apply");
    assert!(denied(gate(&f.repo, &memos, &key, "claude-opus-4")));
}

// go: internal/handlers/chat/plan_failclosed_test.go::TestModelAccess_PlanUnionsWithOwnRows
#[test]
fn model_access_plan_unions_with_own_rows() {
    let f = fixture();
    let memos = RequestMemos::default();
    f.repo
        .set_allowed_models("k-union", &["gpt-4o".into()])
        .expect("own rows");
    f.repo
        .create_plan(&plan("plan-union", &["claude-opus-4"]))
        .expect("plan");
    let key = key_on_plan("k-union", "plan-union");
    gate(&f.repo, &memos, &key, "gpt-4o").expect("own row");
    gate(&f.repo, &memos, &key, "claude-opus-4").expect("plan row");
    assert!(denied(gate(&f.repo, &memos, &key, "gemini-2.5-pro")));
}

// go: internal/handlers/chat/plan_failclosed_test.go::TestModelAccess_NoPlanIsUnaffected
#[test]
fn model_access_no_plan_is_unaffected() {
    let f = fixture();
    let memos = RequestMemos::default();
    f.repo
        .set_allowed_models("k-noplan", &["gpt-4o".into()])
        .expect("own rows");
    exec(&f.db, "ALTER TABLE plans DROP COLUMN allowed_models");
    let key = key_on_plan("k-noplan", "");
    gate(&f.repo, &memos, &key, "gpt-4o").expect("own rows");
    assert!(denied(gate(&f.repo, &memos, &key, "gemini-2.5-pro")));
}

// go: internal/handlers/chat/plan_failclosed_test.go::TestModelAccess_PlanlessDatabaseIsNotAnOutage
#[test]
fn model_access_planless_database_is_not_an_outage() {
    let f = fixture();
    let memos = RequestMemos::default();
    f.repo
        .set_allowed_models("k-legacy", &["gpt-4o".into()])
        .expect("own rows");
    exec(&f.db, "DROP TABLE plans");
    assert!(!f.repo.has_plans_table().expect("probe"));
    let key = KeyRef {
        id: "k-legacy".into(),
        plan_id: None,
    };
    gate(&f.repo, &memos, &key, "gpt-4o").expect("a planless database must not fail closed");
    assert!(denied(gate(&f.repo, &memos, &key, "gemini-2.5-pro")));
    // The same holds for a key whose plan id is known.
    let planned = key_on_plan("k-legacy", "some-plan");
    gate(&f.repo, &memos, &planned, "gpt-4o").expect("a known plan id on a planless database");
}

// go: internal/handlers/chat/plan_failclosed_test.go::TestModelAccess_ClosedDatabaseIsNotAPlanlessDatabase
#[test]
fn model_access_closed_database_is_not_a_planless_database() {
    // A closed database fails the plan read and the table probe alike: that is an outage.
    let closed = || Err(busbar_core::Error::Db("database is closed".into()));
    assert!(!plan_read_is_planless(closed));
    assert!(!plan_read_is_planless(|| Ok(true)));
    assert!(plan_read_is_planless(|| Ok(false)));
}
