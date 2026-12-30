use axum::{Json, Router, extract::State, routing::get};
use futures::{FutureExt, future::BoxFuture};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    panic::AssertUnwindSafe,
    path::PathBuf,
    sync::{Arc, LazyLock},
    time::Duration,
};

use crate::media::clientconfig::env;
use crate::{ApiState, system::process::ProcessRunner};

/// Per-tool installed/version shape the dashboard expects.
#[derive(Serialize, Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CliStatus {
    pub installed: bool,
    pub version: Option<String>,
    #[serde(rename = "hasBusbar")]
    pub has_busbar: bool,
}

/// One tool's status probe; an error or panic reports the tool as `null`.
pub(super) type Detector =
    Box<dyn Fn() -> BoxFuture<'static, Result<CliStatus, String>> + Send + Sync>;

const VERSION_TIMEOUT: Duration = Duration::from_secs(2);

enum Presence {
    /// Binary on `PATH`.
    Binary(&'static str),
    /// Config directory check (`cowork`).
    Dir(fn() -> bool),
    /// No check: the reference hardcodes installed (`copilot`).
    AlwaysOn,
}

struct ToolDef {
    id: &'static str,
    presence: Presence,
    has_version: bool,
    has_busbar: Option<fn() -> bool>,
}

const fn tool(id: &'static str, bin: &'static str) -> ToolDef {
    ToolDef {
        id,
        presence: Presence::Binary(bin),
        has_version: false,
        has_busbar: None,
    }
}

static TOOLS: LazyLock<Vec<ToolDef>> = LazyLock::new(|| {
    vec![
        ToolDef {
            has_version: true,
            has_busbar: Some(raphael_has_busbar),
            ..tool("raphael", "raphael")
        },
        ToolDef {
            has_busbar: Some(claude_has_busbar),
            ..tool("claude", "claude")
        },
        ToolDef {
            has_busbar: Some(codex_has_busbar),
            ..tool("codex", "codex")
        },
        ToolDef {
            has_busbar: Some(opencode_has_busbar),
            ..tool("opencode", "opencode")
        },
        ToolDef {
            has_busbar: Some(droid_has_busbar),
            ..tool("droid", "droid")
        },
        tool("openclaw", "openclaw"),
        ToolDef {
            has_busbar: Some(hermes_has_busbar),
            ..tool("hermes", "hermes")
        },
        ToolDef {
            presence: Presence::Dir(cowork_dir_ok),
            ..tool("cowork", "")
        },
        ToolDef {
            presence: Presence::AlwaysOn,
            ..tool("copilot", "")
        },
        ToolDef {
            has_busbar: Some(cline_has_busbar),
            ..tool("cline", "cline")
        },
        ToolDef {
            has_busbar: Some(kilo_has_busbar),
            ..tool("kilo", "kilo")
        },
        tool("deepseek-tui", "deepseek"),
        tool("jcode", "jcode"),
        tool("grok-build", "grok"),
        ToolDef {
            has_version: true,
            ..tool("devin", "devin")
        },
        ToolDef {
            has_busbar: Some(pi_has_busbar),
            ..tool("pi", "pi")
        },
        ToolDef {
            has_version: true,
            has_busbar: Some(omp_has_busbar),
            ..tool("omp", "omp")
        },
        ToolDef {
            has_busbar: Some(crush_has_busbar),
            ..tool("crush", "crush")
        },
        tool("forge", "forge"),
        tool("smelt", "smelt"),
        tool("codewhale", "codewhale"),
    ]
});

fn home() -> PathBuf {
    env::var("HOME")
        .or_else(|| env::var("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}
fn read(path: &str) -> Vec<u8> {
    fs::read(home().join(path)).unwrap_or_default()
}

static CLAUDE_BASE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#""(ANTHROPIC_BASE_URL|NINEROUTER_URL)"\s*:\s*"[^"]+""#).expect("regex")
});

fn env_set(name: &str) -> bool {
    env::var(name).is_some_and(|value| !value.to_string_lossy().trim().is_empty())
}

fn claude_config_has_busbar(raw: &[u8]) -> bool {
    let parsed: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
    ["ANTHROPIC_BASE_URL", "NINEROUTER_URL"].iter().any(|key| {
        parsed
            .pointer(&format!("/env/{key}"))
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    }) || CLAUDE_BASE_URL.is_match(&String::from_utf8_lossy(raw))
}

fn claude_has_busbar() -> bool {
    env_set("ANTHROPIC_BASE_URL")
        || env_set("NINEROUTER_URL")
        || [".claude/settings.json", ".claude.json"]
            .into_iter()
            .any(|file| claude_config_has_busbar(&read(file)))
}

/// Whether the file carries our entry, under the current name or the one the 9Router builds wrote.
fn mentions(path: &str, names: [&str; 2]) -> bool {
    let bytes = read(path);
    let text = String::from_utf8_lossy(&bytes);
    names.iter().any(|name| text.contains(name))
}

fn codex_has_busbar() -> bool {
    let bytes = read(".codex/config.toml");
    let text = String::from_utf8_lossy(&bytes);
    ["busbar", "9router"].iter().any(|name| {
        text.contains(&format!("model_provider = \"{name}\"")) || text.contains(&format!("[model_providers.{name}]"))
    })
}

fn opencode_has_busbar() -> bool {
    mentions(".config/opencode/opencode.json", ["\"busbar\"", "\"9router\""])
}

fn droid_has_busbar() -> bool {
    mentions(".factory/settings.json", ["\"custom:Busbar", "\"custom:9Router"])
}

fn crush_has_busbar() -> bool {
    mentions(".config/crush/crush.json", ["\"busbar\"", "\"9router\""])
}

/// Cline and Kilo have one unnamed slot for an OpenAI-compatible server.
fn cline_has_busbar() -> bool {
    let state: Value = serde_json::from_slice(&read(".cline/data/globalState.json")).unwrap_or_default();
    ["actModeApiProvider", "planModeApiProvider"].iter().any(|mode| state[mode] == "openai")
        && state["openAiBaseUrl"].as_str().is_some_and(|url| !url.trim().is_empty())
}

fn kilo_has_busbar() -> bool {
    let state: Value = serde_json::from_slice(&read(".local/share/kilo/auth.json")).unwrap_or_default();
    let auth = &state["auth"];
    auth["9router"].is_object() || auth["openai-compatible"]["baseUrl"].as_str().is_some_and(|url| !url.trim().is_empty())
}

fn omp_has_busbar() -> bool {
    mentions(".omp/agent/models.yml", ["busbar", "9router"])
}

fn hermes_has_busbar() -> bool {
    super::tools_hermes::default_home_has_busbar()
}

/// Default and named profile configs of Raphael, which keeps the Hermes model
/// YAML and profile-directory contracts.
fn raphael_has_busbar() -> bool {
    let root = env::var("RAPHAEL_HOME")
        .map(|value| value.to_string_lossy().trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join(".raphael"));
    let mut paths = vec![root.join("config.yaml")];
    paths.extend(
        super::tools_hermes::profile_dir_names(&root.join("profiles"))
            .into_iter()
            .map(|name| root.join("profiles").join(name).join("config.yaml")),
    );
    paths.iter().any(|path| {
        fs::read_to_string(path).is_ok_and(|text| super::tools_hermes::text_has_busbar(&text))
    })
}

fn cowork_dir_ok() -> bool {
    [
        "Library/Application Support/Claude-3p",
        "Library/Application Support/Claude",
    ]
    .iter()
    .any(|path| home().join(path).is_dir())
}

fn pi_has_busbar() -> bool {
    let files = [".pi/agent/models.json", ".pi/models.json"];
    files.iter().any(|file| {
        let parsed: Value = serde_json::from_slice(&read(file)).unwrap_or(Value::Null);
        ["/providers/busbar/baseUrl", "/providers/9router/baseUrl"]
            .iter()
            .filter_map(|path| parsed.pointer(path).and_then(Value::as_str))
            .any(|value| !value.trim().is_empty())
            || parsed
                .pointer("/providers")
                .and_then(Value::as_object)
                .is_some_and(|providers| {
                    providers.values().any(|provider| {
                        provider
                            .get("baseUrl")
                            .and_then(Value::as_str)
                            .is_some_and(|url| url.contains("20128") || url.contains("20130"))
                    })
                })
    })
}

async fn bin_version(runner: &dyn ProcessRunner, bin: &str) -> Option<String> {
    let output = runner
        .run(bin, &["--version".to_owned()], VERSION_TIMEOUT)
        .await
        .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .lines()
        .next()
        .map(str::to_owned)
        .filter(|line| !line.is_empty())
}

impl ToolDef {
    fn detector(&'static self, runner: Arc<dyn ProcessRunner>) -> Detector {
        Box::new(move || {
            let runner = runner.clone();
            async move {
                let has = || self.has_busbar.is_some_and(|probe| probe());
                match self.presence {
                    Presence::AlwaysOn => Ok(CliStatus {
                        installed: true,
                        version: None,
                        has_busbar: has(),
                    }),
                    Presence::Dir(check) => {
                        let installed = check();
                        Ok(CliStatus {
                            installed,
                            version: None,
                            has_busbar: installed && has(),
                        })
                    }
                    Presence::Binary(bin) => {
                        let has_busbar = has();
                        if runner.find(bin).is_none() && !has_busbar {
                            return Ok(CliStatus::default());
                        }
                        let version = if self.has_version {
                            bin_version(runner.as_ref(), bin).await
                        } else {
                            None
                        };
                        Ok(CliStatus {
                            installed: true,
                            version,
                            has_busbar,
                        })
                    }
                }
            }
            .boxed()
        })
    }
}

/// Detection map for every known tool.
pub(super) fn cli_detectors(runner: &Arc<dyn ProcessRunner>) -> BTreeMap<&'static str, Detector> {
    TOOLS
        .iter()
        .map(|tool| (tool.id, tool.detector(runner.clone())))
        .collect()
}

/// Runs each detector under a per-tool try/catch: an error or panic maps to `None`.
pub(super) async fn detect_all(
    detectors: &BTreeMap<&'static str, Detector>,
) -> BTreeMap<String, Option<CliStatus>> {
    let mut out = BTreeMap::new();
    for (id, detector) in detectors {
        out.insert((*id).to_owned(), run_detector(detector).await);
    }
    out
}

async fn run_detector(detector: &Detector) -> Option<CliStatus> {
    let future = std::panic::catch_unwind(AssertUnwindSafe(detector)).ok()?;
    AssertUnwindSafe(future).catch_unwind().await.ok()?.ok()
}

/// Whether the named tool has Busbar configured.
pub(super) fn has_busbar(id: &str) -> bool {
    TOOLS
        .iter()
        .find(|tool| tool.id == id)
        .and_then(|tool| tool.has_busbar)
        .is_some_and(|probe| probe())
}
async fn all_statuses(State(state): State<ApiState>) -> Json<BTreeMap<String, Option<CliStatus>>> {
    Json(detect_all(&cli_detectors(&state.process_runner)).await)
}
pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/cli-tools/all-statuses", get(all_statuses))
}

/// Engine-group alias the Go router registers beside the dashboard route.
pub(super) fn engine_routes() -> Router<ApiState> {
    Router::new().route("/cli-tools/all-statuses", get(all_statuses))
}
#[cfg(test)]
#[path = "tools_status_ports.rs"]
mod ports;
