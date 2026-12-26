use super::fixtures::{UV_ERROR_FIXTURE, UV_INSTALL_FIXTURE};
use super::*;

// go: internal/tokensaver/uv_install_filter_test.go::TestUvInstallFilterKeepsResolvedSummary
#[test]
fn keeps_resolved_summary() {
    let got = tool_result("uv pip install requests", UV_INSTALL_FIXTURE);
    assert!(got.contains("Installed 24 packages in 104ms"), "{got}");
    for noise in [
        " + certifi==",
        " + requests==",
        "Creating virtual environment",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(UV_INSTALL_FIXTURE));
}

// go: internal/tokensaver/uv_install_filter_test.go::TestUvInstallFilterKeepsResolutionError
#[test]
fn keeps_resolution_error() {
    let got = tool_result(
        "uv pip install definitely-not-a-real-package-xyz",
        UV_ERROR_FIXTURE,
    );
    for want in [
        "error: No solution found when resolving dependencies",
        "  cause: Because definitely-not-a-real-package-xyz was not found in the package registry and you require definitely-not-a-real-package-xyz, we can conclude that your requirements are unsatisfiable.",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
}

// go: internal/tokensaver/uv_install_filter_test.go::TestUvSyncFilterKeepsSummaryPair
#[test]
fn sync_keeps_summary_pair() {
    let mut input = String::from("Resolved 10 packages in 5ms\nPrepared 10 packages in 12ms\n");
    for i in 0..40 {
        input.push_str(&format!(" + dependency-package-{i}==1.0.1\n"));
    }
    input.push_str("Installed 10 packages in 20ms\n + certifi==2026.11.20\n + requests==2.34.2\n");
    let got = tool_result("uv sync", &input);
    for want in [
        "Resolved 10 packages in 5ms",
        "Installed 10 packages in 20ms",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [" + certifi==", " + requests=="] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
}

// go: internal/tokensaver/uv_install_filter_test.go::TestUvInstallFilterNoOpOnUnrelatedContent
#[test]
fn no_op_on_unrelated_content() {
    let input = "build log:\nstep 1 configured\nstep 2 compiled\nstep 3 linked ok\nstep 4 packaged ok\nstep 5 deployed ok\nall steps green\n";
    assert_eq!(tool_result("cat build.log", input), input);
}
