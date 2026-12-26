//! Finding, downloading and validating the cloudflared binary (Go `cloudflared.go`).
//!
//! The binary lives in `<DATA_DIR>/bin/cloudflared`, shared with the upstream Node
//! implementation: an operator who switches must not download a second 30 MB binary, and a
//! binary placed there by hand is used rather than replaced.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use super::host::Host;
use super::state::Paths;

pub const BIN_BASE_NAME: &str = "cloudflared";
/// A truncated download or an HTML error page saved as the binary both fail this floor.
pub const MIN_BINARY_SIZE: u64 = 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);

pub const DEFAULT_RELEASE_BASE_URL: &str =
    "https://github.com/cloudflare/cloudflared/releases/latest/download";

pub fn binary_name() -> &'static str {
    if cfg!(windows) {
        "cloudflared.exe"
    } else {
        BIN_BASE_NAME
    }
}

/// This binary's own copy of cloudflared.
pub fn bin_path(paths: &Paths) -> PathBuf {
    paths.bin_dir().join(binary_name())
}

/// The release asset for the running platform. Windows arm64 falls back to the 386 build, as
/// upstream does: Cloudflare publishes no windows-arm64 asset and the x86 one runs emulated.
pub fn asset_name() -> Result<&'static str, String> {
    let (os, arch) = (std::env::consts::OS, std::env::consts::ARCH);
    match (os, arch) {
        ("windows", "x86_64") => Ok("cloudflared-windows-amd64.exe"),
        ("windows", "x86" | "aarch64") => Ok("cloudflared-windows-386.exe"),
        ("macos", "x86_64") => Ok("cloudflared-darwin-amd64.tgz"),
        ("macos", "aarch64") => Ok("cloudflared-darwin-arm64.tgz"),
        ("linux", "x86_64") => Ok("cloudflared-linux-amd64"),
        ("linux", "aarch64") => Ok("cloudflared-linux-arm64"),
        ("linux", "x86") => Ok("cloudflared-linux-386"),
        _ => Err(format!("tunnel.assetName: unsupported platform {os}/{arch}")),
    }
}

/// Leading bytes that identify a valid executable: MZ for PE, the Mach-O pair for macOS, ELF
/// otherwise. A present file that starts with anything else is a failed download renamed.
pub fn magic_for() -> &'static [&'static [u8]] {
    const PE: &[u8] = b"MZ";
    const MACHO_64: &[u8] = &[0xcf, 0xfa, 0xed, 0xfe];
    const MACHO_32: &[u8] = &[0xce, 0xfa, 0xed, 0xfe];
    const ELF: &[u8] = &[0x7f, b'E', b'L', b'F'];
    if cfg!(windows) {
        &[PE]
    } else if cfg!(target_os = "macos") {
        &[MACHO_64, MACHO_32]
    } else {
        &[ELF]
    }
}

/// Complete and executable for this platform. Size alone is not enough: a truncated download
/// is large, and an HTML error page can be too.
pub fn is_valid_binary(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.is_dir() || meta.len() < MIN_BINARY_SIZE {
        return false;
    }
    let mut head = [0u8; 4];
    if std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .is_err()
    {
        return false;
    }
    // Each magic is a prefix: PE is two bytes, Mach-O and ELF four.
    magic_for().iter().any(|magic| head.starts_with(magic))
}

/// PATH first (trusted as-is: re-downloading over an operator's install would discard the
/// version they chose), then the shared data-dir copy.
pub fn find_cloudflared(paths: &Paths, host: &dyn Host) -> Option<PathBuf> {
    if let Some(found) = host.look_path(BIN_BASE_NAME).filter(|p| !p.as_os_str().is_empty()) {
        return Some(found);
    }
    let own = bin_path(paths);
    is_valid_binary(&own).then_some(own)
}

/// A usable binary path, downloading one when needed. `release_base` is where the release
/// assets live; `lock` serialises downloads so two enables never write the same temp file.
pub async fn ensure_cloudflared(
    paths: &Paths,
    host: &dyn Host,
    release_base: &str,
    lock: &tokio::sync::Mutex<()>,
) -> Result<PathBuf, String> {
    if let Some(found) = find_cloudflared(paths, host) {
        tracing::debug!(path = %found.display(), "using existing cloudflared");
        return Ok(found);
    }
    let _guard = lock.lock().await;
    // Another caller may have finished the download while this one waited.
    if let Some(found) = find_cloudflared(paths, host) {
        tracing::debug!(path = %found.display(), "using existing cloudflared");
        return Ok(found);
    }
    std::fs::create_dir_all(paths.bin_dir())
        .map_err(|e| format!("tunnel.EnsureCloudflared: create bin dir: {e}"))?;
    let asset = asset_name()?;
    let url = format!("{release_base}/{asset}");
    tracing::info!(%url, platform = %format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH), "downloading cloudflared");
    let installed = if asset.ends_with(".tgz") {
        download_and_extract(paths, &url).await
    } else {
        download_binary(paths, &url, &bin_path(paths)).await
    };
    match installed {
        Ok(path) => {
            tracing::info!(path = %path.display(), "cloudflared installed");
            Ok(path)
        }
        Err(e) => {
            tracing::error!(%url, error = %e, "cloudflared download failed");
            Err(e)
        }
    }
}

/// Streams the asset to a temp file next to its destination and renames it into place; the
/// rename stays on one filesystem so it is atomic.
pub async fn download_binary(paths: &Paths, url: &str, dest: &Path) -> Result<PathBuf, String> {
    let tmp = new_temp(paths, ".tmp", "downloadBinary")?;
    fetch_to_file(url, tmp.path()).await?;
    if !is_valid_binary(tmp.path()) {
        return Err(format!(
            "tunnel.downloadBinary: {url} is not a valid {} executable",
            std::env::consts::OS
        ));
    }
    install(tmp, dest, "downloadBinary")
}

/// The macOS `.tgz` release wraps the binary in a tarball: only the `cloudflared` member is
/// written out.
pub async fn download_and_extract(paths: &Paths, url: &str) -> Result<PathBuf, String> {
    let archive = new_temp(paths, ".tgz.tmp", "downloadAndExtract")?;
    fetch_to_file(url, archive.path()).await?;
    let out = new_temp(paths, ".tmp", "downloadAndExtract")?;
    let (archive_path, out_path) = (archive.path().to_owned(), out.path().to_owned());
    let name = url.to_owned();
    tokio::task::spawn_blocking(move || extract_member(&archive_path, &out_path, &name))
        .await
        .map_err(|e| format!("tunnel.downloadAndExtract: {e}"))??;
    if !is_valid_binary(out.path()) {
        return Err(format!(
            "tunnel.downloadAndExtract: extracted binary is not valid for {}",
            std::env::consts::OS
        ));
    }
    install(out, &bin_path(paths), "downloadAndExtract")
}

fn extract_member(archive: &Path, out: &Path, url: &str) -> Result<(), String> {
    let file = std::fs::File::open(archive)
        .map_err(|e| format!("tunnel.downloadAndExtract: rewind: {e}"))?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let entries = tar
        .entries()
        .map_err(|e| format!("tunnel.downloadAndExtract: gunzip: {e}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| format!("tunnel.downloadAndExtract: untar: {e}"))?;
        let is_member = entry.header().entry_type().is_file()
            && entry
                .path()
                .ok()
                .and_then(|p| p.file_name().map(|n| n == BIN_BASE_NAME))
                .unwrap_or(false);
        if !is_member {
            continue;
        }
        let mut dest = std::fs::File::create(out)
            .map_err(|e| format!("tunnel.downloadAndExtract: create binary: {e}"))?;
        std::io::copy(&mut entry, &mut dest)
            .and_then(|_| dest.flush())
            .map_err(|e| format!("tunnel.downloadAndExtract: extract: {e}"))?;
        return Ok(());
    }
    Err(format!(
        "tunnel.downloadAndExtract: no {BIN_BASE_NAME} member in {url}"
    ))
}

fn new_temp(paths: &Paths, suffix: &str, who: &str) -> Result<tempfile::NamedTempFile, String> {
    tempfile::Builder::new()
        .prefix(".cloudflared-")
        .suffix(suffix)
        .tempfile_in(paths.bin_dir())
        .map_err(|e| format!("tunnel.{who}: create temp: {e}"))
}

/// 0755 before the rename, so the binary is never briefly present without its execute bit.
fn install(tmp: tempfile::NamedTempFile, dest: &Path, who: &str) -> Result<PathBuf, String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("tunnel.{who}: chmod: {e}"))?;
    }
    tmp.persist(dest)
        .map_err(|e| format!("tunnel.{who}: install: {}", e.error))?;
    Ok(dest.to_owned())
}

/// Streams `url` into `dest`, following redirects (the GitHub release URL redirects to the
/// CDN) and reporting the byte count on failure so a truncated transfer is diagnosable.
async fn fetch_to_file(url: &str, dest: &Path) -> Result<(), String> {
    use tokio::io::AsyncWriteExt;
    let client = reqwest::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|e| format!("tunnel.fetchToFile: request: {e}"))?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("tunnel.fetchToFile: {url}: {e}"))?;
    if resp.status() != reqwest::StatusCode::OK {
        return Err(format!("tunnel.fetchToFile: {url} returned {}", resp.status()));
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| format!("tunnel.fetchToFile: {url}: {e}"))?;
    let mut written: u64 = 0;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => {
                file.write_all(&chunk)
                    .await
                    .map_err(|e| format!("tunnel.fetchToFile: {url} after {written} bytes: {e}"))?;
                written += chunk.len() as u64;
            }
            Ok(None) => break,
            Err(e) => {
                return Err(format!("tunnel.fetchToFile: {url} after {written} bytes: {e}"));
            }
        }
    }
    file.flush()
        .await
        .map_err(|e| format!("tunnel.fetchToFile: {url} after {written} bytes: {e}"))?;
    if written < MIN_BINARY_SIZE {
        return Err(format!(
            "tunnel.fetchToFile: {url} returned only {written} bytes"
        ));
    }
    Ok(())
}
