use super::*;

/// pytest --cov report: `covered` 100% rows, `under` 70% rows, TOTAL; no trailing newline.
pub(super) fn pytest_cov(covered: usize, under: usize) -> String {
    let mut b = String::from(
        "========== test session starts ==========\ncollected 500 items\n\nsrc/test_app.py ..........................................          [100%]\n\n======================== 500 passed in 2.11s ========================\n\n---------- coverage: platform linux, python 3.12 ----------\nName                          Stmts   Miss  Cover   Missing\n-----------------------------------------------------------\n",
    );
    for i in 0..covered {
        b.push_str(&format!(
            "src/pkg/mod_{i:03}.py               42      0   100%\n"
        ));
    }
    for i in 0..under {
        b.push_str(&format!(
            "src/pkg/weak_{i:03}.py              40     12    70%   8-14, 33-40\n"
        ));
    }
    b.push_str("TOTAL                         9123    211    98%");
    b
}

/// istanbul text report (jest/vitest --coverage).
fn jest_cov(covered: usize, under: usize) -> String {
    let mut b = String::from(
        "PASS  src/app.test.ts\nTests: 12 passed, 12 total\n\nFile                  | % Stmts | % Branch | % Funcs | % Lines | Uncovered Line #s \n----------------------|---------|----------|---------|----------|------------------\nAll files             |   96.55 |    88.89 |   92.31 |    96.55 |                  \n",
    );
    for i in 0..covered {
        b.push_str(&format!(" src/svc/handler_{i:03}.ts|     100 |      100 |     100 |      100 |                  \n"));
    }
    for i in 0..under {
        b.push_str(&format!(" src/svc/weak_{i:03}.ts   |   75.00 |    66.67 |      80 |    75.00 | 12,44-51         \n"));
    }
    b.push_str(
        "----------------------|---------|----------|---------|----------|------------------",
    );
    b
}

// go: internal/tokensaver/test_coverage_filter_test.go::TestCoverageFilterCollapsesCoveredPytestRows
#[test]
fn collapses_covered_pytest_rows() {
    let input = pytest_cov(34, 3);
    let got = with_command(&input, "pytest --cov=src");
    for want in [
        "---------- coverage: platform linux, python 3.12 ----------",
        "Name                          Stmts   Miss  Cover   Missing",
        "src/pkg/weak_000.py              40     12    70%   8-14, 33-40",
        "src/pkg/weak_002.py              40     12    70%   8-14, 33-40",
        "TOTAL                         9123    211    98%",
        "... (34 files ≥ 90% elided)",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    assert!(!got.contains("src/pkg/mod_003.py"), "{got}");
    assert!(body_line_count(&got) < body_line_count(&input));
}

// go: internal/tokensaver/test_coverage_filter_test.go::TestCoverageFilterCollapsesCoveredJestRows
#[test]
fn collapses_covered_jest_rows() {
    let input = jest_cov(32, 2);
    let got = with_command(&input, "jest --coverage");
    for want in [
        "File                  | % Stmts | % Branch | % Funcs | % Lines | Uncovered Line #s",
        "All files             |   96.55 |    88.89 |   92.31 |    96.55 |",
        "src/svc/weak_000.ts   |   75.00 |    66.67 |      80 |    75.00 | 12,44-51",
        "... (32 files ≥ 90% elided)",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    assert!(!got.contains("handler_003.ts"), "{got}");
    assert!(body_line_count(&got) < body_line_count(&input));
}

// go: internal/tokensaver/test_coverage_filter_test.go::TestCoverageFilterKeepsGoCoverOneLiners
#[test]
fn keeps_go_cover_one_liners() {
    let input = "ok  \texample.com/api\t0.5s\tcoverage: 83.3% of statements\nok  \texample.com/web\t0.2s\tcoverage: 95.0% of statements\nok  \texample.com/cli\t0.1s\tcoverage: 71.4% of statements";
    assert_eq!(with_command(input, "go test -cover ./..."), input);
}

// go: internal/tokensaver/test_coverage_filter_test.go::TestCoverageFilterLeavesShortTablesUntouched
#[test]
fn leaves_short_tables_untouched() {
    let input = pytest_cov(14, 2);
    assert_eq!(with_command(&input, "pytest --cov=src"), input);
}

// go: internal/tokensaver/test_coverage_filter_test.go::TestCoverageFilterNoOpWithoutCoverageCommand
#[test]
fn no_op_without_coverage_command() {
    let input = "Name                          Stmts   Miss  Cover   Missing\n-----------------------------------------------------------\nsrc/pkg/mod_000.py               42      0   100%\nsrc/pkg/mod_001.py               42      0   100%\nsrc/pkg/mod_002.py               42      0   100%\nsrc/pkg/weak_000.py              40     12    70%   8-14, 33-40\nTOTAL                            82     12    85%";
    assert_eq!(with_command(input, ""), input);
}

// go: internal/tokensaver/test_coverage_filter_test.go::TestCoverageFilterKeepsFailingRunFailureSection
#[test]
fn keeps_failing_run_failure_section() {
    let input = "========== test session starts ==========\nsrc/test_pay.py F                                        [100%]\n================================== FAILURES ==================================\n_________________________________ test_charge ________________________________\nE   AssertionError: charge amount mismatch: want 1200 got 1100\n========================= 1 failed, 9 passed in 0.61s ========================\n---------- coverage: platform linux, python 3.12 ----------\nName                          Stmts   Miss  Cover   Missing\n-----------------------------------------------------------\nsrc/pkg/mod_000.py               42      0   100%\nsrc/pkg/weak_000.py              40     12    70%   8-14, 33-40\nTOTAL                            82     12    85%";
    let got = with_command(input, "pytest --cov=src");
    for want in [
        "================================== FAILURES ==================================",
        "E   AssertionError: charge amount mismatch: want 1200 got 1100",
        "src/pkg/weak_000.py              40     12    70%   8-14, 33-40",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
}
