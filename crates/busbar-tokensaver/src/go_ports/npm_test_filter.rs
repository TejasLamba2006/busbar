use super::*;

use super::fixtures::NPM_TEST_PNPM_FIXTURE as FIXTURE;

// go: internal/tokensaver/npm_test_filter_test.go::TestNpmTestFilterPnpmTestKeepsFailurePayload
#[test]
fn pnpm_test_keeps_failure_payload() {
    let got = tool_result("pnpm test", FIXTURE);
    for want in [
        "FAIL __tests__/sum.test.js",
        "  ● adds failing numbers",
        "    Expected: 5",
        "    Received: 4",
        "Test Suites: 1 failed, 1 total",
        "Tests:       1 failed, 2 passed, 3 total",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in ["$ jest", "Ran all test suites.", "1 | const sum"] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(FIXTURE));
}

// go: internal/tokensaver/npm_test_filter_test.go::TestNpmTestFilterPnpmRunTestKeepsFailurePayload
#[test]
fn pnpm_run_test_keeps_failure_payload() {
    let got = tool_result("pnpm run test", FIXTURE);
    for want in [
        "FAIL __tests__/sum.test.js",
        "Test Suites: 1 failed, 1 total",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(FIXTURE));
}

// go: internal/tokensaver/npm_test_filter_test.go::TestNpmTestFilterNoOpOnUnrelatedContent
#[test]
fn no_op_on_unrelated_content() {
    let input = "deploy checklist:\n1. build the image\n2. push the tag\n3. verify health\n";
    assert_eq!(tool_result("cat src/notes.txt", input), input);
}
