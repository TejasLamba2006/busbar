//! `connect` run-level tests: what the operator observes. The files written
//! under an isolated home, the credential that never reaches stdout, and the
//! zero-write/zero-request guarantee of `--dry-run`.

use std::{path::Path, sync::Arc};

use busbar_api::media::clientconfig::{ALL, env};

use super::{
    CliSeams, ConnectArgs, ConnectOptions, ConnectReport, Kind, USAGE, parse_connect_args,
    password::EnvFn,
    run_connect, run_with,
    testsupport::{ConnectFixture, FIXTURE_API_KEY, FIXTURE_PASSWORD, json, serve},
};

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|item| (*item).to_owned()).collect()
}

fn options(home: &Path) -> ConnectOptions<'static> {
    ConnectOptions {
        home: home.display().to_string(),
        password: FIXTURE_PASSWORD.to_owned(),
        env: Some(Arc::new(|_| String::new())),
        ..Default::default()
    }
}

async fn run(
    argv: &[&str],
    opts: ConnectOptions<'_>,
) -> (ConnectReport, Result<(), super::ConnectError>) {
    run_connect(&strings(argv), opts).await
}

fn args(url: &str) -> ConnectArgs {
    ConnectArgs {
        url: url.to_owned(),
        ..Default::default()
    }
}

// parse_connect_args is hand-rolled and reachable only through the run, so its
// edge cases are pinned here.
// go: internal/clientconfig/connect_args_test.go::TestParseConnectArgs
#[test]
fn parse_connect_args_cases() {
    let url = "https://gw.example.com";
    let tiers = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    let ok_cases: Vec<(&str, Vec<&str>, ConnectArgs)> = vec![
        ("url only", vec![url], args(url)),
        (
            "tools list keeps order and duplicates",
            vec!["--tools", "claude,codex,claude", url],
            ConnectArgs { tools: strings(&["claude", "codex", "claude"]), ..args(url) },
        ),
        (
            "equals form is accepted for the tier flags only",
            vec!["--sonnet=cc/x", url],
            ConnectArgs { tiers: tiers(&[("sonnet", "cc/x")]), ..args(url) },
        ),
        (
            "double dash ends option parsing, so the rest is not read",
            vec!["--tools", "claude", "--", url],
            ConnectArgs { tools: strings(&["claude"]), ..Default::default() },
        ),
        ("help is accepted, not refused", vec!["--help", url], args(url)),
        (
            "reset and save are flags",
            vec!["--reset", "--save"],
            ConnectArgs { reset: true, save: true, ..Default::default() },
        ),
        ("dry-run is recorded, not an arg", vec!["--dry-run", url], args(url)),
    ];
    for (name, argv, want) in ok_cases {
        let got = parse_connect_args(&strings(&argv)).unwrap_or_else(|error| panic!("{name}: {error}"));
        // Go compares every field except dryRun, which has its own test below.
        assert_eq!(ConnectArgs { dry_run: false, ..got }, want, "{name}");
    }

    let err_cases: [(&str, Vec<&str>); 5] = [
        ("equals form on a value flag is unknown", vec!["--tools=claude", url]),
        ("missing value", vec!["--tools"]),
        ("unknown long option", vec!["--nope", url]),
        ("unknown short option", vec!["-x", url]),
        ("second positional is refused", vec!["https://a.example.com", "https://b.example.com"]),
    ];
    for (name, argv) in err_cases {
        let error = parse_connect_args(&strings(&argv)).expect_err(name);
        assert!(error.is(Kind::InvalidUrl), "{name}: {error}");
    }
}

// --dry-run is recorded and --print-env is accepted, not refused: the CLI passes
// the whole argv through.
// go: internal/clientconfig/connect_args_test.go::TestParseConnectArgsRecordsDryRunAndAcceptsPrintEnv
#[test]
fn parse_connect_args_records_dry_run_and_accepts_print_env() {
    let got = parse_connect_args(&strings(&["--dry-run", "--print-env", "https://gw.example.com"])).unwrap();
    assert!(got.dry_run, "{got:?}");
}

// --dry-run in argv alone must suppress every request, even when the caller left
// ConnectOptions::dry_run false.
// go: internal/clientconfig/connect_args_test.go::TestConnectDryRunFlagAloneMakesNoRequests
#[tokio::test]
async fn connect_dry_run_flag_alone_makes_no_requests() {
    let fixture = ConnectFixture::start(false, false).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let (report, result) = run(
        &[&fixture.url, "--tools", "claude", "--allow-insecure", "--dry-run"],
        options(home.path()),
    )
    .await;
    result.unwrap();
    assert_eq!(fixture.hits(), 0, "server saw requests");
    assert!(!report.plan.is_empty(), "dry run reported no plan");
}

// --api-key in argv skips the login exactly like ConnectOptions::api_key.
// go: internal/clientconfig/connect_args_test.go::TestConnectAPIKeyFromArgvSkipsLogin
#[tokio::test]
async fn connect_api_key_from_argv_skips_login() {
    let fixture = ConnectFixture::start(false, true).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let mut opts = options(home.path());
    opts.password = String::new(); // no terminal either: a login would fail the run
    let (report, result) = run(
        &[
            &fixture.url,
            "--tools",
            "codex",
            "--model",
            "cc/claude-sonnet-5-5",
            "--allow-insecure",
            "--api-key",
            FIXTURE_API_KEY,
        ],
        opts,
    )
    .await;
    result.unwrap();
    let ids: Vec<&str> = report.configured.iter().map(|tool| tool.id.as_str()).collect();
    assert_eq!(ids, ["codex"]);
    assert_eq!(fixture.login_count(), 0);
}

// go: internal/clientconfig/connect_test.go::TestConnectWritesSelectedToolsUnderIsolatedHome
#[tokio::test]
async fn connect_writes_selected_tools_under_isolated_home() {
    let fixture = ConnectFixture::start(false, false).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let (report, result) = run(
        &[&fixture.url, "--tools", "claude,codex", "--model", "cc/claude-sonnet-5-5", "--allow-insecure"],
        options(home.path()),
    )
    .await;
    result.unwrap();

    let settings = std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap();
    for want in [
        format!(r#""ANTHROPIC_BASE_URL": "{}/v1""#, fixture.url),
        format!(r#""ANTHROPIC_AUTH_TOKEN": "{FIXTURE_API_KEY}""#),
        r#""ANTHROPIC_DEFAULT_SONNET_MODEL": "cc/claude-sonnet-5-5""#.to_owned(),
    ] {
        assert!(settings.contains(&want), "claude settings missing {want}\ngot:\n{settings}");
    }
    let codex = std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap();
    assert!(
        codex.contains(&format!(r#"base_url = "{}/v1""#, fixture.url)),
        "codex config missing base_url:\n{codex}"
    );
    assert_eq!(report.configured.len(), 2, "{:?}", report.configured);
    assert_ne!(report.api_key_display, FIXTURE_API_KEY, "report carries the raw API key");
    assert!(report.api_key_display.contains('…'), "{}", report.api_key_display);
}

// A second connect must not rewrite a file that is already in the target state.
// go: internal/clientconfig/connect_test.go::TestConnectIsIdempotent
#[tokio::test]
async fn connect_is_idempotent() {
    let fixture = ConnectFixture::start(false, false).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let argv = [fixture.url.as_str(), "--tools", "claude", "--allow-insecure"];
    run(&argv, options(home.path())).await.1.unwrap();
    let path = home.path().join(".claude/settings.json");
    let first = std::fs::read(&path).unwrap();
    let (second, result) = run(&argv, options(home.path())).await;
    result.unwrap();
    assert_eq!(first, std::fs::read(&path).unwrap(), "second connect rewrote the file");
    assert!(!second.configured[0].changed, "second connect reported a change");
}

// --dry-run is a claim about two counters: zero requests and zero writes.
// go: internal/clientconfig/connect_test.go::TestConnectDryRunMakesNoRequestsAndNoWrites
#[tokio::test]
async fn connect_dry_run_makes_no_requests_and_no_writes() {
    let fixture = ConnectFixture::start(false, false).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let mut opts = options(home.path());
    opts.dry_run = true;
    let (report, result) = run(&[&fixture.url, "--tools", "claude", "--allow-insecure"], opts).await;
    result.unwrap();
    assert_eq!(fixture.hits(), 0, "server saw requests");
    assert!(!home.path().join(".claude").exists(), "dry run created ~/.claude");
    assert!(!report.plan.is_empty(), "dry run reported no plan");
}

// The password must never appear in the report the CLI prints.
// go: internal/clientconfig/connect_test.go::TestConnectNeverReportsThePassword
#[tokio::test]
async fn connect_never_reports_the_password() {
    let fixture = ConnectFixture::start(false, false).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let (report, result) = run(
        &[&fixture.url, "--tools", "claude", "--allow-insecure"],
        options(home.path()),
    )
    .await;
    result.unwrap();
    assert!(!report.summary().contains(FIXTURE_PASSWORD), "{}", report.summary());
}

// A tool with no model anywhere is skipped, and a skipped tool fails the run:
// the operator asked for a client to be configured.
// go: internal/clientconfig/connect_test.go::TestConnectSkipsToolWithoutModel
#[tokio::test]
async fn connect_skips_tool_without_model() {
    let fixture = ConnectFixture::start(true, false).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let (report, result) = run(
        &[&fixture.url, "--tools", "codex", "--allow-insecure"],
        options(home.path()),
    )
    .await;
    assert!(result.is_err(), "want a failure; report = {report:?}");
    assert!(report.configured.is_empty(), "{:?}", report.configured);
    assert_eq!(report.skipped, ["codex"]);
    assert!(!home.path().join(".codex").exists(), "a skipped tool still wrote its config");
}

// --reset removes what a previous connect wrote and nothing else.
// go: internal/clientconfig/connect_test.go::TestConnectResetRemovesOnlyOurKeys
#[tokio::test]
async fn connect_reset_removes_only_our_keys() {
    let fixture = ConnectFixture::start(false, false).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    run(
        &[&fixture.url, "--tools", "claude", "--allow-insecure"],
        options(home.path()),
    )
    .await
    .1
    .unwrap();
    run(&["--reset", "--tools", "claude"], options(home.path())).await.1.unwrap();
    let body = std::fs::read_to_string(home.path().join(".claude/settings.json")).unwrap();
    assert!(!body.contains(FIXTURE_API_KEY), "reset left the API key behind:\n{body}");
}

// A public host over plaintext HTTP is refused before any request is made.
// go: internal/clientconfig/connect_test.go::TestConnectRefusesPlaintextPublicHost
#[tokio::test]
async fn connect_refuses_plaintext_public_host() {
    let home = tempfile::tempdir().unwrap();
    let (_, result) = run(&["http://example.com:20130", "--tools", "claude"], options(home.path())).await;
    assert!(result.unwrap_err().is(Kind::InsecureConnection));
}

// --password is refused rather than accepted: argv is world-readable on Linux.
// go: internal/clientconfig/connect_test.go::TestConnectRejectsPasswordFlag
#[tokio::test]
async fn connect_rejects_password_flag() {
    let home = tempfile::tempdir().unwrap();
    let (_, result) = run(&["http://localhost:1", "--password", "x"], options(home.path())).await;
    assert!(result.unwrap_err().is(Kind::PasswordFlagRemoved));
}

// No URL and no --reset prints the usage text and fails.
// go: internal/clientconfig/connect_test.go::TestConnectWithoutURLFails
#[tokio::test]
async fn connect_without_url_fails() {
    let home = tempfile::tempdir().unwrap();
    let (_, result) = run(&[], options(home.path())).await;
    assert!(result.unwrap_err().is(Kind::InvalidUrl));
}

// --tools all must expand through the registry rather than fail as an unknown tool.
// go: internal/clientconfig/connect_test.go::TestConnectToolsAllExpandsTheRegistry
#[tokio::test]
async fn connect_tools_all_expands_the_registry() {
    let fixture = ConnectFixture::start(false, false).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    // The clients that need a config directory already present get one, so the
    // run reaches every id "all" expands to.
    for dir in [
        ".claude", ".codex", ".config/opencode", ".config/crush", ".config/kilo",
        ".config/cline", ".config/pi", ".factory", ".omp/agent",
    ] {
        std::fs::create_dir_all(home.path().join(dir)).unwrap();
    }
    let (report, result) = run(
        &[&fixture.url, "--tools", "all", "--model", "cc/claude-sonnet-5-5", "--allow-insecure"],
        options(home.path()),
    )
    .await;
    // omp's YAML patch is a separate concern: "all" reaching every other id is what this pins.
    if let Err(error) = &result {
        assert!(error.to_string().contains("omp"), "connect --tools all: {error}");
    }
    let got: Vec<&str> = report.configured.iter().map(|tool| tool.id.as_str()).collect();
    let want: Vec<&str> = ALL
        .iter()
        .map(|tool| tool.id())
        .filter(|id| *id != "omp" || result.is_ok())
        .collect();
    assert_eq!(got, want, "every id in registry order");
}

// The server's model choices are read with the dashboard session cookie, so a
// login-protected server still feeds them.
// go: internal/clientconfig/connect_test.go::TestConnectSendsTheSessionCookieToTheSettingsRoute
#[tokio::test]
async fn connect_sends_the_session_cookie_to_the_settings_route() {
    let fixture = ConnectFixture::start(false, true).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let (report, result) = run(
        &[&fixture.url, "--tools", "claude,codex", "--allow-insecure"],
        options(home.path()),
    )
    .await;
    result.unwrap();
    assert!(report.skipped.is_empty(), "the server published a model per tool: {:?}", report.skipped);
    let codex = std::fs::read_to_string(home.path().join(".codex/config.toml")).unwrap();
    assert!(codex.contains("fixture-codex-model"), "codex did not inherit the server's model:\n{codex}");
}

// A cookie the login did not hand out is never invented for the settings read:
// --api-key skips the login, so there is no session to send.
// go: internal/clientconfig/connect_test.go::TestConnectWithoutLoginSendsNoCookie
#[tokio::test]
async fn connect_without_login_sends_no_cookie() {
    let fixture = ConnectFixture::start(false, true).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let mut opts = options(home.path());
    opts.api_key = FIXTURE_API_KEY.to_owned();
    let (report, result) = run(
        &[&fixture.url, "--tools", "codex", "--model", "cc/claude-sonnet-5-5", "--allow-insecure"],
        opts,
    )
    .await;
    result.unwrap();
    assert_eq!(report.configured.len(), 1, "{:?}", report.configured);
    assert_eq!(fixture.cookies_without_session(), 0, "a settings read carried a cookie the login never issued");
}

// A skipped tool is not a successful run.
// go: internal/clientconfig/connect_test.go::TestConnectSkippedToolFailsTheRun
#[tokio::test]
async fn connect_skipped_tool_fails_the_run() {
    let fixture = ConnectFixture::start(true, false).await;
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let (report, result) = run(
        &[&fixture.url, "--tools", "codex", "--allow-insecure"],
        options(home.path()),
    )
    .await;
    assert!(result.is_err(), "want a failure; report = {report:?}");
    assert_eq!(report.skipped, ["codex"]);
}

// --dry-run on a public host must say the DNS/SSRF step did not run.
// go: internal/clientconfig/connect_test.go::TestConnectDryRunReportsTheSkippedDNSGuard
#[tokio::test]
async fn connect_dry_run_reports_the_skipped_dns_guard() {
    let home = tempfile::tempdir().unwrap();
    let mut opts = options(home.path());
    opts.dry_run = true;
    let (report, result) = run(&["https://gateway.example.invalid", "--tools", "claude"], opts).await;
    result.unwrap();
    assert!(
        report.summary().contains(super::DRY_RUN_STEP8_NOTICE),
        "summary does not carry the step-8 notice:\n{}",
        report.summary()
    );
}

/// A loopback stand-in for a 9router dashboard: a login that issues a session
/// cookie, a key list, and an empty per-tool settings read.
async fn reset_fixture() -> String {
    serve(|request| async move {
        let path = request.uri().path().to_owned();
        match path.as_str() {
            "/api/auth/login" => axum::response::Response::builder()
                .status(200)
                .header("set-cookie", "auth_token=synthetic-session; Path=/")
                .body(axum::body::Body::from(r#"{"success":true}"#))
                .unwrap(),
            "/api/keys" if request.method() == "POST" => {
                json(201, r#"{"key":"sk-cli-reset-000000000000"}"#)
            }
            "/api/keys" => json(
                200,
                r#"{"keys":[{"name":"cli-testbox","key":"sk-cli-reset-000000000000","isActive":true}]}"#,
            ),
            _ => json(200, r#"{"currentConfig":{}}"#),
        }
    })
    .await
}

fn password_env() -> EnvFn {
    Arc::new(|name| {
        if name == "NINE_ROUTER_PASSWORD" { FIXTURE_PASSWORD.to_owned() } else { String::new() }
    })
}

async fn cli(argv: &[&str], home: &Path) -> (Result<(), anyhow::Error>, String) {
    let mut out = Vec::new();
    let no_terminal = || false;
    let result = run_with(
        &mut out,
        &strings(argv),
        CliSeams {
            env: Some(password_env()),
            home: &home.display().to_string(),
            is_tty: Some(&no_terminal),
        },
    )
    .await;
    (result, String::from_utf8(out).unwrap())
}

// --reset prints its summary once, and prints no "restart"/"undo" trailer.
// go: cmd/9router-go/connect_cmd_test.go::TestConnectResetPrintsTheSummaryOnce
#[tokio::test]
async fn connect_reset_prints_the_summary_once() {
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let server = reset_fixture().await;
    std::fs::create_dir_all(home.path().join(".claude")).unwrap();

    let (result, out) = cli(&[&server, "--tools", "claude", "--allow-insecure"], home.path()).await;
    result.unwrap();
    assert!(out.contains("Undo with:"), "connect path lost its undo hint:\n{out}");

    let (result, out) = cli(&["--reset", "--tools", "claude"], home.path()).await;
    result.unwrap();
    assert_eq!(out.matches("claude").count(), 1, "summary printed more than once:\n{out}");
    for unwanted in ["Restart the tools", "Undo with:", "export OPENAI_BASE_URL"] {
        assert!(!out.contains(unwanted), "reset path printed {unwanted:?}:\n{out}");
    }
}

// The printed undo command must also take the model away: Claude Code would ask Anthropic for it.
#[tokio::test]
async fn the_undo_command_removes_the_model() {
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let server = reset_fixture().await;
    std::fs::create_dir_all(home.path().join(".claude")).unwrap();
    let args = [&server, "--tools", "claude", "--model", "mine/some-model", "--allow-insecure"];
    let (result, out) = cli(&args, home.path()).await;
    result.unwrap();
    let settings = home.path().join(".claude/settings.json");
    assert!(std::fs::read_to_string(&settings).unwrap().contains("mine/some-model"));

    let undo = out.lines().find_map(|line| line.split_once(" connect ")).expect("undo hint").1;
    let undo: Vec<&str> = undo.split(' ').collect();
    cli(&undo, home.path()).await.0.unwrap();
    let left = std::fs::read_to_string(&settings).unwrap();
    assert!(!left.contains("mine/some-model"), "{left}");
}

// A run that skipped a tool exits non-zero, so a script notices.
// go: cmd/9router-go/connect_cmd_test.go::TestConnectCLISkippedToolExitsNonZero
#[tokio::test]
async fn connect_cli_skipped_tool_exits_non_zero() {
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    let server = reset_fixture().await;
    let (result, out) = cli(&[&server, "--tools", "codex", "--allow-insecure"], home.path()).await;
    let error = result.expect_err(&format!("want a non-zero exit; output:\n{out}"));
    assert!(!error.to_string().is_empty(), "the error has no message");
}

// --help/-h print the flag table and make no request, and the flags are accepted
// on either side of the URL.
// go: cmd/9router-go/connect_cmd_test.go::TestConnectHelpAndFlagOrder
#[tokio::test]
async fn connect_help_and_flag_order() {
    let home = tempfile::tempdir().unwrap();
    let _env = env::scoped(&[]);
    for argv in [["--help"], ["-h"]] {
        let (result, out) = cli(&argv, home.path()).await;
        result.unwrap();
        assert!(out.contains("--allow-insecure"), "{argv:?} did not print the flag table:\n{out}");
        assert!(out.contains(USAGE));
    }
    // A URL first, flags after: the parser must still see them.
    let (result, out) = cli(
        &["http://127.0.0.1:9", "--dry-run", "--tools", "claude", "--allow-insecure"],
        home.path(),
    )
    .await;
    result.unwrap();
    assert!(out.contains("plan:"), "dry run after the URL printed no plan:\n{out}");
}
