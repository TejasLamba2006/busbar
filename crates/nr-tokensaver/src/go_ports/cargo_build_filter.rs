use super::fixtures::{CARGO_BUILD_FAIL_FIXTURE, RUSTC_FAIL_FIXTURE};
use super::*;

// go: internal/tokensaver/cargo_build_filter_test.go::TestCargoBuildFilterKeepsErrorPayload
#[test]
fn keeps_error_payload() {
    let got = tool_result("cargo build", CARGO_BUILD_FAIL_FIXTURE);
    for want in [
        "error[E0369]: cannot add `{integer}` to `()`",
        " --> src/main.rs:3:22",
        "3 |     println!(\"{}\", x + 1);",
        "  |                    - ^ - {integer}",
        "  |                    ()",
        "warning: unused variable: `unused`",
        " --> src/main.rs:6:9",
        "6 |     let unused = 5;",
        "  |         ^^^^^^ help: if this is intentional, prefix it with an underscore: `_unused`",
        "  = note: `#[warn(unused_variables)]` (part of `#[warn(unused)]`) on by default",
        "For more information about this error, try `rustc --explain E0369`.",
        "warning: `cargoboom` (bin \"cargoboom\") generated 1 warning",
        "error: could not compile `cargoboom` (bin \"cargoboom\") due to 1 previous error; 1 warning emitted",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    assert!(!got.contains("Compiling cargoboom"), "{got}");
    assert!(body_line_count(&got) < body_line_count(CARGO_BUILD_FAIL_FIXTURE));
}

// go: internal/tokensaver/cargo_build_filter_test.go::TestCargoBuildFilterRustcKeepsErrorPayload
#[test]
fn rustc_keeps_error_payload() {
    let got = tool_result("rustc /app/src/main.rs", RUSTC_FAIL_FIXTURE);
    for want in [
        "error[E0369]: cannot add `{integer}` to `()`",
        " --> /app/src/main.rs:3:22",
        "3 |     println!(\"{}\", x + 1);",
        "error: aborting due to 1 previous error; 1 warning emitted",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(RUSTC_FAIL_FIXTURE));
}

// go: internal/tokensaver/cargo_build_filter_test.go::TestCargoBuildFilterSuccessKeepsFinishedLine
#[test]
fn success_keeps_finished_line() {
    let mut input = String::from("    Updating crates.io index\n");
    for i in 0..12 {
        input.push_str(&format!("   Compiling crate{i} v0.1.{i} ({i}/12)\n"));
    }
    input.push_str("    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.52s\n");
    let got = tool_result("cargo build", &input);
    assert!(
        got.contains("    Finished `dev` profile [unoptimized + debuginfo] target(s) in 0.52s"),
        "{got}"
    );
    assert!(!got.contains("Compiling"), "{got}");
}

// go: internal/tokensaver/cargo_build_filter_test.go::TestCargoBuildFilterNoOpOnCargoRunOutput
#[test]
fn no_op_on_cargo_run_output() {
    let mut input = String::from("server listening on :8080\n");
    for i in 0..12 {
        input.push_str(&format!("request {i} handled in {i}ms\n"));
    }
    assert_eq!(tool_result("cargo run", &input), input);
}
