use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{
        Arc,
        Mutex as StdMutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use nr_server::updater::*;
use serde_json::json;
use tokio::sync::Mutex;

/// Serializes tests that mutate updater process-wide state.
static GLOBAL: Mutex<()> = Mutex::const_new(());

struct Resp(u16, &'static str, Vec<u8>);

fn json_resp(v: serde_json::Value) -> Resp {
    Resp(200, "application/json", v.to_string().into_bytes())
}

fn text_resp(s: String) -> Resp {
    Resp(200, "text/plain", s.into_bytes())
}

fn not_found() -> Resp {
    Resp(404, "text/plain", b"not found".to_vec())
}

/// A loopback HTTP server; `handler` maps a request path to a response and may be
/// handed the server's own base URL through the returned `Arc<Mutex<String>>`.
fn serve(handler: impl Fn(&str) -> Resp + Send + Sync + 'static) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let handler = handler.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = request
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .split('?')
                    .next()
                    .unwrap_or("/")
                    .to_owned();
                let Resp(status, content_type, body) = handler(&path);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            });
        }
    });
    base
}

fn platform_asset() -> String {
    let mut name = format!("rs-router_{}_{}", host_os(), host_arch());
    if host_os() == "windows" {
        name.push_str(".exe");
    }
    name
}

fn channel(update_url: &str, repo: &str, api_base: &str, current: &str) -> Channel {
    Channel {
        update_url: update_url.to_owned(),
        repo: repo.to_owned(),
        api_base: api_base.to_owned(),
        current_version: current.to_owned(),
    }
}

fn http() -> reqwest::Client {
    reqwest::Client::new()
}

fn targz(name: &str, payload: &[u8]) -> Vec<u8> {
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    let mut header = tar::Header::new_gnu();
    header.set_size(payload.len() as u64);
    header.set_mode(0o755);
    header.set_cksum();
    tar.append_data(&mut header, name, payload).expect("append");
    tar.into_inner().expect("tar").finish().expect("gz")
}

fn release_json(tag: &str, base: &str, asset: &str, with_sums: bool) -> serde_json::Value {
    let mut assets =
        vec![json!({"name": asset, "browser_download_url": format!("{base}/{asset}")})];
    if with_sums {
        assets.push(json!({"name": "SHA256SUMS.txt", "browser_download_url": format!("{base}/SHA256SUMS.txt")}));
    }
    json!({"tag_name": tag, "body": "notes", "assets": assets})
}

// go: internal/updater/updater_test.go::TestCompareVersions
#[test]
fn go_compare_versions() {
    for (a, b, want) in [
        ("1.0.0", "1.0.0", 0),
        ("1.1.0", "1.0.0", 1),
        ("1.0.0", "1.1.0", -1),
        ("2.0.0", "1.9.9", 1),
        ("1.0.1", "1.0.0", 1),
        ("v1.2.3", "1.2.3", 0),
        ("v1.2.4", "v1.2.3", 1),
        ("v1.8.6-rc1", "1.8.5", 1),
        ("1.8.5", "1.8.6", -1),
    ] {
        assert_eq!(compare_versions(a, b), want, "{a} vs {b}");
    }
}

// go: internal/updater/updater_test.go::TestCompareVersions_PrereleasePrecedence
#[test]
fn go_compare_versions_prerelease_precedence() {
    for (a, b, want) in [
        ("1.9.7", "1.9.7-rc1", 1),
        ("1.9.7-rc1", "1.9.7", -1),
        ("1.9.7-rc2", "1.9.7-rc1", 1),
        ("1.9.7-10", "1.9.7-9", 1),
        ("1.9.7-rc1", "1.9.8", -1),
        ("1.9.7-rc", "1.9.7-rc.1", -1),
        ("1.9.7-rc.1", "1.9.7-rc", 1),
        ("1.9.7-1", "1.9.7-alpha", -1),
        ("1.9.7-beta", "1.9.7-alpha", 1),
        ("1.9.7-alpha.2", "1.9.7-alpha.1", 1),
        ("1.9.7+build.9", "1.9.7", 0),
        ("1.9.7", "1.9.7-rc1+build.9", 1),
        ("1.9.7+aaa", "1.9.7+zzz", 0),
        ("1.10.0-rc1", "1.9.9", 1),
        ("v1.9.7", "v1.9.7-rc1", 1),
    ] {
        assert_eq!(compare_versions(a, b), want, "{a} vs {b}");
    }
}

// go: internal/updater/updater_test.go::TestGetCachedInfo
#[test]
fn go_get_cached_info() {
    assert!(!cached_info().current_version.is_empty());
}

#[tokio::test]
async fn no_update_source_makes_no_requests() {
    let _guard = GLOBAL.lock().await;
    let requests = Arc::new(AtomicUsize::new(0));
    let seen = requests.clone();
    let url = serve(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        not_found()
    });
    let ch = channel("", "", &url, CURRENT_VERSION);
    assert!(check_update(&http(), &ch).await.unwrap_err().contains("no update source configured"));
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn release_with_only_legacy_assets_is_not_installable() {
    let _guard = GLOBAL.lock().await;
    let name = format!("9router-go_{}_{}", host_os(), host_arch());
    let url = serve(move |_| json_resp(json!({
        "tag_name": "v9.9.9",
        "assets": [{"name": name, "browser_download_url": "https://example.invalid/legacy"}]
    })));
    let info = check_update(&http(), &channel("", "o/r", &url, CURRENT_VERSION)).await.unwrap();
    assert!(info.has_update);
    assert!(info.download_url.is_empty());
    assert!(info.sha256.is_empty());
}

#[tokio::test]
async fn wrong_checksum_does_not_replace_binary() {
    let _guard = GLOBAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let executable = temp.path().join("rs-router");
    fs::write(&executable, b"running binary").unwrap();
    let payload = b"new rs-router binary";
    let base = Arc::new(StdMutex::new(String::new()));
    let b = base.clone();
    let file = platform_asset();
    let asset_name = file.clone();
    let bytes = payload.to_vec();
    let sum_name = file.clone();
    let url = serve(move |path| {
        if path == "/SHA256SUMS.txt" {
            return text_resp(format!("{}  {sum_name}\n", "00".repeat(32)));
        }
        if path == format!("/{asset_name}") {
            return Resp(200, "application/octet-stream", bytes.clone());
        }
        json_resp(json!({
            "tag_name": "v99.0.0",
            "assets": [
                {"name": asset_name, "browser_download_url": format!("{}/{}", b.lock().unwrap(), asset_name)},
                {"name": "SHA256SUMS.txt", "browser_download_url": format!("{}/SHA256SUMS.txt", b.lock().unwrap())}
            ]
        }))
    });
    *base.lock().unwrap() = url.clone();
    let channel = channel("", "o/r", &url, "0.0.0");
    let client = http();
    let info = check_update(&client, &channel).await.unwrap();
    assert!(info.has_update);
    assert!(!info.sha256.is_empty());
    assert!(perform_self_update_at(&client, &executable, &info.download_url, &info.sha256).await.is_err());
    assert_eq!(fs::read(&executable).unwrap(), b"running binary");
}

// go: internal/updater/updater_test.go::TestCheckUpdate_Manifest
#[tokio::test]
async fn go_check_update_manifest() {
    let _g = GLOBAL.lock().await;
    let base = serve(|_| {
        json_resp(json!({
            "latestVersion": "2.0.0",
            "downloadUrl": "https://example.com/downloads/rs-router-linux-amd64",
            "releaseNotes": "Major release 2.0.0",
            "sha256": "abcdef123456",
        }))
    });
    let info = check_update(&http(), &channel(&base, "", "", "1.9.20-exp.6"))
        .await
        .expect("check");
    assert!(info.has_update, "2.0.0 vs {}", info.current_version);
    assert_eq!(info.latest_version, "2.0.0");
    assert_eq!(
        info.download_url,
        "https://example.com/downloads/rs-router-linux-amd64"
    );
}

// go: internal/updater/updater_test.go::TestCheckUpdate_GitHubReleasesFallback
#[tokio::test]
async fn go_check_update_github_releases_fallback() {
    let _g = GLOBAL.lock().await;
    let gh = serve(|_| {
        json_resp(json!({
            "tag_name": "v3.0.0", "name": "Release 3.0.0", "body": "Awesome new features",
            "assets": [
                {"name": "rs-router_darwin_arm64.tar.gz", "browser_download_url": "https://github.com/releases/rs-router_darwin_arm64.tar.gz"},
                {"name": "rs-router_linux_amd64.tar.gz", "browser_download_url": "https://github.com/releases/rs-router_linux_amd64.tar.gz"},
            ],
        }))
    });
    let ch = channel("", "o/r", &gh, "1.9.20-exp.6");
    let info = check_github_releases(&http(), &ch, &format!("{gh}/anything"))
        .await
        .expect("check");
    assert_eq!(info.latest_version, "3.0.0");
    assert!(info.has_update);
    assert_eq!(info.source, "github_releases");
}

// go: internal/updater/updater_test.go::TestExtractExecutableBytes_TarGz
#[test]
fn go_extract_executable_bytes_tar_gz() {
    let content = b"BINARY_PAYLOAD_CONTENT_TEST_EXEC_DATA".repeat(100);
    let archive = targz("rs-router", &content);
    assert_eq!(
        extract_executable_bytes(&archive, "rs-router_darwin_arm64.tar.gz").expect("extract"),
        content
    );
}

// go: internal/updater/updater_test.go::TestExtractExecutableBytes_Zip
#[test]
fn go_extract_executable_bytes_zip() {
    let content = b"ZIP_BINARY_PAYLOAD_TEST_DATA".repeat(100);
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(&mut buf);
    zip.start_file("rs-router.exe", zip::write::SimpleFileOptions::default())
        .expect("entry");
    zip.write_all(&content).expect("write");
    zip.finish().expect("finish");
    assert_eq!(
        extract_executable_bytes(&buf.into_inner(), "rs-router_windows_amd64.zip")
            .expect("extract"),
        content
    );
}

fn asset(name: &str, url: &str) -> ReleaseAsset {
    ReleaseAsset {
        name: name.into(),
        browser_download_url: url.into(),
    }
}

// go: internal/updater/updater_test.go::TestMatchReleaseAsset
#[test]
fn go_match_release_asset() {
    let assets = [
        asset("rs-router_linux_amd64.tar.gz", "url-linux-amd64"),
        asset("rs-router_darwin_arm64.tar.gz", "url-darwin-arm64"),
        asset("rs-router_windows_amd64.zip", "url-windows-amd64"),
        asset("checksums.txt", "url-checksums"),
    ];
    assert_eq!(
        match_release_asset(&assets, "darwin", "arm64"),
        "url-darwin-arm64"
    );
    assert_eq!(
        match_release_asset(&assets, "linux", "amd64"),
        "url-linux-amd64"
    );
    assert_eq!(
        match_release_asset(&assets, "windows", "amd64"),
        "url-windows-amd64"
    );

    // Regression for #1229: the tray companion is listed first and shares the OS/arch
    // substrings; the server binary must win and an uncovered platform gets no fallback.
    let v1916 = [
        asset(
            "rs-router-tray-windows-amd64.exe",
            "url-tray-windows-amd64",
        ),
        asset("rs-router-windows-amd64.exe", "url-server-windows-amd64"),
        asset("rs-router-linux-amd64", "url-server-linux-amd64"),
        asset("SHA256SUMS.txt", "url-checksums"),
    ];
    assert_eq!(
        match_release_asset(&v1916, "windows", "amd64"),
        "url-server-windows-amd64"
    );
    assert_eq!(match_release_asset(&v1916, "freebsd", "amd64"), "");
    assert_eq!(
        match_release_asset(&v1916, "linux", "amd64"),
        "url-server-linux-amd64"
    );
}

// go: internal/updater/updater_foreign_platform_test.go::TestMatchReleaseAssetHasNoForeignPlatformFallback
#[test]
fn go_match_release_asset_has_no_foreign_platform_fallback() {
    let assets = [
        asset(
            "rs-router-tray-freebsd-amd64.exe",
            "url-tray-freebsd-amd64",
        ),
        asset("rs-router_windows_amd64.zip", "url-windows-amd64"),
        asset("rs-router_linux_amd64.tar.gz", "url-linux-amd64"),
        asset("SHA256SUMS.txt", "url-checksums"),
    ];
    assert_eq!(match_release_asset(&assets, "freebsd", "amd64"), "");
}

// go: internal/updater/updater_test.go::TestAutoUpdate_StatusAndToggle
#[test]
fn go_auto_update_status_and_toggle() {
    set_auto_update(true);
    assert!(is_auto_update_enabled());
    let st = status();
    assert!(st.auto_update_enabled);
    assert_eq!(st.current_version, CURRENT_VERSION);
    set_auto_update(false);
    assert!(!is_auto_update_enabled());
}

// go: internal/updater/updater_test.go::TestCheckGitHubReleases_PublishesPlatformChecksum
#[tokio::test]
async fn go_check_github_releases_publishes_platform_checksum() {
    let platform = platform_asset();
    let want = "ab".repeat(32);
    let (rel, sums) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (r, s) = (rel.clone(), sums.clone());
    let base = Arc::new(StdMutex::new(String::new()));
    let b = base.clone();
    let (p, w) = (platform.clone(), want.clone());
    let url = serve(move |path| {
        if path.ends_with("/SHA256SUMS.txt") {
            s.fetch_add(1, Ordering::SeqCst);
            return text_resp(format!(
                "{}  rs-router-linux-amd64\n{w} *{p}\n",
                "11".repeat(32)
            ));
        }
        r.fetch_add(1, Ordering::SeqCst);
        json_resp(release_json("v9.9.9", &b.lock().expect("base"), &p, true))
    });
    *base.lock().expect("base") = url.clone();
    let ch = channel("", "o/r", &url, "1.0.0");
    let info = check_github_releases(&http(), &ch, &url)
        .await
        .expect("check");
    assert_eq!(info.download_url, format!("{url}/{platform}"));
    assert_eq!(info.sha256, want);
    assert_eq!(
        sums.load(Ordering::SeqCst),
        1,
        "checksum asset fetched once"
    );
    assert_eq!(rel.load(Ordering::SeqCst), 1, "release API fetched once");
}

// go: internal/updater/updater_test.go::TestCheckGitHubReleases_ChecksumLookupFailures
#[tokio::test]
async fn go_check_github_releases_checksum_lookup_failures() {
    let platform = format!("rs-router_{}_{}", host_os(), host_arch());
    let cases: [(&str, Option<Vec<String>>); 3] = [
        ("release has no SHA256SUMS.txt asset", None),
        (
            "no entry for this platform",
            Some(vec!["ab".repeat(32) + "  rs-router-plan9-mips.tar.gz"]),
        ),
        (
            "unreadable lines",
            Some(vec![
                String::new(),
                "not a checksum line".into(),
                "zz".repeat(32) + "  " + &platform,
            ]),
        ),
    ];
    for (name, lines) in cases {
        let base = Arc::new(StdMutex::new(String::new()));
        let (b, p, l) = (base.clone(), platform.clone(), lines.clone());
        let url = serve(move |path| {
            if path.ends_with("/SHA256SUMS.txt") {
                return text_resp(l.clone().unwrap_or_default().join("\n") + "\n");
            }
            json_resp(release_json(
                "v9.9.9",
                &b.lock().expect("base"),
                &p,
                l.is_some(),
            ))
        });
        *base.lock().expect("base") = url.clone();
        let info = check_github_releases(&http(), &channel("", "o/r", &url, "1.0.0"), &url)
            .await
            .unwrap_or_else(|e| {
                panic!("{name}: a failed checksum lookup must not fail the check: {e}")
            });
        assert_eq!(info.sha256, "", "{name}");
        assert!(info.has_update, "{name}");
        assert_eq!(info.latest_version, "9.9.9");
        assert_eq!(info.download_url, format!("{url}/{platform}"));
    }
}

// go: internal/updater/updater_test.go::TestParseChecksumLine
#[test]
fn go_parse_checksum_line() {
    let digest = "9a".repeat(32);
    let ok = |line: String, name: &str| {
        assert_eq!(
            parse_checksum_line(&line),
            Some((digest.clone(), name.to_owned())),
            "{line:?}"
        );
    };
    ok(
        format!("{digest}  rs-router-linux-amd64"),
        "rs-router-linux-amd64",
    );
    ok(
        format!("{digest} rs-router-linux-amd64"),
        "rs-router-linux-amd64",
    );
    ok(
        format!("{digest} *rs-router-linux-amd64"),
        "rs-router-linux-amd64",
    );
    ok(
        format!("{digest}  ./rs-router-linux-amd64"),
        "./rs-router-linux-amd64",
    );
    for bad in [
        "abc123  rs-router-linux-amd64".to_owned(),
        format!("{}  rs-router-linux-amd64", "zz".repeat(32)),
        digest.clone(),
        String::new(),
    ] {
        assert_eq!(parse_checksum_line(&bad), None, "{bad:?}");
    }
}

// go: internal/updater/updater_test.go::TestAssetFileName
#[test]
fn go_asset_file_name() {
    for (url, want) in [
        (
            "https://example.test/rs-router-linux-amd64",
            "rs-router-linux-amd64",
        ),
        (
            "https://example.test/rs-router-windows-amd64.exe?token=abc",
            "rs-router-windows-amd64.exe",
        ),
        ("https://example.test/dir/", "dir"),
        (
            "rs-router-darwin-arm64.tar.gz",
            "rs-router-darwin-arm64.tar.gz",
        ),
    ] {
        assert_eq!(asset_file_name(url), want, "{url}");
    }
}

fn stub_binary(payload: &[u8]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("rs-router");
    fs::write(&path, payload).expect("write");
    (dir, path)
}

// go: internal/updater/updater_test.go::TestPerformSelfUpdate_RefusesInstallWithoutChecksum
#[tokio::test]
async fn go_perform_self_update_refuses_install_without_checksum() {
    let _g = GLOBAL.lock().await;
    let (_d, stub) = stub_binary(b"ORIGINAL_RUNNING_BINARY");
    let url = serve(|_| {
        Resp(
            200,
            "application/gzip",
            targz("rs-router", &b"NEW_BINARY_PAYLOAD".repeat(200)),
        )
    });
    let err = perform_self_update_at(
        &http(),
        &stub,
        &format!("{url}/rs-router_linux_amd64.tar.gz"),
        "",
    )
    .await
    .expect_err("no checksum");
    assert!(err.contains("no checksum"), "{err}");
    assert_eq!(fs::read(&stub).expect("read"), b"ORIGINAL_RUNNING_BINARY");
}

// go: internal/updater/updater_test.go::TestPerformSelfUpdate_KeepsBinaryOnChecksumMismatch
#[tokio::test]
async fn go_perform_self_update_keeps_binary_on_checksum_mismatch() {
    let _g = GLOBAL.lock().await;
    let (_d, stub) = stub_binary(b"ORIGINAL_RUNNING_BINARY");
    let url = serve(|_| {
        Resp(
            200,
            "application/gzip",
            targz("rs-router", &b"NEW_BINARY_PAYLOAD".repeat(200)),
        )
    });
    let err = perform_self_update_at(
        &http(),
        &stub,
        &format!("{url}/rs-router_linux_amd64.tar.gz"),
        &"ff".repeat(32),
    )
    .await
    .expect_err("mismatch");
    assert!(err.contains("SHA256 mismatch"), "{err}");
    assert_eq!(fs::read(&stub).expect("read"), b"ORIGINAL_RUNNING_BINARY");
}

// go: internal/updater/updater_test.go::TestRunCheckCycle_SkipsPrereleaseForFinalInstall
#[tokio::test]
async fn go_run_check_cycle_skips_prerelease_for_final_install() {
    let _g = GLOBAL.lock().await;
    let (_d, stub) = stub_binary(b"ORIGINAL_RUNNING_BINARY");
    let payload = b"NEW_BINARY_PAYLOAD".repeat(200);
    let digest = compute_sha256(&payload);
    let asset_name = platform_asset();
    let release = Arc::new(StdMutex::new(String::from("1.9.8-rc1")));
    let base = Arc::new(StdMutex::new(String::new()));
    let (rel, b, a, d, pl) = (
        release.clone(),
        base.clone(),
        asset_name.clone(),
        digest.clone(),
        payload.clone(),
    );
    let url = serve(move |path| {
        if path == "/repos/owner/repo/releases/latest" {
            let tag = format!("v{}", rel.lock().expect("release"));
            return json_resp(release_json(&tag, &b.lock().expect("base"), &a, true));
        }
        if path.ends_with("/SHA256SUMS.txt") {
            return text_resp(format!("{d}  {a}\n"));
        }
        if path == format!("/{a}") {
            return Resp(200, "application/gzip", targz("rs-router", &pl));
        }
        not_found()
    });
    *base.lock().expect("base") = url.clone();
    let ch = channel(&format!("{url}/manifest.json"), "owner/repo", &url, "1.9.7");
    set_auto_update(true);
    let restarts = Arc::new(AtomicUsize::new(0));
    let r = restarts.clone();
    let restart = move || {
        r.fetch_add(1, Ordering::SeqCst);
    };

    // A prerelease carrying a valid checksum is still not applied.
    run_check_cycle(&http(), &ch, &stub, &restart).await;
    let info = check_github_releases(
        &http(),
        &ch,
        &format!("{url}/repos/owner/repo/releases/latest"),
    )
    .await
    .expect("check");
    assert!(
        info.has_update && info.latest_version == "1.9.8-rc1",
        "{info:?}"
    );
    assert_eq!(info.sha256, digest);
    assert_eq!(
        fs::read(&stub).expect("stub"),
        b"ORIGINAL_RUNNING_BINARY",
        "prerelease was auto-applied"
    );
    assert_eq!(restarts.load(Ordering::SeqCst), 0);

    // The final release is applied: the binary is replaced and a restart scheduled.
    *release.lock().expect("release") = "1.9.8".into();
    run_check_cycle(&http(), &ch, &stub, &restart).await;
    assert_eq!(
        fs::read(&stub).expect("installed"),
        payload,
        "installed binary does not match the release payload"
    );
    assert_eq!(restarts.load(Ordering::SeqCst), 1);
    set_auto_update(false);
}

// go: internal/updater/updater_test.go::TestCheckUpdate_ManifestWithoutDigestFallsThroughToReleaseDigest
#[tokio::test]
async fn go_check_update_manifest_without_digest_falls_through_to_release_digest() {
    let _g = GLOBAL.lock().await;
    let payload = b"NEW_BINARY_PAYLOAD".repeat(200);
    let digest = compute_sha256(&payload);
    let asset_name = platform_asset();
    let release_requests = Arc::new(AtomicUsize::new(0));
    let base = Arc::new(StdMutex::new(String::new()));
    let (rr, b, a, d) = (
        release_requests.clone(),
        base.clone(),
        asset_name.clone(),
        digest.clone(),
    );
    let url = serve(move |path| match path {
        // Exactly the shape this repo publishes: no sha256 key at all.
        "/version.json" => json_resp(json!({
            "downloadUrl": "https://example.invalid/releases/latest", "latestVersion": "1.9.7", "releaseNotes": "notes"
        })),
        "/repos/owner/repo/releases/latest" => {
            rr.fetch_add(1, Ordering::SeqCst);
            json_resp(release_json("v1.9.7", &b.lock().expect("base"), &a, true))
        }
        p if p.ends_with("/SHA256SUMS.txt") => text_resp(format!("{d}  {a}\n")),
        _ => not_found(),
    });
    *base.lock().expect("base") = url.clone();
    let info = check_update(
        &http(),
        &channel(&format!("{url}/version.json"), "owner/repo", &url, "1.9.6"),
    )
    .await
    .expect("check");
    assert!(
        release_requests.load(Ordering::SeqCst) > 0,
        "manifest answered without consulting the release digest"
    );
    assert_eq!(info.sha256, digest);
    assert_eq!(
        info.source, "manifest",
        "the pin is the answer, the feed only fills the digest"
    );
    assert!(
        info.has_update && info.latest_version == "1.9.7",
        "{info:?}"
    );
}

// go: internal/updater/updater_test.go::TestCheckUpdate_ManifestWithDigestStillAnswersWithoutGitHub
#[tokio::test]
async fn go_check_update_manifest_with_digest_still_answers_without_git_hub() {
    let _g = GLOBAL.lock().await;
    let digest = "cd".repeat(32);
    let release_requests = Arc::new(AtomicUsize::new(0));
    let (rr, d) = (release_requests.clone(), digest.clone());
    let url = serve(move |path| {
        if path == "/version.json" {
            return json_resp(
                json!({"latestVersion": "1.9.7", "downloadUrl": "https://example.invalid/bin.zip", "sha256": d}),
            );
        }
        rr.fetch_add(1, Ordering::SeqCst);
        json_resp(json!({"tag_name": "v1.9.7", "assets": []}))
    });
    let info = check_update(
        &http(),
        &channel(&format!("{url}/version.json"), "owner/repo", &url, "1.9.6"),
    )
    .await
    .expect("check");
    assert_eq!(info.sha256, digest);
    assert_eq!(info.source, "manifest");
    assert_eq!(
        release_requests.load(Ordering::SeqCst),
        0,
        "consulted GitHub for a manifest that already had a digest"
    );
}

// go: internal/updater/updater_test.go::TestCheckUpdate_UpToDateManifestNeedsNoDigest
#[tokio::test]
async fn go_check_update_up_to_date_manifest_needs_no_digest() {
    let _g = GLOBAL.lock().await;
    let url = serve(|path| {
        if path == "/version.json" {
            json_resp(json!({"latestVersion": "1.9.6"}))
        } else {
            Resp(500, "text/plain", Vec::new())
        }
    });
    let info = check_update(
        &http(),
        &channel(&format!("{url}/version.json"), "owner/repo", &url, "1.9.6"),
    )
    .await
    .expect("check");
    assert!(!info.has_update, "{info:?}");
    assert_eq!(info.source, "manifest");
}

// go: internal/updater/updater_test.go::TestCheckUpdate_ManifestWithoutDigestServesAsFallbackWhenGitHubFails
#[tokio::test]
async fn go_check_update_manifest_without_digest_serves_as_fallback_when_git_hub_fails() {
    let _g = GLOBAL.lock().await;
    let release_requests = Arc::new(AtomicUsize::new(0));
    let rr = release_requests.clone();
    let url = serve(move |path| {
        if path == "/version.json" {
            return json_resp(json!({
                "downloadUrl": "https://example.invalid/releases/latest", "latestVersion": "1.9.7", "releaseNotes": "notes from manifest"
            }));
        }
        rr.fetch_add(1, Ordering::SeqCst);
        Resp(503, "text/plain", Vec::new())
    });
    let info = check_update(
        &http(),
        &channel(&format!("{url}/version.json"), "owner/repo", &url, "1.9.6"),
    )
    .await
    .expect("manifest lead must serve as fallback on a GitHub outage");
    assert_eq!(release_requests.load(Ordering::SeqCst), 1);
    assert!(
        info.has_update && info.latest_version == "1.9.7",
        "{info:?}"
    );
    assert_eq!(info.release_notes, "notes from manifest");
    assert_eq!(info.source, "manifest");
    assert_eq!(info.sha256, "");
    assert_eq!(cached_info().latest_version, "1.9.7");
}

// go: internal/updater/updater_pin_test.go::TestCheckUpdate_ManifestPinBeatsNewerRelease
#[tokio::test]
async fn go_check_update_manifest_pin_beats_newer_release() {
    let _g = GLOBAL.lock().await;
    let digest = compute_sha256(&b"NEWER_BINARY_PAYLOAD".repeat(200));
    let asset_name = platform_asset();
    let base = Arc::new(StdMutex::new(String::new()));
    let (b, a, d) = (base.clone(), asset_name.clone(), digest.clone());
    let url = serve(move |path| match path {
        "/version.json" => json_resp(json!({
            "downloadUrl": format!("{}/pinned-asset", b.lock().expect("base")),
            "latestVersion": "1.9.20", "releaseNotes": "pinned notes"
        })),
        "/repos/owner/repo/releases/latest" => {
            json_resp(release_json("v1.9.21", &b.lock().expect("base"), &a, true))
        }
        p if p.ends_with("/SHA256SUMS.txt") => text_resp(format!("{d}  {a}\n")),
        _ => not_found(),
    });
    *base.lock().expect("base") = url.clone();
    let info = check_update(
        &http(),
        &channel(&format!("{url}/version.json"), "owner/repo", &url, "1.9.19"),
    )
    .await
    .expect("check");
    assert_eq!(info.latest_version, "1.9.20", "the pinned version");
    assert_eq!(info.download_url, format!("{url}/pinned-asset"));
    assert_eq!(
        info.sha256, "",
        "the feed's digest verifies 1.9.21, not the pinned 1.9.20"
    );
    assert_eq!(info.source, "manifest");
    assert!(info.has_update);
}

// go: internal/updater/updater_pin_test.go::TestCheckUpdate_ManifestPinFillsDigestFromSameVersionRelease
#[tokio::test]
async fn go_check_update_manifest_pin_fills_digest_from_same_version_release() {
    let _g = GLOBAL.lock().await;
    let digest = compute_sha256(&b"PINNED_BINARY_PAYLOAD".repeat(200));
    let asset_name = platform_asset();
    let base = Arc::new(StdMutex::new(String::new()));
    let (b, a, d) = (base.clone(), asset_name.clone(), digest.clone());
    let url = serve(move |path| match path {
        "/version.json" => json_resp(
            json!({"latestVersion": "1.9.20", "downloadUrl": format!("{}/{}", b.lock().expect("base"), a)}),
        ),
        "/repos/owner/repo/releases/latest" => {
            json_resp(release_json("v1.9.20", &b.lock().expect("base"), &a, true))
        }
        p if p.ends_with("/SHA256SUMS.txt") => text_resp(format!("{d}  {a}\n")),
        _ => not_found(),
    });
    *base.lock().expect("base") = url.clone();
    let info = check_update(
        &http(),
        &channel(&format!("{url}/version.json"), "owner/repo", &url, "1.9.19"),
    )
    .await
    .expect("check");
    assert_eq!(info.latest_version, "1.9.20");
    assert_eq!(info.sha256, digest);
    assert_eq!(
        info.source, "manifest",
        "the pin is the answer, the feed only fills the digest"
    );
}

// go: internal/updater/updater_pin_test.go::TestCheckUpdate_ReleaseFeedAnswersWhenManifestAbsent
#[tokio::test]
async fn go_check_update_release_feed_answers_when_manifest_absent() {
    let _g = GLOBAL.lock().await;
    let asset_name = platform_asset();
    let base = Arc::new(StdMutex::new(String::new()));
    let (b, a) = (base.clone(), asset_name.clone());
    let url = serve(move |path| {
        if path == "/repos/owner/repo/releases/latest" {
            return json_resp(release_json("v1.9.21", &b.lock().expect("base"), &a, false));
        }
        not_found()
    });
    *base.lock().expect("base") = url.clone();
    let info = check_update(
        &http(),
        &channel(&format!("{url}/missing.json"), "owner/repo", &url, "1.9.19"),
    )
    .await
    .expect("check");
    assert!(
        info.latest_version == "1.9.21" && info.source == "github_releases",
        "{info:?}"
    );
}

// go: internal/updater/fork_channel_test.go::TestParityUnconfiguredChannelMakesNoRequest
#[tokio::test]
async fn go_parity_unconfigured_channel_makes_no_request() {
    let _g = GLOBAL.lock().await;
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let url = serve(move |_| {
        h.fetch_add(1, Ordering::SeqCst);
        not_found()
    });
    let (_d, stub) = stub_binary(b"ORIGINAL_RUNNING_BINARY");
    let ch = channel("", "", &url, "1.0.0");

    run_check_cycle(&http(), &ch, &stub, &|| {}).await;

    assert_eq!(hits.load(Ordering::SeqCst), 0, "no update request may leave");
    assert_eq!(
        fs::read(&stub).expect("read stub"),
        b"ORIGINAL_RUNNING_BINARY",
        "unconfigured periodic check must not replace the binary"
    );
}

// go: internal/updater/fork_channel_test.go::TestParityForkFallbackStaysOnConfiguredRepository
#[tokio::test]
async fn go_parity_fork_fallback_stays_on_configured_repository() {
    let _g = GLOBAL.lock().await;
    let digest = "a".repeat(64);
    let asset_name = platform_asset();
    let base = Arc::new(StdMutex::new(String::new()));
    let (b, a, d) = (base.clone(), asset_name.clone(), digest.clone());
    let unexpected = Arc::new(AtomicUsize::new(0));
    let u = unexpected.clone();
    let url = serve(move |path| match path {
        "/manifest" => not_found(),
        "/repos/fixture/fork/releases/latest" => json_resp(release_json(
            "v1.0.1-local.2",
            &b.lock().expect("base"),
            &a,
            true,
        )),
        "/SHA256SUMS.txt" => text_resp(format!("{d}  {a}\n")),
        _ => {
            u.fetch_add(1, Ordering::SeqCst);
            not_found()
        }
    });
    *base.lock().expect("base") = url.clone();
    let info = check_update(
        &http(),
        &channel(
            &format!("{url}/manifest"),
            "fixture/fork",
            &url,
            "1.0.1-local.1",
        ),
    )
    .await
    .expect("check");
    assert_eq!(info.source, "github_releases");
    assert_eq!(info.download_url, format!("{url}/{asset_name}"));
    assert_eq!(info.sha256, digest);
    assert!(info.has_update);
    assert_eq!(
        unexpected.load(Ordering::SeqCst),
        0,
        "unexpected update path requested"
    );
}

// go: internal/updater/fork_channel_test.go::TestParityHalfConfiguredChannelStillChecks
#[tokio::test]
async fn go_parity_half_configured_channel_still_checks() {
    let _g = GLOBAL.lock().await;
    // Manifest only: no repo request may leave.
    let digest = "b".repeat(64);
    let base = Arc::new(StdMutex::new(String::new()));
    let (b, d) = (base.clone(), digest.clone());
    let stray = Arc::new(AtomicUsize::new(0));
    let s = stray.clone();
    let url = serve(move |path| {
        if path != "/manifest" {
            s.fetch_add(1, Ordering::SeqCst);
            return not_found();
        }
        json_resp(
            json!({"latestVersion": "1.0.2", "downloadUrl": format!("{}/asset", b.lock().expect("base")), "sha256": d}),
        )
    });
    *base.lock().expect("base") = url.clone();
    let info = check_update(
        &http(),
        &channel(&format!("{url}/manifest"), "", &url, "1.0.1-local.1"),
    )
    .await
    .expect("manifest-only channel");
    assert!(info.source == "manifest" && info.has_update, "{info:?}");
    assert_eq!(
        stray.load(Ordering::SeqCst),
        0,
        "repo channel is unconfigured"
    );

    // Repo only: no manifest request may leave.
    let digest = "a".repeat(64);
    let asset_name = platform_asset();
    let base = Arc::new(StdMutex::new(String::new()));
    let (b, a, d) = (base.clone(), asset_name.clone(), digest.clone());
    let stray = Arc::new(AtomicUsize::new(0));
    let s = stray.clone();
    let url = serve(move |path| match path {
        "/repos/fixture/fork/releases/latest" => {
            json_resp(release_json("v1.0.2", &b.lock().expect("base"), &a, true))
        }
        "/SHA256SUMS.txt" => text_resp(format!("{d}  {a}\n")),
        _ => {
            s.fetch_add(1, Ordering::SeqCst);
            not_found()
        }
    });
    *base.lock().expect("base") = url.clone();
    let info = check_update(&http(), &channel("", "fixture/fork", &url, "1.0.1-local.1"))
        .await
        .expect("repo-only channel");
    assert!(
        info.source == "github_releases" && info.has_update,
        "{info:?}"
    );
    assert_eq!(
        stray.load(Ordering::SeqCst),
        0,
        "manifest channel is unconfigured"
    );
}
