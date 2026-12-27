use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    sync::{
        Arc, LazyLock, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::ApiState;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
static AUTO_UPDATE: AtomicBool = AtomicBool::new(false);
static UPDATE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInfo {
    current_version: String,
    latest_version: String,
    has_update: bool,
    download_url: String,
    release_notes: String,
    /// Go reports its toolchain here; the field stays so the dashboard keeps its key.
    go_version: String,
    os: String,
    arch: String,
    checked_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    sha256: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    source: String,
}

/// Last successful `/api/version/check` (Go `updater.cachedInfo` plus `lastCheckTime`).
static LAST_CHECK: LazyLock<RwLock<Option<(UpdateInfo, String)>>> =
    LazyLock::new(|| RwLock::new(None));

fn default_info() -> UpdateInfo {
    UpdateInfo {
        current_version: CURRENT_VERSION.to_owned(),
        latest_version: CURRENT_VERSION.to_owned(),
        has_update: false,
        download_url: String::new(),
        release_notes: String::new(),
        go_version: "rustc".into(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        checked_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        sha256: String::new(),
        source: String::new(),
    }
}

fn cached_info() -> Option<(UpdateInfo, String)> {
    LAST_CHECK
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<ReleaseAsset>,
}
#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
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

#[derive(Clone)]
pub struct SelfUpdater {
    http: reqwest::Client,
    api_base: String,
    repository: String,
    /// Version manifest consulted before the Releases API; `None` skips that channel.
    manifest_url: Option<String>,
    executable: PathBuf,
}
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Manifest {
    version: String,
    latest_version: String,
    download_url: String,
    download_urls: std::collections::HashMap<String, String>,
    release_notes: String,
    sha256: String,
}
impl SelfUpdater {
    pub fn with_manifest(mut self, url: impl Into<String>) -> Self {
        let url = url.into();
        self.manifest_url = (!url.is_empty()).then_some(url);
        self
    }

    pub fn new(
        http: reqwest::Client,
        api_base: impl Into<String>,
        repository: impl Into<String>,
        executable: PathBuf,
    ) -> Self {
        Self {
            http,
            api_base: api_base.into().trim_end_matches('/').to_owned(),
            repository: repository.into(),
            manifest_url: None,
            executable,
        }
    }
    /// Manifest first, Releases API second (Go `updater.CheckUpdate`). A manifest that advertises
    /// an update without a digest is only a lead; the version it names stays pinned.
    async fn check(&self) -> Result<UpdateInfo, String> {
        if self.manifest_url.is_none() && self.repository.is_empty() {
            return Err("no update source configured".into());
        }
        let manifest = match &self.manifest_url {
            Some(url) => self.check_manifest(url).await,
            None => Err("no manifest channel configured".to_owned()),
        };
        if let Ok(info) = &manifest
            && (!info.sha256.is_empty() || !info.has_update)
        {
            return Ok(info.clone());
        }
        let github = if self.repository.is_empty() {
            Err("no repo channel configured".to_owned())
        } else {
            self.check_github().await
        };
        match (github, manifest) {
            (Ok(feed), Ok(mut pinned)) if pinned.has_update => {
                if feed.latest_version == pinned.latest_version {
                    pinned.sha256 = feed.sha256;
                    if pinned.download_url.is_empty() {
                        pinned.download_url = feed.download_url;
                    }
                }
                Ok(pinned)
            }
            (Ok(feed), _) => Ok(feed),
            (Err(_), Ok(info)) => Ok(info),
            (Err(github), Err(manifest)) => Err(format!(
                "check update failed: manifest error ({manifest}), github releases error ({github})"
            )),
        }
    }
    async fn check_manifest(&self, url: &str) -> Result<UpdateInfo, String> {
        let response = self
            .http
            .get(url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if response.status().as_u16() != 200 {
            return Err(format!("manifest HTTP {}", response.status().as_u16()));
        }
        let body = response.bytes().await.map_err(|error| error.to_string())?;
        let remote: Manifest = serde_json::from_slice(&body[..body.len().min(1 << 20)])
            .map_err(|error| error.to_string())?;
        let version = if remote.latest_version.is_empty() {
            &remote.version
        } else {
            &remote.latest_version
        };
        if version.is_empty() {
            return Err("manifest missing version field".into());
        }
        let latest = version.trim_start_matches('v').to_owned();
        let platform = format!("{}_{}", std::env::consts::OS, std::env::consts::ARCH);
        let download_url = remote
            .download_urls
            .get(&platform)
            .filter(|url| !url.is_empty())
            .or_else(|| {
                remote
                    .download_urls
                    .get("default")
                    .filter(|url| !url.is_empty())
            })
            .cloned()
            .unwrap_or(remote.download_url);
        Ok(UpdateInfo {
            current_version: CURRENT_VERSION.into(),
            has_update: compare_versions(&latest, CURRENT_VERSION).is_gt(),
            latest_version: latest,
            download_url,
            release_notes: remote.release_notes,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            checked_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            sha256: remote.sha256,
            go_version: "rustc".into(),
            source: "manifest".into(),
        })
    }
    async fn check_github(&self) -> Result<UpdateInfo, String> {
        let url = format!(
            "{}/repos/{}/releases/latest",
            self.api_base, self.repository
        );
        let response = self
            .http
            .get(url)
            .timeout(Duration::from_secs(10))
            .header("accept", "application/vnd.github.v3+json")
            .header("user-agent", format!("rs-router/{CURRENT_VERSION}"))
            .send()
            .await
            .map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!(
                "GitHub releases HTTP {}",
                response.status().as_u16()
            ));
        }
        let release = response
            .json::<Release>()
            .await
            .map_err(|error| error.to_string())?;
        let latest = release.tag_name.trim_start_matches('v').to_owned();
        let asset = release.assets.iter().find(|asset| {
            asset_matches(&asset.name, std::env::consts::OS, std::env::consts::ARCH)
                && !asset.name.to_ascii_lowercase().contains("sha256")
        });
        let download_url = asset
            .map(|asset| asset.browser_download_url.clone())
            .unwrap_or_default();
        let checksum_url = release
            .assets
            .iter()
            .find(|asset| asset.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
            .map(|asset| asset.browser_download_url.clone());
        let sha256 = if let Some(url) = checksum_url {
            match self
                .http
                .get(url)
                .timeout(Duration::from_secs(10))
                .send()
                .await
            {
                Ok(response) if response.status().is_success() => response
                    .text()
                    .await
                    .ok()
                    .and_then(|text| checksum_for(&text, &download_url))
                    .unwrap_or_default(),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        Ok(UpdateInfo {
            current_version: CURRENT_VERSION.into(),
            has_update: compare_versions(&latest, CURRENT_VERSION).is_gt(),
            latest_version: latest,
            download_url,
            release_notes: release.body,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            checked_at: chrono::Utc::now().to_rfc3339(),
            sha256,
            go_version: "rustc".into(),
            source: "github_releases".into(),
        })
    }
    async fn update(&self, state: &ApiState) -> Response {
        if self.manifest_url.is_none() && self.repository.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"no update source configured"})),
            )
                .into_response();
        }
        if UPDATE_IN_PROGRESS.swap(true, Ordering::AcqRel) {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error":"update already in progress"})),
            )
                .into_response();
        }
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                UPDATE_IN_PROGRESS.store(false, Ordering::Release);
            }
        }
        let _reset = Reset;
        let info = match self.check().await {
            Ok(value) => value,
            Err(error) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error":format!("check update failed: {error}")})),
                )
                    .into_response();
            }
        };
        if !info.has_update {
            return (StatusCode::OK, Json(json!({"status":"up_to_date","message":"rs-router is already on the latest version","version":info.current_version}))).into_response();
        }
        if !asset_file_name(&info.download_url).is_some_and(|name| name.starts_with("rs-router"))
            || info.sha256.is_empty()
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"error":"no verified update asset for this platform"})),
            )
                .into_response();
        }
        let downloaded = match self
            .http
            .get(&info.download_url)
            .timeout(Duration::from_secs(120))
            .send()
            .await
        {
            Ok(response) if response.status().is_success() => match response.bytes().await {
                Ok(bytes) => bytes,
                Err(error) => {
                    return (
                        StatusCode::BAD_GATEWAY,
                        Json(json!({"error":error.to_string()})),
                    )
                        .into_response();
                }
            },
            Ok(response) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error":format!("download HTTP {}",response.status().as_u16())})),
                )
                    .into_response();
            }
            Err(error) => {
                return (
                    StatusCode::BAD_GATEWAY,
                    Json(json!({"error":error.to_string()})),
                )
                    .into_response();
            }
        };
        if hex::encode(Sha256::digest(&downloaded)) != info.sha256 {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error":"update checksum mismatch"})),
            )
                .into_response();
        }
        let destination = self.executable.clone();
        let bytes = downloaded.to_vec();
        let installed =
            tokio::task::spawn_blocking(move || atomic_replace(&destination, &bytes)).await;
        if !matches!(installed, Ok(Ok(()))) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error":"failed to install update"})),
            )
                .into_response();
        }
        let draining = state.draining.clone();
        let shutdown = state.shutdown.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(1)).await;
            request_restart_after_drain();
            draining.store(true, Ordering::SeqCst);
            let _ = shutdown.send(());
        });
        (StatusCode::OK, Json(json!({"status":"updated","message":"Update installed successfully. Process is restarting...","version":info.latest_version}))).into_response()
    }
}

fn checksum_for(contents: &str, asset_url: &str) -> Option<String> {
    let name = asset_file_name(asset_url)?;
    contents.lines().find_map(|line| {
        let (digest, file) = parse_checksum_line(line)?;
        (file == name).then(|| digest.to_ascii_lowercase())
    })
}

fn asset_file_name(download_url: &str) -> Option<&str> {
    let path = download_url.split(['?', '#']).next()?;
    let path = path.strip_suffix('/').unwrap_or(path);
    path.rsplit('/').next()
}

fn parse_checksum_line(line: &str) -> Option<(&str, &str)> {
    let mut fields = line.split_whitespace();
    let digest = fields.next()?;
    let file = fields.next()?;
    (fields.next().is_none()
        && digest.len() == 64
        && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
    .then(|| (digest, file.trim_start_matches('*')))
}
fn asset_matches(name: &str, os: &str, arch: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.contains("tray") {
        return false;
    }
    let os = os.to_ascii_lowercase();
    let os = match os.as_str() {
        "macos" => "darwin",
        value => value,
    };
    let arch = arch.to_ascii_lowercase();
    let arch_match = match arch.as_str() {
        "amd64" | "x86_64" | "x64" => {
            name.contains("amd64") || name.contains("x86_64") || name.contains("x64")
        }
        "arm64" | "aarch64" => name.contains("arm64") || name.contains("aarch64"),
        "386" | "x86" | "i386" => {
            name.contains("386") || name.contains("x86") || name.contains("i386")
        }
        value => name.contains(value),
    };
    name.contains(os) && arch_match
}
pub fn auto_apply_allowed(current: &str, latest: &str) -> bool {
    let (_, current_prerelease) = parse_version(current);
    let (_, latest_prerelease) = parse_version(latest);
    !current_prerelease.is_empty() || latest_prerelease.is_empty()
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

fn atomic_replace(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    use std::io::Write;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)
            .map(|metadata| metadata.permissions().mode())
            .unwrap_or(0o755);
        temporary
            .as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))?;
    }
    // Windows cannot overwrite a running image, but it can rename one out of the way. The
    // renamed file stays until the next update, when nothing runs from it any more.
    #[cfg(windows)]
    {
        let mut old = path.as_os_str().to_owned();
        old.push(".old");
        let _ = std::fs::remove_file(&old);
        std::fs::rename(path, &old)?;
        if let Err(error) = temporary.persist(path) {
            std::fs::rename(&old, path)?;
            return Err(error.error);
        }
    }
    #[cfg(not(windows))]
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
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
    let auto = !state.config.busbar
        && state
            .repo
            .get_settings_raw()
            .ok()
            .and_then(|settings| settings.get("autoUpdate").and_then(Value::as_bool))
            .unwrap_or_else(|| AUTO_UPDATE.load(Ordering::Relaxed));
    let update_in_progress = UPDATE_IN_PROGRESS.load(Ordering::Acquire);
    let updater = updater(&state);
    let has_source = updater.manifest_url.is_some() || !updater.repository.is_empty();
    let cached = cached_info();
    let (latest, has_update) = if has_source {
        cached
            .as_ref()
            .map_or((CURRENT_VERSION.to_owned(), false), |(info, _)| {
                (info.latest_version.clone(), info.has_update)
            })
    } else {
        (CURRENT_VERSION.to_owned(), false)
    };
    let mut body = json!({"currentVersion":CURRENT_VERSION,"latestVersion":latest,"hasUpdate":has_update,"autoUpdateEnabled":auto,"updateInProgress":update_in_progress,"checkInterval":"6h0m0s"});
    if has_source
        && let Some((info, at)) = cached
    {
        body["lastCheckTime"] = json!(at);
        body["cachedInfo"] = serde_json::to_value(info).unwrap_or_default();
    }
    (StatusCode::OK, Json(body)).into_response()
}
/// `GET /version`, `/api/version`: the cached update info, or the running version (Go `HandleVersion`).
async fn version(State(state): State<ApiState>) -> Response {
    let updater = updater(&state);
    let info = if updater.manifest_url.is_some() || !updater.repository.is_empty() {
        cached_info().map_or_else(default_info, |(info, _)| info)
    } else {
        default_info()
    };
    (StatusCode::OK, Json(info)).into_response()
}
async fn check(State(state): State<ApiState>) -> Response {
    let updater = updater(&state);
    if updater.manifest_url.is_none() && updater.repository.is_empty() {
        return (StatusCode::OK, Json(default_info())).into_response();
    }
    match updater.check().await {
        Ok(info) => {
            *LAST_CHECK
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((
                info.clone(),
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            ));
            (
                StatusCode::OK,
                Json(serde_json::to_value(info).unwrap_or_default()),
            )
                .into_response()
        }
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error":format!("check update failed: {error}")})),
        )
            .into_response(),
    }
}
async fn update(State(state): State<ApiState>) -> Response {
    if state.config.busbar {
        return npm_update_only();
    }
    updater(&state).update(&state).await
}
/// An npm installation never replaces its own binary.
fn npm_update_only() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": nr_core::config::NPM_UPDATE_MESSAGE})),
    )
        .into_response()
}
fn updater(state: &ApiState) -> SelfUpdater {
    let env_value = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let repository = env_value("UPDATE_REPO").unwrap_or_default();
    let manifest = env_value("UPDATE_URL");
    let mut updater = SelfUpdater::new(
        state.http.clone(),
        std::env::var("UPSTREAM_API_BASE").unwrap_or_else(|_| "https://api.github.com".into()),
        repository,
        std::env::current_exe().unwrap_or_else(|_| PathBuf::from("rs-router")),
    );
    if let Some(manifest) = manifest {
        updater = updater.with_manifest(manifest);
    }
    updater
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
    if request.enabled && state.config.busbar {
        return npm_update_only();
    }
    let repo = state.repo.clone();
    let enabled = request.enabled;
    let saved = tokio::task::spawn_blocking(move || {
        let mut settings = repo.get_settings_raw()?;
        settings.insert("autoUpdate".into(), Value::Bool(enabled));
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
    AUTO_UPDATE.store(enabled, Ordering::Release);
    (
        StatusCode::OK,
        Json(json!({"success":true,"autoUpdateEnabled":enabled})),
    )
        .into_response()
}

#[cfg(test)]
#[path = "updater_go_tests.rs"]
mod go_tests;

/// The version and auto-update handlers of Go `handlers/chat/version_test.go`.
#[cfg(test)]
mod handler_tests {
    use super::*;
    use crate::admin::test_support::test_state;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use tower::ServiceExt;

    /// `UPDATE_URL` is process-wide, so the tests that read or set it take turns.
    static ENV_TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Holds the env turn and leaves `UPDATE_URL` unset again, whatever the test does.
    struct UpdateUrl(#[allow(dead_code)] tokio::sync::MutexGuard<'static, ()>);

    impl UpdateUrl {
        async fn set(url: Option<&str>) -> Self {
            let turn = ENV_TURN.lock().await;
            unsafe {
                match url {
                    Some(url) => std::env::set_var("UPDATE_URL", url),
                    None => std::env::remove_var("UPDATE_URL"),
                }
            }
            Self(turn)
        }
    }

    impl Drop for UpdateUrl {
        fn drop(&mut self) {
            unsafe { std::env::remove_var("UPDATE_URL") };
        }
    }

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

    /// Serves `manifest` as JSON for any path on a loopback port; returns the base URL.
    async fn manifest_server(manifest: Value) -> String {
        let body = Arc::new(manifest.to_string());
        let app = axum::Router::new().fallback(move || {
            let body = body.clone();
            async move { ([("content-type", "application/json")], body.as_str().to_owned()) }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        url
    }

    // go: internal/handlers/chat/version_test.go::TestHandleVersion
    #[tokio::test]
    async fn an_npm_installation_answers_updates_with_the_npm_command() {
        let (_file, mut state) = test_state();
        std::sync::Arc::make_mut(&mut state.config).busbar = true;
        for (uri, body) in [
            ("/api/version/update", "{}"),
            ("/api/version/auto-update", r#"{"enabled":true}"#),
        ] {
            let (status, answer) = send(&state, "POST", uri, body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
            assert!(answer["error"].as_str().unwrap().contains("npm install -g busbar-ai"), "{answer}");
        }
    }

    #[tokio::test]
    async fn version_names_the_running_version() {
        let _env = UpdateUrl::set(None).await;
        let (_file, state) = test_state();
        let (status, info) = send(&state, "GET", "/api/version", "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(info["currentVersion"].as_str().is_some_and(|version| !version.is_empty()), "{info}");
    }

    // go: internal/handlers/chat/version_test.go::TestHandleVersionStatus
    #[tokio::test]
    async fn version_status_names_the_running_version() {
        let _env = UpdateUrl::set(None).await;
        let (_file, state) = test_state();
        let (status, body) = send(&state, "GET", "/api/version/status", "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body["currentVersion"].as_str().is_some_and(|version| !version.is_empty()), "{body}");
    }

    // go: internal/handlers/chat/version_test.go::TestHandleToggleAutoUpdate
    #[tokio::test]
    async fn toggling_auto_update_switches_the_updater_and_saves_the_setting() {
        let _env = UpdateUrl::set(None).await;
        let (_file, state) = test_state();
        let (status, body) = send(&state, "POST", "/api/version/auto-update", r#"{"enabled":true}"#).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(AUTO_UPDATE.load(Ordering::Acquire), "the updater must report auto-update enabled");
        let settings = state.repo.get_settings_raw().expect("settings");
        assert_eq!(settings.get("autoUpdate"), Some(&Value::Bool(true)), "the setting must be saved in the database");
    }

    // go: internal/handlers/chat/version_test.go::TestHandleCheckUpdate_Mock
    #[tokio::test]
    async fn check_update_reads_the_manifest_that_carries_a_digest() {
        // A digest-less manifest is only a lead; this one carries it, so it answers on its own.
        let url = manifest_server(json!({
            "latestVersion": "9.9.9",
            "downloadUrl": "https://example.com/download",
            "releaseNotes": "Test release notes",
            "sha256": "ab".repeat(32),
        }))
        .await;
        let _env = UpdateUrl::set(Some(&url)).await;
        let (_file, state) = test_state();
        let (status, info) = send(&state, "GET", "/api/version/check", "").await;
        assert_eq!(status, StatusCode::OK, "{info}");
        assert_eq!(info["latestVersion"], "9.9.9", "{info}");
        assert_eq!(info["hasUpdate"], true, "{info}");
    }

    // go: internal/handlers/chat/version_test.go::TestHandleTriggerUpdate_UpToDate
    #[tokio::test]
    async fn triggering_an_update_on_the_latest_version_reports_up_to_date() {
        let url = manifest_server(json!({"latestVersion": CURRENT_VERSION, "downloadUrl": "https://example.com/download"})).await;
        let _env = UpdateUrl::set(Some(&url)).await;
        let (_file, state) = test_state();
        let (status, body) = send(&state, "POST", "/api/version/update", "{}").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["status"], "up_to_date", "{body}");
    }
}
