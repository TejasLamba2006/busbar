use super::evals::{evaluate_eval_case, validate_suite};

// go: internal/handlers/dashboard/evals_test.go::TestEvaluateEvalCase_Strategies
#[test]
fn evaluator_parity_covers_strategy_verdicts_and_errors() {
    let make_case = |strategy: &str, value: &str| busbar_db::usage::EvalCase {
        id: "c".into(),
        name: "Case".into(),
        expected: busbar_db::usage::EvalCaseExpected {
            strategy: strategy.into(),
            value: value.into(),
        },
        ..Default::default()
    };
    let oversized = "a".repeat(600);
    for (strategy, expected, output, passed, has_error) in [
        ("exact", "The answer is 4.", "The answer is 4.", true, false),
        ("exact", "OK", "ok", false, false),
        ("contains", "Paris", "the capital is paris.", true, false),
        ("contains", "Paris", "Lyon", false, false),
        (
            "regex",
            r#""status"\s*:\s*"ok""#,
            r#"{"status": "ok"}"#,
            true,
            false,
        ),
        ("regex", r"^\s*\[$", "not json", false, false),
        ("regex", "[invalid(", "x", false, true),
        ("regex", &oversized, "aaa", false, true),
        ("fuzzy", "x", "x", false, true),
        ("custom", "x", "x", false, true),
    ] {
        let result = evaluate_eval_case(&make_case(strategy, expected), output);
        assert_eq!(result.passed, passed, "{strategy}");
        assert_eq!(!result.error.is_empty(), has_error, "{strategy}");
        assert_eq!(result.case_id, "c");
        assert!(result.duration_ms >= 0);
    }
    assert!(!evaluate_eval_case(&make_case("exact", " ok "), "ok").passed);
}

#[test]
fn eval_suite_validation_rejects_cases_the_dashboard_cannot_run() {
    let valid = busbar_db::usage::EvalSuite {
        id: "s".into(),
        name: "Suite".into(),
        cases: vec![busbar_db::usage::EvalCase {
            name: "case".into(),
            input: busbar_db::usage::EvalCaseInput {
                messages: vec![busbar_db::usage::EvalMessage {
                    role: "user".into(),
                    content: "hi".into(),
                }],
                max_tokens: 0,
            },
            expected: busbar_db::usage::EvalCaseExpected {
                strategy: "contains".into(),
                value: "hi".into(),
            },
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(validate_suite(&valid).is_ok());
    let mut bad = valid.clone();
    bad.cases[0].input.messages.clear();
    assert!(validate_suite(&bad).is_err());
    let mut bad = valid;
    bad.cases[0].expected.strategy = "custom".into();
    assert!(validate_suite(&bad).is_err());
}
