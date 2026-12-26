//! Self-update (Go `internal/updater`): version manifest / GitHub Releases check,
//! checksum-verified download and in-place binary swap.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::{Deserialize, Serialize};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const DEFAULT_CHECK_INTERVAL: Duration = Duration::from_secs(6 * 3600);
const CHECKSUMS_ASSET_NAME: &str = "SHA256SUMS.txt";

static AUTO_UPDATE: AtomicBool = AtomicBool::new(false);
static UPDATE_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
type CachedUpdateInfo = Option<(UpdateInfo, chrono::DateTime<chrono::Utc>)>;
static CACHED: LazyLock<Mutex<CachedUpdateInfo>> =
    LazyLock::new(|| Mutex::new(None));

/// Detailed version and asset information.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub download_url: String,
    pub release_notes: String,
    pub go_version: String,
    pub os: String,
    pub arch: String,
    pub checked_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sha256: String,
    /// `manifest` or `github_releases`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
}

/// Where updates are looked up; explicit `UPDATE_URL` / `UPDATE_REPO` values
/// opt into update checks; `UPSTREAM_API_BASE` overrides the GitHub API base.
#[derive(Clone, Debug)]
pub struct Channel {
    pub update_url: String,
    pub repo: String,
    pub api_base: String,
    pub current_version: String,
}

impl Channel {
    pub fn from_env() -> Channel {
        let pick = |key: &str, default: &str| {
            std::env::var(key)
                .ok()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| default.to_owned())
        };
        Channel {
            update_url: pick("UPDATE_URL", ""),
            repo: pick("UPDATE_REPO", ""),
            api_base: pick("UPSTREAM_API_BASE", "https://api.github.com"),
            current_version: CURRENT_VERSION.to_owned(),
        }
    }
}

// ---- semver --------------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct Semver {
    core: [i64; 3],
    prerelease: Vec<String>,
}

fn parse_semver(v: &str) -> Semver {
    let v = v.trim();
    let v = v.strip_prefix('v').unwrap_or(v);
    let v = v.split('+').next().unwrap_or(v);
    let (core, prerelease) = match v.split_once('-') {
        Some((c, p)) => (c, p.split('.').map(str::to_owned).collect()),
        None => (v, Vec::new()),
    };
    let mut parsed = Semver {
        prerelease,
        ..Default::default()
    };
    // fmt.Sscanf("%d.%d.%d"): components that fail to parse stay 0 and stop the scan.
    for (i, part) in core.split('.').take(3).enumerate() {
        let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
        match digits.parse() {
            Ok(n) => parsed.core[i] = n,
            Err(_) => break,
        }
        if digits.len() != part.len() {
            break;
        }
    }
    parsed
}

fn numeric_identifier(id: &str) -> Option<i64> {
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
        .then(|| id.parse().ok())
        .flatten()
}

fn compare_identifier(a: &str, b: &str) -> std::cmp::Ordering {
    match (numeric_identifier(a), numeric_identifier(b)) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.cmp(b),
    }
}

fn compare_semver(a: &Semver, b: &Semver) -> std::cmp::Ordering {
    use std::cmp::Ordering::*;
    for i in 0..3 {
        match a.core[i].cmp(&b.core[i]) {
            Equal => {}
            other => return other,
        }
    }
    match (a.prerelease.is_empty(), b.prerelease.is_empty()) {
        (true, true) => return Equal,
        (true, false) => return Greater,
        (false, true) => return Less,
        _ => {}
    }
    for (x, y) in a.prerelease.iter().zip(&b.prerelease) {
        match compare_identifier(x, y) {
            Equal => {}
            other => return other,
        }
    }
    a.prerelease.len().cmp(&b.prerelease.len())
}

/// Compares two semver strings: `1` when `v1 > v2`, `-1` when `v1 < v2`, else `0`.
pub fn compare_versions(v1: &str, v2: &str) -> i32 {
    compare_semver(&parse_semver(v1), &parse_semver(v2)) as i32
}

// ---- release assets ------------------------------------------------------

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ReleaseAsset {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub browser_download_url: String,
}

pub fn arch_aliases(arch: &str) -> Vec<String> {
    let arch = arch.to_lowercase();
    let list: &[&str] = match arch.as_str() {
        "amd64" | "x86_64" | "x64" => &["amd64", "x86_64", "x64"],
        "arm64" | "aarch64" => &["arm64", "aarch64"],
        "386" | "x86" | "i386" => &["386", "x86", "i386"],
        _ => return vec![arch],
    };
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// The URL for the asset matching the platform, or `""`. The tray companion and
/// checksum manifests are never self-update payloads.
pub fn match_release_asset(assets: &[ReleaseAsset], target_os: &str, target_arch: &str) -> String {
    let os_key = target_os.to_lowercase();
    let arches = arch_aliases(target_arch);
    for asset in assets {
        let name = asset.name.to_lowercase();
        if !name.starts_with("rs-router") || name.contains("tray") || !name.contains(&os_key) {
            continue;
        }
        if arches.iter().any(|a| name.contains(a.as_str())) {
            return asset.browser_download_url.clone();
        }
    }
    String::new()
}

/// Checksum-file entry name from a download URL.
pub fn asset_file_name(download_url: &str) -> String {
    let path = download_url.split(['?', '#']).next().unwrap_or_default();
    let path = path.trim_end_matches('/');
    let name = path.rsplit('/').next().unwrap_or(path);
    urlencoding::decode(name)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| name.to_owned())
}

/// One `sha256sum` output line; a `*` marks binary mode.
pub fn parse_checksum_line(line: &str) -> Option<(String, String)> {
    let fields: Vec<&str> = line.split_whitespace().collect();
    if fields.len() != 2 || !is_sha256_hex(fields[0]) {
        return None;
    }
    Some((
        fields[0].to_owned(),
        fields[1].strip_prefix('*').unwrap_or(fields[1]).to_owned(),
    ))
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The digest recorded for `download_url` in the release's `SHA256SUMS.txt`.
pub async fn lookup_asset_sha256(
    http: &reqwest::Client,
    assets: &[ReleaseAsset],
    download_url: &str,
) -> Result<String, String> {
    let manifest_url = assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(CHECKSUMS_ASSET_NAME))
        .map(|a| a.browser_download_url.clone())
        .filter(|u| !u.is_empty())
        .ok_or_else(|| format!("release has no {CHECKSUMS_ASSET_NAME} asset"))?;
    if download_url.is_empty() {
        return Err("no binary asset selected for this platform".into());
    }
    let response = http
        .get(&manifest_url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("fetch {CHECKSUMS_ASSET_NAME}: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "{CHECKSUMS_ASSET_NAME} HTTP {}",
            response.status().as_u16()
        ));
    }
    let body = response
        .bytes()
        .await
        .map_err(|e| format!("read {CHECKSUMS_ASSET_NAME}: {e}"))?;
    let body = String::from_utf8_lossy(&body[..body.len().min(1 << 20)]).into_owned();
    let wanted = asset_file_name(download_url);
    let mut fallback = String::new();
    for line in body.lines() {
        let Some((digest, name)) = parse_checksum_line(line) else {
            continue;
        };
        if name.eq_ignore_ascii_case(&wanted) {
            return Ok(digest);
        }
        // Some Windows publish paths fold `./9router-go.exe` into the name.
        if fallback.is_empty() && name.trim_start_matches("./").eq_ignore_ascii_case(&wanted) {
            fallback = digest;
        }
    }
    if !fallback.is_empty() {
        return Ok(fallback);
    }
    Err(format!("{CHECKSUMS_ASSET_NAME} has no entry for {wanted}"))
}

// ---- checks --------------------------------------------------------------

pub fn host_os() -> String {
    std::env::consts::OS.replace("macos", "darwin")
}

pub fn host_arch() -> String {
    match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    }
    .to_owned()
}

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub async fn check_manifest(
    http: &reqwest::Client,
    ch: &Channel,
    url: &str,
) -> Result<UpdateInfo, String> {
    #[derive(Deserialize, Default)]
    #[serde(default, rename_all = "camelCase")]
    struct Remote {
        version: String,
        latest_version: String,
        download_url: String,
        download_urls: std::collections::HashMap<String, String>,
        release_notes: String,
        sha256: String,
    }
    let response = http
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("manifest HTTP {}", response.status().as_u16()));
    }
    let body = response.bytes().await.map_err(|e| e.to_string())?;
    let remote: Remote =
        serde_json::from_slice(&body[..body.len().min(1 << 20)]).map_err(|e| e.to_string())?;
    let version = if remote.latest_version.is_empty() {
        remote.version
    } else {
        remote.latest_version
    };
    if version.is_empty() {
        return Err("manifest missing version field".into());
    }
    let latest = version.trim_start_matches('v').to_owned();
    let current = ch.current_version.trim_start_matches('v');
    let platform = format!("{}_{}", host_os(), host_arch());
    let mut download_url = remote
        .download_urls
        .get(&platform)
        .or_else(|| remote.download_urls.get("default"))
        .cloned()
        .unwrap_or_default();
    if download_url.is_empty() {
        download_url = remote.download_url;
    }
    Ok(UpdateInfo {
        current_version: ch.current_version.clone(),
        has_update: compare_versions(&latest, current) > 0,
        latest_version: latest,
        download_url,
        release_notes: remote.release_notes,
        go_version: String::new(),
        os: host_os(),
        arch: host_arch(),
        checked_at: now_rfc3339(),
        sha256: remote.sha256,
        source: "manifest".into(),
    })
}

pub async fn check_github_releases(
    http: &reqwest::Client,
    ch: &Channel,
    url: &str,
) -> Result<UpdateInfo, String> {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Release {
        tag_name: String,
        body: String,
        assets: Vec<ReleaseAsset>,
    }
    let response = http
        .get(url)
        .timeout(Duration::from_secs(10))
        .header("Accept", "application/vnd.github.v3+json")
        .header("User-Agent", format!("rs-router/{}", ch.current_version))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!(
            "github releases HTTP {}",
            response.status().as_u16()
        ));
    }
    let release: Release = response.json().await.map_err(|e| e.to_string())?;
    let latest = release.tag_name.trim_start_matches('v').to_owned();
    let current = ch.current_version.trim_start_matches('v');
    let download_url = match_release_asset(&release.assets, &host_os(), &host_arch());
    // A missing digest only disables the install; the notes stay visible.
    let sha256 = match lookup_asset_sha256(http, &release.assets, &download_url).await {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(latest = %latest, error = %e, "release checksum unavailable — update cannot be installed automatically");
            String::new()
        }
    };
    Ok(UpdateInfo {
        current_version: ch.current_version.clone(),
        has_update: compare_versions(&latest, current) > 0,
        latest_version: latest,
        download_url,
        release_notes: release.body,
        go_version: String::new(),
        os: host_os(),
        arch: host_arch(),
        checked_at: now_rfc3339(),
        sha256,
        source: "github_releases".into(),
    })
}

fn cache_update_info(info: &UpdateInfo) {
    if let Ok(mut cached) = CACHED.lock() {
        *cached = Some((info.clone(), chrono::Utc::now()));
    }
}

/// Queries the manifest, then the GitHub Releases API, and compares versions.
///
/// A manifest answers only when it can produce an installable update (a digest)
/// or reports none; otherwise the Releases feed fills the digest, but only for the
/// same version the manifest pinned.
pub async fn check_update(http: &reqwest::Client, ch: &Channel) -> Result<UpdateInfo, String> {
    if ch.update_url.is_empty() && ch.repo.is_empty() {
        return Err("no update source configured".into());
    }
    let (mut info, manifest_err) = if ch.update_url.is_empty() {
        (None, "no manifest channel configured".to_owned())
    } else {
        match check_manifest(http, ch, &ch.update_url).await {
            Ok(i) => (Some(i), String::new()),
            Err(e) => (None, e),
        }
    };
    if let Some(i) = &info
        && (!i.sha256.is_empty() || !i.has_update)
    {
        cache_update_info(i);
        return Ok(i.clone());
    }
    let gh = if ch.repo.is_empty() {
        Err("no repo channel configured".to_owned())
    } else {
        let url = format!(
            "{}/repos/{}/releases/latest",
            ch.api_base.trim_end_matches('/'),
            ch.repo
        );
        check_github_releases(http, ch, &url).await
    };
    match gh {
        Ok(gh_info) => {
            if let Some(pinned) = info.as_mut()
                && pinned.has_update
            {
                if gh_info.latest_version == pinned.latest_version {
                    pinned.sha256 = gh_info.sha256;
                    if pinned.download_url.is_empty() {
                        pinned.download_url = gh_info.download_url;
                    }
                }
                cache_update_info(pinned);
                return Ok(pinned.clone());
            }
            cache_update_info(&gh_info);
            Ok(gh_info)
        }
        Err(gh_err) => {
            if let Some(i) = info {
                cache_update_info(&i);
                return Ok(i);
            }
            if !manifest_err.is_empty() {
                return Err(format!(
                    "check update failed: manifest error ({manifest_err}), github releases error ({gh_err})"
                ));
            }
            Err(gh_err)
        }
    }
}

pub fn set_auto_update(enabled: bool) {
    AUTO_UPDATE.store(enabled, Ordering::SeqCst);
}

pub fn is_auto_update_enabled() -> bool {
    AUTO_UPDATE.load(Ordering::SeqCst)
}

/// The latest cached check, or a no-update default.
pub fn cached_info() -> UpdateInfo {
    CACHED
        .lock()
        .ok()
        .and_then(|c| c.as_ref().map(|(i, _)| i.clone()))
        .unwrap_or_else(|| UpdateInfo {
            current_version: CURRENT_VERSION.into(),
            latest_version: CURRENT_VERSION.into(),
            os: host_os(),
            arch: host_arch(),
            checked_at: now_rfc3339(),
            ..Default::default()
        })
}

/// The live status of the auto-update engine.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdaterStatus {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub auto_update_enabled: bool,
    pub update_in_progress: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_check_time: String,
    pub check_interval: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cached_info: Option<UpdateInfo>,
}

pub fn status() -> UpdaterStatus {
    let cached = CACHED.lock().ok().and_then(|c| c.clone());
    let (info, last_check) = match cached {
        Some((info, at)) => (
            Some(info),
            at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        ),
        None => (None, String::new()),
    };
    UpdaterStatus {
        current_version: CURRENT_VERSION.into(),
        latest_version: info
            .as_ref()
            .map_or_else(|| CURRENT_VERSION.into(), |i| i.latest_version.clone()),
        has_update: info.as_ref().is_some_and(|i| i.has_update),
        auto_update_enabled: is_auto_update_enabled(),
        update_in_progress: UPDATE_IN_PROGRESS.load(Ordering::SeqCst),
        last_check_time: last_check,
        check_interval: "6h0m0s".into(),
        cached_info: info,
    }
}

/// One background pass: check, and apply the update when auto-update is on and the
/// prerelease policy allows it, then call `restart`.
pub async fn run_check_cycle(
    http: &reqwest::Client,
    ch: &Channel,
    exec_path: &Path,
    restart: &(dyn Fn() + Sync),
) {
    if ch.update_url.is_empty() && ch.repo.is_empty() {
        return;
    }
    let info = match tokio::time::timeout(Duration::from_secs(15), check_update(http, ch)).await {
        Ok(Ok(info)) => info,
        Ok(Err(e)) => {
            tracing::debug!(error = %e, "periodic update check failed");
            return;
        }
        Err(_) => return,
    };
    if !info.has_update {
        tracing::debug!(version = %info.current_version, "rs-router is up to date");
        return;
    }
    if !nr_api::system::auto_apply_allowed(&ch.current_version, &info.latest_version) {
        tracing::info!(
            current = %info.current_version,
            latest = %info.latest_version,
            "auto-update skipped: prerelease does not replace a final release — install it manually"
        );
        return;
    }
    tracing::info!(current = %info.current_version, latest = %info.latest_version, url = %info.download_url, "NEW RS-ROUTER VERSION AVAILABLE!");
    if is_auto_update_enabled() || std::env::var("AUTO_UPDATE").is_ok_and(|v| v == "true") {
        tracing::info!(version = %info.latest_version, "auto-update is enabled — applying update...");
        match perform_self_update_at(http, exec_path, &info.download_url, &info.sha256).await {
            Ok(()) => {
                tracing::info!("rs-router auto-update applied successfully! Restarting process...");
                restart();
            }
            Err(e) => tracing::error!(error = %e, "auto-update download/apply failed"),
        }
    }
}

/// Recurring background check (first after 5s, then every `AUTO_UPDATE_INTERVAL_HOURS`,
/// default 6h) until `stop` is cancelled.
pub fn start_background_check(
    stop: tokio_util::sync::CancellationToken,
    initial_auto_update: bool,
    restart: std::sync::Arc<dyn Fn() + Send + Sync>,
) {
    if nr_core::config::is_busbar() {
        if initial_auto_update {
            tracing::warn!("{}", nr_core::config::NPM_UPDATE_MESSAGE);
        }
        return;
    }
    set_auto_update(initial_auto_update);
    let interval = std::env::var("AUTO_UPDATE_INTERVAL_HOURS")
        .ok()
        .and_then(|h| h.parse::<u64>().ok())
        .filter(|h| *h > 0)
        .map_or(DEFAULT_CHECK_INTERVAL, |h| Duration::from_secs(h * 3600));
    tokio::spawn(async move {
        let http = reqwest::Client::new();
        let Ok(exec) = std::env::current_exe() else {
            return;
        };
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(5)) => {}
        }
        loop {
            run_check_cycle(&http, &Channel::from_env(), &exec, &*restart).await;
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(interval) => {}
            }
        }
    });
}

// ---- download / apply ----------------------------------------------------

/// Hex SHA-256 of `data`.
pub fn compute_sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(data))
}

fn is_elf(d: &[u8]) -> bool {
    d.len() > 4 && d[..4] == [0x7f, b'E', b'L', b'F']
}

fn is_macho(d: &[u8]) -> bool {
    d.len() >= 8
        && matches!(
            d[..4],
            [0xfe, 0xed, 0xfa, 0xce]
                | [0xce, 0xfa, 0xed, 0xfe]
                | [0xfe, 0xed, 0xfa, 0xcf]
                | [0xcf, 0xfa, 0xed, 0xfe]
        )
}

fn is_pe(d: &[u8]) -> bool {
    d.len() > 2 && d[..2] == *b"MZ"
}

fn is_gzip(d: &[u8]) -> bool {
    d.len() >= 2 && d[..2] == [0x1f, 0x8b]
}

fn is_zip(d: &[u8]) -> bool {
    d.len() >= 4 && d[..4] == [b'P', b'K', 3, 4]
}

/// Confidence that an archive entry is the target executable.
pub fn score_archive_entry(name: &str, content: &[u8]) -> i32 {
    let low = name.to_lowercase();
    let mut score = 0;
    if low.contains("rs-router") || low.contains("rs_router") {
        score += 10;
    }
    if low.contains("9router-go") || low.contains("9router_go") {
        return -100;
    }
    if low.contains(&host_os()) {
        score += 3;
    }
    if arch_aliases(&host_arch())
        .iter()
        .any(|a| low.contains(a.as_str()))
    {
        score += 3;
    }
    if [
        ".md", ".txt", ".sha256", ".md5", ".yaml", ".yml", ".json", ".toml",
    ]
    .iter()
    .any(|e| low.ends_with(e))
    {
        score -= 5;
    }
    let base = low.strip_prefix("./").unwrap_or(&low);
    let base = base.strip_suffix(".exe").unwrap_or(base);
    if [
        "readme",
        "license",
        "changelog",
        "contributing",
        "version",
        "manifest",
    ]
    .contains(&base)
    {
        score -= 10;
    }
    if is_elf(content) || is_macho(content) || is_pe(content) {
        score += 8;
    }
    score
}

/// Pulls the executable out of a `.tar.gz`, `.zip` or raw download.
pub fn extract_executable_bytes(data: &[u8], filename_or_url: &str) -> Result<Vec<u8>, String> {
    let lower = filename_or_url.to_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") || is_gzip(data) {
        let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(data));
        if let Ok(entries) = archive.entries() {
            let (mut best, mut best_score) = (Vec::new(), 0);
            for entry in entries {
                let mut entry = entry.map_err(|e| format!("read tar entry: {e}"))?;
                if entry.header().entry_type() != tar::EntryType::Regular {
                    continue;
                }
                let name = entry
                    .path()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let mut extracted = Vec::new();
                if entry.read_to_end(&mut extracted).is_err() {
                    continue;
                }
                let score = score_archive_entry(&name, &extracted);
                if score > best_score {
                    best_score = score;
                    best = extracted;
                }
            }
            if best_score >= 3 && best.len() > 1024 {
                return Ok(best);
            }
        }
    }
    if (lower.ends_with(".zip") || is_zip(data))
        && let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(data))
    {
            let (mut best, mut best_score) = (Vec::new(), 0);
            for i in 0..archive.len() {
                let Ok(mut file) = archive.by_index(i) else {
                    continue;
                };
                if file.is_dir() {
                    continue;
                }
                let name = file.name().to_owned();
                let mut extracted = Vec::new();
                if file.read_to_end(&mut extracted).is_err() {
                    continue;
                }
                let score = score_archive_entry(&name, &extracted);
                if score > best_score {
                    best_score = score;
                    best = extracted;
                }
            }
            if best_score >= 3 && best.len() > 1024 {
                return Ok(best);
            }
    }
    Ok(data.to_vec())
}

/// Downloads, extracts, verifies against `expected_sha256` and swaps the binary at
/// `exec_path`; a mismatch leaves the running binary intact.
pub async fn perform_self_update_at(
    http: &reqwest::Client,
    exec_path: &Path,
    download_url: &str,
    expected_sha256: &str,
) -> Result<(), String> {
    if nr_core::config::is_busbar() {
        return Err(nr_core::config::NPM_UPDATE_MESSAGE.into());
    }
    if download_url.is_empty() {
        return Err(format!(
            "missing download URL for platform {}_{}",
            host_os(),
            host_arch()
        ));
    }
    if !asset_file_name(download_url).starts_with("rs-router") {
        return Err("refusing update: asset is not an rs-router binary".into());
    }
    // Renaming over the running executable with no digest is the unverified
    // install this refuses, before any request.
    if expected_sha256.is_empty() {
        return Err(format!(
            "refusing to install {download_url}: release carries no checksum"
        ));
    }
    if UPDATE_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        return Err("update already in progress".into());
    }
    let result = apply_update(http, exec_path, download_url, expected_sha256).await;
    UPDATE_IN_PROGRESS.store(false, Ordering::SeqCst);
    result
}

async fn apply_update(
    http: &reqwest::Client,
    exec_path: &Path,
    download_url: &str,
    expected_sha256: &str,
) -> Result<(), String> {
    let exec_path = exec_path
        .canonicalize()
        .map_err(|e| format!("resolve symlink path: {e}"))?;
    tracing::info!(url = download_url, target = %exec_path.display(), "downloading update asset");
    let response = http
        .get(download_url)
        .timeout(Duration::from_secs(90))
        .send()
        .await
        .map_err(|e| format!("download binary asset: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "download asset returned status {}",
            response.status().as_u16()
        ));
    }
    let raw = response
        .bytes()
        .await
        .map_err(|e| format!("read downloaded asset: {e}"))?;
    let raw = &raw[..raw.len().min(150 << 20)];
    let binary = extract_executable_bytes(raw, download_url)
        .map_err(|e| format!("extract executable: {e}"))?;
    let actual = compute_sha256(&binary);
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        return Err(format!(
            "SHA256 mismatch: expected {expected_sha256}, got {actual}"
        ));
    }
    let dir = exec_path.parent().unwrap_or(Path::new("."));
    let mut tmp = tempfile::Builder::new()
        .prefix(".9router-go-update-")
        .suffix(".tmp")
        .tempfile_in(dir)
        .map_err(|e| format!("create temp file: {e}"))?;
    tmp.write_all(&binary)
        .map_err(|e| format!("write binary to temp file: {e}"))?;
    tmp.flush()
        .map_err(|e| format!("flush binary to temp file: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod executable: {e}"))?;
    }
    let old = append_ext(&exec_path, ".old");
    let new = append_ext(&exec_path, ".new");
    let _ = std::fs::remove_file(&old);
    let _ = std::fs::remove_file(&new);
    // The old image moves aside first so a failed rename can restore it.
    std::fs::rename(&exec_path, &old).map_err(|e| format!("backup active binary: {e}"))?;
    if let Err(e) = tmp.persist(&new) {
        let _ = std::fs::rename(&old, &exec_path);
        return Err(format!("stage updated binary: {}", e.error));
    }
    if let Err(e) = std::fs::rename(&new, &exec_path) {
        let _ = std::fs::rename(&old, &exec_path);
        let _ = std::fs::remove_file(&new);
        return Err(format!("swap binary asset: {e}"));
    }
    let _ = std::fs::remove_file(&old);
    tracing::info!(binary = %exec_path.display(), "self-update applied successfully!");
    Ok(())
}

fn append_ext(path: &Path, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(ext);
    PathBuf::from(s)
}

/// `perform_self_update_at` for the running binary.
pub async fn perform_self_update(
    http: &reqwest::Client,
    download_url: &str,
    sha256: &str,
) -> Result<(), String> {
    let exec = std::env::current_exe().map_err(|e| format!("locate executable path: {e}"))?;
    perform_self_update_at(http, &exec, download_url, sha256).await
}

// ---- CLI -----------------------------------------------------------------

/// `version`: prints the version and the update state; a failed check is not an error.
pub async fn print_version(out: &mut dyn Write) -> anyhow::Result<()> {
    let name = crate::cmd::binary_name();
    if nr_core::config::is_busbar() {
        writeln!(out, "{name} version {CURRENT_VERSION} ({}/{})", host_os(), host_arch())?;
        writeln!(out, "{}", nr_core::config::NPM_UPDATE_MESSAGE)?;
        return Ok(());
    }
    let http = reqwest::Client::new();
    let channel = Channel::from_env();
    if channel.update_url.is_empty() && channel.repo.is_empty() {
        writeln!(out, "rs-router version {CURRENT_VERSION} ({}/{})", host_os(), host_arch())?;
        writeln!(out, "No update source configured.")?;
        return Ok(());
    }
    match check_update(&http, &channel).await {
        Err(e) => {
            writeln!(
                out,
                "rs-router version {CURRENT_VERSION} ({}/{})\nUpdate check failed: {e}",
                host_os(),
                host_arch()
            )?;
        }
        Ok(info) => {
            writeln!(
                out,
                "rs-router version {} ({}/{})",
                info.current_version, info.os, info.arch
            )?;
            writeln!(out, "Latest version: {}", info.latest_version)?;
            if info.has_update {
                write!(
                    out,
                    "\n🚀 NEW UPDATE AVAILABLE! ({})\nNotes: {}\nRun 'rs-router update' to install.\n",
                    info.latest_version, info.release_notes
                )?;
            } else {
                writeln!(out, "App is up to date.")?;
            }
        }
    }
    Ok(())
}

/// `update`: check, then download and install the latest version.
pub async fn run_update(out: &mut dyn Write) -> anyhow::Result<()> {
    if nr_core::config::is_busbar() {
        writeln!(out, "{}", nr_core::config::NPM_UPDATE_MESSAGE)?;
        return Ok(());
    }
    let http = reqwest::Client::new();
    let channel = Channel::from_env();
    if channel.update_url.is_empty() && channel.repo.is_empty() {
        anyhow::bail!("no update source configured");
    }
    writeln!(out, "Checking for updates (current: {CURRENT_VERSION})...")?;
    let info = check_update(&http, &channel)
        .await
        .map_err(|e| anyhow::anyhow!("update check failed: {e}"))?;
    if !info.has_update {
        writeln!(
            out,
            "rs-router is already on the latest version ({}).",
            info.current_version
        )?;
        return Ok(());
    }
    writeln!(out, "Downloading update v{}...", info.latest_version)?;
    perform_self_update(&http, &info.download_url, &info.sha256)
        .await
        .map_err(|e| anyhow::anyhow!("update failed: {e}"))?;
    writeln!(out, "✅ rs-router updated successfully!")?;
    Ok(())
}
