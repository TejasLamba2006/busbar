use super::*;

pub(super) fn progress_run(from: usize, to: usize, total: usize) -> String {
    (from..=to)
        .map(|i| {
            format!("[{i}/{total}] Building CXX object CMakeFiles/foo.dir/src/file{i}.cpp.o\n")
        })
        .collect()
}

// go: internal/tokensaver/build_ninja_filter_test.go::TestBuildNinjaFilterCollapsesProgressFlood
#[test]
fn collapses_progress_flood() {
    let input = progress_run(12, 41, 4821);
    let out = with_command(&input, "ninja -C build");
    assert!(
        out.contains("... (progress: 12 → 41 of 4821 steps)"),
        "{out}"
    );
    assert!(!out.contains("[30/4821]"), "{out}");
    assert!(out.contains("[12/4821] Building CXX object CMakeFiles/foo.dir/src/file12.cpp.o"));
    assert!(out.contains("[41/4821] Building CXX object CMakeFiles/foo.dir/src/file41.cpp.o"));
    assert_eq!(body_line_count(&out), 3, "{out}");
}

// go: internal/tokensaver/build_ninja_filter_test.go::TestBuildNinjaFilterKeepsFailureBlockPosition
#[test]
fn keeps_failure_block_position() {
    let input = format!(
        "{}FAILED: CXX object CMakeFiles/foo.dir/src/broken.cpp.o\nsrc/broken.cpp:9:3: error: use of undeclared identifier 'bar'\n{}ninja: build stopped: subcommand failed.\n",
        progress_run(1, 25, 4821),
        progress_run(26, 50, 4821)
    );
    let out = with_command(&input, "ninja -C build");
    let at = |needle: &str| {
        out.find(needle)
            .unwrap_or_else(|| panic!("{needle} missing:\n{out}"))
    };
    let first = at("... (progress: 1 → 25 of 4821 steps)");
    let failed = at("FAILED: CXX object CMakeFiles/foo.dir/src/broken.cpp.o");
    let err = at("src/broken.cpp:9:3: error: use of undeclared identifier 'bar'");
    let second = at("... (progress: 26 → 50 of 4821 steps)");
    let stopped = at("ninja: build stopped: subcommand failed.");
    assert!(
        first < failed && failed < err && err < second && second < stopped,
        "{out}"
    );
}

// go: internal/tokensaver/build_ninja_filter_test.go::TestBuildNinjaFilterShortRunUntouched
#[test]
fn short_run_untouched() {
    let input = progress_run(1, 20, 4821);
    assert_eq!(with_command(&input, "ninja -C build"), input);
}

// go: internal/tokensaver/build_ninja_filter_test.go::TestBuildNinjaFilterCmakeBuildCommand
#[test]
fn cmake_build_command() {
    let out = with_command(
        &progress_run(1, 30, 500),
        "cmake --build build --config Release",
    );
    assert!(out.contains("... (progress: 1 → 30 of 500 steps)"), "{out}");
}

// go: internal/tokensaver/build_ninja_filter_test.go::TestBuildNinjaFilterCommandScoped
#[test]
fn command_scoped() {
    let input = progress_run(1, 40, 4821);
    assert_eq!(with_command(&input, ""), input);
}

// go: internal/tokensaver/build_ninja_filter_test.go::TestBuildNinjaFilterDispatchMetadata
#[test]
fn dispatch_metadata() {
    let res = detailed(&progress_run(1, 30, 500), "ninja -C build");
    assert_eq!(res.matched_filter.as_deref(), Some("build-ninja"));
    assert_eq!(res.detected_category, "build");
}

// go: internal/tokensaver/build_ninja_filter_test.go::TestBuildNinjaFilterRequestPath
#[test]
fn request_path() {
    let input = format!(
        "{}FAILED: CXX object CMakeFiles/foo.dir/src/broken.cpp.o\nsrc/broken.cpp:9:3: error: use of undeclared identifier 'bar'\nninja: build stopped: subcommand failed.\n",
        progress_run(1, 25, 4821)
    );
    let got = tool_result("ninja -C build", &input);
    assert!(
        got.contains("... (progress: 1 → 25 of 4821 steps)"),
        "{got}"
    );
    assert!(
        got.contains("ninja: build stopped: subcommand failed."),
        "{got}"
    );
}
