use super::*;

pub(super) fn download_flood(n: usize) -> String {
    (0..n)
        .map(|i| format!("go: downloading github.com/pkg/pkg{i} v1.{i}.0\n"))
        .collect()
}
const COLLAPSED: &str =
    "... (60 modules downloaded; last: go: downloading github.com/pkg/pkg59 v1.59.0)";

// go: internal/tokensaver/build_go_filter_test.go::TestBuildGoFilterCollapsesDownloadRun
#[test]
fn collapses_download_run() {
    let input = format!("{}github.com/aws/aws-sdk-go v1.55.5\n", download_flood(60));
    let out = with_command(&input, "go mod download");
    assert!(out.contains(COLLAPSED), "{out}");
    assert!(!out.contains("github.com/pkg/pkg3 v1.3.0"), "{out}");
    assert!(out.contains("github.com/aws/aws-sdk-go v1.55.5"), "{out}");
    assert!(body_line_count(&out) < body_line_count(&input));
}

// go: internal/tokensaver/build_go_filter_test.go::TestBuildGoFilterRunAtThresholdUntouched
#[test]
fn run_at_threshold_untouched() {
    let input = download_flood(10);
    assert_eq!(with_command(&input, "go build ./..."), input);
}

// go: internal/tokensaver/build_go_filter_test.go::TestBuildGoFilterKeepsDiagnostics
#[test]
fn keeps_diagnostics() {
    let input = format!(
        "{}# github.com/example/api\n./client.go:42:5: undefined: client.New\n./client.go:44:2: import declared and not used: \"fmt\"\n2026/12/17 10:00:00 build failed: exit status 1\n",
        download_flood(60)
    );
    let out = with_command(&input, "go build ./...");
    for want in [
        "# github.com/example/api",
        "./client.go:42:5: undefined: client.New",
        "./client.go:44:2: import declared and not used: \"fmt\"",
        "2026/12/17 10:00:00 build failed: exit status 1",
    ] {
        assert!(out.contains(want), "want {want:?}\n{out}");
    }
    assert!(out.contains(COLLAPSED), "{out}");
}

// go: internal/tokensaver/build_go_filter_test.go::TestBuildGoFilterMinSaveGuard
#[test]
fn min_save_guard() {
    let mut input: String = (0..60)
        .map(|i| format!("./pkg/pkg{i}/handler.go:120:34: cannot use {i} (untyped int constant) as string value in struct literal\n"))
        .collect();
    input.push_str(&download_flood(12));
    assert_eq!(with_command(&input, "go vet ./..."), input);
}

// go: internal/tokensaver/build_go_filter_test.go::TestBuildGoFilterCommandScoped
#[test]
fn command_scoped() {
    let input = download_flood(60);
    assert_eq!(with_command(&input, ""), input);
}

// go: internal/tokensaver/build_go_filter_test.go::TestBuildGoFilterDispatchMetadata
#[test]
fn dispatch_metadata() {
    let res = detailed(&download_flood(60), "go mod download");
    assert_eq!(res.matched_filter.as_deref(), Some("build-go"));
    assert_eq!(res.detected_category, "build");
    assert!(res.saved_tokens > 0);
}

// go: internal/tokensaver/build_go_filter_test.go::TestBuildGoFilterRequestPath
#[test]
fn request_path() {
    let got = tool_result("go mod download", &download_flood(60));
    assert!(got.contains(COLLAPSED), "{got}");
}
