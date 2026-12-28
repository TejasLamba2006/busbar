use std::sync::Arc;

use axum::response::IntoResponse;
use busbar_chat::access_policy::*;
use busbar_chat::lanes::access::{ModelNotAllowed, candidates, model_allowed};
use busbar_db::repo::{MODEL_ACCESS_DENY_ALL, Repo};
use busbar_db::{Db, SqlExt, schema::ensure_core_schema};
use serde_json::Value;
use tempfile::NamedTempFile;

fn s(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

async fn render(error: &AccessError) -> (u16, Value) {
    let response = access_error_response(error).into_response();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("body");
    (status, serde_json::from_slice(&bytes).expect("json body"))
}

fn denied(model: &str) -> AccessError {
    AccessError::NotAllowed(ModelNotAllowed {
        model: model.into(),
    })
}

// go: internal/handlers/chat/access_error_shape_test.go::TestWriteModelAccessError_ForbiddenBodyMatchesUpstream
#[tokio::test]
async fn write_model_access_error_forbidden_body_matches_upstream() {
    for model in ["gpt-4o", "openai/gpt-4o", "smart-mix"] {
        let (status, body) = render(&denied(model)).await;
        assert_eq!(status, 403);
        let envelope = body.as_object().expect("object");
        assert_eq!(
            envelope.len(),
            1,
            "body = {body}, want only the error envelope"
        );
        let error = body["error"].as_object().expect("error object");
        assert_eq!(
            error.len(),
            3,
            "error = {error:?}, want exactly message, type and code"
        );
        assert_eq!(error["type"], "permission_error");
        assert_eq!(error["code"], "insufficient_quota");
        assert_eq!(
            error["message"],
            format!("This API key is not allowed to use model \"{model}\"")
        );
    }
}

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

fn key(id: &str) -> KeyRef {
    KeyRef {
        id: id.into(),
        plan_id: None,
    }
}

fn gate(repo: &Repo, key: &KeyRef, model: &str) -> Result<(), AccessError> {
    check_model_access(
        repo,
        &RequestMemos::default(),
        Some(key),
        model,
        &candidates(model, None),
    )
}

// go: internal/handlers/chat/access_failclosed_test.go::TestModelAccess_FailClosedSemantics
#[tokio::test]
async fn model_access_fail_closed_semantics() {
    // storage_error_503: a policy read that errors fails closed. (Go's nil-repo arm has no Rust
    // analogue: the gate takes a `&Repo`, so a missing repo cannot be expressed.)
    let broken = fixture();
    broken
        .db
        .with(|c| c.execute_batch("DROP TABLE api_key_model_access").db())
        .expect("drop");
    let error = gate(&broken.repo, &key("k1"), "gpt-4o").expect_err("storage error must refuse");
    assert!(
        matches!(error, AccessError::Unavailable(_)),
        "want policy unavailable: {error:?}"
    );
    let (status, body) = render(&error).await;
    assert_eq!(status, 503);
    assert_eq!(body["error"]["code"], "policy_unavailable", "{body}");

    // restricted_empty_403: the deny-all sentinel refuses every model with the 403 envelope.
    let f = fixture();
    f.repo
        .set_allowed_models("k-empty", &[MODEL_ACCESS_DENY_ALL.to_owned()])
        .expect("set");
    let error = gate(&f.repo, &key("k-empty"), "gpt-4o").expect_err("!* denies");
    assert!(matches!(error, AccessError::NotAllowed(_)), "{error:?}");
    let (status, body) = render(&error).await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "insufficient_quota");
    assert_eq!(body["error"]["type"], "permission_error");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("gpt-4o"),
        "{body}"
    );

    // combo_leaves_isolation: a combo name passes, a direct leaf outside the list is a 403.
    f.repo
        .set_allowed_models("k-c", &s(&["smart-mix"]))
        .expect("set");
    gate(&f.repo, &key("k-c"), "smart-mix").expect("combo name is allowed");
    let leaf = gate(&f.repo, &key("k-c"), "gpt-4o").expect_err("direct leaf must be refused");
    assert!(matches!(leaf, AccessError::NotAllowed(_)), "{leaf:?}");
    let (status, body) = render(&leaf).await;
    assert_eq!(status, 403);
    assert_eq!(body["error"]["code"], "insufficient_quota");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("gpt-4o"),
        "{body}"
    );

    // unauthenticated_bypass_unaffected: no key, or a blank key id, reads no policy at all.
    let memos = RequestMemos::default();
    assert!(
        allowed_models_for_request(&f.repo, &memos, None)
            .expect("nil key")
            .is_empty()
    );
    let blank = key("");
    assert!(
        allowed_models_for_request(&f.repo, &memos, Some(&blank))
            .expect("blank id")
            .is_empty()
    );

    // allowedModelPatterns_failclosed: empty id is no constraint, a read failure is deny-all.
    assert!(allowed_model_patterns(&f.repo, "").is_empty());
    assert_eq!(
        allowed_model_patterns(&broken.repo, "k-test"),
        vec![MODEL_ACCESS_DENY_ALL.to_owned()]
    );
}

// go: internal/handlers/chat/access_patterns_test.go::TestAccessCandidatesDropTheThinkingSuffix
#[test]
fn access_candidates_drop_the_thinking_suffix() {
    let found = candidates("gpt-5(high)", None);
    assert!(
        found.iter().any(|candidate| candidate == "gpt-5"),
        "candidates = {found:?}, want the suffix-free model among them"
    );
}

// go: internal/handlers/chat/access_patterns_test.go::TestModelAllowedPatterns
#[test]
fn model_allowed_patterns() {
    let cases: &[(&str, &[&str], &[&str], bool)] = &[
        (
            "no allowlist allows everything",
            &[],
            &["openai/gpt-4o"],
            true,
        ),
        (
            "blank entries are not an allowlist",
            &[" ", ""],
            &["openai/gpt-4o"],
            true,
        ),
        ("exact entry", &["openai/gpt-4o"], &["openai/gpt-4o"], true),
        (
            "exact entry misses another model",
            &["openai/gpt-4o"],
            &["openai/gpt-4o-mini"],
            false,
        ),
        (
            "wildcard spanning the slash",
            &["*claude*"],
            &["anthropic/claude-sonnet-4"],
            true,
        ),
        (
            "wildcard spanning both sides",
            &["*haiku*"],
            &["anthropic/claude-haiku-4"],
            true,
        ),
        ("provider prefix wildcard", &["oc/*"], &["oc/gpt-5"], true),
        (
            "provider prefix wildcard misses other providers",
            &["oc/*"],
            &["openai/gpt-4o"],
            false,
        ),
        (
            "wildcard is case-insensitive",
            &["*CLAUDE*"],
            &["anthropic/claude-sonnet-4"],
            true,
        ),
        (
            "deny-only opens what it does not name",
            &["!opus"],
            &["anthropic/claude-sonnet-4"],
            true,
        ),
        (
            "deny-only denies the named term",
            &["!opus"],
            &["anthropic/opus-4"],
            false,
        ),
        (
            "bare deny term matches as a substring",
            &["-haiku"],
            &["anthropic/claude-haiku-4"],
            false,
        ),
        (
            "bare deny term still allows the rest",
            &["-haiku"],
            &["openai/gpt-4o"],
            true,
        ),
        (
            "deny beats a wildcard allow",
            &["*", "!opus"],
            &["google/opus-3"],
            false,
        ),
        (
            "deny beats an explicit allow",
            &["anthropic/*", "-opus"],
            &["anthropic/opus-4"],
            false,
        ),
        (
            "allow still works beside a deny",
            &["anthropic/*", "-haiku"],
            &["anthropic/claude-sonnet-4"],
            true,
        ),
        (
            "deny matches either candidate spelling",
            &["!claude"],
            &["claude-sonnet-4", "anthropic/claude-sonnet-4"],
            false,
        ),
    ];
    for (name, patterns, candidates, want) in cases {
        assert_eq!(
            model_allowed(&s(patterns), &s(candidates)),
            *want,
            "{name}: {patterns:?} {candidates:?}"
        );
    }
}
