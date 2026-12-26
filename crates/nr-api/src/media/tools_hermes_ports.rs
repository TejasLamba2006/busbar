//! Ports of `hermes_settings_test.go` and `hermes_profiles_test.go`.

use std::path::{Path, PathBuf};

use axum::Router;
use serde_json::{Value, json};

use super::{list, resolve, routes};
use crate::{
    ApiState,
    media::{
        clientconfig::env,
        test_support::{call, state},
    },
};

/// Scratch `HERMES_HOME` for one test (thread-scoped, like `t.Setenv`).
fn hermes_home() -> (tempfile::TempDir, PathBuf, env::Scope) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let scope = env::scoped(&[("HERMES_HOME", root.to_str().unwrap())]);
    (dir, root, scope)
}

fn write_profile(root: &Path, name: &str, config: &str) -> PathBuf {
    let dir = root.join("profiles").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.yaml"), config).unwrap();
    dir
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

async fn send(state: &ApiState, method: &str, uri: &str, body: &str) -> (u16, String) {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .body(axum::body::Body::from(body.to_owned()))
        .unwrap();
    let (status, _, bytes) = call(Router::new().merge(routes()), state, request).await;
    (
        status.as_u16(),
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

async fn post_settings(state: &ApiState, body: Value) -> (u16, String) {
    send(
        state,
        "POST",
        "/api/cli-tools/hermes-settings",
        &body.to_string(),
    )
    .await
}

fn decode(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("body {body:?}: {e}"))
}

// go: internal/handlers/media/hermes_settings_test.go::TestHermesGet_InvalidProfileIs400
#[tokio::test]
async fn get_invalid_profile_is_400() {
    let (_dir, _root, _scope) = hermes_home();
    let (_db, state) = state();
    let (status, body) = send(
        &state,
        "GET",
        "/api/cli-tools/hermes-settings?profile=..%2Fsecrets",
        "",
    )
    .await;
    assert_eq!(status, 400, "{body}");
}

// go: internal/handlers/media/hermes_settings_test.go::TestHermesGet_MissingNamedProfileIs404
#[tokio::test]
async fn get_missing_named_profile_is_404() {
    let (_dir, root, _scope) = hermes_home();
    let (_db, state) = state();
    let (status, body) = send(
        &state,
        "GET",
        "/api/cli-tools/hermes-settings?profile=ghost",
        "",
    )
    .await;
    assert_eq!(status, 404, "{body}");
    std::fs::write(root.join("config.yaml"), "telemetry: false\n").unwrap();
    let (status, body) = send(&state, "GET", "/api/cli-tools/hermes-settings", "").await;
    assert_eq!(status, 200, "default profile: {body}");
}

// go: internal/handlers/media/hermes_settings_test.go::TestHermesPost_ApplyIsScopedToOneProfile
#[tokio::test]
async fn post_apply_is_scoped_to_one_profile() {
    let (_dir, root, _scope) = hermes_home();
    let work_dir = write_profile(&root, "work", "");
    let (_db, state) = state();
    let (status, body) = post_settings(
        &state,
        json!({
            "profile": "work",
            "baseUrl": "http://127.0.0.1:20130",
            "apiKey": "sk-test-key",
            "model": "deepseek/deepseek-chat",
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let work = read(&work_dir.join("config.yaml"));
    assert!(
        work.contains("default: \"deepseek/deepseek-chat\""),
        "{work}"
    );
    assert!(
        work.contains("base_url: \"http://127.0.0.1:20130/v1\""),
        "{work}"
    );
    let env_file = read(&work_dir.join(".env"));
    assert!(
        env_file.contains("OPENAI_API_KEY=sk-test-key"),
        "{env_file:?}"
    );
    assert!(
        !root.join("config.yaml").exists(),
        "default profile was written by a scoped apply"
    );
}

// go: internal/handlers/media/hermes_settings_test.go::TestHermesPost_KeepsForeignConfigInSameFile
#[tokio::test]
async fn post_keeps_foreign_config_in_same_file() {
    let (_dir, root, _scope) = hermes_home();
    let dir = write_profile(
        &root,
        "work",
        "telemetry: false\ndelegation:\n  model: \"openrouter/x\"\n  provider: \"openrouter\"\n",
    );
    let (_db, state) = state();
    let (status, body) = post_settings(
        &state,
        json!({
            "profile": "work",
            "baseUrl": "http://127.0.0.1:20130/v1",
            "selections": [{"role": "default", "model": "deepseek/chat"}],
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let got = read(&dir.join("config.yaml"));
    assert!(
        got.contains("telemetry: false"),
        "unrelated key lost:\n{got}"
    );
    assert!(
        got.contains("model: \"openrouter/x\""),
        "foreign delegation rewritten:\n{got}"
    );
}

// go: internal/handlers/media/hermes_settings_test.go::TestHermesDelete_KeepsBlocksOwnedByOtherProviders
#[tokio::test]
async fn delete_keeps_blocks_owned_by_other_providers() {
    let (_dir, root, _scope) = hermes_home();
    let dir = write_profile(
        &root,
        "work",
        &[
            "telemetry: false",
            "model:",
            "  default: \"deepseek/chat\"",
            "  provider: \"openrouter\"",
            "  base_url: \"https://openrouter.ai/api/v1\"",
            "delegation:",
            "  model: \"deepseek/sub\"",
            "  provider: \"custom\"",
            "  base_url: \"http://127.0.0.1:20130/v1\"",
            "auxiliary:",
            "  compression:",
            "    provider: \"custom\"",
            "    model: \"deepseek/c\"",
            "  review:",
            "    provider: \"openrouter\"",
            "    model: \"openrouter/r\"",
            "",
        ]
        .join("\n"),
    );
    let (_db, state) = state();
    let (status, body) = send(
        &state,
        "DELETE",
        "/api/cli-tools/hermes-settings",
        r#"{"profile":"work"}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let removed = &decode(&body)["removed"];
    assert_eq!(
        removed["model"], false,
        "foreign model block must not be removed"
    );
    assert_eq!(
        removed["delegation"], true,
        "custom delegation must be removed"
    );
    assert_eq!(removed["auxiliary"], json!(["compression"]));
    let got = read(&dir.join("config.yaml"));
    for want in [
        "telemetry: false",
        "provider: \"openrouter\"",
        "default: \"deepseek/chat\"",
        "  review:",
    ] {
        assert!(
            got.contains(want),
            "user-owned content {want:?} was destroyed:\n{got}"
        );
    }
    for gone in ["model: \"deepseek/sub\"", "model: \"deepseek/c\""] {
        assert!(
            !got.contains(gone),
            "9router block {gone:?} survived the reset:\n{got}"
        );
    }
}

// go: internal/handlers/media/hermes_settings_test.go::TestHermesDelete_MissingConfigIsNotAnError
#[tokio::test]
async fn delete_missing_config_is_not_an_error() {
    let (_dir, _root, _scope) = hermes_home();
    let (_db, state) = state();
    let (status, body) = send(&state, "DELETE", "/api/cli-tools/hermes-settings", "").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(decode(&body)["message"], "No config file to reset");
}

// go: internal/handlers/media/hermes_settings_test.go::TestHermesPost_ApplyToAllReportsPerProfile
#[tokio::test]
async fn post_apply_to_all_reports_per_profile() {
    let (_dir, root, _scope) = hermes_home();
    write_profile(
        &root,
        "routed",
        "model:\n  default: \"deepseek/keepme\"\n  provider: \"custom\"\n  base_url: \"https://old.example.com/v1\"\n",
    );
    write_profile(
        &root,
        "foreign",
        "model:\n  default: \"openrouter/x\"\n  provider: \"openrouter\"\n  base_url: \"https://openrouter.ai/api/v1\"\n",
    );
    write_profile(&root, "fresh", "");
    let (_db, state) = state();
    let (status, body) = post_settings(
        &state,
        json!({
            "applyToAll": true,
            "baseUrl": "http://127.0.0.1:20130",
            "apiKey": "sk-test-key",
            "model": "deepseek/chat",
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let body = decode(&body);
    assert_eq!(body["bulk"], true);
    assert_eq!(body["updated"], 3);
    assert_eq!(body["skipped"], 1);
    let by_profile = |name: &str| -> Value {
        body["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["profile"] == name)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(by_profile("routed")["status"], "updated");
    assert_eq!(by_profile("routed")["model"], "deepseek/keepme");
    assert_eq!(by_profile("foreign")["status"], "skipped");
    assert!(
        by_profile("foreign")["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("openrouter"),
        "{}",
        by_profile("foreign")
    );
    assert_eq!(by_profile("fresh")["status"], "updated");
    let routed = read(&root.join("profiles/routed/config.yaml"));
    assert!(
        routed.contains("base_url: \"http://127.0.0.1:20130/v1\""),
        "{routed}"
    );
    let foreign = read(&root.join("profiles/foreign/config.yaml"));
    assert!(
        !foreign.contains("127.0.0.1"),
        "a foreign profile was rewritten:\n{foreign}"
    );
}

// go: internal/handlers/media/hermes_settings_test.go::TestHermesProfiles_EndpointListsEveryProfile
#[tokio::test]
async fn profiles_endpoint_lists_every_profile() {
    let (_dir, root, _scope) = hermes_home();
    write_profile(&root, "work", "");
    let (_db, state) = state();
    let (status, body) = send(&state, "GET", "/api/cli-tools/hermes-profiles", "").await;
    assert_eq!(status, 200, "{body}");
    let profiles = decode(&body)["profiles"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[0]["name"], "default");
    assert_eq!(profiles[0]["isDefault"], true);
}

// go: internal/handlers/media/hermes_profiles_test.go::TestResolveHermesHome_InvalidNameIsRejected
#[test]
fn resolve_home_invalid_name_is_rejected() {
    let (_dir, _root, _scope) = hermes_home();
    let long = "a".repeat(65);
    let cases = [
        ("path traversal", "../secrets"),
        ("absolute path", "/etc"),
        ("nested separator", "a/b"),
        ("leading dash", "-work"),
        ("dot segment", "."),
        ("too long", long.as_str()),
        ("space", "my profile"),
        ("default is reserved", "Default"),
    ];
    for (name, profile) in cases {
        assert!(
            resolve(profile).is_err(),
            "{name}: resolve({profile:?}) should have failed"
        );
    }
}

// go: internal/handlers/media/hermes_profiles_test.go::TestResolveHermesHome_NamedProfileStaysUnderProfilesRoot
#[test]
fn resolve_home_named_profile_stays_under_profiles_root() {
    let (_dir, root, _scope) = hermes_home();
    let home = resolve("work").expect("resolve work");
    let want = root.join("profiles").join("work");
    assert_eq!(home.dir, want);
    assert!(!home.is_default, "named profile must not report isDefault");
    assert_eq!(home.config(), want.join("config.yaml"));
}

// go: internal/handlers/media/hermes_profiles_test.go::TestListHermesProfiles_SkipsBareDirectories
#[test]
fn list_profiles_skips_bare_directories() {
    let (_dir, root, _scope) = hermes_home();
    std::fs::create_dir_all(root.join("profiles").join("leftover")).unwrap();
    write_profile(
        &root,
        "work",
        "model:\n  default: \"deepseek/deepseek-chat\"\n  provider: \"custom\"\n  base_url: \"http://127.0.0.1:20130/v1\"\n",
    );
    let profiles = list().unwrap();
    assert_eq!(profiles.len(), 2, "want default + work");
    assert_eq!(profiles[0].name, "default");
    assert!(profiles[0].is_default);
    assert_eq!(profiles[1].command, "hermes -p work");
    assert!(
        profiles[1].has9_router,
        "a custom provider on 127.0.0.1 must report has9Router"
    );
    assert_eq!(profiles[1].alias.as_deref(), Some("work"));
}

// go: internal/handlers/media/hermes_profiles_test.go::TestListHermesProfiles_MissingInstallReturnsDefaultOnly
#[test]
fn list_profiles_missing_install_returns_default_only() {
    let (_dir, _root, _scope) = hermes_home();
    let profiles = list().unwrap();
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].name, "default");
}

// go: internal/handlers/media/hermes_profiles_test.go::TestListHermesProfiles_ReadsDisplayNameFromProfileYAML
#[test]
fn list_profiles_reads_display_name_from_profile_yaml() {
    let (_dir, root, _scope) = hermes_home();
    let dir = write_profile(&root, "work", "");
    std::fs::write(dir.join("profile.yaml"), "display_name: \"Work Agent\"\n").unwrap();
    let profiles = list().unwrap();
    assert_eq!(profiles.len(), 2);
    assert_eq!(profiles[1].display_name.as_deref(), Some("Work Agent"));
}

// go: internal/handlers/media/settings_atomicwrite_test.go::TestWriteHermesConfig_KeepsFileMode
#[cfg(unix)]
#[test]
fn write_hermes_config_keeps_file_mode() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let home = super::Home {
        name: "work".into(),
        dir: dir.path().to_path_buf(),
        is_default: false,
    };
    std::fs::write(home.config(), "telemetry: false\n").unwrap();
    std::fs::set_permissions(home.config(), std::fs::Permissions::from_mode(0o640)).unwrap();
    super::write_settings(&home, "telemetry: true\n", "").unwrap();
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&home.config()), 0o640, "config mode must be preserved");
    super::write_settings(&home, "telemetry: true\n", "sk-test").unwrap();
    assert_eq!(mode(&home.env()), 0o600, "the env file holds the API key");
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(!name.to_string_lossy().starts_with(".tmp"), "temp file left behind: {name:?}");
    }
}
