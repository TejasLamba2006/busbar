use super::*;
use crate::{FilterCounts, compress_messages_with_config, merge_filter_counts};

// go: internal/tokensaver/rtk_category_stats_test.go::TestRTKCategoryCountsAddMerge
#[test]
fn category_counts_add_merge() {
    let mut c = FilterCounts::new();
    for (filter, saved) in [("git", 40), ("git", 20), ("test", 10)] {
        c.entry(filter.into()).or_default().record(saved);
    }
    let git = c["git"];
    assert_eq!(
        (git.count, git.tokens_saved, git.compressed_outputs),
        (2, 60, 2)
    );
    let mut other = FilterCounts::new();
    other.entry("git".into()).or_default().record(5);
    other.entry("build".into()).or_default().record(7);
    merge_filter_counts(&mut c, &other);
    assert_eq!(
        (c["git"].tokens_saved, c["git"].compressed_outputs),
        (65, 3)
    );
    assert_eq!(c["build"].count, 1);
}

// go: internal/tokensaver/rtk_category_stats_test.go::TestCompressMessagesWithConfig_PerFilterStats
#[test]
fn per_filter_stats() {
    let content = format!(
        "  main\n* feature/rtk\n  release\n{}",
        "noise line\n".repeat(200)
    );
    let body = serde_json::to_vec(&json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"git branch\"}"}}]},
        {"role":"tool","tool_call_id":"call_1","content":content}
    ]}))
    .expect("marshal");
    let cfg = RTKConfig::default();
    let mut stats = crate::FilterSavingsById::new();
    let (out, ok) = compress_messages_with_config(&body, &cfg, Some(&mut stats));
    assert!(ok, "expected compression to apply");
    let entry = stats
        .get("git-branch")
        .unwrap_or_else(|| panic!("expected a git-branch filter entry, got {stats:?}"));
    assert_eq!((entry.count, entry.compressed_outputs), (1, 1));
    assert!(entry.tokens_saved > 0);
    let (out2, ok2) = compress_messages_with_config(&body, &cfg, None);
    assert!(ok2, "the sink-less call must still compress");
    assert_eq!(out, out2, "the sink must not change the compressed body");
}
