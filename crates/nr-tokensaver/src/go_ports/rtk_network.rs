use super::fixtures::PING_UNREACHABLE;
use super::*;

fn build_ping(echoes: usize) -> String {
    let mut b = String::from("PING example.com (93.184.216.34): 56 data bytes\n");
    b.push_str(&"64 bytes from 93.184.216.34: icmp_seq=1 ttl=56 time=11.2 ms\n".repeat(echoes));
    b.push_str("\n--- example.com ping statistics ---\n3 packets transmitted, 3 packets received, 0.0% packet loss\nround-trip min/avg/max/mdev = 11.108/11.208/11.292/0.090 ms\n");
    b
}

// go: internal/tokensaver/rtk_network_test.go::TestPingFilter_MatchesCommand
#[test]
fn ping_filter_matches_command() {
    let f = crate::match_filter(
        &build_ping(200),
        "ping -c 3 example.com",
        &RTKConfig::default(),
    )
    .expect("the ping filter");
    assert_eq!(f.id, "ping");
    assert_eq!(f.category, "docker", "cloud normalizes to docker");
}

// go: internal/tokensaver/rtk_network_test.go::TestPingFilter_ContentMatchWithoutCommand
#[test]
fn ping_filter_content_match_without_command() {
    let cfg = RTKConfig::default();
    assert_eq!(
        crate::match_filter(&build_ping(200), "", &cfg).map(|f| f.id.as_str()),
        Some("ping")
    );
    let prose = crate::match_filter(
        "the user asked me to run a ping and it said 100% packet loss",
        "",
        &cfg,
    );
    assert!(
        prose.is_none_or(|f| f.id != "ping"),
        "prose must not be claimed by the ping filter"
    );
}

// go: internal/tokensaver/rtk_network_test.go::TestPingFilter_FoldsEchoesKeepsStatistics
#[test]
fn ping_filter_folds_echoes_keeps_statistics() {
    let cfg = RTKConfig::default();
    let input = build_ping(200);
    let f =
        crate::match_filter(&input, "ping -c 3 example.com", &cfg).expect("no ping filter matched");
    let (max_lines, _) = crate::pipeline::resolve_limits(&cfg);
    let (out, techniques) = crate::apply_filter(f, input.trim(), max_lines);
    assert_ne!(
        out,
        input.trim(),
        "the filter did not change a 200-echo ping run"
    );
    assert_eq!(techniques.first().map(String::as_str), Some("ping"));
    for keep in [
        "PING example.com (93.184.216.34): 56 data bytes",
        "--- example.com ping statistics ---",
        "3 packets transmitted, 3 packets received, 0.0% packet loss",
        "round-trip min/avg/max/mdev = 11.108/11.208/11.292/0.090 ms",
    ] {
        assert!(out.contains(keep), "fold dropped {keep:?}");
    }
    assert!(
        out.matches("icmp_seq=").count() <= 20,
        "echoes were not folded"
    );
}

// go: internal/tokensaver/rtk_network_test.go::TestPingFilter_KeepsFailure
#[test]
fn ping_filter_keeps_failure() {
    let cfg = RTKConfig::default();
    let f = crate::match_filter(PING_UNREACHABLE, "ping -c 1 nosuchhost.invalid", &cfg)
        .expect("no ping filter matched");
    let (max_lines, _) = crate::pipeline::resolve_limits(&cfg);
    let (out, _) = crate::apply_filter(f, PING_UNREACHABLE.trim(), max_lines);
    for keep in ["100% packet loss", "ping statistics"] {
        assert!(
            out.contains(keep),
            "failure detail {keep:?} was dropped:\n{out}"
        );
    }
}
