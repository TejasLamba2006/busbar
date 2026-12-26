use super::*;

const INFO: &str = "2026-12-17T09:12:01.234Z INFO http GET /api/v1/items 200 3ms\n";

// go: internal/tokensaver/kubectl_logs_filter_test.go::TestKubectlLogsFilterKeepsErrorWindow
#[test]
fn keeps_error_window() {
    // INFO runs of 40,20,20,20,20 with an ERROR, a PANIC, a WARN injected after the first three runs.
    let injected = [
        "2026-12-17T09:12:44.001Z ERROR db query failed: context deadline exceeded\n",
        "2026-12-17T09:12:50.100Z PANIC runtime: goroutine stack exhausted\n",
        "2026-12-17T09:12:55.900Z WARN connection pool exhausted\n",
        "2026-12-17T09:13:02.900Z INFO http GET /api/v1/health 200 1ms\n",
    ];
    let mut input = String::new();
    for (i, run) in [40, 20, 20, 20, 20].into_iter().enumerate() {
        input.push_str(&INFO.repeat(run));
        input.push_str(injected[i.min(3)]);
    }
    let input = input.trim_end_matches('\n');
    let got = with_command(input, "kubectl logs api-pod --tail=5000");
    for want in [
        "2026-12-17T09:12:44.001Z ERROR db query failed: context deadline exceeded",
        "2026-12-17T09:12:50.100Z PANIC runtime: goroutine stack exhausted",
        "2026-12-17T09:12:55.900Z WARN connection pool exhausted",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    assert!(!got.contains("GET /api/v1/items"), "{got}");
    assert!(body_line_count(&got) < body_line_count(input));
}

// go: internal/tokensaver/kubectl_logs_filter_test.go::TestKubectlLogsFilterCollapsesIdenticalRuns
#[test]
fn collapses_identical_runs() {
    let mut b = String::new();
    for i in 0..120 {
        if i == 60 {
            b.push_str(
                "2026-12-17T09:12:40.500Z ERROR db query failed: context deadline exceeded\n",
            );
        } else if i == 61 {
            b.push_str(&"ERROR health probe failed: connection refused\n".repeat(4));
        } else {
            b.push_str(&format!(
                "2026-12-17T09:12:{:02}.234Z INFO http GET /api/v1/items 200 3ms\n",
                i % 60
            ));
        }
    }
    let input = b.trim_end_matches('\n');
    let got = with_command(input, "kubectl logs api-pod --tail=5000");
    assert!(
        got.contains("ERROR health probe failed: connection refused\n... (repeated 3 times)"),
        "{got}"
    );
    assert!(body_line_count(&got) < body_line_count(input));
}

// go: internal/tokensaver/kubectl_logs_filter_test.go::TestKubectlLogsFilterLeavesShortStreamsUntouched
#[test]
fn leaves_short_streams_untouched() {
    let input =
        "2026-05-28T10:00:00 INFO request handled\n2026-05-28T10:00:01 INFO request handled";
    assert_eq!(with_command(input, "kubectl logs api-pod"), input);
}

// go: internal/tokensaver/kubectl_logs_filter_test.go::TestKubectlLogsFilterDoesNotChangeKubectlFilter
#[test]
fn does_not_change_kubectl_filter() {
    let input = "NAME       READY   STATUS             RESTARTS   AGE\napi-7d8    1/1     Running            0          2h\nweb-2c4    0/1     CrashLoopBackOff   5          12m\ndb-9f1     1/1     Running            0          2h";
    let got = with_command(input, "kubectl get pods");
    for want in [
        "NAME       READY   STATUS",
        "web-2c4    0/1     CrashLoopBackOff   5          12m",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
}

// go: internal/tokensaver/kubectl_logs_filter_test.go::TestKubectlLogsFilterCompressMessagesIntegration
#[test]
fn compress_messages_integration() {
    let mut b = String::new();
    for i in 0..120 {
        if i == 60 {
            b.push_str(
                "2026-12-17T09:12:44.001Z ERROR db query failed: context deadline exceeded\n",
            );
        } else {
            b.push_str(&format!(
                "2026-12-17T09:12:{:02}.234Z INFO http GET /api/v1/items 200 3ms\n",
                i % 60
            ));
        }
    }
    let got = with_command(b.trim_end_matches('\n'), "kubectl logs api-pod --tail=5000");
    assert!(
        got.contains("ERROR db query failed") && !got.contains("GET /api/v1/items"),
        "{got}"
    );
}
