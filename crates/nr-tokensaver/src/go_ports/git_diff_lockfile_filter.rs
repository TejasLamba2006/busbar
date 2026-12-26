use super::*;

pub(super) fn fixture() -> String {
    let mut b = String::from(
        "diff --git a/package-lock.json b/package-lock.json\nindex 1111111..2222222 100644\n--- a/package-lock.json\n+++ b/package-lock.json\n@@ -100,201 +100,201 @@\n",
    );
    for i in 0..100 {
        b.push_str(&format!(
            "-        \"version\": \"1.2.{i}\",\n+        \"version\": \"1.3.{i}\",\n"
        ));
    }
    b.push_str("diff --git a/src/index.ts b/src/index.ts\nindex 3333333..4444444 100644\n--- a/src/index.ts\n+++ b/src/index.ts\n@@ -12,6 +12,7 @@\n import { old } from \"./old\"\n+import { newClient } from \"./client\"\n export function main() {\n-  old()\n+  newClient().run()\n }\n");
    b
}

// go: internal/tokensaver/git_diff_lockfile_filter_test.go::TestGitDiffLockfileCollapsesBigLockfileHunks
#[test]
fn collapses_big_lockfile_hunks() {
    let got = crate::cross_line::git_lockfiles(&fixture())
        .expect("the 200-line lockfile hunk was not collapsed");
    assert!(
        got.contains("... (lockfile: +100 −100 lines elided)"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(!got.contains("\"version\": \"1.2."));
    for want in [
        "diff --git a/package-lock.json b/package-lock.json",
        "@@ -100,201 +100,201 @@",
        "diff --git a/src/index.ts b/src/index.ts",
        "@@ -12,6 +12,7 @@",
        "+import { newClient } from \"./client\"",
    ] {
        assert!(
            got.contains(want),
            "dropped {want:?}\n{}",
            truncate_for_message(&got)
        );
    }
}

// go: internal/tokensaver/git_diff_lockfile_filter_test.go::TestGitDiffLockfileSmallHunkUntouched
#[test]
fn small_hunk_untouched() {
    let mut b = String::from(
        "diff --git a/go.sum b/go.sum\nindex 1111111..2222222 100644\n--- a/go.sum\n+++ b/go.sum\n@@ -1,11 +1,11 @@\n",
    );
    for i in 0..10 {
        b.push_str(&format!(
            "+cloud.google.com/go/compute v0.{i}.0 h1:abc{i}=\n"
        ));
    }
    assert_eq!(crate::cross_line::git_lockfiles(&b), None);
}

// go: internal/tokensaver/git_diff_lockfile_filter_test.go::TestGitDiffLockfileNoOpWithoutLockfiles
#[test]
fn no_op_without_lockfiles() {
    let input = "diff --git a/a.go b/a.go\nindex 1111111..2222222 100644\n--- a/a.go\n+++ b/a.go\n@@ -1,2 +1,2 @@\n-old\n+new\n";
    assert_eq!(crate::cross_line::git_lockfiles(input), None);
}

// go: internal/tokensaver/git_diff_lockfile_filter_test.go::TestGitDiffLockfileCommandLane
#[test]
fn command_lane() {
    for command in ["git diff", "git show"] {
        let got = with_command(&fixture(), command);
        assert!(
            got.contains("lockfile: +100 −100 lines elided"),
            "{command}: {}",
            truncate_for_message(&got)
        );
        assert!(!got.contains("\"version\": \"1.2."), "{command}");
        assert!(
            got.contains("+import { newClient } from \"./client\""),
            "{command}"
        );
        assert!(got.contains("@@ -12,6 +12,7 @@"), "{command}");
    }
}

// go: internal/tokensaver/git_diff_lockfile_filter_test.go::TestGitDiffLockfileToggleOff
#[test]
fn toggle_off() {
    let mut cfg = RTKConfig::default();
    cfg.filters.insert("git-diff-lockfile".into(), false);
    let got = compress_text(&fixture(), "git diff", "", &cfg).text;
    assert!(!got.contains("lockfile:"), "{}", truncate_for_message(&got));
}
