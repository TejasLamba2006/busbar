use std::{
    io::{Read, Write},
    net::TcpListener,
    time::Duration,
};

use busbar_core::config::Config;
use busbar_server::{
    bench,
    cli::{guide_misplaced_root_flag, parse_go_duration},
    cmd::{self, BenchArgs, bench_run},
    daemon::{Paths, StartError, StartResult},
    menu,
};

fn paths() -> (tempfile::TempDir, Paths) {
    let dir = tempfile::tempdir().expect("dir");
    let paths = Paths::new(dir.path());
    (dir, paths)
}

// go: cmd/9router-go/daemon_cmd_test.go::TestStartDetached_AlreadyRunningVariants
#[test]
fn go_start_detached_already_running_variants() {
    let (_d, paths) = paths();
    let url = health_server(r#"{"stall":{},"status":"ok"}"#);
    let url = url.as_str();
    type StartErrorVariant<'a> = (&'static str, Box<dyn Fn() -> StartError + 'a>);
    let variants: [StartErrorVariant; 2] = [
        (
            "bare sentinel",
            Box::new(|| StartError::AlreadyRunning {
                pid: 7,
                url: url.into(),
            }),
        ),
        (
            "wrapped sentinel with port owner",
            Box::new(|| StartError::PortHeld {
                url: url.into(),
                who: "some other process".into(),
            }),
        ),
    ];
    for (name, make) in variants {
        let mut out = Vec::new();
        let start = |_: &Paths, _: &str, _: &[String]| Err(make());
        cmd::start_detached(&mut out, &paths, url, &[], &start).unwrap_or_else(|e| {
            panic!("{name}: the friendly message must swallow the already-running case: {e}")
        });
        assert!(
            String::from_utf8_lossy(&out).contains("already running"),
            "{name}"
        );
    }
}

fn health_server(body: &'static str) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = std::io::Read::read(&mut stream, &mut [0; 1024]);
            let reply = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            let _ = std::io::Write::write_all(&mut stream, reply.as_bytes());
        }
    });
    url
}

#[test]
fn start_does_not_take_another_program_on_the_port_for_busbar() {
    let (_d, paths) = paths();
    let url = health_server(r#"{"status":"ok"}"#);
    let start = |_: &Paths, _: &str, _: &[String]| {
        Err(StartError::PortHeld { url: url.clone(), who: "started outside this binary".into() })
    };
    let error = cmd::start_detached(&mut Vec::new(), &paths, &url, &[], &start).expect_err("not Busbar");
    assert!(error.to_string().contains("already in use"), "{error}");
}

// go: cmd/9router-go/daemon_cmd_test.go::TestStartDetached_OtherErrorsPropagate
#[test]
fn go_start_detached_other_errors_propagate() {
    let (_d, paths) = paths();
    let start = |_: &Paths, _: &str, _: &[String]| -> Result<StartResult, StartError> {
        Err(StartError::Other(anyhow::anyhow!("locate binary: gone")))
    };
    let err = cmd::start_detached(
        &mut Vec::new(),
        &paths,
        "http://127.0.0.1:20130",
        &[],
        &start,
    )
    .expect_err("start failure must propagate");
    assert!(err.to_string().contains("locate binary: gone"));
    assert!(!err.to_string().contains("already running"));
}

fn status_server(status: u16) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            );
        }
    });
    format!("http://{addr}")
}

fn bench_args(target: &str, concurrency: i64, requests: i64) -> BenchArgs {
    BenchArgs {
        target: Some(target.to_owned()),
        path: "/api/health".into(),
        method: None,
        body: None,
        api_key: None,
        concurrency,
        requests,
        timeout: Duration::from_secs(2),
    }
}

// go: cmd/9router-go/bench_cmd_test.go::TestBenchRunAgainstLocalServer
#[tokio::test]
async fn go_bench_run_against_local_server() {
    let url = status_server(200);
    let mut out = Vec::new();
    bench_run(&mut out, &Config::default(), bench_args(&url, 2, 6))
        .await
        .expect("bench");
    let out = String::from_utf8(out).expect("utf8");
    assert!(out.contains("6 total, 6 ok, 0 failed"), "{out}");
}

// go: cmd/9router-go/bench_cmd_test.go::TestBenchRunFailureIsAnError
#[tokio::test]
async fn go_bench_run_failure_is_an_error() {
    let url = status_server(418);
    let err = bench_run(&mut Vec::new(), &Config::default(), bench_args(&url, 1, 2))
        .await
        .expect_err("a failing run must be an error");
    assert!(err.to_string().contains("failed"), "{err}");
}

// go: cmd/9router-go/bench_cmd_test.go::TestBenchRunRejectsZeroWorkers
#[tokio::test]
async fn go_bench_run_rejects_zero_workers() {
    let err = bench_run(
        &mut Vec::new(),
        &Config::default(),
        bench_args("http://127.0.0.1:1/x", 0, 0),
    )
    .await
    .expect_err("guard error");
    assert!(err.to_string().contains("must be > 0"), "{err}");
}

// go: cmd/9router-go/bench_cmd_test.go::TestBenchCommandExposesFlags
#[test]
fn go_bench_command_exposes_flags() {
    use clap::CommandFactory;
    let cli = busbar_server::cli::Cli::command();
    let bench = cli.find_subcommand("bench").expect("bench subcommand");
    let names: Vec<&str> = bench.get_arguments().map(|a| a.get_id().as_str()).collect();
    for want in [
        "target",
        "concurrency",
        "requests",
        "api_key",
        "timeout",
        "path",
        "method",
        "body",
    ] {
        assert!(
            names.contains(&want),
            "bench command missing flag {want:?}: {names:?}"
        );
    }
}

// go: internal/bench/bench_test.go::TestRunCountsRequestsAndPercentiles
#[tokio::test]
async fn go_bench_run_counts_requests_and_percentiles() {
    let url = status_server(200);
    let res = bench::run(&bench::Config {
        url,
        concurrency: 8,
        requests: 40,
        timeout: Duration::from_secs(2),
        ..Default::default()
    })
    .await
    .expect("run");
    assert_eq!((res.total, res.success, res.failed), (40, 40, 0));
    assert_eq!(res.statuses.get(&200), Some(&40));
    assert!(res.rps > 0.0);
    assert!(!res.min.is_zero() && !res.p50.is_zero() && res.max >= res.p50);
    assert!(bench::report(&res).contains("40 total, 40 ok"));
}

// go: internal/bench/bench_test.go::TestRunCountsFailuresByStatusAndTransport
#[tokio::test]
async fn go_bench_run_counts_failures_by_status_and_transport() {
    let url = status_server(500);
    let res = bench::run(&bench::Config {
        url,
        concurrency: 4,
        requests: 12,
        ..Default::default()
    })
    .await
    .expect("run");
    assert_eq!((res.total, res.success, res.failed), (12, 0, 12));
    assert_eq!(res.statuses.get(&500), Some(&12));
    assert!(
        res.p50.is_zero(),
        "failed responses must not enter percentiles"
    );
    let res = bench::run(&bench::Config {
        url: "http://127.0.0.1:1/unreachable".into(),
        requests: 3,
        ..Default::default()
    })
    .await
    .expect("unreachable run");
    assert_eq!((res.failed, res.statuses.get(&0)), (3, Some(&3)));
}

// go: internal/bench/bench_test.go::TestRunRejectsEmptyTarget
#[tokio::test]
async fn go_bench_run_rejects_empty_target() {
    assert!(
        bench::run(&bench::Config {
            requests: 1,
            ..Default::default()
        })
        .await
        .is_err()
    );
}

// go: internal/bench/bench_test.go::TestOneSendsMethodBodyAndHeaders
#[tokio::test]
async fn go_bench_one_sends_method_body_and_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    let seen = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = vec![0u8; 4096];
        let mut raw = Vec::new();
        loop {
            let n = stream.read(&mut buf).expect("read");
            raw.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&raw).into_owned();
            if text.contains("\r\n\r\n") && text.ends_with("{\"ping\":true}") {
                break;
            }
        }
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        String::from_utf8_lossy(&raw).into_owned()
    });
    bench::run(&bench::Config {
        url,
        method: "POST".into(),
        body: Some(br#"{"ping":true}"#.to_vec()),
        headers: vec![("Authorization".into(), "Bearer test".into())],
        requests: 1,
        ..Default::default()
    })
    .await
    .expect("run");
    let raw = seen.join().expect("server thread");
    assert!(raw.starts_with("POST "), "{raw}");
    assert!(
        raw.to_lowercase().contains("authorization: bearer test"),
        "{raw}"
    );
    assert!(raw.ends_with(r#"{"ping":true}"#), "{raw}");
}

// go: cmd/9router-go/cli_usage_guidance_test.go::TestGuideMisplacedRootFlag
#[test]
fn go_guide_misplaced_root_flag() {
    let cases = [
        (true, "flag provided but not defined: -rtk", true),
        (true, "flag provided but not defined: -background", true),
        (true, "flag provided but not defined: -rtkk", false),
        (true, "flag provided but not defined: -lins", false),
        (false, "flag provided but not defined: -rtk", false),
        (true, "flag needs an argument: -lines", false),
    ];
    for (is_sub, text, rewritten) in cases {
        let got = guide_misplaced_root_flag(text, is_sub);
        if !rewritten {
            assert_eq!(got, text);
            continue;
        }
        assert_ne!(got, text);
        assert!(got.contains("before the sub-command"), "{got}");
        assert!(got.contains("busbar --"), "{got}");
    }
}

// go: cmd/9router-go/cli_usage_guidance_test.go::TestInstallUsageGuidanceCoversSubcommands
#[tokio::test]
async fn go_install_usage_guidance_covers_subcommands() {
    // Every sub-command and nested sub-command routes a misplaced root flag to the guidance.
    use clap::CommandFactory;
    let root = busbar_server::cli::Cli::command();
    for sub in root.get_subcommands() {
        let mut args = vec!["busbar".to_owned(), sub.get_name().to_owned()];
        if let Some(nested) = sub.get_subcommands().next() {
            args.push(nested.get_name().to_owned());
        }
        args.push("--rtk=false".into());
        if sub.get_name() == "connect" || sub.get_name() == "help" {
            continue;
        }
        let err = busbar_server::cli::execute(args, &mut Vec::new())
            .await
            .expect_err("misplaced flag");
        assert!(
            err.to_string().contains("before the sub-command"),
            "{}: {err}",
            sub.get_name()
        );
    }
}

// go: cmd/9router-go/cli_usage_guidance_test.go::TestServeSubcommand
#[tokio::test]
async fn go_serve_subcommand() {
    use clap::CommandFactory;
    assert!(
        busbar_server::cli::Cli::command()
            .find_subcommand("serve")
            .is_some(),
        "missing serve subcommand"
    );
    let err = busbar_server::cli::execute(
        vec!["busbar".into(), "serve".into(), "--rtk=false".into()],
        &mut Vec::new(),
    )
    .await
    .expect_err("misplaced flag");
    assert!(err.to_string().contains("before the sub-command"), "{err}");
}

// go: cmd/9router-go/menu_test.go::TestParseChoice
#[test]
fn go_parse_choice() {
    for (input, want) in [
        ("", "1"),
        ("\n", "1"),
        ("1\n", "1"),
        ("3", "3"),
        ("6\n", "6"),
        (" 5 \n", "5"),
        ("0\n", "0"),
        ("q\n", "0"),
        ("bogus\n", "0"),
    ] {
        assert_eq!(menu::parse_choice(input), want, "{input:?}");
    }
}

// go: cmd/9router-go/menu_test.go::TestReadChoiceEOFIsNotABlankLine
#[test]
fn go_read_choice_eof_is_not_a_blank_line() {
    assert_eq!(menu::read_choice(&mut std::io::Cursor::new("")), None);
    assert_eq!(
        menu::read_choice(&mut std::io::Cursor::new("\n")),
        Some("\n".into())
    );
    assert_eq!(
        menu::read_choice(&mut std::io::Cursor::new("3")),
        Some("3".into())
    );
}

/// A temp install dir holding stub `self` and `tray` binaries, and seams around it.
fn tray_fixture(
    daemon_running: Option<u32>,
    start_result: fn() -> Result<StartResult, StartError>,
    log: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
) -> (tempfile::TempDir, menu::TraySeams, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("dir");
    let name = cmd::binary_name();
    let self_path = dir.path().join(name);
    let tray = dir.path().join(menu::tray_binary_name());
    std::fs::write(&self_path, "self").expect("self");
    std::fs::write(&tray, "tray").expect("tray");
    let (l1, l2) = (log.clone(), log);
    let sp = self_path.clone();
    let seams = menu::TraySeams {
        self_executable: Box::new(move || Ok(sp.clone())),
        daemon_running: Box::new(move || daemon_running),
        daemon_start: Box::new(move |_, _| {
            l1.borrow_mut().push("daemon".into());
            start_result()
        }),
        spawn_tray: Box::new(move |exe, _| {
            l2.borrow_mut().push(format!("tray:{}", exe.display()));
            Ok(())
        }),
    };
    (dir, seams, tray)
}

fn ok_start() -> Result<StartResult, StartError> {
    Ok(StartResult {
        pid: 42,
        url: String::new(),
        existing: false,
    })
}

// go: cmd/9router-go/menu_test.go::TestStartTray_StartsDaemonWhenStopped
#[test]
fn go_start_tray_starts_daemon_when_stopped() {
    let log = Default::default();
    let (_d, seams, tray) = tray_fixture(None, ok_start, std::rc::Rc::clone(&log));
    let (_dd, paths) = paths();
    menu::start_tray(&mut Vec::new(), &seams, &paths, &Config::default(), &[]).expect("start_tray");
    assert_eq!(
        *log.borrow(),
        ["daemon".to_owned(), format!("tray:{}", tray.display())]
    );
}

// go: cmd/9router-go/menu_test.go::TestStartTray_SkipsDaemonStartWhenAlreadyRunning
#[test]
fn go_start_tray_skips_daemon_start_when_already_running() {
    let log = Default::default();
    let (_d, seams, _tray) = tray_fixture(Some(1234), ok_start, std::rc::Rc::clone(&log));
    let (_dd, paths) = paths();
    menu::start_tray(&mut Vec::new(), &seams, &paths, &Config::default(), &[]).expect("start_tray");
    let calls = log.borrow();
    assert!(
        !calls.contains(&"daemon".to_owned()),
        "daemon start must be skipped: {calls:?}"
    );
    assert!(
        calls.iter().any(|c| c.starts_with("tray:")),
        "tray must spawn: {calls:?}"
    );
}

// go: cmd/9router-go/menu_test.go::TestStartTray_ToleratesErrAlreadyRunningAndPropagatesRealError
#[test]
fn go_start_tray_tolerates_already_running_and_propagates_real_error() {
    let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let (_d, seams, _tray) = tray_fixture(
        None,
        || {
            Err(StartError::AlreadyRunning {
                pid: 1,
                url: String::new(),
            })
        },
        std::rc::Rc::clone(&log),
    );
    let (_dd, paths) = paths();
    menu::start_tray(&mut Vec::new(), &seams, &paths, &Config::default(), &[]).expect("tolerated");
    assert!(
        log.borrow().iter().any(|c| c.starts_with("tray:")),
        "tray must spawn on already-running"
    );

    let log = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let (_d, seams, _tray) = tray_fixture(
        None,
        || Err(StartError::Other(anyhow::anyhow!("port busy"))),
        std::rc::Rc::clone(&log),
    );
    let err = menu::start_tray(&mut Vec::new(), &seams, &paths, &Config::default(), &[])
        .expect_err("real error");
    assert!(err.to_string().contains("port busy"));
    assert!(
        !log.borrow().iter().any(|c| c.starts_with("tray:")),
        "tray must not spawn when the daemon fails"
    );
}

#[test]
fn duration_flag_parses_go_syntax() {
    assert_eq!(parse_go_duration("10s"), Ok(Duration::from_secs(10)));
    assert_eq!(parse_go_duration("1m30s"), Ok(Duration::from_secs(90)));
    assert_eq!(parse_go_duration("500ms"), Ok(Duration::from_millis(500)));
    assert!(parse_go_duration("ten").is_err());
}
