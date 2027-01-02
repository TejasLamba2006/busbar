//! Command-line entry: flags, subcommands, exit codes.

use std::{
    io::{IsTerminal, Write},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::Context;
use axum::extract::FromRef;
use clap::{Arg, ArgAction, ArgMatches, Args, CommandFactory, FromArgMatches, Parser, Subcommand, error::ErrorKind};
use busbar_core::config::{CliParams, Config};

use crate::{AppState, cmd, daemon, doctor, menu, service::BACKEND_OVERRIDE_ENV, updater};

/// Root flags a misplaced sub-command argument may be rewritten into guidance for.
const ROOT_FLAGS: [&str; 8] = [
    "app",
    "rtk",
    "caveman",
    "ponytail",
    "adhd",
    "auto-update",
    "no-injection-guard",
    "background",
];

#[derive(Debug, Parser)]
#[command(
    name = "busbar",
    version,
    about = "AI API proxy gateway with token saver features",
    disable_help_subcommand = false
)]
pub struct Cli {
    /// enable RTK input compression (env: RTK_ENABLED)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    rtk: Option<bool>,
    /// enable Caveman terse output style (env: CAVEMAN_ENABLED)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    caveman: Option<bool>,
    /// enable Ponytail lazy dev code style (env: PONYTAIL_ENABLED)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    ponytail: Option<bool>,
    /// enable I have ADHD action-first output style (env: ADHD_ENABLED)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    adhd: Option<bool>,
    /// automatically download and install updates if available (env: AUTO_UPDATE)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    auto_update: Option<bool>,
    /// disable the prompt-injection detector, which only writes a warning to the log (on by default; env: INJECTION_GUARD_DISABLED)
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    no_injection_guard: Option<bool>,
    /// run as a background daemon: detaches from the terminal and returns
    #[arg(short = 'd', long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    background: Option<bool>,
    /// open the dashboard in its own window, starting the gateway when needed; --app=<url> opens another server
    #[arg(long, value_name = "URL", num_args = 0..=1, default_missing_value = "", require_equals = true)]
    app: Option<String>,
    /// use the desktop app to connect to a remote Busbar server without starting a local gateway
    #[arg(long, requires = "app")]
    remote: bool,
    /// open the desktop app on the form for a server address and password, even when one is saved
    #[arg(long, requires = "app")]
    switch_server: bool,
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Point the local CLI tools at a Busbar server
    #[command(disable_help_flag = true)]
    Connect {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Display version details and check for updates
    Version,
    /// Show how to update
    Update,
    /// Manage MITM proxy for CLI tool traffic interception
    Mitm {
        #[command(subcommand)]
        command: MitmCommand,
    },
    /// Run the gateway in the foreground without the interactive menu
    Serve,
    /// Start the gateway in the background and return (same as --background)
    Start,
    /// Stop the background gateway
    Stop,
    /// Restart the background gateway
    Restart,
    /// Show whether the background gateway is running
    Status,
    /// Diagnose why the gateway is not reachable, with a platform-aware fix
    Doctor {
        /// port to diagnose (overrides PORT and .env)
        #[arg(long, allow_negative_numbers = true)]
        port: Option<i64>,
    },
    /// Load-test a URL (default: the local gateway's /api/health) and print throughput and latency
    Bench(BenchOpts),
    /// Print the tail of the background run log
    Logs {
        /// number of log lines to print
        #[arg(short = 'n', long, default_value_t = 40, allow_negative_numbers = true)]
        lines: i64,
    },
    /// Manage the gateway service: boot autostart plus start/stop/restart
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Debug, Args)]
struct BenchOpts {
    /// full URL to bench; overrides the default local gateway URL
    #[arg(long)]
    target: Option<String>,
    /// path appended to the default target
    #[arg(long, default_value = "/api/health")]
    path: String,
    /// HTTP method
    #[arg(long)]
    method: Option<String>,
    /// request body (implies POST unless --method is set)
    #[arg(long)]
    body: Option<String>,
    /// Authorization: Bearer <key> header
    #[arg(long)]
    api_key: Option<String>,
    /// parallel workers
    #[arg(short = 'c', long, default_value_t = 50, allow_negative_numbers = true)]
    concurrency: i64,
    /// total requests
    #[arg(
        short = 'n',
        long,
        default_value_t = 1000,
        allow_negative_numbers = true
    )]
    requests: i64,
    /// per-request timeout (e.g. 10s, 500ms)
    #[arg(long, default_value = "10s", value_parser = parse_go_duration)]
    timeout: Duration,
}

#[derive(Debug, Subcommand)]
enum MitmCommand {
    /// Run the MITM proxy (DNS redirect + TLS intercept on :443) until Ctrl+C
    Enable,
    /// Remove the DNS entries of a MITM proxy that was killed
    Disable,
    /// Show MITM proxy status
    Status,
}

#[derive(Debug, Subcommand)]
enum ServiceCommand {
    /// Install autostart (systemd user unit, launchd agent, OpenRC/runit service, cron @reboot, scheduled task, or Windows Run key)
    Install {
        /// force a backend: systemd, launchd, openrc, runit, cron, windows-task, windows-run
        #[arg(long)]
        backend: Option<String>,
    },
    /// Remove the autostart entry
    Uninstall,
    /// Start the supervised service now (falls back to background daemon)
    Start,
    /// Stop the supervised service now, stays enabled for boot
    Stop,
    /// Restart the supervised service now
    Restart,
    /// Show the autostart entry in effect
    Status,
}

/// Go `time.ParseDuration` for the `--timeout` flag: a number with a unit, or a
/// sequence of them (`1m30s`).
pub fn parse_go_duration(raw: &str) -> Result<Duration, String> {
    let bad = || format!("invalid duration {raw:?}");
    let mut rest = raw.trim();
    if rest == "0" {
        return Ok(Duration::ZERO);
    }
    if rest.is_empty() {
        return Err(bad());
    }
    let mut total = 0f64;
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .ok_or_else(bad)?;
        let value: f64 = rest[..end].parse().map_err(|_| bad())?;
        rest = &rest[end..];
        let unit_end = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let scale = match &rest[..unit_end] {
            "ns" => 1e-9,
            "us" | "µs" | "μs" => 1e-6,
            "ms" => 1e-3,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            _ => return Err(format!("unknown unit in duration {raw:?}")),
        };
        total += value * scale;
        rest = &rest[unit_end..];
    }
    Ok(Duration::from_secs_f64(total))
}

/// Process entry: parses `args`, runs the command and returns the exit code.
pub async fn run(args: Vec<String>) -> i32 {
    let mut out = std::io::stdout().lock();
    match execute(args, &mut out).await {
        Ok(()) => 0,
        Err(e) => {
            let _ = out.flush();
            // Go's log.Fatal: a timestamped line on stderr, exit 1.
            eprintln!("{} {e:#}", chrono::Local::now().format("%Y/%m/%d %H:%M:%S"));
            1
        }
    }
}

/// Go `guideMisplacedRootFlag`: names a root flag typed after the sub-command.
pub fn guide_misplaced_root_flag(message: &str, is_subcommand: bool) -> String {
    const PREFIX: &str = "flag provided but not defined: -";
    if !is_subcommand {
        return message.to_owned();
    }
    let Some(name) = message.strip_prefix(PREFIX) else {
        return message.to_owned();
    };
    if !ROOT_FLAGS.contains(&name) {
        return message.to_owned();
    }
    format!(
        "{name} is a global flag — put it before the sub-command: {} --{name}=... <command>",
        cmd::binary_name()
    )
}

/// Flags of the Node CLI that Busbar 1.x accepted before the command word; only Busbar has them.
#[derive(Debug, Default, PartialEq, Eq)]
struct OldFlags {
    port: Option<u16>,
    host: Option<String>,
    save_port: bool,
    log: bool,
    tray: bool,
}

impl OldFlags {
    fn read(matches: &ArgMatches) -> Self {
        Self {
            port: matches.get_one("port").copied(),
            host: matches.get_one::<String>("host").cloned(),
            save_port: matches.get_flag("save-port"),
            log: matches.get_flag("log"),
            tray: matches.get_flag("tray"),
        }
    }

    /// Applies the typed values over environment and `port.json`, and returns the arguments a
    /// daemon, a service unit or a restart must repeat.
    fn apply(&self, config: &mut Config) -> std::io::Result<Vec<String>> {
        let mut forward = Vec::new();
        if let Some(port) = self.port {
            config.port = port;
            forward.push(format!("--port={port}"));
        }
        if let Some(host) = &self.host {
            config.host.clone_from(host);
            forward.push(format!("--host={host}"));
        }
        if self.save_port {
            busbar_core::config::write_port_file(&config.data_dir, config.port)?;
        }
        Ok(forward)
    }
}

fn old_args() -> [Arg; 7] {
    let switch = |id: &'static str, short: char, help: &'static str| {
        Arg::new(id).short(short).long(id).action(ArgAction::SetTrue).help(help)
    };
    [
        Arg::new("port")
            .short('p')
            .long("port")
            .value_parser(clap::value_parser!(u16).range(1..))
            .help("port to listen on (over PORT and the saved port)"),
        Arg::new("host").short('H').long("host").help("host to bind (over HOST)"),
        Arg::new("save-port")
            .long("save-port")
            .action(ArgAction::SetTrue)
            .help("save the port to port.json for later runs"),
        // Old scripts pass it; the gateway never opens a browser.
        switch("no-browser", 'n', "accepted and ignored").hide(true),
        switch("log", 'l', "run in the foreground and show the log"),
        switch("tray", 't', "run in the background"),
        // `service install` writes it; `main` reads it before anything else does.
        Arg::new("data-dir").long("data-dir").require_equals(true).hide(true),
    ]
}

/// What clap reports, on one line and without the usage text after it.
fn usage_problem(error: &str) -> String {
    let problem = error.trim_start_matches("error: ").split("\n\n").next().unwrap_or_default();
    problem.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn parse(args: Vec<String>) -> Result<(Cli, OldFlags), anyhow::Error> {
    let name = cmd::binary_name();
    let command = Cli::command().name(name).bin_name(name).args(old_args());
    let matches = match command.try_get_matches_from(args) {
        Ok(m) => m,
        Err(e) => match e.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                print!("{e}");
                std::process::exit(0);
            }
            ErrorKind::UnknownArgument => {
                let raw = e.to_string();
                let name = raw
                    .split('\'')
                    .nth(1)
                    .map(|a| {
                        a.trim_start_matches('-')
                            .split('=')
                            .next()
                            .unwrap_or_default()
                            .to_owned()
                    })
                    .unwrap_or_default();
                if ROOT_FLAGS.contains(&name.as_str()) {
                    anyhow::bail!(
                        "{}",
                        guide_misplaced_root_flag(
                            &format!("flag provided but not defined: -{name}"),
                            true
                        )
                    );
                }
                anyhow::bail!(
                    "{}",
                    raw.lines()
                        .next()
                        .unwrap_or("usage error")
                        .trim_start_matches("error: ")
                );
            }
            _ => anyhow::bail!(
                "{}",
                usage_problem(&e.to_string())
            ),
        },
    };
    let old = OldFlags::read(&matches);
    let cli = Cli::from_arg_matches(&matches).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok((cli, old))
}

/// Root flags typed at launch, repeated by the in-place restart.
static LAUNCH_ARGS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();

/// The parsed root flags as Go's `CLIParams` plus which switches were typed.
struct RootFlags {
    params: CliParams,
    auto_update_set: bool,
    guard_set: bool,
    background: bool,
}

fn root_flags(cli: &Cli, base: &CliParams) -> RootFlags {
    let mut params = base.clone();
    if cli.rtk.is_some() {
        params.rtk = cli.rtk;
    }
    if cli.caveman.is_some() {
        params.caveman = cli.caveman;
    }
    if cli.ponytail.is_some() {
        params.ponytail = cli.ponytail;
    }
    if cli.adhd.is_some() {
        params.adhd = cli.adhd;
    }
    if let Some(v) = cli.auto_update {
        params.auto_update = v;
    }
    if let Some(v) = cli.no_injection_guard {
        params.no_injection_guard = v;
    }
    RootFlags {
        params,
        auto_update_set: cli.auto_update.is_some(),
        guard_set: cli.no_injection_guard.is_some(),
        background: cli.background.unwrap_or(false),
    }
}

pub async fn execute(args: Vec<String>, out: &mut dyn Write) -> anyhow::Result<()> {
    let (cli, old) = parse(args)?;
    // Env first (Go flag defaults), then flags: Go's `Value: os.Getenv(...) == ...`.
    let mut config = Config::load_after(crate::import::import_on_first_start);
    let flags = root_flags(&cli, &config.cli);
    config.cli = flags.params.clone();
    let launch = old.apply(&mut config)?;
    let paths = daemon::Paths::new(&config.data_dir);
    let foreground = cli.command.is_none()
        && cli.app.is_none()
        && !cli.remote
        && !flags.background
        && !old.tray
        && (old.log || !std::io::stdin().is_terminal());
    // Every other command is about the daemon that runs, wherever it listens: one data directory
    // must not get a second server. A restart takes the configured port.
    let configured = foreground
        || matches!(
            &cli.command,
            Some(
                Commands::Serve
                    | Commands::Restart
                    | Commands::Service { command: ServiceCommand::Restart | ServiceCommand::Install { .. } }
            )
        );
    if !configured && let Some(port) = daemon::running_port(&paths) {
        config.port = port;
    }
    let url = cmd::daemon_url(&config);
    let mut forward = cmd::forward_args(&flags.params, flags.auto_update_set, flags.guard_set);
    forward.extend_from_slice(&launch);
    let _ = LAUNCH_ARGS.set(forward.clone());
    let start = |p: &daemon::Paths, u: &str, a: &[String]| daemon::start(p, u, a);
    match cli.command {
        None => {
            if let Some(remote) = &cli.app {
                let remote = Some(remote.as_str()).filter(|url| !url.is_empty());
                return crate::app::open(out, &paths, &url, &forward, remote, cli.remote, cli.switch_server);
            }
            if flags.background || old.tray {
                return cmd::start_detached(out, &paths, &url, &forward, &start);
            }
            // On a terminal, bare invocation offers the interface picker; without
            // one (service unit, container, pipe) it boots the server as before.
            if std::io::stdin().is_terminal() && !old.log {
                return menu::run_menu(out, &mut std::io::stdin().lock(), config, &forward).await;
            }
            serve(config).await
        }
        Some(Commands::External(args)) => {
            anyhow::bail!(
                "unknown command {:?} — see '{} help'",
                args[0],
                cmd::binary_name()
            )
        }
        Some(Commands::Serve) => serve(config).await,
        Some(Commands::Start) => cmd::start_detached(out, &paths, &url, &forward, &start),
        Some(Commands::Stop) => {
            if cmd::control_service(out, &crate::service::Host::real(), &paths, &url, "stop")? {
                return Ok(());
            }
            cmd::stop_detached(out, &paths, config.port)
        }
        Some(Commands::Restart) => {
            if cmd::control_service(out, &crate::service::Host::real(), &paths, &url, "restart")? {
                return Ok(());
            }
            cmd::restart_detached(out, &paths, &url, config.port, &forward)
        }
        Some(Commands::Status) => {
            if cmd::control_service(out, &crate::service::Host::real(), &paths, &url, "status")? {
                return Ok(());
            }
            cmd::status_detached(out, &paths, &url)
        }
        Some(Commands::Logs { lines }) => cmd::logs_detached(out, &paths, Some(lines)),
        Some(Commands::Doctor { port }) => doctor::run_doctor(out, &config, &paths, port),
        Some(Commands::Bench(o)) => {
            cmd::bench_run(
                out,
                &config,
                cmd::BenchArgs {
                    target: o.target,
                    path: o.path,
                    method: o.method,
                    body: o.body,
                    api_key: o.api_key,
                    concurrency: o.concurrency,
                    requests: o.requests,
                    timeout: o.timeout,
                },
            )
            .await
        }
        Some(Commands::Connect { args }) => crate::connect::run(out, &args).await,
        Some(Commands::Version) => updater::print_version(out),
        Some(Commands::Update) => updater::run_update(out),
        Some(Commands::Mitm { command }) => mitm_command(out, command, &config.data_dir).await,
        Some(Commands::Service { command }) => {
            service_command(out, command, &paths, &url, config.port, &forward)
        }
    }
}

async fn mitm_command(
    out: &mut dyn Write,
    command: MitmCommand,
    data_dir: &std::path::Path,
) -> anyhow::Result<()> {
    // Go resolves the data dir from DATA_DIR/$HOME, never .env, for mitm.
    let manager = crate::mitm::Manager::new(&mitm_data_dir(data_dir));
    match command {
        MitmCommand::Enable => {
            manager
                .enable()
                .map_err(|e| anyhow::anyhow!("MITM enable failed: {e}"))?;
            writeln!(
                out,
                "MITM proxy enabled. Intercepted traffic on :443 → Busbar proxy.\nIt works while this command runs. Press Ctrl+C to stop it."
            )?;
            out.flush()?;
            wait_for_signal().await;
            manager
                .disable()
                .map_err(|e| anyhow::anyhow!("MITM disable failed: {e}"))?;
            writeln!(out, "MITM proxy disabled.")?;
        }
        MitmCommand::Disable => {
            manager
                .disable()
                .map_err(|e| anyhow::anyhow!("MITM disable failed: {e}"))?;
            writeln!(out, "MITM proxy disabled.")?;
        }
        MitmCommand::Status => {
            let status = manager.status();
            writeln!(out, "Running: {}", status.running)?;
            writeln!(out, "CA installed: {}", status.ca_installed)?;
            writeln!(out, "MITM dir: {}", status.mitm_dir.display())?;
        }
    }
    Ok(())
}

fn mitm_data_dir(resolved: &std::path::Path) -> PathBuf {
    resolved.to_owned()
}

fn service_command(
    out: &mut dyn Write,
    command: ServiceCommand,
    paths: &daemon::Paths,
    url: &str,
    port: u16,
    forward: &[String],
) -> anyhow::Result<()> {
    let start = |p: &daemon::Paths, u: &str, a: &[String]| daemon::start(p, u, a);
    match command {
        ServiceCommand::Install { backend } => {
            let host = cmd::service_host(backend.as_deref());
            let exe = crate::proc::self_executable().context("service.Install: locate binary")?;
            cmd::service_install(out, &host, &exe, paths, port, forward)
        }
        ServiceCommand::Uninstall => cmd::service_uninstall(out, &crate::service::Host::real()),
        ServiceCommand::Status => cmd::service_status(out, &crate::service::Host::real()),
        ServiceCommand::Start => {
            let host = crate::service::Host::real();
            if let Some(w) = daemon::running_pid(paths) {
                writeln!(
                    out,
                    "  Warning: background daemon (pid {w}) from `{n} start` is also running — both bind the same port. Keep one: `{n} stop` or `{n} service stop`.",
                    n = cmd::binary_name()
                )?;
            }
            match cmd::supervised(host.start())? {
                Some(info) => Ok(cmd::print_supervised(out, "start", &info)?),
                None => cmd::start_detached(out, paths, url, forward, &start),
            }
        }
        ServiceCommand::Stop => match cmd::supervised(crate::service::Host::real().stop())? {
            Some(info) => Ok(cmd::print_supervised(out, "stop", &info)?),
            None => cmd::stop_detached(out, paths, port),
        },
        ServiceCommand::Restart => match cmd::supervised(crate::service::Host::real().restart())? {
            Some(info) => Ok(cmd::print_supervised(out, "restart", &info)?),
            None => cmd::restart_detached(out, paths, url, port, forward),
        },
    }
}

/// Below this size the free pages are not worth the wait at start.
const COMPACT_MIN_BYTES: i64 = 256 << 20;

/// Runs the server in this terminal until a signal or an operator stop request.
pub async fn serve(config: Config) -> anyhow::Result<()> {
    crate::import::refuse_to_start_empty(&config)?;
    if let Ok(path) = std::env::var("LOG_FILE")
        && !path.is_empty()
        && let Err(e) = busbar_core::log::open_app_log_file(std::path::Path::new(&path))
    {
        eprintln!(
            "{} [config] warning: cannot open LOG_FILE={path}, using stderr: {e}",
            chrono::Local::now().format("%Y/%m/%d %H:%M:%S")
        );
    }
    let paths = daemon::Paths::new(&config.data_dir);
    let port = config.port;
    if let Some(pid) = tokio::task::spawn_blocking(move || daemon::stop_node_version(port)).await?? {
        tracing::info!(pid, "stopped Busbar 1.x, which held the port");
    }
    busbar_api::system::register_restart_hook(Arc::new(RestartAfterDrain));
    let console_log = busbar_api::system::install_console_log();
    let mut state = AppState::open_with_console_log(config, console_log)?;
    state.chat.after_claude_served =
        Some(busbar_api::usage::claude_extra_usage_sync(Default::default()));
    // Before the port opens, so no request waits for it or runs into the locked database.
    match state.repo.vacuum_if_mostly_free(COMPACT_MIN_BYTES) {
        Ok(Some(bytes)) => tracing::info!(bytes, "compacted the database"),
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "database not compacted"),
    }
    if daemon::is_background_process() {
        // A daemon records its PID so stop/status/restart find it after the
        // launching terminal is gone.
        if let Err(e) = daemon::register(&paths).and_then(|()| daemon::record_port(&paths, port)) {
            tracing::warn!(error = %e, "could not record pid");
        }
    }
    let repo = state.repo.clone();
    let audit_trail = crate::audit_boot::start(&repo);
    let for_signal = state.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        for_signal.request_stop();
        // A second signal force-quits immediately (e.g. a stream stuck mid-drain).
        wait_for_signal().await;
        println!("\n  Force quitting...");
        std::process::exit(1);
    });
    let api_state = busbar_api::ApiState::from_ref(&state);
    busbar_api::media::install_web_tools(api_state.clone());
    busbar_api::providers::spawn_checkins(api_state.clone());
    tokio::spawn(busbar_api::media::start_headroom_on_boot(api_state.clone()));
    busbar_oauth::start_background_refresh(api_state.clone());
    // Go `dashboard.StartJailbreakSync`: the preset library follows the operator's sources.
    busbar_api::admin::jailbreak_sync::start(api_state.repo.clone(), state.shutdown.subscribe());
    busbar_api::system::start_auto_update(api_state.clone());
    tokio::spawn(busbar_api::system::spawn_health(api_state));
    crate::background::start(&state);
    if state.repo.get_settings_raw().is_ok_and(|settings| busbar_auth::api_key_optional(&settings)) {
        tracing::warn!("requireApiKey is off: every program on this machine can use the gateway without an API key");
    }
    crate::jobs::start_all(&state);
    // Go `startCLIVersionRefresh`: the claude-cli version is looked up at start and every 10 min.
    busbar_chat::lanes::claude_version::spawn_refresher();
    busbar_chat::lanes::codex_version::spawn_refresher();
    let result = crate::serve(state).await;
    // Go `agy.DefaultPool().Close()`: after requests drained, kill the agent processes still
    // running and clear their credential files.
    busbar_executor::acp::close_all().await;
    if let Some(trail) = audit_trail {
        trail.stop();
    }
    // Signature rows queued by the last turns are written by a background thread.
    let _ = tokio::task::spawn_blocking(busbar_executor::flush_thought_signature_writes).await;
    // Land pending per-key request counts before exit (Go repo.FlushAllApiKeyUsage on stop).
    if let Err(error) = repo.flush_all_api_key_usage() {
        tracing::warn!(%error, "api key usage flush failed");
    }
    daemon::unregister(&paths);
    busbar_core::log::close_app_log_file();
    // The listener is closed now, so a restart hook can bind the same port.
    busbar_api::system::run_after_drain()
        .await
        .map_err(anyhow::Error::msg)?;
    result
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut interrupt), Ok(mut terminate)) = (
            signal(SignalKind::interrupt()),
            signal(SignalKind::terminate()),
        ) else {
            return std::future::pending().await;
        };
        tokio::select! { _ = interrupt.recv() => {}, _ = terminate.recv() => {} }
    }
    #[cfg(windows)]
    {
        use tokio::signal::windows::{ctrl_break, ctrl_close, ctrl_shutdown};
        // Closing the console window or shutting Windows down drains the same way as Ctrl+C.
        let (Ok(mut stop), Ok(mut close), Ok(mut shutdown)) =
            (ctrl_break(), ctrl_close(), ctrl_shutdown())
        else {
            let _ = tokio::signal::ctrl_c().await;
            return;
        };
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = stop.recv() => {}
            _ = close.recv() => {}
            _ = shutdown.recv() => {}
        }
    }
}

/// Respawns the gateway once the old listener is closed (updater / dashboard restart).
struct RestartAfterDrain;

#[async_trait::async_trait]
impl busbar_api::system::RestartHook for RestartAfterDrain {
    fn supervisor(&self) -> Option<busbar_api::system::Supervisor> {
        use crate::service::Backend;
        let info = crate::service::Host::real().status()?;
        Some(busbar_api::system::Supervisor {
            restarts_on_exit: matches!(
                info.backend,
                Backend::SystemdUser | Backend::Launchd | Backend::OpenRc | Backend::Runit
            ),
            active: info.active,
            active_unknown: info.active_unknown,
        })
    }

    fn self_restart_supported(&self) -> Result<(), String> {
        crate::proc::self_executable()
            .map(|_| ())
            .map_err(|error| format!("locate binary: {error}"))
    }

    async fn restart_after_drain(&self) -> Result<(), String> {
        let executable = crate::proc::self_executable().map_err(|e| e.to_string())?;
        let mut command = std::process::Command::new(executable);
        command
            .args(LAUNCH_ARGS.get().into_iter().flatten())
            .arg("serve")
            .env_remove(BACKEND_OVERRIDE_ENV);
        // The same process goes on with the new binary, so whatever started it (a systemd unit of
        // any restart policy, a container, a terminal) sees no exit.
        #[cfg(unix)]
        return Err(std::os::unix::process::CommandExt::exec(&mut command).to_string());
        #[cfg(not(unix))]
        {
            let paths = daemon::Paths::new(&busbar_core::config::resolve_data_dir());
            let log = daemon::open_run_log(&paths).map_err(|e| e.to_string())?;
            command
                .env(daemon::ENV_BACKGROUND, "1")
                .stdin(std::process::Stdio::null())
                .stdout(log.try_clone().map_err(|e| e.to_string())?)
                .stderr(log);
            daemon::spawn_detached(&mut command).map_err(|e| e.to_string())?;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_argument_is_named() {
        let argv = ["busbar", "bench", "--target"].map(str::to_owned).to_vec();
        let error = parse(argv).expect_err("--target needs a value").to_string();
        assert_eq!(error, "a value is required for '--target <TARGET>' but none was supplied");
    }

    #[test]
    fn the_database_commands_are_gone() {
        let argv = ["busbar", "db", "export", "--from", "a", "--out", "b"].map(str::to_owned).to_vec();
        let (cli, _) = parse(argv).expect("parse");
        assert!(matches!(cli.command, Some(Commands::External(args)) if args[0] == "db"));
    }

    #[test]
    fn the_flags_a_service_entry_carries_are_taken() {
        let argv = ["busbar", "--port=3000", "--data-dir=/data/my dir", "start"].map(str::to_owned).to_vec();
        assert!(parse(argv).is_ok());
    }

    #[test]
    fn no_browser_is_taken_but_not_in_the_help() {
        let help = Cli::command().args(old_args()).render_long_help().to_string();
        assert!(help.contains("--save-port"), "{help}");
        assert!(!help.contains("no-browser"), "{help}");
    }

    #[test]
    fn the_node_cli_flags_are_taken() {
        let argv = |a: &str| a.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let line = "busbar -p 3000 --host 127.0.0.1 --save-port -n -l -t";
        let (cli, old) = parse(argv(line)).expect("parse");
        assert!(cli.command.is_none() && old.log && old.tray);
        let data = tempfile::tempdir().expect("data dir");
        let mut config = Config { data_dir: data.path().into(), ..Config::default() };
        let forward = old.apply(&mut config).expect("apply");
        assert_eq!((config.port, config.host.as_str()), (3000, "127.0.0.1"));
        assert_eq!(forward, ["--port=3000", "--host=127.0.0.1"]);
        assert_eq!(std::fs::read_to_string(data.path().join("port.json")).unwrap(), r#"{"port":3000}"#);
    }

    // go: internal/app/app_test.go::TestNewCLIParams_WithContext
    #[test]
    fn go_cli_params_from_parsed_flags() {
        let cli = Cli::try_parse_from([
            "busbar",
            "--rtk",
            "--caveman",
            "--ponytail",
            "--adhd",
            "--auto-update",
            "--no-injection-guard",
        ])
        .expect("parse root flags");
        let flags = root_flags(&cli, &CliParams::default());
        assert_eq!(flags.params.rtk, Some(true));
        assert_eq!(flags.params.caveman, Some(true));
        assert_eq!(flags.params.ponytail, Some(true));
        assert_eq!(flags.params.adhd, Some(true));
        assert!(flags.params.auto_update);
        assert!(flags.params.no_injection_guard);
    }
}
