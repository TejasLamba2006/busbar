//! Go `modelgroups_test.go`: model access groups (#2717) reach the gate through the allowlist read.

use busbar_chat::access_policy::{AccessError, KeyRef, RequestMemos, check_model_access};
use busbar_chat::lanes::access::candidates;
use busbar_db::repo::{CreateApiKeyParams, MODEL_ACCESS_DENY_ALL};

use crate::common::{Fixture, fixture};

fn key_k1(f: &Fixture) -> KeyRef {
    f.repo
        .create_api_key(CreateApiKeyParams {
            id: "k1".into(),
            key: "probe-k1".into(),
            name: Some("k1".into()),
            machine_id: None,
            key_display: None,
            token_quota: 0,
            context_limit: 0,
        })
        .expect("create key");
    KeyRef {
        id: "k1".into(),
        plan_id: None,
    }
}

fn gate(f: &Fixture, key: &KeyRef, model: &str) -> Result<(), AccessError> {
    check_model_access(&f.repo, &RequestMemos::default(), Some(key), model, &candidates(model, None))
}

fn denied(result: Result<(), AccessError>) -> bool {
    matches!(result, Err(AccessError::NotAllowed(_)))
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

// go: internal/handlers/chat/modelgroups_test.go::TestModelAccess_GroupGateEndToEnd
#[test]
fn group_gate_end_to_end() {
    let f = fixture();
    let key = key_k1(&f);
    f.repo
        .set_model_access_group("beta", &strings(&["gpt-4o", "anthropic/*"]))
        .expect("set group");
    f.repo
        .set_allowed_models("k1", &strings(&["group:beta"]))
        .expect("set allowed");

    // Members grant; a model outside the group stays out. The bare id claude-3 resolves to
    // anthropic/claude-3 (matching the glob member), so the outside probe is an id no provider claims.
    assert!(gate(&f, &key, "gpt-4o").is_ok(), "group member gpt-4o denied");
    assert!(gate(&f, &key, "anthropic/claude-3").is_ok(), "glob member anthropic/* denied");
    assert!(denied(gate(&f, &key, "totally-unknown-model")), "model outside the group");

    // Editing the group reaches every key holding it without touching any allowlist row.
    f.repo
        .set_model_access_group("beta", &strings(&["claude-*"]))
        .expect("edit group");
    assert!(denied(gate(&f, &key, "gpt-4o")), "gpt-4o after the group edit");
    assert!(gate(&f, &key, "claude-3").is_ok(), "claude-3 after the group edit");

    // A group that resolves to nothing (deleted) denies: the raw rows were non-empty, so the read
    // must never collapse to allow-all.
    f.repo.delete_model_access_group("beta").expect("delete group");
    assert!(denied(gate(&f, &key, "gpt-4o")), "gpt-4o with the group deleted (fail-closed)");
}

// go: internal/handlers/chat/modelgroups_test.go::TestModelAccess_SentinelBeatsGroupGrant
#[test]
fn the_deny_all_sentinel_beats_a_group_grant() {
    let f = fixture();
    let key = key_k1(&f);
    f.repo
        .set_model_access_group("beta", &strings(&["gpt-4o"]))
        .expect("set group");
    f.repo
        .set_allowed_models("k1", &[MODEL_ACCESS_DENY_ALL.to_owned(), "group:beta".to_owned()])
        .expect("set allowed");
    assert!(denied(gate(&f, &key, "gpt-4o")), "the sentinel wins over every grant beside it");
}
