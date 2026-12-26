//! Ports of `codex_profiles_test.go`.

use std::path::Path;

use axum::Router;
use serde_json::{Value, json};

use super::{MODEL, routes};
use crate::{
    ApiState,
    media::{
        clientconfig::env,
        test_support::{call, state},
    },
};

async fn send(state: &ApiState, method: &str, body: Option<&Value>) -> (u16, String) {
    let request = axum::http::Request::builder()
        .method(method)
        .uri("/api/cli-tools/codex-profiles")
        .body(axum::body::Body::from(body.map(Value::to_string).unwrap_or_default()))
        .unwrap();
    let (status, _, bytes) = call(Router::new().merge(routes()), state, request).await;
    (status.as_u16(), String::from_utf8_lossy(&bytes).into_owned())
}

/// 200-only call returning the decoded body.
async fn ok_call(state: &ApiState, method: &str, body: Option<Value>) -> Value {
    let (status, text) = send(state, method, body.as_ref()).await;
    assert_eq!(status, 200, "{method}: {text}");
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{method} unmarshal: {e} ({text})"))
}

fn temp_home() -> (tempfile::TempDir, env::Scope) {
    let home = tempfile::tempdir().unwrap();
    let scope = env::scoped(&[
        ("HOME", home.path().to_str().unwrap()),
        ("USERPROFILE", home.path().to_str().unwrap()),
    ]);
    (home, scope)
}

fn seed(home: &Path, files: &[(&str, &str)]) {
    let dir = home.join(".codex");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, content) in files {
        std::fs::write(dir.join(name), content).unwrap();
    }
}

// go: internal/handlers/media/codex_profiles_test.go::TestCodexProfiles_ListEmpty
#[tokio::test]
async fn list_empty() {
    let (_home, _scope) = temp_home();
    let (_db, state) = state();
    let out = ok_call(&state, "GET", None).await;
    assert_eq!(out["profiles"], json!([]), "{out}");
}

// go: internal/handlers/media/codex_profiles_test.go::TestCodexProfiles_ListAndModel
#[tokio::test]
async fn list_and_model() {
    let (home, _scope) = temp_home();
    seed(
        home.path(),
        &[
            ("fast.config.toml", "# codex -p fast\nmodel = \"gpt-5.5\"\nmodel_provider = \"9router\"\n"),
            ("slow.config.toml", "# codex -p slow\nmodel = 'claude-opus-5'\nmodel_provider = \"9router\"\n"),
            ("config.toml", "model = \"the-default-profile\"\n"),
            ("hand-written.toml", "model = \"ignored\"\n"),
        ],
    );
    let (_db, state) = state();
    let out = ok_call(&state, "GET", None).await;
    let profiles = out["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2, "config.toml and non-profile files excluded: {out}");
    assert_eq!(profiles[0]["name"], "fast");
    assert_eq!(profiles[0]["model"], "gpt-5.5");
    assert_eq!(profiles[0]["command"], "codex -p fast");
    assert_eq!(profiles[1]["name"], "slow");
    assert_eq!(profiles[1]["model"], "claude-opus-5");
}

// go: internal/handlers/media/codex_profiles_test.go::TestCodexProfiles_Create
#[tokio::test]
async fn create() {
    let (home, _scope) = temp_home();
    let (_db, state) = state();
    let out = ok_call(&state, "POST", Some(json!({"name": "Fast", "model": " gpt-5.5 "}))).await;
    assert_eq!(out["success"], true, "{out}");
    assert_eq!(out["profile"]["name"], "fast");
    assert_eq!(out["profile"]["model"], "gpt-5.5");
    assert_eq!(out["profile"]["command"], "codex -p fast");
    let raw = std::fs::read_to_string(home.path().join(".codex/fast.config.toml")).unwrap();
    assert!(raw.contains("# codex -p fast"), "{raw:?}");
    assert!(raw.contains("model = \"gpt-5.5\"\n"), "{raw:?}");
    assert!(raw.contains("model_provider = \"9router\""), "{raw:?}");

    ok_call(&state, "POST", Some(json!({"name": "fast", "model": "claude-opus-5"}))).await;
    let listed = ok_call(&state, "GET", None).await;
    let profiles = listed["profiles"].as_array().unwrap();
    assert!(
        profiles.len() == 1 && profiles[0]["model"] == "claude-opus-5",
        "rewrite did not take: {listed}"
    );
}

// go: internal/handlers/media/codex_profiles_test.go::TestCodexProfiles_CreateValidation
#[tokio::test]
async fn create_validation() {
    let long_name = "a".repeat(65);
    let long_model = "m".repeat(257);
    let cases: [(&str, &str, &str, &str); 11] = [
        ("empty name", "  ", "m", "alphanumeric"),
        ("path traversal", "../evil", "m", "alphanumeric"),
        ("separator", "a/b", "m", "alphanumeric"),
        ("dot in name", "a.toml", "m", "alphanumeric"),
        ("too long", &long_name, "m", "alphanumeric"),
        ("reserved config", "config", "m", "cannot be 'config'"),
        ("reserved CONFIG", "CONFIG", "m", "cannot be 'config'"),
        ("empty model", "ok", "   ", "Invalid model name"),
        ("quote in model", "ok", "mo\"del", "Invalid model name"),
        ("newline in model", "ok", "mo\ndel", "Invalid model name"),
        ("model too long", "ok", &long_model, "Invalid model name"),
    ];
    for (name, profile, model, want) in cases {
        let (home, _scope) = temp_home();
        let (_db, state) = state();
        let (status, body) =
            send(&state, "POST", Some(&json!({"name": profile, "model": model}))).await;
        assert_eq!(status, 400, "{name}: {body}");
        assert!(body.contains(want), "{name}: body = {body}, want it to name {want:?}");
        assert!(
            !home.path().join(".codex").exists(),
            "{name}: codex directory created for a rejected body"
        );
    }
}

// go: internal/handlers/media/codex_profiles_test.go::TestCodexProfiles_Delete
#[tokio::test]
async fn delete() {
    let (home, _scope) = temp_home();
    seed(home.path(), &[("fast.config.toml", "model = \"gpt-5.5\"\n")]);
    let (_db, state) = state();
    let out = ok_call(&state, "DELETE", Some(json!({"name": "Fast"}))).await;
    assert_eq!(out["message"], "Profile fast deleted");
    assert!(
        !home.path().join(".codex/fast.config.toml").exists(),
        "profile file still present after delete"
    );
    let (status, body) = send(&state, "DELETE", Some(&json!({"name": "fast"}))).await;
    assert!(
        status == 404 && body.contains("Profile not found"),
        "second delete = {status} {body}, want 404 'Profile not found'"
    );
    let (status, _) = send(&state, "DELETE", Some(&json!({"name": "../etc"}))).await;
    assert_eq!(status, 400, "traversal delete");
}

// go: internal/handlers/media/codex_profiles_test.go::TestCodexProfiles_ModelRE
#[test]
fn model_regex() {
    let cases = [
        ("double quotes", "model = \"gpt-5.5\"\n", "gpt-5.5"),
        ("single quotes", "model = 'claude-opus-5'\n", "claude-opus-5"),
        ("leading space", "  model = \"m\"\n", "m"),
        ("no model line", "# just a comment\n", ""),
        ("hand-edited extra keys", "model = \"m\"\nfoo = \"bar\"\n", "m"),
    ];
    for (name, content, want) in cases {
        let got = MODEL
            .captures(content)
            .and_then(|capture| capture.get(1))
            .map_or("", |m| m.as_str());
        assert_eq!(got, want, "{name}");
    }
}
