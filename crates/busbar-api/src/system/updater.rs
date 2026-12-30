//! Updates of a global npm installation: what the registry offers, the install itself, and the
//! optional loop that does it unattended.

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, LazyLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::process::Command;

use crate::ApiState;
use busbar_core::config::NPM_PACKAGE;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const PACKAGE: &str = "busbar-ai";
/// `/api/version/check` needs no login, so callers share one registry answer for this long.
const CHECK_REUSE: Duration = Duration::from_secs(300);
const AUTO_FIRST_DELAY: Duration = Duration::from_secs(60);
const AUTO_INTERVAL: Duration = Duration::from_secs(6 * 3600);
/// How long an unattended restart waits for a moment without chat requests.
const QUIET_WAIT: Duration = Duration::from_secs(600);
const NPM_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    current_version: String,
    latest_version: String,
    has_update: bool,
    /// Whether this process can install the update itself; `update_hint` says why not.
    can_update: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    update_hint: String,
    os: String,
    arch: String,
    checked_at: String,
}

static LAST_CHECK: LazyLock<RwLock<Option<(UpdateInfo, Instant)>>> =
    LazyLock::new(|| RwLock::new(None));
/// Held while npm replaces the files.
static UPDATING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn update_info(latest: &str) -> UpdateInfo {
    let update_hint = NpmInstall::of_this_process().err().unwrap_or_default();
    UpdateInfo {
        current_version: CURRENT_VERSION.to_owned(),
        latest_version: latest.to_owned(),
        has_update: compare_versions(latest, CURRENT_VERSION).is_gt(),
        can_update: update_hint.is_empty(),
        update_hint,
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        checked_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    }
}

fn cached_info() -> Option<(UpdateInfo, Instant)> {
    LAST_CHECK
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Asks the registry npm itself would use and remembers the answer.
async fn check_npm(http: &reqwest::Client) -> Result<UpdateInfo, String> {
    let registry = std::env::var("npm_config_registry")
        .ok()
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| "https://registry.npmjs.org".into());
    let info = update_info(&newest_version(http, &registry, CURRENT_VERSION).await?);
    *LAST_CHECK
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((info.clone(), Instant::now()));
    Ok(info)
}

/// The version to run after `current`: a stable build follows `latest`, a beta also takes betas.
async fn newest_version(http: &reqwest::Client, registry: &str, current: &str) -> Result<String, String> {
    #[derive(Deserialize)]
    struct Tags {
        latest: Option<String>,
        beta: Option<String>,
    }
    let url = format!("{}/-/package/{PACKAGE}/dist-tags", registry.trim_end_matches('/'));
    let response = http
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("npm registry HTTP {}", response.status().as_u16()));
    }
    let tags: Tags = response.json().await.map_err(|error| error.to_string())?;
    let beta = tags.beta.filter(|_| !parse_version(current).1.is_empty());
    tags.latest
        .into_iter()
        .chain(beta)
        // The version becomes part of an npm package spec, where "file:" or a URL means another source.
        .filter(|version| {
            version.starts_with(|c: char| c.is_ascii_digit())
                && version.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
        })
        .max_by(|a, b| compare_versions(a, b))
        .ok_or_else(|| "the npm registry named no version".into())
}

/// A global npm installation (`<prefix>/lib/node_modules/busbar-ai`) this process may replace.
struct NpmInstall {
    prefix: PathBuf,
    exe: PathBuf,
}

impl NpmInstall {
    fn of(exe: &Path) -> Option<Self> {
        let package = exe
            .ancestors()
            .find(|dir| dir.ends_with(format!("lib/node_modules/{PACKAGE}")))?;
        Some(Self {
            prefix: package.ancestors().nth(3)?.to_owned(),
            exe: exe.to_owned(),
        })
    }

    fn of_this_process() -> Result<Self, String> {
        if cfg!(windows) {
            return Err(format!("Windows cannot replace a running Busbar. Run busbar stop, then npm install -g {NPM_PACKAGE}."));
        }
        let exe = busbar_core::platform::self_executable().map_err(|error| error.to_string())?;
        let install = Self::of(&exe).ok_or(
            "Only a Busbar installed with npm install -g can update itself. Update this one the way it was installed.",
        )?;
        let writable = |dir: PathBuf| tempfile::tempfile_in(dir).is_ok();
        if !writable(install.prefix.join("lib/node_modules")) || !writable(install.prefix.join("bin")) {
            return Err(format!("Busbar may not write to the npm folder. Run sudo npm install -g {NPM_PACKAGE}, then restart Busbar."));
        }
        Ok(install)
    }

    /// The version npm has on disk, which a manual update moves ahead of the running one.
    fn version_on_disk(&self) -> Option<String> {
        let manifest = self.prefix.join("lib/node_modules").join(PACKAGE).join("package.json");
        let manifest: Value = serde_json::from_slice(&std::fs::read(manifest).ok()?).ok()?;
        manifest["version"].as_str().map(str::to_owned)
    }

    /// npm downloads, checks the registry's digest and swaps the files.
    async fn npm_install(&self, version: &str) -> Result<(), String> {
        // A service has a short PATH; node and npm usually sit beside the busbar command.
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        let path = std::iter::once(self.prefix.join("bin")).chain(std::env::split_paths(&inherited));
        let mut command = Command::new("npm");
        command
            .args(["install", "-g", "--ignore-scripts", "--include=optional", "--no-audit", "--no-fund", "--loglevel=error"])
            .arg("--prefix")
            .arg(&self.prefix)
            .arg(format!("{PACKAGE}@{version}"))
            .env("PATH", std::env::join_paths(path).map_err(|error| error.to_string())?)
            .current_dir(&self.prefix);
        run(command, NPM_TIMEOUT).await.map(drop).map_err(|error| format!("npm install failed: {error}"))
    }

    /// Installs `version`. One that does not start is swapped back for the running version.
    async fn update_to(&self, version: &str) -> Result<(), String> {
        self.npm_install(version).await?;
        let mut probe = Command::new(&self.exe);
        probe.arg("--version");
        let problem = match run(probe, Duration::from_secs(30)).await {
            Ok(answer) if answer.split_whitespace().last() == Some(version) => return Ok(()),
            Ok(answer) => format!("version {version} calls itself {:?}", answer.trim()),
            Err(error) => format!("version {version} does not start: {error}"),
        };
        Err(match self.npm_install(CURRENT_VERSION).await {
            Ok(()) => format!("{problem}. Version {CURRENT_VERSION} was put back"),
            Err(error) => format!("{problem}. Putting version {CURRENT_VERSION} back failed too: {error}"),
        })
    }
}

/// Runs to the end or the time limit; returns stdout, or the end of stderr as the error.
async fn run(mut command: Command, limit: Duration) -> Result<String, String> {
    let output = command.stdin(Stdio::null()).kill_on_drop(true).output();
    let output = tokio::time::timeout(limit, output)
        .await
        .map_err(|_| format!("no answer after {} seconds", limit.as_secs()))?
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = stderr.lines().filter(|line| !line.trim().is_empty()).collect();
    Err(format!("{} {}", output.status, lines[lines.len().saturating_sub(6)..].join(" ")))
}

fn auto_update_enabled(state: &ApiState) -> bool {
    state.config.cli.auto_update
        || busbar_db::settings::get_settings(&state.db).is_ok_and(|settings| settings.auto_update)
}

/// Installs new versions by itself while the setting, `--auto-update` or `AUTO_UPDATE` asks for it.
pub fn start_auto_update(state: ApiState) {
    // An update moves the file away, after which the system no longer names this process's path.
    let _ = busbar_core::platform::self_executable();
    let mut shutdown = state.shutdown.subscribe();
    tokio::spawn(async move {
        tokio::select! {
            _ = shutdown.recv() => {}
            () = auto_update_loop(&state) => {}
        }
    });
}

async fn auto_update_loop(state: &ApiState) {
    tokio::time::sleep(AUTO_FIRST_DELAY).await;
    loop {
        if auto_update_enabled(state)
            && let Err(error) = auto_update_pass(state).await
        {
            tracing::warn!("[UPDATE] {error}");
        }
        tokio::time::sleep(AUTO_INTERVAL).await;
    }
}

async fn auto_update_pass(state: &ApiState) -> Result<(), String> {
    let install = NpmInstall::of_this_process()?;
    let info = check_npm(&state.http).await?;
    let version = info.latest_version;
    // Already on disk: someone updated by hand and restarts when it suits them.
    if !info.has_update || install.version_on_disk().as_deref() == Some(version.as_str()) {
        return Ok(());
    }
    {
        let Ok(_turn) = UPDATING.try_lock() else { return Ok(()) };
        tracing::info!("[UPDATE] installing {version}");
        install.update_to(&version).await?;
    }
    tracing::info!("[UPDATE] {version} installed, restarting when no chat request is running");
    let give_up = Instant::now() + QUIET_WAIT;
    while !state.chat.tracker.running().is_empty() && Instant::now() < give_up {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    super::restart::restart_now(state).await
}

/// What the init system reports about the autostart entry (Go `service.Info`).
#[derive(Clone, Copy, Debug, Default)]
pub struct Supervisor {
    /// The backend keeps the service alive after it exits: systemd user, launchd, OpenRC or
    /// runit. Cron and the Windows logon entries launch the gateway once and never bring it back.
    pub restarts_on_exit: bool,
    pub active: bool,
    /// The backend could not be interrogated, so `active` carries no information.
    pub active_unknown: bool,
}

#[async_trait::async_trait]
pub trait RestartHook: Send + Sync {
    async fn restart_after_drain(&self) -> Result<(), String>;

    /// The autostart entry in effect, if any. Blocking: it may interrogate the init system.
    fn supervisor(&self) -> Option<Supervisor> {
        None
    }

    /// Whether this process can replace itself; the error says why not.
    fn self_restart_supported(&self) -> Result<(), String> {
        Ok(())
    }
}

static RESTART_HOOK: LazyLock<RwLock<Option<Arc<dyn RestartHook>>>> =
    LazyLock::new(|| RwLock::new(None));
static RESTART_AFTER_DRAIN: AtomicBool = AtomicBool::new(false);

pub fn register_restart_hook(hook: Arc<dyn RestartHook>) {
    *RESTART_HOOK.write().expect("restart hook lock") = Some(hook);
}

pub(super) fn registered_restart_hook() -> Option<Arc<dyn RestartHook>> {
    RESTART_HOOK.read().expect("restart hook lock").clone()
}

pub fn request_restart_after_drain() {
    RESTART_AFTER_DRAIN.store(true, Ordering::Release);
}

pub async fn run_after_drain() -> Result<(), String> {
    if !RESTART_AFTER_DRAIN.swap(false, Ordering::AcqRel) {
        return Ok(());
    }
    let hook = RESTART_HOOK.read().expect("restart hook lock").clone();
    if let Some(hook) = hook {
        hook.restart_after_drain().await
    } else {
        Ok(())
    }
}

fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    let (left_core, left_pre) = parse_version(left);
    let (right_core, right_pre) = parse_version(right);
    left_core
        .cmp(&right_core)
        .then_with(|| compare_prerelease(&left_pre, &right_pre))
}

fn parse_version(version: &str) -> ([u64; 3], Vec<&str>) {
    let version = version.trim().strip_prefix('v').unwrap_or(version.trim());
    let version = version.split('+').next().unwrap_or_default();
    let (core, prerelease) = version.split_once('-').unwrap_or((version, ""));
    let mut components = core.split('.');
    let core = std::array::from_fn(|_| {
        components
            .next()
            .and_then(|component| component.parse().ok())
            .unwrap_or(0)
    });
    let prerelease = prerelease
        .split('.')
        .filter(|part| !part.is_empty())
        .collect();
    (core, prerelease)
}

fn compare_prerelease(left: &[&str], right: &[&str]) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    match (left.is_empty(), right.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => return Ordering::Greater,
        (false, true) => return Ordering::Less,
        (false, false) => {}
    }
    for (left, right) in left.iter().zip(right) {
        let left_number = left.parse::<u64>().ok();
        let right_number = right.parse::<u64>().ok();
        let ordering = match (left_number, right_number) {
            (Some(left), Some(right)) => left.cmp(&right),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => left.cmp(right),
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
    left.len().cmp(&right.len())
}

pub(super) fn public_routes() -> Router<ApiState> {
    Router::new()
        .route("/version", get(version))
        .route("/api/version", get(version))
        .route("/api/version/status", get(status))
        .route("/api/version/check", get(check))
}
pub(super) fn admin_routes() -> Router<ApiState> {
    Router::new()
        .route("/api/version/update", post(update))
        .route("/api/version/auto-update", post(auto_update))
}
async fn status(State(state): State<ApiState>) -> Response {
    let mut body = json!(version_info());
    body["autoUpdateEnabled"] = json!(auto_update_enabled(&state));
    body["updateInProgress"] = json!(UPDATING.try_lock().is_err());
    Json(body).into_response()
}
fn version_info() -> UpdateInfo {
    cached_info().map_or_else(|| update_info(CURRENT_VERSION), |(info, _)| info)
}
/// `GET /version`, `/api/version`: the last update check, or the running version.
async fn version() -> Response {
    Json(version_info()).into_response()
}
async fn check(State(state): State<ApiState>) -> Response {
    if let Some((info, at)) = cached_info()
        && at.elapsed() < CHECK_REUSE
    {
        return Json(info).into_response();
    }
    match check_npm(&state.http).await {
        Ok(info) => Json(info).into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error":format!("check update failed: {error}")})),
        )
            .into_response(),
    }
}
/// Installs the newest version and restarts into it. The answer comes once the files are in place.
async fn update(State(state): State<ApiState>) -> Response {
    let refuse = |status: StatusCode, error: String| (status, Json(json!({"error": error}))).into_response();
    let install = match NpmInstall::of_this_process() {
        Ok(install) => install,
        Err(hint) => return refuse(StatusCode::BAD_REQUEST, hint),
    };
    let Ok(turn) = UPDATING.try_lock() else {
        return refuse(StatusCode::CONFLICT, "An update is already running.".into());
    };
    // Its own task: a browser that goes away must not stop npm half way.
    let work = tokio::spawn(async move {
        let _turn = turn;
        let info = check_npm(&state.http).await?;
        if info.has_update {
            install.update_to(&info.latest_version).await?;
            super::restart::restart_now(&state).await?;
        }
        Ok::<_, String>((info.latest_version, info.has_update))
    });
    match work.await.unwrap_or_else(|error| Err(error.to_string())) {
        Ok((version, restarting)) => {
            Json(json!({"success": true, "version": version, "restarting": restarting})).into_response()
        }
        Err(error) => refuse(StatusCode::INTERNAL_SERVER_ERROR, error),
    }
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct AutoUpdateRequest {
    enabled: bool,
}
async fn auto_update(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let Ok(request) = serde_json::from_slice::<AutoUpdateRequest>(&body) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":{"message":"invalid request body","type":"invalid_request_error","code":"bad_request"}})),
        )
            .into_response();
    };
    if request.enabled
        && let Err(hint) = NpmInstall::of_this_process()
    {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": hint}))).into_response();
    }
    let repo = state.repo.clone();
    let saved = tokio::task::spawn_blocking(move || {
        let mut settings = repo.get_settings_raw()?;
        settings.insert("autoUpdate".into(), Value::Bool(request.enabled));
        repo.update_settings_raw(&settings)
    })
    .await;
    if !matches!(saved, Ok(Ok(()))) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"error":"failed to save auto-update setting"})),
        )
            .into_response();
    }
    Json(json!({"success":true,"autoUpdateEnabled":auto_update_enabled(&state)})).into_response()
}

#[cfg(test)]
#[path = "updater_go_tests.rs"]
mod go_tests;

#[cfg(test)]
mod handler_tests {
    use super::*;
    use crate::admin::test_support::test_state;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    async fn send(state: &ApiState, method: &str, uri: &str, body: &str) -> (StatusCode, Value) {
        let routes = crate::routes();
        let app = routes.public.merge(routes.admin).with_state(state.clone());
        let response = app
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_owned()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    /// Serves `answer` as JSON for any path on a loopback port; returns the base URL.
    async fn registry(answer: Value) -> String {
        let app = axum::Router::new().fallback(move || {
            let answer = answer.clone();
            async move { Json(answer) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        url
    }

    /// The test binary is no npm installation, so nothing may start an install or save the switch.
    #[tokio::test]
    async fn a_binary_npm_did_not_install_refuses_to_update_itself() {
        let (_file, state) = test_state();
        for (uri, body) in [
            ("/api/version/update", "{}"),
            ("/api/version/auto-update", r#"{"enabled":true}"#),
        ] {
            let (status, answer) = send(&state, "POST", uri, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
            assert!(answer["error"].as_str().unwrap().contains("npm install -g"), "{answer}");
        }
        let (_, status) = send(&state, "GET", "/api/version/status", "").await;
        assert_eq!(status["autoUpdateEnabled"], false, "{status}");
        assert_eq!(status["canUpdate"], false, "{status}");
        assert_eq!(status["currentVersion"], CURRENT_VERSION, "{status}");
    }

    #[tokio::test]
    async fn a_stable_build_never_moves_to_a_beta() {
        let http = reqwest::Client::new();
        for (tags, current, expected) in [
            (json!({"latest":"1.0.80","beta":"2.0.0-beta.6"}), "2.0.0-beta.5", "2.0.0-beta.6"),
            (json!({"latest":"2.0.0","beta":"2.0.0-beta.6"}), "2.0.0-beta.5", "2.0.0"),
            (json!({"latest":"2.0.0","beta":"2.1.0-beta.1"}), "2.0.0", "2.0.0"),
            (json!({"latest":"2.0.0","beta":"file:/tmp/x"}), "2.0.0-beta.5", "2.0.0"),
        ] {
            let url = registry(tags.clone()).await;
            assert_eq!(newest_version(&http, &url, current).await.as_deref(), Ok(expected), "{current} with {tags}");
        }
        let url = registry(json!({})).await;
        assert!(newest_version(&http, &url, "2.0.0").await.is_err());
    }

    #[test]
    fn only_a_global_npm_installation_has_a_prefix() {
        let native = "node_modules/busbar-ai/node_modules/busbar-ai-native-linux-x64/native/busbar";
        let prefix = |path: &str| NpmInstall::of(Path::new(path)).map(|install| install.prefix);
        assert_eq!(prefix(&format!("/home/a/.nvm/v22/lib/{native}")), Some("/home/a/.nvm/v22".into()));
        // A project dependency, an npx cache and a copied binary belong to someone else.
        for other in [format!("/srv/app/{native}"), format!("/home/a/.npm/_npx/1f/{native}"), "/opt/busbar/native/busbar".into()] {
            assert_eq!(prefix(&other), None, "{other}");
        }
    }
}
