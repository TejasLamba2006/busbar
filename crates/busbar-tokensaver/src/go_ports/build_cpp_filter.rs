use super::*;

pub(super) const SIGN_COMPARE: &str = "comparison of integer expressions of different signedness: 'int' and 'size_t' [-Wsign-compare]";

pub(super) fn warning_flood(n: usize) -> String {
    let mut s: String = (0..n)
        .map(|i| {
            format!(
                "src/net/file{i}.c:{}:34: warning: {SIGN_COMPARE}\n",
                100 + i
            )
        })
        .collect();
    s.push_str("src/main.c:10:5: error: expected ';' before 'return'\n");
    s.push_str(&format!("{n} warnings generated.\n"));
    s
}

// go: internal/tokensaver/build_cpp_filter_test.go::TestBuildCppFilterDedupesRepeatedSignatures
#[test]
fn dedupes_repeated_signatures() {
    let input = warning_flood(20);
    let out = with_command(&input, "gcc -O2 -c src/net/conn.c");
    assert!(
        out.contains(&format!("src/net/file0.c:100:34: warning: {SIGN_COMPARE}")),
        "{out}"
    );
    assert!(
        out.contains(&format!("... (warning ×19: {SIGN_COMPARE})")),
        "{out}"
    );
    assert!(!out.contains("src/net/file5.c:105:34"), "{out}");
    assert!(
        out.contains("src/main.c:10:5: error: expected ';' before 'return'"),
        "{out}"
    );
    assert!(out.contains("20 warnings generated."), "{out}");
    assert!(body_line_count(&out) < body_line_count(&input));
}

// go: internal/tokensaver/build_cpp_filter_test.go::TestBuildCppFilterSubThresholdUntouched
#[test]
fn sub_threshold_untouched() {
    let input = warning_flood(19);
    assert_eq!(
        with_command(&input, "clang++ -std=c++17 -c main.cpp"),
        input
    );
}

// go: internal/tokensaver/build_cpp_filter_test.go::TestBuildCppFilterDistinctSignaturesKept
#[test]
fn distinct_signatures_kept() {
    let mut input = String::new();
    for i in 0..15 {
        input.push_str(&format!("src/a.c:{i}:1: warning: {SIGN_COMPARE}\n"));
    }
    for i in 0..15 {
        input.push_str(&format!(
            "src/b.c:{i}:1: warning: format '%d' expects argument of type 'int' [-Wformat=]\n"
        ));
    }
    input.push_str("src/main.c:1:1: error: unknown type name 'Foo'\n");
    input.push_str("/usr/bin/ld: main.o: in function `main': undefined reference to 'Foo'\n");
    input.push_str("30 warnings generated.\n");
    let out = with_command(&input, "cc -c main.c");
    assert!(
        out.contains(&format!("src/a.c:0:1: warning: {SIGN_COMPARE}")),
        "{out}"
    );
    assert!(
        out.contains(
            "src/b.c:0:1: warning: format '%d' expects argument of type 'int' [-Wformat=]"
        ),
        "{out}"
    );
    assert!(
        out.contains(&format!("... (warning ×14: {SIGN_COMPARE})")),
        "{out}"
    );
    assert!(
        out.contains("... (warning ×14: format '%d' expects argument of type 'int' [-Wformat=])"),
        "{out}"
    );
    assert!(out.contains("undefined reference to 'Foo'"), "{out}");
}

// go: internal/tokensaver/build_cpp_filter_test.go::TestBuildCppFilterMinSaveGuard
#[test]
fn min_save_guard() {
    let mut input = String::new();
    for i in 0..120 {
        input.push_str(&format!(
            "src/keep{i}.c:1:1: error: expected declaration or statement at end of input — {}{i}\n",
            "context ".repeat(6)
        ));
    }
    input.push_str(&warning_flood(20));
    assert_eq!(with_command(&input, "gcc -c main.c"), input);
}

// go: internal/tokensaver/build_cpp_filter_test.go::TestBuildCppFilterCommandScoped
#[test]
fn command_scoped() {
    let input = warning_flood(20);
    assert_eq!(with_command(&input, ""), input);
}

// go: internal/tokensaver/build_cpp_filter_test.go::TestBuildCppFilterDispatchMetadata
#[test]
fn dispatch_metadata() {
    let res = detailed(&warning_flood(20), "gcc -O2 -c foo.c");
    assert_eq!(res.matched_filter.as_deref(), Some("build-cpp"));
    assert_eq!(res.detected_category, "build");
}

// go: internal/tokensaver/build_cpp_filter_test.go::TestBuildCppFilterRequestPath
#[test]
fn request_path() {
    let got = tool_result("gcc -O2 -c src/net/conn.c", &warning_flood(20));
    assert!(
        got.contains(&format!("... (warning ×19: {SIGN_COMPARE})")),
        "{got}"
    );
}
