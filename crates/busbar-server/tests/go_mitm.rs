use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
};

use busbar_server::mitm::{
    Manager, Server, all_domains, cert,
    handlers::{self, Inbound, Router, Tool, rewrite_antigravity_user_agent},
    hosts_entries,
};
use serde_json::{Value, json};

fn x509(pem: &str) -> Vec<u8> {
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    base64::Engine::decode(&base64::engine::general_purpose::STANDARD, body).expect("base64 pem")
}

// go: internal/mitm/mitm_test.go::TestAllDomains
#[test]
fn go_all_domains() {
    let domains = all_domains();
    assert!(!domains.is_empty());
    assert!(domains.contains(&"cloudcode-pa.googleapis.com"));
}

// go: internal/mitm/mitm_test.go::TestGetHandler_stripsPort
#[test]
fn go_get_handler_strips_port() {
    assert_eq!(
        handlers::handler_for("cloudcode-pa.googleapis.com:443"),
        Some(Tool::Antigravity)
    );
    assert_eq!(handlers::handler_for("CHATGPT.com"), Some(Tool::Codex));
    assert_eq!(handlers::handler_for("example.com"), None);
}

// go: internal/mitm/mitm_test.go::TestCertToPEM
#[test]
fn go_cert_to_pem() {
    let ca = cert::generate_root_ca().expect("root CA");
    assert!(
        ca.cert_pem.starts_with("-----BEGIN CERTIFICATE-----"),
        "{}",
        ca.cert_pem
    );
    let der = x509(&ca.cert_pem);
    let (_, parsed) = x509_parser::parse_x509_certificate(&der).expect("valid certificate");
    assert!(parsed.is_ca());
}

// go: internal/mitm/mitm_test.go::TestGenerateLeafCert
#[test]
fn go_generate_leaf_cert() {
    let ca = cert::generate_root_ca().expect("root CA");
    let leaf = cert::generate_leaf_cert("test.example.com", &ca).expect("leaf");
    let der = x509(&ca.cert_pem);
    let (_, ca_cert) = x509_parser::parse_x509_certificate(&der).expect("ca");
    let (_, leaf_cert) = x509_parser::parse_x509_certificate(&leaf.cert_der).expect("leaf");
    let sans = leaf_cert
        .subject_alternative_name()
        .expect("san ext")
        .expect("san present")
        .value
        .general_names
        .iter()
        .map(|n| n.to_string())
        .collect::<Vec<_>>();
    assert_eq!(sans, ["DNSName(test.example.com)"], "{sans:?}");
    leaf_cert
        .verify_signature(Some(ca_cert.public_key()))
        .expect("leaf cert signature not valid");
}

// go: internal/mitm/mitm_test.go::TestPrivateKeyToPEM
#[test]
fn go_private_key_to_pem() {
    let ca = cert::generate_root_ca().expect("root CA");
    let leaf = cert::generate_leaf_cert("test.example.com", &ca).expect("leaf");
    assert!(
        leaf.key_pem.starts_with("-----BEGIN PRIVATE KEY-----"),
        "{}",
        leaf.key_pem
    );
    assert!(!x509(&leaf.key_pem).is_empty());
}

// go: internal/mitm/mitm_test.go::TestRootCASaveAndLoad
#[test]
fn go_root_ca_save_and_load() {
    let dir = tempfile::tempdir().expect("dir");
    let (cert_path, key_path) = (
        dir.path().join("testCA.pem"),
        dir.path().join("testCA-key.pem"),
    );
    let ca = cert::generate_root_ca().expect("root CA");
    cert::save_root_ca(&cert_path, &key_path, &ca).expect("save");
    let loaded = cert::load_root_ca(&cert_path, &key_path).expect("load");
    let der = x509(&loaded.cert_pem);
    let (_, parsed) = x509_parser::parse_x509_certificate(&der).expect("parse");
    assert!(parsed.is_ca(), "loaded cert should be CA");
    // The loaded CA can still issue.
    cert::generate_leaf_cert("a.example.com", &loaded).expect("leaf from loaded CA");
}

// go: internal/mitm/mitm_test.go::TestHostsEntries
#[test]
fn go_hosts_entries() {
    let entries = hosts_entries();
    assert!(
        entries.contains("cloudcode-pa.googleapis.com"),
        "antigravity domain"
    );
    assert!(entries.contains("chatgpt.com"), "codex domain");
    assert!(entries.contains("# busbar-mitm"), "marker comment");
}

// go: internal/mitm/mitm_test.go::TestEnsureRootCA
#[test]
fn go_ensure_root_ca() {
    let dir = tempfile::tempdir().expect("dir");
    let first = cert::ensure_root_ca_with(dir.path(), false).expect("ensure");
    let second = cert::ensure_root_ca_with(dir.path(), false).expect("ensure again");
    assert_eq!(
        first.cert_pem, second.cert_pem,
        "second call should return the cached cert"
    );
}

// go: internal/mitm/mitm_test.go::TestMITMDir
#[test]
fn go_mitm_dir() {
    assert!(cert::mitm_dir(Path::new("/tmp/test")).ends_with("tmp/test/mitm"));
}

// go: internal/mitm/mitm_test.go::TestCertDir
#[test]
fn go_cert_dir() {
    assert!(cert::cert_dir(Path::new("/tmp/test")).ends_with("tmp/test/mitm/certs"));
}

// go: internal/mitm/mitm_test.go::TestGetOrCreateLeafCert
#[test]
fn go_get_or_create_leaf_cert() {
    let dir = tempfile::tempdir().expect("dir");
    let ca = cert::ensure_root_ca_with(dir.path(), false).expect("ca");
    let first = cert::get_or_create_leaf_cert(dir.path(), "test.example.com", &ca).expect("leaf");
    let second =
        cert::get_or_create_leaf_cert(dir.path(), "test.example.com", &ca).expect("leaf again");
    assert_eq!(
        first.cert_der, second.cert_der,
        "second call should return the cached cert"
    );
    assert!(
        cert::get_or_create_leaf_cert(dir.path(), "../outside", &ca).is_err(),
        "path traversal must be refused"
    );
}

// go: internal/mitm/mitm_test.go::TestManagerStatus_noInit
#[test]
fn go_manager_status_no_init() {
    let dir = tempfile::tempdir().expect("dir");
    assert!(
        !Manager::new(dir.path()).status().running,
        "expected not running before Enable"
    );
}

// go: internal/mitm/mitm_test.go::TestNewServer_noCA
#[test]
fn go_new_server_no_ca() {
    let dir = tempfile::tempdir().expect("dir");
    let base = dir.path().join("fresh");
    Server::new_with(&base, false).expect("NewServer should create the CA");
    assert!(cert::root_ca_paths(&base).0.exists());
}

// go: internal/mitm/cert_atomic_test.go::TestSaveRootCA_AtomicReplace
#[test]
fn go_save_root_ca_atomic_replace() {
    let dir = tempfile::tempdir().expect("dir");
    let (cert_path, key_path) = (dir.path().join("cert.pem"), dir.path().join("key.pem"));
    let ca = cert::generate_root_ca().expect("root CA");
    cert::save_root_ca(&cert_path, &key_path, &ca).expect("save");
    let mode = |p: &Path| fs::metadata(p).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode(&key_path), 0o600, "key mode");
    // A second save keeps the mode the operator chose on the cert.
    fs::set_permissions(&cert_path, fs::Permissions::from_mode(0o640)).expect("chmod");
    cert::save_root_ca(&cert_path, &key_path, &ca).expect("save again");
    assert_eq!(mode(&cert_path), 0o640, "cert mode preserved");
    for e in fs::read_dir(dir.path()).expect("readdir") {
        let name = e.expect("entry").file_name();
        assert!(
            !name.to_string_lossy().starts_with(".tmp-"),
            "temp left behind: {name:?}"
        );
    }
}

// ---- handlers -------------------------------------------------------------

#[derive(Default, Clone)]
struct Captured {
    body: Vec<u8>,
    user_agent: String,
}

/// A router stand-in recording the last forwarded request.
fn capture_router() -> (Router, Arc<Mutex<Captured>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    let captured: Arc<Mutex<Captured>> = Arc::default();
    let c = captured.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let (head_end, length) = loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                raw.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&raw).into_owned();
                if let Some(i) = text.find("\r\n\r\n") {
                    let len = text[..i]
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if raw.len() >= i + 4 + len {
                        break (i + 4, len);
                    }
                }
                if n == 0 {
                    break (raw.len(), 0);
                }
            };
            let head = String::from_utf8_lossy(&raw[..head_end]).into_owned();
            let ua = head
                .lines()
                .find_map(|l| {
                    l.to_lowercase()
                        .starts_with("user-agent:")
                        .then(|| l[11..].trim().to_owned())
                })
                .unwrap_or_default();
            *c.lock().expect("captured") = Captured {
                body: raw[head_end..head_end + length].to_vec(),
                user_agent: ua,
            };
            let body = br#"{"choices":[{"message":{"content":"ok"}}]}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(body);
        }
    });
    (Router::new(base), captured)
}

async fn run(tool: Tool, url: &str, ua: Option<&str>, body: &Value) -> Captured {
    let (router, captured) = capture_router();
    let mut headers = http::HeaderMap::new();
    if let Some(ua) = ua {
        headers.insert("user-agent", ua.parse().expect("ua"));
    }
    let raw = body.to_string().into_bytes();
    tool.handle(
        &router,
        &Inbound {
            url,
            headers: &headers,
            body: &raw,
        },
    )
    .await;
    captured.lock().expect("captured").clone()
}

// go: internal/mitm/handlers/mitm_handlers_test.go::TestHandleKiro_RemoveSystemPrompt
#[tokio::test]
async fn go_handle_kiro_remove_system_prompt() {
    let body = json!({"model": "test-model", "systemPrompt": "should be removed", "messages": [{"role": "user", "content": "hi"}]});
    let got = run(Tool::Kiro, "/v1/chat/completions", None, &body).await;
    assert!(!got.body.is_empty(), "expected captured body");
    let parsed: Value = serde_json::from_slice(&got.body).expect("json");
    assert!(
        parsed.get("systemPrompt").is_none(),
        "systemPrompt should be removed"
    );
    assert_eq!(parsed["model"], "kiro/test-model");
}

// go: internal/mitm/handlers/mitm_handlers_test.go::TestHandleKiro_InlineImages
#[tokio::test]
async fn go_handle_kiro_inline_images() {
    let body = json!({"model": "test-model", "userInputMessage": {"content": "hello", "images": [
        {"format": "png", "source": {"bytes": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"}}
    ]}});
    let got = run(Tool::Kiro, "/v1/chat/completions", None, &body).await;
    assert!(!got.body.is_empty(), "expected captured body");
    let parsed: Value = serde_json::from_slice(&got.body).expect("json");
    let content = parsed["messages"][0]["content"]
        .as_array()
        .unwrap_or_else(|| panic!("messages with image: {parsed}"));
    let found = content.iter().any(|c| {
        c["type"] == "image_url"
            && c["image_url"]["url"]
                .as_str()
                .is_some_and(|u| u.starts_with("data:image/png;base64,"))
    });
    assert!(found, "expected image_url with base64, got {content:?}");
    assert!(
        parsed["userInputMessage"].get("images").is_none(),
        "images should be removed after conversion"
    );
}

// go: internal/mitm/handlers/mitm_handlers_test.go::TestHandleAntigravity_CatalogPreserve
#[tokio::test]
async fn go_handle_antigravity_catalog_preserve() {
    let body = json!({"model": "test", "metadata": {"ideVersion": "2.11.0"}});
    let got = run(
        Tool::Antigravity,
        "/v1internal:fetchAvailableModels",
        Some("antigravity/2.11.0"),
        &body,
    )
    .await;
    assert!(!got.body.is_empty());
    let parsed: Value = serde_json::from_slice(&got.body).expect("json");
    assert_ne!(
        parsed["metadata"]["ideVersion"], "2.33.0",
        "catalog request should preserve 2.11.0"
    );
    assert_ne!(
        got.user_agent, "antigravity/2.33.0",
        "catalog should preserve the User-Agent"
    );

    let body = json!({"model": "gemini-3.8-flash", "metadata": {"ideVersion": "2.11.0"}});
    let got = run(
        Tool::Antigravity,
        "/v1internal:streamGenerateContent?alt=sse",
        Some("antigravity/2.11.0"),
        &body,
    )
    .await;
    let parsed: Value = serde_json::from_slice(&got.body).expect("json");
    assert_eq!(
        parsed["metadata"]["ideVersion"], "2.33.0",
        "generation overrides the IDE version"
    );
    assert_eq!(got.user_agent, "antigravity/2.33.0");
    assert_eq!(parsed["model"], "antigravity/gemini-3.8-flash");
    assert_eq!(parsed["userAgent"], "antigravity");
}

// go: internal/mitm/handlers/mitm_handlers_test.go::TestRewriteAntigravityUserAgent
#[test]
fn go_rewrite_antigravity_user_agent() {
    for (ua, want) in [
        (
            "antigravity/hub/2.32.2 darwin/arm64",
            "antigravity/hub/2.33.0 darwin/arm64",
        ),
        (
            "antigravity/2.32.2 linux/x64",
            "antigravity/2.33.0 linux/x64",
        ),
        ("antigravity/2.32.2", "antigravity/2.33.0"),
        ("antigravity/hub/2.11.0", "antigravity/hub/2.33.0"),
        ("curl/7.68.0", "curl/7.68.0"),
        ("", ""),
    ] {
        assert_eq!(rewrite_antigravity_user_agent(ua, "2.33.0"), want, "{ua:?}");
    }
}

// go: internal/mitm/handlers/mitm_handlers_test.go::TestHandleAntigravity_GenerationOverridesIDEVersion
#[tokio::test]
async fn go_handle_antigravity_generation_overrides_ide_version() {
    let body = json!({"model": "gemini-3.8-flash", "metadata": {"ideVersion": "2.32.2"}});
    let got = run(
        Tool::Antigravity,
        "/v1internal:streamGenerateContent?alt=sse",
        Some("antigravity/hub/2.32.2 darwin/arm64"),
        &body,
    )
    .await;
    assert_eq!(got.user_agent, "antigravity/hub/2.33.0 darwin/arm64");
}
