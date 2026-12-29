//! `connect`: point the local CLI tools at a Busbar server (Go `connect_cmd.go`
//! and `internal/clientconfig/connect*.go`).
//!
//! Two invariants shape the whole command. Nothing is written that the operator
//! did not ask for: a run writes only the selected clients' own config files, the
//! saved password only under `--save`, and `--dry-run` writes and requests
//! nothing. And the password and API key never reach the report or an error: the
//! report carries a masked key, and every error names the fault, not the secret.

use std::{collections::BTreeMap, io::Write, sync::Arc};

use busbar_api::media::clientconfig::{self, ALL, Options, Tool, with_v1};

use crate::cmd::binary_name;

pub mod api;
pub mod errors;
pub mod password;
pub mod redirect;
pub mod saved;
pub mod validate;

#[cfg(test)]
mod dryrun_tests;
#[cfg(test)]
mod testsupport;
#[cfg(test)]
mod tests;

pub use errors::{ConnectError, Kind};
use password::{EnvFn, StdinSource, reject_password_flag};
use redirect::{ConnectClient, Transport};
use validate::{AssertPublic, ConnectUrlOptions, DRY_RUN_STEP8_NOTICE, validate_connect_url};

pub const USAGE: &str = r#"   --tools value          comma-separated client ids, or "all" (default: "claude")
   --save                 save the dashboard password to <data-dir>/connect.env (plain text, mode 600)
   --key-name value       API key to reuse or create (default: cli-<hostname>)
   --api-key value        use this API key and skip the login
   --model value          model id for the selected clients
   --fable value          Claude Code fable-tier model
   --opus value           Claude Code opus-tier model
   --sonnet value         Claude Code sonnet-tier model
   --haiku value          Claude Code haiku-tier model
   --print-env            print the shell exports for the selected clients
   --reset                remove what a previous connect wrote instead of connecting
   --dry-run              show what would be written; make no request and write nothing
   --allow-insecure       allow plaintext HTTP to a loopback host only
   --help, -h             show help
"#;

/// Whether one of the boolean flags was typed.
pub fn has_flag(argv: &[String], name: &str) -> bool {
    argv.iter()
        .any(|a| *a == format!("--{name}") || (name.len() == 1 && *a == format!("-{name}")))
}


/// The value of a value flag, or `fallback` when absent.
fn flag_value<'a>(argv: &'a [String], name: &str, fallback: &'a str) -> &'a str {
    let flag = format!("--{name}");
    argv.windows(2)
        .find(|pair| pair[0] == flag && !pair[1].starts_with('-'))
        .map_or(fallback, |pair| pair[1].as_str())
}

/// The inputs a caller supplies. Every field has a safe zero value: no dry-run,
/// no insecure allowance, the real SSRF guard, the process's own stdin.
#[derive(Default)]
pub struct ConnectOptions<'a> {
    /// The directory the client paths resolve against. Empty means the user's
    /// home; tests use a temp dir so a run never touches the developer's own
    /// `~/.claude`.
    pub home: String,
    /// The dashboard password. Empty means the saved one, else a prompt on a
    /// terminal, else `NINE_ROUTER_PASSWORD`. It is never taken from argv.
    pub password: String,
    /// Skips the login and the key lookup entirely.
    pub api_key: String,
    /// Reads an environment variable. `None` reads the process environment.
    pub env: Option<EnvFn>,
    /// The terminal the prompt reads from. `None` is the process's stdin.
    pub stdin: Option<&'a StdinSource>,
    /// Whether stdin is a terminal. `None` asks the platform.
    pub is_tty: Option<&'a dyn Fn() -> bool>,
    /// Receives the prompt and the env-fallback warning. `None` is stderr.
    pub out: Option<&'a mut dyn Write>,
    /// No request and no write; the plan is reported instead.
    pub dry_run: bool,
    /// Plaintext HTTP to a loopback host only.
    pub allow_insecure: bool,
    /// The step-8 seam. `None` is the production guard.
    pub assert_public: Option<AssertPublic>,
    /// The round-trip seam. `None` is the real network.
    pub transport: Option<Arc<dyn Transport>>,
}

/// What one client's write did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolResult {
    pub id: String,
    pub changed: bool,
    pub backups: Vec<String>,
}

/// What the run did, in the only terms the CLI prints.
#[derive(Debug, Clone, Default)]
pub struct ConnectReport {
    pub base_url: String,
    /// Masked. The raw key is not a field, so no caller can print it by accident.
    pub api_key_display: String,
    pub configured: Vec<ToolResult>,
    pub skipped: Vec<String>,
    pub failed: Vec<String>,
    /// The dry-run rendering: one line per key the run would write.
    pub plan: Vec<String>,
    /// Set only when `--save` wrote one.
    pub saved_password_file: String,
}

impl ConnectReport {
    /// The single place the CLI turns a report into text, so the "never the
    /// password" property is checked in one place.
    pub fn summary(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        if !self.base_url.is_empty() {
            let _ = writeln!(out, "   Base URL: {}", self.base_url);
        }
        if !self.api_key_display.is_empty() {
            let _ = writeln!(out, "   API key: {}", self.api_key_display);
        }
        for tool in &self.configured {
            let note = if tool.changed { "" } else { " (already configured)" };
            let _ = writeln!(out, "   ✅ {}{note}", tool.id);
        }
        for id in &self.skipped {
            let _ = writeln!(
                out,
                "   ⏭  {id}: no model on the server — skipped (pass --model <model>)"
            );
        }
        for failure in &self.failed {
            let _ = writeln!(out, "   ❌ {failure}");
        }
        for line in &self.plan {
            let _ = writeln!(out, "   plan: {line}");
        }
        if !self.saved_password_file.is_empty() {
            let _ = writeln!(
                out,
                "   saved password: {} (plain text, mode 600)",
                self.saved_password_file
            );
        }
        out
    }
}

/// The parsed command line.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectArgs {
    pub url: String,
    pub tools: Vec<String>,
    pub model: String,
    pub tiers: BTreeMap<String, String>,
    pub api_key: String,
    pub key_name: String,
    pub reset: bool,
    pub save: bool,
    pub allow_insecure: bool,
    pub dry_run: bool,
}

const TIER_FLAGS: [&str; 4] = ["fable", "opus", "sonnet", "haiku"];

fn args_error(detail: String) -> ConnectError {
    ConnectError::new(Kind::InvalidUrl, detail)
}

/// Reads the command line. A password flag is refused by
/// `reject_password_flag` before this runs; the value is never stored.
pub fn parse_connect_args(argv: &[String]) -> Result<ConnectArgs, ConnectError> {
    let mut out = ConnectArgs::default();
    let mut index = 0;
    while index < argv.len() {
        let arg = argv[index].as_str();
        index += 1;
        let value = |index: &mut usize| -> Result<String, ConnectError> {
            let next = argv
                .get(*index)
                .ok_or_else(|| args_error(format!("missing value for {arg}")))?;
            *index += 1;
            Ok(next.clone())
        };
        match arg {
            "--" => return Ok(out),
            // The CLI renders the flag table; the library must not refuse these.
            "--help" | "-h" | "--print-env" => {}
            "--reset" => out.reset = true,
            "--save" => out.save = true,
            // Recorded so a library caller that only passes the flag does not
            // make requests it asked not to make.
            "--dry-run" => out.dry_run = true,
            "--allow-insecure" => out.allow_insecure = true,
            "--tools" => out.tools = value(&mut index)?.split(',').map(str::to_owned).collect(),
            "--model" => out.model = value(&mut index)?,
            "--api-key" => out.api_key = value(&mut index)?,
            "--key-name" => out.key_name = value(&mut index)?,
            _ if arg.starts_with("--") && arg.contains('=') => {
                let (name, tier_value) = arg.split_once('=').unwrap_or_default();
                let tier = name.trim_start_matches("--");
                if !TIER_FLAGS.contains(&tier) {
                    return Err(args_error(format!("unknown option {name:?}")));
                }
                out.tiers.insert(tier.to_owned(), tier_value.to_owned());
            }
            _ if arg.starts_with("--") => {
                let tier = arg.trim_start_matches("--");
                if !TIER_FLAGS.contains(&tier) {
                    return Err(args_error(format!("unknown option {arg:?}")));
                }
                let tier_value = value(&mut index)?;
                out.tiers.insert(tier.to_owned(), tier_value);
            }
            _ if arg.starts_with('-') => {
                return Err(args_error(format!("unknown option {arg:?}")));
            }
            _ if out.url.is_empty() => out.url = arg.to_owned(),
            _ => return Err(args_error(format!("unexpected argument {arg:?}"))),
        }
    }
    Ok(out)
}

/// Turns the typed names into adapters: "all" expands to every adapter in
/// declared order, duplicates are dropped keeping the first mention's position,
/// and an unknown name is an error rather than a silent skip.
fn resolve_all(names: &[String]) -> Result<Vec<Tool>, ConnectError> {
    let mut tools: Vec<Tool> = Vec::new();
    for name in names {
        let single;
        let found: &[Tool] = if name.trim().eq_ignore_ascii_case("all") {
            &ALL
        } else {
            single = [clientconfig::resolve(name)?];
            &single
        };
        for tool in found {
            if !tools.contains(tool) {
                tools.push(*tool);
            }
        }
    }
    Ok(tools)
}

fn resolve_home(home: &str) -> Result<String, ConnectError> {
    if !home.is_empty() {
        return Ok(home.to_owned());
    }
    let (variable, name) = if cfg!(windows) {
        ("USERPROFILE", "%userprofile%")
    } else {
        ("HOME", "$HOME")
    };
    match std::env::var(variable) {
        Ok(found) if !found.is_empty() => Ok(found),
        Ok(_) => Err(ConnectError::other("resolve home directory: empty result")),
        Err(_) => Err(ConnectError::other(format!(
            "resolve home directory: {name} is not defined"
        ))),
    }
}

/// claude takes its models per tier, and omp discovers every model the server
/// publishes, so neither needs one.
fn needs_connect_model(tool: Tool) -> bool {
    !matches!(tool, Tool::Claude | Tool::Omp)
}

/// The whole command. `argv` is the option list without the binary name. The
/// report is returned alongside the error, as Go does: the CLI prints what the
/// run did before it prints why it stopped.
pub async fn run_connect(
    argv: &[String],
    mut opts: ConnectOptions<'_>,
) -> (ConnectReport, Result<(), ConnectError>) {
    let mut report = ConnectReport::default();
    let result = connect(argv, &mut opts, &mut report).await;
    (report, result)
}

async fn connect(
    argv: &[String],
    opts: &mut ConnectOptions<'_>,
    report: &mut ConnectReport,
) -> Result<(), ConnectError> {
    reject_password_flag(argv)?;
    let args = parse_connect_args(argv)?;
    let dry_run = opts.dry_run || args.dry_run;
    if args.url.is_empty() && !args.reset {
        return Err(ConnectError::new(Kind::InvalidUrl, format!("{} connect <server-url>", binary_name())));
    }

    let names = if args.tools.is_empty() {
        vec!["claude".to_owned()]
    } else {
        args.tools.clone()
    };
    let tools = resolve_all(&names)?;
    let home = resolve_home(&opts.home)?;

    if args.reset {
        return connect_reset(&tools, &home, &args.url, report);
    }

    let endpoint = validate_connect_url(
        &args.url,
        &ConnectUrlOptions {
            allow_insecure: opts.allow_insecure || args.allow_insecure,
            dry_run,
            assert_public: opts.assert_public.clone(),
        },
    )
    .await?;
    let server = endpoint.url.clone();
    report.base_url = with_v1(&server);

    if dry_run {
        report.plan = connect_plan(&tools, &home, &server);
        if endpoint.step8_skipped {
            report.plan.push(DRY_RUN_STEP8_NOTICE.to_owned());
        }
        return Ok(());
    }

    let client = ConnectClient::new(opts.transport.clone(), &endpoint, opts.assert_public.clone());
    // --api-key is a library input too: spelling it in argv reaches the same
    // "skip the login" path as `ConnectOptions::api_key`.
    let mut api_key = [args.api_key.trim(), opts.api_key.trim()]
        .into_iter()
        .find(|key| !key.is_empty())
        .unwrap_or_default()
        .to_owned();
    let mut cookie = String::new();
    if api_key.is_empty() {
        (cookie, api_key) = api::connect_login(&client, &server, &args, opts, report).await?;
    }
    report.api_key_display = saved::mask_connect_key(&api_key);

    // The server's own model choices are best-effort: a server that will not
    // answer the dashboard route leaves the tables empty, which is the "keep the
    // client's own default" case.
    let server_models = api::connect_server_models(&client, &server, &cookie, &tools).await;
    let shared = server_models.get("opencode").cloned().unwrap_or_default();
    // One read for the whole run: claude is the only client with tiers.
    let claude_tiers = api::connect_claude_tiers(&client, &server, &cookie).await;
    for tool in tools {
        let mut model = args.model.clone();
        if model.is_empty() {
            model = server_models.get(tool.id()).cloned().unwrap_or_default();
        }
        if model.is_empty() {
            model = shared.clone();
        }
        if needs_connect_model(tool) && model.trim().is_empty() {
            report.skipped.push(tool.id().to_owned());
            continue;
        }
        let options = Options {
            home: home.clone(),
            base_url: server.clone(),
            api_key: api_key.clone(),
            model: model.trim().to_owned(),
            tiers: args.tiers.clone(),
            server_tiers: claude_tiers.clone(),
            ..Default::default()
        };
        match tool.apply(&options) {
            Ok(applied) => report.configured.push(ToolResult {
                id: tool.id().to_owned(),
                changed: applied.changed,
                backups: applied.backups,
            }),
            Err(error) => report.failed.push(format!("{}: {error}", tool.id())),
        }
    }
    if !report.failed.is_empty() {
        return Err(ConnectError::other(format!(
            "connect: {} tool(s) failed: {}",
            report.failed.len(),
            report.failed.join("; ")
        )));
    }
    if !report.skipped.is_empty() {
        return Err(ConnectError::other(format!(
            "connect: {} tool(s) skipped: {}",
            report.skipped.len(),
            report.skipped.join(", ")
        )));
    }
    Ok(())
}

/// Removes what a previous connect wrote. It prints nothing: the CLI renders
/// every report in one place.
fn connect_reset(tools: &[Tool], home: &str, server: &str, report: &mut ConnectReport) -> Result<(), ConnectError> {
    for tool in tools {
        let options = Options {
            home: home.to_owned(),
            // Tells the model name we wrote from one the user chose for another server.
            base_url: server.to_owned(),
            ..Default::default()
        };
        match tool.reset(&options) {
            Ok(reset) if reset.changed => report.configured.push(ToolResult {
                id: tool.id().to_owned(),
                changed: true,
                backups: reset.backups,
            }),
            Ok(_) => {}
            Err(error) => report.failed.push(format!("{}: {error}", tool.id())),
        }
    }
    if report.failed.is_empty() {
        Ok(())
    } else {
        Err(ConnectError::other(format!(
            "connect --reset: {} tool(s) failed",
            report.failed.len()
        )))
    }
}

/// What a run would write, without touching the disk. A client whose config
/// directory does not exist yet has nothing to plan.
fn connect_plan(tools: &[Tool], home: &str, server: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for tool in tools {
        let options = Options {
            home: home.to_owned(),
            base_url: server.to_owned(),
            ..Default::default()
        };
        let Ok(plans) = tool.plan(&options) else { continue };
        for plan in plans {
            for edit in &plan.edits {
                lines.push(format!("{}: {}", plan.file.path.display(), edit.path.join(".")));
            }
        }
    }
    lines
}

/// `connect` as the CLI runs it: the process environment and the user's home.
pub async fn run(out: &mut dyn Write, argv: &[String]) -> anyhow::Result<()> {
    run_with(out, argv, CliSeams::default()).await
}

/// What `run_with` takes from the process: injected, so a test never touches
/// the process's own environment, home or terminal.
#[derive(Default)]
pub struct CliSeams<'a> {
    pub env: Option<EnvFn>,
    pub home: &'a str,
    pub is_tty: Option<&'a dyn Fn() -> bool>,
}

pub async fn run_with(
    out: &mut dyn Write,
    argv: &[String],
    seams: CliSeams<'_>,
) -> anyhow::Result<()> {
    if has_flag(argv, "help") || has_flag(argv, "h") {
        write!(out, "{} connect <server-url> [options]\n\n{USAGE}", binary_name())?;
        return Ok(());
    }
    let opts = ConnectOptions {
        home: seams.home.to_owned(),
        env: seams.env,
        is_tty: seams.is_tty,
        out: Some(&mut *out),
        dry_run: has_flag(argv, "dry-run"),
        ..Default::default()
    };
    let (report, result) = run_connect(argv, opts).await;
    write!(out, "{}", report.summary())?;
    // The caller maps the error to exit 1, which is what a script checks.
    result?;
    if has_flag(argv, "reset") {
        return Ok(());
    }
    writeln!(out, "   Restart the tools for the change to take effect")?;
    if has_flag(argv, "print-env") {
        writeln!(out, "   export OPENAI_BASE_URL={}", report.base_url)?;
    }
    writeln!(
        out,
        "   Undo with: {} connect {} --reset --tools {}",
        binary_name(),
        report.base_url,
        flag_value(argv, "tools", "claude")
    )?;
    Ok(())
}
