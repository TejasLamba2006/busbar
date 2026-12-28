use super::*;
use std::collections::HashMap;

fn run_body(command: &str, content: &str) -> (Value, bool) {
    let mut body = json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"bash","arguments":json!({"command":command}).to_string()}}]},
        {"role":"tool","tool_call_id":"call_1","content":content}
    ]});
    let report = apply(&mut body, &RTKConfig::default());
    (body, report.changed)
}

// go: internal/tokensaver/command_scoped_filter_test.go::TestCommandScopedFilterIsNotChosenByContentAlone
#[test]
fn filter_is_not_chosen_by_content_alone() {
    let content = format!(
        "  build ok\n* item one\n  item two\nAlready on\n{}",
        "some file content line\n".repeat(200)
    );
    let (body, _) = run_body("sed -n 1,45p notes.txt", &content);
    let got = body.to_string();
    assert!(
        !got.contains("git: already on branch"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(
        got.contains("some file content line"),
        "{}",
        truncate_for_message(&got)
    );
}

// go: internal/tokensaver/command_scoped_filter_test.go::TestCommandScopedFilterStillAppliesToItsOwnCommand
#[test]
fn filter_still_applies_to_its_own_command() {
    let content = format!(
        "  main\n* feature/rtk\n  release\n{}",
        "noise line\n".repeat(200)
    );
    let (body, changed) = run_body("git branch", &content);
    assert!(changed, "a git branch result must still be compressed");
    let got = body.to_string();
    assert!(
        !got.contains("noise line"),
        "{}",
        truncate_for_message(&got)
    );
    assert!(
        got.contains("feature/rtk"),
        "{}",
        truncate_for_message(&got)
    );
}

// go: internal/tokensaver/command_scoped_filter_test.go::TestCommandIsResolvedFromEveryToolCallShape
#[test]
fn command_is_resolved_from_every_tool_call_shape() {
    let cases = [
        (
            json!({"role":"assistant","tool_calls":[{"id":"call_1","function":{"name":"bash","arguments":"{\"command\":\"git status\"}"}}]}),
            "git status",
        ),
        (
            json!({"type":"function_call","call_id":"call_2","name":"bash","arguments":"{\"command\":\"git diff\"}"}),
            "git diff",
        ),
        (
            json!({"role":"assistant","content":[{"type":"tool_use","id":"call_3","name":"bash","input":{"command":"git log"}}]}),
            "git log",
        ),
        (
            json!({"role":"assistant","tool_calls":[{"id":"call_4","function":{"name":"bash","arguments":"{\"cmd\":\"git status\"}"}}]}),
            "git status",
        ),
    ];
    for (item, want) in cases {
        let (mut names, mut cmds) = (HashMap::new(), HashMap::new());
        crate::index_calls(&item, &mut names, &mut cmds);
        assert_eq!(
            cmds.values().next().map(String::as_str),
            Some(want),
            "{item}"
        );
    }
}

// go: internal/tokensaver/command_scoped_filter_test.go::TestCommandlessToolCallResolvesNoCommand
#[test]
fn commandless_tool_call_resolves_no_command() {
    let item = json!({"role":"assistant","tool_calls":[{"id":"call_1","function":{"name":"read","arguments":"{\"path\":\"/tmp/x\"}"}}]});
    let (mut names, mut cmds) = (HashMap::new(), HashMap::new());
    crate::index_calls(&item, &mut names, &mut cmds);
    assert!(cmds.is_empty(), "{cmds:?}");
}

fn big_diff() -> String {
    let mut diff = String::from(
        "diff --git a/big.go b/big.go\n--- a/big.go\n+++ b/big.go\n@@ -1,60 +1,60 @@\n",
    );
    diff.push_str(
        &"-old line content here number 1234567890\n+new line content here number 1234567890\n"
            .repeat(60),
    );
    diff
}

// go: internal/tokensaver/command_scoped_filter_test.go::TestAnchoredPatternsMatchAfterALeadingBanner
#[test]
fn anchored_patterns_match_after_a_leading_banner() {
    let cfg = RTKConfig::default();
    let body = big_diff();
    for text in [
        body.clone(),
        format!("Here is the diff:\n{body}"),
        format!("\n{body}"),
    ] {
        let f = crate::match_filter(&text, "", &cfg).expect("no filter matched");
        assert_eq!(f.id, "git-diff");
    }
}

// go: internal/tokensaver/command_scoped_filter_test.go::TestGitGlobalOptionsDoNotHideTheSubcommand
#[test]
fn git_global_options_do_not_hide_the_subcommand() {
    for (input, want) in [
        ("git -C /repo diff", "git diff"),
        ("git -C /repo -c a=b diff", "git diff"),
        ("git --no-pager log", "git log"),
        ("git --git-dir=/x status", "git status"),
        ("git diff", "git diff"),
        ("ls -la", "ls -la"),
    ] {
        assert_eq!(crate::norm_cmd(input), want, "{input}");
    }
    let f = crate::match_filter(&big_diff(), "git -C /repo diff", &RTKConfig::default())
        .expect("a wrapped git diff matched no filter");
    assert_eq!(f.id, "git-diff");
}
