use super::fixtures::JOURNALCTL_FIXTURE;
use super::*;

// go: internal/tokensaver/journalctl_filter_test.go::TestJournalctlFilterKeepsErrorWindowPayload
#[test]
fn keeps_error_window_payload() {
    let got = tool_result("journalctl -t tokensaver-demo", JOURNALCTL_FIXTURE);
    for want in [
        "Dec 15 07:23:51 Legion5 tokensaver-demo[3316829]: disk usage critical: 91% on /var (threshold 90%)",
        "Dec 15 07:23:51 Legion5 tokensaver-demo[3316830]: payment gateway critical: timeout while charging card",
        "Dec 15 07:24:15 Legion5 tokensaver-demo[3320566]: Out of memory: Killed process 4242 (worker) total-vm:8123401kB",
        "Failed to start llama.cpp router on :18434 (GTX 1650 Ti / Vulkan1).",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    for noise in [
        "Scheduled restart job, restart counter is at",
        "health check ok on node-3",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(JOURNALCTL_FIXTURE));
}

// go: internal/tokensaver/journalctl_filter_test.go::TestJournalctlFilterDropsLifecycleChatter
#[test]
fn drops_lifecycle_chatter() {
    let input = "-- Logs begin at Mon 2026-12-14 09:00:01 +0800, end at Mon 2026-12-15 07:24:15 +0800. --\n\
Dec 15 07:20:01 Legion5 systemd[866]: Started Daily apt upgrade and clean activities.\n\
Dec 15 07:20:02 Legion5 systemd[866]: autoclaw-credits-snapshot.service: Consumed 1min 19s CPU time over 4m 59s wall clock time, 66.1M memory peak.\n\
Dec 15 07:20:05 Legion5 systemd[866]: session-3.scope: Consumed by PID 4242.\n\
Dec 15 07:21:00 Legion5 nginx[900]: 2026/12/15 07:21:00 [error] 900#0: *123 connect() failed (111: Connection refused) while connecting to upstream\n\
Dec 15 07:22:00 Legion5 systemd[866]: Stopped Session 3 of user lwx.\n";
    let got = tool_result("journalctl --no-pager", input);
    assert!(got.contains("nginx[900]: 2026/12/15 07:21:00 [error] 900#0: *123 connect() failed (111: Connection refused) while connecting to upstream"), "{got}");
    for noise in [
        "Started Daily apt upgrade",
        "Consumed 1min 19s CPU time",
        "Stopped Session 3",
        "Logs begin at",
    ] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
}

// go: internal/tokensaver/journalctl_filter_test.go::TestJournalctlFilterNoOpOnUnrelatedContent
#[test]
fn no_op_on_unrelated_content() {
    let input = "Dec 15 07:20:01 host app[1]: started ok\n".to_owned()
        + &(1..=7)
            .map(|i| format!("Dec 15 07:20:0{} host app[1]: handled request {i}\n", i + 1))
            .collect::<String>();
    assert_eq!(tool_result("cat /var/log/app.log", &input), input);
}
