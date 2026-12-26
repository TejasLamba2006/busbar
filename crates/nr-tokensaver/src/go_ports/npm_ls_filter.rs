use super::*;

pub(super) fn fixture() -> String {
    let mut b = String::from("my-app@1.0.0 /repo\n");
    for i in 0..10 {
        b.push_str(&format!("├─┬ pkg{i}@1.0.{i}\n"));
        for j in 0..3 {
            b.push_str(&format!("│ ├── dep{i}-{j}@2.0.{j}\n"));
            for k in 0..100 {
                b.push_str(&format!("│ │ └── deep{i}-{j}-{k}@3.0.{k}\n"));
            }
        }
    }
    b.push_str("├── UNMET DEPENDENCY react@^18.0.0\n└─┬ webpack@5.90.0\n  └── deduped\n");
    b.push_str(
        "npm ERR! code ELSPROBLEMS\nnpm ERR! missing: react@^18.0.0, required by my-app@1.0.0\n",
    );
    b
}

// go: internal/tokensaver/npm_ls_filter_test.go::TestNpmLsCollapsesDeepHealthySubtrees
#[test]
fn collapses_deep_healthy_subtrees() {
    let got = crate::cross_line::npm_ls(&fixture()).expect("the deep subtrees were not elided");
    for want in [
        "my-app@1.0.0 /repo",
        "├─┬ pkg0@1.0.0",
        "│ ├── dep0-0@2.0.0",
        "├── UNMET DEPENDENCY react@^18.0.0",
        "└─┬ webpack@5.90.0",
        "  └── deduped",
        "npm ERR! code ELSPROBLEMS",
        "npm ERR! missing: react@^18.0.0, required by my-app@1.0.0",
        "... (100 deeper levels elided under dep0-0@2.0.0)",
    ] {
        assert!(
            got.contains(want),
            "dropped {want:?}\n{}",
            truncate_for_message(&got)
        );
    }
    assert!(!got.contains("deep0-0-0@3.0.0") && !got.contains("deep9-2-99@3.0.99"));
    assert!(
        body_line_count(&got) <= 80,
        "{} lines",
        body_line_count(&got)
    );
}

// go: internal/tokensaver/npm_ls_filter_test.go::TestNpmLsKeepsDeepProblemMarkers
#[test]
fn keeps_deep_problem_markers() {
    let mut b = String::from("my-app@1.0.0 /repo\n├─┬ pkg@1.0.0\n│ ├── broken@1.0.0\n");
    for i in 0..300 {
        b.push_str(&format!("│ │ └── nested{i}@1.0.{i}\n"));
    }
    b.push_str("│ │ └── UNMET DEPENDENCY react@^18.0.0\n");
    let got = crate::cross_line::npm_ls(&b).expect("the deep subtree was not elided");
    assert!(
        got.contains("UNMET DEPENDENCY react@^18.0.0"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(!got.contains("nested299@1.0.299"));
}

// go: internal/tokensaver/npm_ls_filter_test.go::TestNpmLsSmallListingUntouched
#[test]
fn small_listing_untouched() {
    let input = format!("my-app@1.0.0 /repo\n{}", "├── pkg@1.0.0\n".repeat(49));
    assert_eq!(crate::cross_line::npm_ls(&input), None);
}

// go: internal/tokensaver/npm_ls_filter_test.go::TestNpmLsCommandLane
#[test]
fn command_lane() {
    let cfg = RTKConfig::default();
    let got = with_command(&fixture(), "npm ls --all");
    assert!(
        got.contains("... (100 deeper levels elided under dep0-0@2.0.0)"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(!got.contains("deep0-0-0@3.0.0"));
    assert!(got.contains("npm ERR! code ELSPROBLEMS"));
    for command in [
        "npm ls",
        "npm list --depth=0",
        "pnpm ls -r --depth 10",
        "yarn why react",
        "bun ls",
    ] {
        let id = crate::match_filter("my-app@1.0.0 /repo\n├── pkg@1.0.0\n", command, &cfg)
            .map(|f| f.id.as_str());
        assert_eq!(id, Some("npm-ls"), "{command}");
    }
}

// go: internal/tokensaver/npm_ls_filter_test.go::TestNpmLsToggleOff
#[test]
fn toggle_off() {
    let mut cfg = RTKConfig::default();
    cfg.filters.insert("npm-ls".into(), false);
    let m = crate::match_filter("my-app@1.0.0 /repo\n├── pkg@1.0.0\n", "npm ls", &cfg);
    assert!(m.is_none_or(|f| f.id != "npm-ls"));
}
