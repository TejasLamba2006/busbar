//! Ported Go tests: small repo round-trips (blocked IPs, key templates, evals, KV, session caps).

use busbar_db::repo::{CreateApiKeyParams, KeyTemplate, Repo};
use busbar_db::usage::{
    EvalCase, EvalCaseExpected, EvalCaseInput, EvalCaseResult, EvalMessage, EvalRun, EvalSuite,
};
use busbar_db::{Db, Error, schema};
use tempfile::TempDir;

fn setup() -> (TempDir, Repo) {
    let dir = tempfile::tempdir().expect("temp dir");
    let db = Db::open(dir.path().join("data.sqlite")).expect("open");
    schema::ensure_all(&db).expect("schema");
    (dir, Repo::new(db))
}

// go: internal/db/blocked_ips_test.go::TestBlockedIPsCRUD
#[test]
fn blocked_ips_crud() {
    let (_d, repo) = setup();
    assert!(repo.list_blocked_ips().unwrap().is_empty());
    assert!(!repo.is_ip_blocked("203.0.113.7").unwrap());
    let entry = repo
        .block_ip("203.0.113.7", "US", "spamming", "admin")
        .unwrap();
    assert_eq!(
        (
            entry.ip.as_str(),
            entry.country.as_str(),
            entry.reason.as_str()
        ),
        ("203.0.113.7", "US", "spamming")
    );
    assert!(repo.is_ip_blocked("203.0.113.7").unwrap());
    let list = repo.list_blocked_ips().unwrap();
    assert!(list.len() == 1 && list[0].ip == "203.0.113.7", "{list:?}");
    repo.unblock_ip("203.0.113.7").unwrap();
    assert!(!repo.is_ip_blocked("203.0.113.7").unwrap());
    for bad in ["127.0.0.1", "::1", "0.0.0.0"] {
        assert!(
            repo.block_ip(bad, "XX", "loopback", "admin").is_err(),
            "BlockIP({bad}) must fail"
        );
    }
}

// go: internal/db/blocked_ips_test.go::TestListBlockedIPsDeterministicOrder
#[test]
fn list_blocked_ips_deterministic_order() {
    let (_d, repo) = setup();
    for ip in ["203.0.113.9", "198.51.100.2", "192.0.2.7"] {
        repo.block_ip(ip, "XX", "test", "admin").unwrap();
    }
    for run in 0..5 {
        let ips: Vec<String> = repo
            .list_blocked_ips()
            .unwrap()
            .into_iter()
            .map(|e| e.ip)
            .collect();
        assert_eq!(
            ips,
            ["192.0.2.7", "198.51.100.2", "203.0.113.9"],
            "run {run}"
        );
    }
}

fn template(id: &str, name: &str, policy: &str) -> KeyTemplate {
    KeyTemplate {
        id: id.into(),
        name: name.into(),
        description: String::new(),
        policy: policy.into(),
        source_key_id: String::new(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

// go: internal/db/keytemplates_test.go::TestKeyTemplateRoundTripAndNameConflict
#[test]
fn key_template_round_trip_and_name_conflict() {
    let (_d, repo) = setup();
    repo.create_key_template(&KeyTemplate {
        description: "caps".into(),
        source_key_id: "key-9".into(),
        ..template("tpl-1", "Reseller Tier", r#"{"schemaVersion":1}"#)
    })
    .unwrap();
    let got = repo
        .get_key_template("tpl-1")
        .unwrap()
        .expect("get returned none");
    assert_eq!(
        (
            got.name.as_str(),
            got.description.as_str(),
            got.policy.as_str(),
            got.source_key_id.as_str()
        ),
        ("Reseller Tier", "caps", r#"{"schemaVersion":1}"#, "key-9")
    );
    assert!(
        !got.created_at.is_empty() && !got.updated_at.is_empty(),
        "timestamps not stamped"
    );

    let err = repo
        .create_key_template(&template("tpl-2", "reseller tier", "{}"))
        .unwrap_err();
    assert!(
        matches!(err, Error::Conflict(_)),
        "duplicate name err = {err:?}, want a name conflict"
    );

    repo.create_key_template(&template("tpl-3", "Other", "{}"))
        .unwrap();
    assert_eq!(repo.list_key_templates().unwrap().len(), 2);
    assert!(repo.get_key_template("ghost").unwrap().is_none());
}

// go: internal/db/keytemplates_test.go::TestKeyTemplateTimestampsAreRFC3339
#[test]
fn key_template_timestamps_are_rfc3339() {
    let (_d, repo) = setup();
    repo.create_key_template(&template("tpl-ts", "TS", "{}"))
        .unwrap();
    let got = repo.get_key_template("tpl-ts").unwrap().expect("get");
    assert!(
        chrono::DateTime::parse_from_rfc3339(&got.created_at).is_ok(),
        "createdAt {:?} is not RFC3339",
        got.created_at
    );
    assert!(got.created_at.contains('T'));
}

fn eval_cases() -> Vec<EvalCase> {
    vec![
        EvalCase {
            id: "c-1".into(),
            name: "Math".into(),
            input: EvalCaseInput {
                messages: vec![EvalMessage {
                    role: "user".into(),
                    content: "What is 2+2?".into(),
                }],
                max_tokens: 0,
            },
            expected: EvalCaseExpected {
                strategy: "contains".into(),
                value: "4".into(),
            },
            tags: vec!["math".into()],
            ..EvalCase::default()
        },
        EvalCase {
            id: "c-2".into(),
            name: "Regex".into(),
            input: EvalCaseInput {
                messages: vec![EvalMessage {
                    role: "user".into(),
                    content: "Say ok".into(),
                }],
                max_tokens: 64,
            },
            expected: EvalCaseExpected {
                strategy: "regex".into(),
                value: r#""status"\s*:\s*"ok""#.into(),
            },
            ..EvalCase::default()
        },
    ]
}

fn suite(id: &str, name: &str, desc: &str, cases: Vec<EvalCase>) -> EvalSuite {
    EvalSuite {
        id: id.into(),
        name: name.into(),
        description: desc.into(),
        cases,
        ..EvalSuite::default()
    }
}

// go: internal/db/evals_test.go::TestSaveCustomEvalSuiteRoundTrip
#[test]
fn save_custom_eval_suite_round_trip() {
    let (_d, repo) = setup();
    let saved = repo
        .save_custom_eval_suite(suite("my-suite", "My Suite", "desc", eval_cases()))
        .unwrap();
    assert_eq!(
        (
            saved.id.as_str(),
            saved.name.as_str(),
            saved.description.as_str()
        ),
        ("my-suite", "My Suite", "desc")
    );
    assert_eq!(saved.source, "custom");
    assert!(
        saved.cases.len() == 2
            && saved.cases[0].id == "c-1"
            && saved.cases[1].input.max_tokens == 64,
        "{:?}",
        saved.cases
    );
    assert_eq!(saved.cases[0].tags, ["math"]);

    let got = repo
        .get_custom_eval_suite("my-suite")
        .unwrap()
        .expect("get");
    assert_eq!(got.cases[1].expected.value, r#""status"\s*:\s*"ok""#);
    assert_eq!(repo.list_custom_eval_suites().unwrap().len(), 1);

    repo.save_custom_eval_suite(suite("my-suite", "Renamed", "", eval_cases()))
        .unwrap();
    let list = repo.list_custom_eval_suites().unwrap();
    assert!(list.len() == 1 && list[0].name == "Renamed", "{list:?}");

    assert!(repo.delete_custom_eval_suite("my-suite").unwrap());
    assert!(
        repo.get_custom_eval_suite("my-suite").unwrap().is_none(),
        "suite survived delete"
    );
    assert!(
        !repo.delete_custom_eval_suite("my-suite").unwrap(),
        "second delete"
    );
}

// go: internal/db/evals_test.go::TestSaveCustomEvalSuite_GeneratesCaseIDs
#[test]
fn save_custom_eval_suite_generates_case_ids() {
    let (_d, repo) = setup();
    let mut cases = eval_cases();
    cases[0].id.clear();
    cases[1].id.clear();
    let saved = repo
        .save_custom_eval_suite(suite("gen", "Gen", "", cases))
        .unwrap();
    let (a, b) = (&saved.cases[0].id, &saved.cases[1].id);
    assert!(
        !a.is_empty() && !b.is_empty() && a != b,
        "case ids not generated/unique: {a:?} {b:?}"
    );
}

// go: internal/db/evals_test.go::TestSaveCustomEvalSuite_RejectsInvalid
#[test]
fn save_custom_eval_suite_rejects_invalid() {
    let msgs = || {
        vec![EvalMessage {
            role: "user".into(),
            content: "x".into(),
        }]
    };
    let case = |name: &str, messages: Vec<EvalMessage>, strategy: &str, value: &str| EvalCase {
        name: name.into(),
        input: EvalCaseInput {
            messages,
            max_tokens: 0,
        },
        expected: EvalCaseExpected {
            strategy: strategy.into(),
            value: value.into(),
        },
        ..EvalCase::default()
    };
    let cases: Vec<(&str, &str, Vec<EvalCase>)> = vec![
        ("empty name", "  ", eval_cases()),
        ("no cases", "Suite", vec![]),
        (
            "case without name",
            "Suite",
            vec![case("", msgs(), "contains", "x")],
        ),
        (
            "case without messages",
            "Suite",
            vec![case("n", vec![], "contains", "x")],
        ),
        (
            "contains without value",
            "Suite",
            vec![case("n", msgs(), "contains", "")],
        ),
        (
            "custom strategy not savable",
            "Suite",
            vec![case("n", msgs(), "custom", "x")],
        ),
        (
            "unknown strategy",
            "Suite",
            vec![case("n", msgs(), "fuzzy", "x")],
        ),
    ];
    for (name, suite_name, cs) in cases {
        let (_d, repo) = setup();
        assert!(
            repo.save_custom_eval_suite(suite("", suite_name, "", cs))
                .is_err(),
            "{name}"
        );
    }
}

// go: internal/db/evals_test.go::TestSaveEvalRunAndList
#[test]
fn save_eval_run_and_list() {
    let (_d, repo) = setup();
    let mut run = EvalRun {
        suite_id: "golden-set".into(),
        suite_name: "Golden Set".into(),
        target_type: "suite-default".into(),
        target_label: "Suite defaults".into(),
        total: 2,
        passed: 1,
        failed: 1,
        pass_rate: 50,
        avg_latency_ms: 120,
        results: vec![
            EvalCaseResult {
                case_id: "gs-01".into(),
                case_name: "Greeting".into(),
                passed: true,
                duration_ms: 100,
                actual_snippet: "hello".into(),
                ..EvalCaseResult::default()
            },
            EvalCaseResult {
                case_id: "gs-02".into(),
                case_name: "Math".into(),
                passed: false,
                duration_ms: 140,
                error: "no match".into(),
                ..EvalCaseResult::default()
            },
        ],
        ..EvalRun::default()
    };
    repo.save_eval_run(&mut run).unwrap();
    assert!(
        !run.id.is_empty() && !run.created_at.is_empty(),
        "run id/created_at not stamped"
    );

    let runs = repo.list_eval_runs(20).unwrap();
    assert_eq!(runs.len(), 1);
    let got = &runs[0];
    assert_eq!(
        (got.suite_id.as_str(), got.passed, got.failed, got.pass_rate),
        ("golden-set", 1, 1, 50)
    );
    assert!(
        got.results.len() == 2
            && got.results[1].error == "no match"
            && got.results[0].actual_snippet == "hello",
        "{:?}",
        got.results
    );

    let mut second = EvalRun {
        suite_id: "coding-proficiency".into(),
        suite_name: "Coding".into(),
        target_type: "model".into(),
        target_id: "m".into(),
        target_label: "Model: m".into(),
        total: 1,
        passed: 1,
        pass_rate: 100,
        ..EvalRun::default()
    };
    repo.save_eval_run(&mut second).unwrap();
    let runs = repo.list_eval_runs(1).unwrap();
    assert!(
        runs.len() == 1 && runs[0].suite_id == "coding-proficiency",
        "limit/order failed: {runs:?}"
    );
}

// go: internal/db/dashboard_test.go::TestKVCRUD
#[test]
fn kv_crud() {
    let (_d, repo) = setup();
    repo.set_kv("disabledModels", "openai", r#"["gpt-3.5-turbo"]"#)
        .unwrap();
    repo.set_kv("disabledModels", "anthropic", r#"["claude-2"]"#)
        .unwrap();
    repo.set_kv("customModels", "gemini", r#"{"id":"custom-1"}"#)
        .unwrap();
    let disabled = repo.get_kv_scope("disabledModels").unwrap();
    assert_eq!(disabled.len(), 2);
    assert_eq!(disabled["openai"], r#"["gpt-3.5-turbo"]"#);
    assert_eq!(disabled["anthropic"], r#"["claude-2"]"#);
    repo.set_kv(
        "disabledModels",
        "openai",
        r#"["gpt-3.5-turbo","gpt-4-0314"]"#,
    )
    .unwrap();
    assert_eq!(
        repo.get_kv_scope("disabledModels").unwrap()["openai"],
        r#"["gpt-3.5-turbo","gpt-4-0314"]"#,
        "upsert on conflict"
    );
    repo.delete_kv("disabledModels", "openai").unwrap();
    let left = repo.get_kv_scope("disabledModels").unwrap();
    assert!(left.len() == 1 && !left["anthropic"].is_empty(), "{left:?}");
}

// go: internal/db/apikey_session_caps_test.go::TestSessionCapsRoundTrip
#[test]
fn session_caps_round_trip() {
    let (_d, repo) = setup();
    repo.create_api_key(CreateApiKeyParams {
        id: "sc".into(),
        key: "sk-sess...-001".into(),
        name: Some("session caps key".into()),
        machine_id: Some("m".into()),
        key_display: None,
        token_quota: 0,
        context_limit: 0,
    })
    .unwrap();
    let caps = |repo: &Repo| {
        let k = repo.get_api_key_by_id("sc").unwrap().expect("key");
        let n = |name: &str| {
            k.extra
                .get(name)
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0)
        };
        (
            n("maxBudgetPerSession"),
            n("maxIterations"),
            n("requireSessionID") != 0,
        )
    };
    assert_eq!(caps(&repo), (0, 0, false), "fresh key caps are all off");
    repo.set_api_key_session_caps("sc", 2_500_000, 200, true)
        .unwrap();
    assert_eq!(caps(&repo), (2_500_000, 200, true));
    let listed = repo.get_api_keys().unwrap();
    let k = listed.iter().find(|k| k.id == "sc").expect("listed");
    assert_eq!(
        k.extra
            .get("maxIterations")
            .and_then(serde_json::Value::as_i64),
        Some(200),
        "listing MaxIterations"
    );
    repo.set_api_key_session_caps("sc", 0, 0, false).unwrap();
    assert_eq!(caps(&repo), (0, 0, false), "cleared caps are all off");
}
