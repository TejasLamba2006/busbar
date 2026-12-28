use super::{PidClaim, at_least_python_310, log_tail, parse_proxy_claim};

#[test]
fn proxy_claim_parses_pid_and_image_and_tolerates_bare_pid() {
    assert_eq!(
        parse_proxy_claim("20130 /home/me/my tools/headroom\n"),
        PidClaim {
            pid: 20130,
            exe: "/home/me/my tools/headroom".into()
        }
    );
    assert_eq!(
        parse_proxy_claim("77"),
        PidClaim {
            pid: 77,
            exe: String::new()
        }
    );
    assert_eq!(parse_proxy_claim("nope /x"), PidClaim::default());
    assert_eq!(parse_proxy_claim("  "), PidClaim::default());
}

#[test]
fn unverifiable_or_foreign_claims_do_not_own_a_process() {
    let own = std::process::id();
    assert!(
        !PidClaim {
            pid: own,
            exe: String::new()
        }
        .owner()
    );
    assert!(
        !PidClaim {
            pid: own,
            exe: "/definitely/not/this".into()
        }
        .owner()
    );
    if let Ok(exe) = std::env::current_exe() {
        assert!(
            PidClaim {
                pid: own,
                exe: exe.to_string_lossy().into_owned()
            }
            .owner()
        );
    }
}

#[test]
fn python_version_gate_and_log_tail() {
    assert!(at_least_python_310("Python 3.12.1"));
    assert!(at_least_python_310("Python 3.10.0"));
    assert!(!at_least_python_310("Python 3.9.18"));
    assert!(!at_least_python_310("Python 2.7.18"));
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("x.log");
    std::fs::write(&log, "a\n\nb\nc\nd\n").unwrap();
    assert_eq!(log_tail(&log, 2), "c\nd");
}
