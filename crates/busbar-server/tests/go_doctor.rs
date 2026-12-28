use std::{
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
};

use busbar_core::config::Config;
use busbar_server::{
    daemon::Paths,
    doctor::{self, DoctorCheck, Probes},
};

fn probes(pid: Option<u32>, busy: Option<&str>, healthy: bool) -> Probes {
    let busy = busy.map(str::to_owned);
    Probes {
        running_pid: Box::new(move || pid),
        port_status: Box::new(move |_| busy.clone()),
        healthy_at: Box::new(move |_| healthy),
        is_windows: false,
        log_path: PathBuf::from("/nonexistent/gateway.log"),
        bind_failure_logged: Box::new(|| false),
    }
}

/// A loopback HTTP server that answers every request with `status` for `/health`
/// only when `health_only` holds, else with 404.
fn http_server(health_status: u16, other_status: u16) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 1024];
            let n = stream.read(&mut buf).unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]);
            let status = if request.starts_with("GET /health ") {
                health_status
            } else {
                other_status
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
    });
    format!("http://{addr}")
}

fn real_probes() -> (tempfile::TempDir, Probes) {
    let dir = tempfile::tempdir().expect("data dir");
    let p = Probes::real(&Paths::new(dir.path()));
    (dir, p)
}

// go: cmd/9router-go/doctor_cmd_test.go::TestDoctorCheckFormat
#[test]
fn go_doctor_check_format() {
    let ok = DoctorCheck {
        name: "port",
        ok: true,
        detail: "free".into(),
        fix: String::new(),
    };
    let got = ok.format();
    assert!(!got.contains("FAIL") && !got.contains("fix:"), "{got}");
    let bad = DoctorCheck {
        name: "port",
        ok: false,
        detail: "held".into(),
        fix: "kill <pid>".into(),
    };
    let got = bad.format();
    assert!(
        got.contains("FAIL") && got.contains("fix: kill <pid>"),
        "{got}"
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestPortReleaseHintNamesPlatformTool
#[test]
fn go_port_release_hint_names_platform_tool() {
    let windows = doctor::port_release_hint("http://127.0.0.1:20130", true);
    for want in ["netstat -ano", "taskkill /PID", "20130"] {
        assert!(windows.contains(want), "{windows}");
    }
    assert!(!windows.contains("lsof"));
    let unix = doctor::port_release_hint("http://127.0.0.1:20130", false);
    for want in ["lsof -i :20130", "kill <pid>"] {
        assert!(unix.contains(want), "{unix}");
    }
    assert!(!unix.contains("taskkill"));
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckDataDirReportsWritability
#[test]
fn go_check_data_dir_reports_writability() {
    let missing = tempfile::tempdir().expect("dir").path().join("absent");
    let got = doctor::check_data_dir(&missing);
    assert!(!got.ok, "missing data dir reported OK: {}", got.detail);
    assert!(!got.fix.is_empty(), "failure carried no fix");

    let dir = tempfile::tempdir().expect("dir");
    let got = doctor::check_data_dir(dir.path());
    assert!(got.ok, "{} ({})", got.detail, got.fix);
    assert_eq!(
        std::fs::read_dir(dir.path()).expect("readdir").count(),
        0,
        "write probe left behind"
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckDatabase
#[test]
fn go_check_database() {
    let dir = tempfile::tempdir().expect("dir");
    let missing = dir.path().join("data.sqlite");
    assert!(
        !doctor::check_database(&missing.to_string_lossy()).ok,
        "missing database reported OK"
    );

    let present = dir.path().join("present.sqlite");
    std::fs::write(&present, "x").expect("write");
    let got = doctor::check_database(&present.to_string_lossy());
    assert!(got.ok, "{}", got.detail);

    // Go reports a DSN as fine; this build has no PostgreSQL engine and refuses to start on one.
    let got = doctor::check_database("postgres://user:pass@localhost/db");
    assert!(!got.ok && got.detail.contains("postgres"), "{}", got.detail);
    assert!(!got.detail.contains("pass@"), "{}", got.detail);
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckPortFreeDoesNotClaimForeignListener
#[test]
fn go_check_port_free_does_not_claim_foreign_listener() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    // A bare listener answers no /health: held by something that is not the gateway.
    let (_d, p) = real_probes();
    let got = doctor::check_port(&p, &url);
    assert!(!got.ok, "foreign listener reported OK: {}", got.detail);
    assert!(
        !got.fix.is_empty(),
        "foreign listener failure carried no fix"
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckPortFreePasses
#[test]
fn go_check_port_free_passes() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    drop(listener);
    let (_d, p) = real_probes();
    let got = doctor::check_port(&p, &url);
    assert!(
        got.ok,
        "closed port reported failure: {} ({})",
        got.detail, got.fix
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckPortReportsNonHealthAnswerAsForeign
#[test]
fn go_check_port_reports_non_health_answer_as_foreign() {
    let url = http_server(404, 404);
    let (_d, p) = real_probes();
    let got = doctor::check_port(&p, &url);
    assert!(!got.ok, "{}", got.detail);
    assert!(
        got.detail.contains("held by another process"),
        "{}",
        got.detail
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckPortReportsGatewayAsHealthy
#[test]
fn go_check_port_reports_gateway_as_healthy() {
    let url = http_server(200, 404);
    let (_d, p) = real_probes();
    let got = doctor::check_port(&p, &url);
    assert!(got.ok, "{} ({})", got.detail, got.fix);
    assert!(
        got.detail.contains("served by the gateway"),
        "{}",
        got.detail
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckPortNamesAWedgedGatewayAsOurs
#[test]
fn go_check_port_names_a_wedged_gateway_as_ours() {
    let p = probes(Some(4242), Some("pid 4242 owns it"), false);
    let got = doctor::check_port(&p, "http://127.0.0.1:20130");
    assert!(!got.ok);
    assert!(got.detail.contains("wedged"), "{}", got.detail);
    assert!(got.fix.contains("busbar restart"), "{}", got.fix);
    // Never advise killing our own daemon.
    assert!(
        !got.fix.contains("taskkill") && !got.fix.contains("lsof"),
        "{}",
        got.fix
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckPortStillNamesAForeignListenerWhenNoClaimExists
#[test]
fn go_check_port_still_names_a_foreign_listener_when_no_claim_exists() {
    let p = probes(None, Some("started outside this binary"), false);
    let got = doctor::check_port(&p, "http://127.0.0.1:20130");
    assert!(!got.ok);
    assert!(got.detail.contains("another process"), "{}", got.detail);
    assert!(
        got.fix.contains("taskkill") || got.fix.contains("lsof"),
        "{}",
        got.fix
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckPortPassesAGatewayThatAnswers
#[test]
fn go_check_port_passes_a_gateway_that_answers() {
    let p = probes(Some(4242), Some("pid 4242 owns it"), true);
    let got = doctor::check_port(&p, "http://127.0.0.1:20130");
    assert!(
        got.ok && got.detail.contains("served by the gateway"),
        "{} ({})",
        got.detail,
        got.fix
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckDaemonFailsForAWedgedGateway
#[test]
fn go_check_daemon_fails_for_a_wedged_gateway() {
    let p = probes(Some(4242), Some("pid 4242 owns it"), false);
    let got = doctor::check_daemon(&p, "http://127.0.0.1:20130");
    assert!(
        !got.ok,
        "a wedged gateway reported as running: {}",
        got.detail
    );
    assert!(got.detail.contains("wedged"), "{}", got.detail);
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckDaemonHonorsHealthyAtProbeForLivePID
#[test]
fn go_check_daemon_honors_healthy_at_probe_for_live_pid() {
    let p = probes(Some(4242), None, true);
    let got = doctor::check_daemon(&p, "http://127.0.0.1:20130");
    assert!(got.ok, "{} ({})", got.detail, got.fix);
    assert!(got.detail.contains("running"), "{}", got.detail);
}

// go: cmd/9router-go/doctor_cmd_test.go::TestDoctorCommandExplicitZeroPortFailsConfigCheck
#[test]
fn go_doctor_command_explicit_zero_port_fails_config_check() {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::create_dir_all(dir.path().join("db")).expect("db dir");
    std::fs::write(dir.path().join("db/data.sqlite"), "ok").expect("db");
    let cfg = Config {
        data_dir: dir.path().to_owned(),
        port: 20130,
        ..Config::default()
    };
    let p = probes(Some(4242), Some("pid 4242 owns it"), true);
    let mut out = Vec::new();
    let result = doctor::run_doctor_with(&mut out, &cfg, &p, Some(0));
    let out = String::from_utf8(out).expect("utf8");
    assert!(
        result.is_err(),
        "expected a non-nil error for explicit --port 0:\n{out}"
    );
    assert!(
        out.contains("[FAIL] config") && out.contains("port 0 is out of range"),
        "{out}"
    );
}

// go: cmd/9router-go/doctor_cmd_test.go::TestCheckDatabaseRejectsDirectoryPath
#[test]
fn go_check_database_rejects_directory_path() {
    let dir = tempfile::tempdir().expect("dir");
    assert!(!doctor::check_database(&dir.path().to_string_lossy()).ok);
}

#[test]
fn a_postgres_dsn_is_refused_instead_of_becoming_a_file_name() {
    let dir = tempfile::tempdir().expect("data dir");
    let error = busbar_server::AppState::open(busbar_server::Config {
        data_dir: dir.path().to_owned(),
        database: Some("postgres://user:secret@db.internal/router".into()),
        ..busbar_server::Config::default()
    })
    .err()
    .expect("a postgres DSN must stop the start")
    .to_string();
    assert!(error.contains("PostgreSQL is not supported"), "{error}");
    assert!(!error.contains("secret"), "{error}");
    assert!(!std::path::Path::new("postgres:").exists());
}
