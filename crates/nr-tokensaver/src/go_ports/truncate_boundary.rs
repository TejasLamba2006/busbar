use super::legacy_shapes::smart_truncate;
use super::*;
use crate::read_numbered::compress_read_numbered;

fn line_counted(n: usize) -> String {
    (1..=n)
        .map(|i| format!("line {i} of the payload"))
        .collect::<Vec<_>>()
        .join("\n")
}
fn numbered_dump(lines: usize) -> String {
    (1..=lines)
        .map(|i| format!("{i:3}|content line {i} with some text"))
        .collect::<Vec<_>>()
        .join("\n")
}

// go: internal/tokensaver/truncate_boundary_test.go::TestSmartTruncateBoundaryMatchesUpstream
#[test]
fn smart_truncate_boundary_matches_upstream() {
    for (lines, truncated) in [(249, false), (250, true), (251, true)] {
        let input = line_counted(lines);
        assert_eq!(input.split('\n').count(), lines);
        let out = smart_truncate(&input);
        if !truncated {
            assert_eq!(out, input);
            continue;
        }
        assert_ne!(out, input);
        let got: Vec<&str> = out.split('\n').collect();
        assert_eq!(got.len(), 181);
        assert_eq!(got[120], format!("... ({} lines truncated)", lines - 180));
    }
}

// go: internal/tokensaver/truncate_boundary_test.go::TestCompressReadNumberedBoundaryMatchesUpstream
#[test]
fn compress_read_numbered_boundary_matches_upstream() {
    for (lines, truncated) in [(249, false), (250, true), (251, true)] {
        let input = numbered_dump(lines);
        let out = compress_read_numbered(&input);
        if !truncated {
            assert_eq!(out, input);
            continue;
        }
        assert_ne!(out, input);
        let got: Vec<&str> = out.split('\n').collect();
        assert_eq!(got.len(), 181);
        assert_eq!(
            got[120],
            format!("... +{} lines truncated (file continues)", lines - 180)
        );
    }
}

// go: internal/tokensaver/truncate_boundary_test.go::TestProtectedReadResultNeverTruncatedRegardlessOfLines
#[test]
fn protected_read_result_never_truncated_regardless_of_lines() {
    for lines in [249, 250, 500] {
        let content = numbered_dump(lines);
        let mut body = json!({"messages":[
            {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"read","arguments":"{\"path\":\"/tmp/example.txt\"}"}}]},
            {"role":"tool","tool_call_id":"call_1","content":content}
        ]});
        assert!(
            !apply(&mut body, &RTKConfig::default()).changed,
            "{lines} lines"
        );
        assert_eq!(tool_content(&body), content);
    }
}
