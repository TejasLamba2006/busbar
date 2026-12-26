//! Go `pi_settings_test.go` and the Pi half of `settings_atomicwrite_test.go`.

use std::{fs, path::PathBuf};

use axum::{body::Body, http::Request};
use serde_json::{Value, json};

use super::routes;
use crate::media::{
    clientconfig::env,
    test_support::{call, state},
};

const URI: &str = "/api/cli-tools/pi-settings";

/// A scratch home with an empty PATH, so neither the real `~/.pi` nor a real `pi` binary leaks in.
struct PiHome {
    home: PathBuf,
    _dir: tempfile::TempDir,
    _path_dir: tempfile::TempDir,
    _scope: env::Scope,
}

fn pi_home() -> PiHome {
    let dir = tempfile::tempdir().unwrap();
    let path_dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let scope = env::scoped(&[
        ("HOME", home.to_str().unwrap()),
        ("USERPROFILE", home.to_str().unwrap()),
        ("PATH", path_dir.path().to_str().unwrap()),
    ]);
    PiHome {
        home,
        _dir: dir,
        _path_dir: path_dir,
        _scope: scope,
    }
}

impl PiHome {
    fn write_config(&self, rel: &str, content: &str) -> PathBuf {
        let path = self.home.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }

    /// The file a POST writes when no config existed yet.
    fn written(&self) -> Value {
        let path = self.home.join(".pi/agent/models.json");
        let raw = fs::read(&path).unwrap_or_else(|error| panic!("config was not written: {error}"));
        serde_json::from_slice(&raw).unwrap_or_else(|error| {
            panic!("written config is not JSON: {error}\n{}", String::from_utf8_lossy(&raw))
        })
    }
}

async fn send(state: &crate::ApiState, method: &str, body: Option<&str>) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(URI)
        .header("content-type", "application/json")
        .body(Body::from(body.unwrap_or_default().to_owned()))
        .unwrap();
    let (status, _, bytes) = call(routes(), state, request).await;
    (
        status.as_u16(),
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn nine_router_models(config: &Value) -> &Vec<Value> {
    config["providers"]["9router"]["models"]
        .as_array()
        .expect("models array")
}

// go: internal/handlers/media/pi_settings_test.go::TestPiSettingsGet
#[tokio::test]
async fn pi_settings_get() {
    let (_dir, state) = state();
    {
        let _home = pi_home();
        let (status, body) = send(&state, "GET", None).await;
        assert!(status == 200 && body["installed"] == false, "without an install: {status} {body}");
        assert!(body["config"].is_null(), "expected config null, got {}", body["config"]);
    }
    {
        let home = pi_home();
        home.write_config(
            ".pi/agent/models.json",
            r#"{"providers":{"9router":{"baseUrl":"http://localhost:20130/v1"}},"other":1}"#,
        );
        let (_, body) = send(&state, "GET", None).await;
        assert!(body["installed"] == true && body["has9Router"] == true, "{body}");
        assert!(body["config"].get("other").is_some(), "expected the whole config relayed: {body}");
        assert!(
            body["configPath"].as_str().unwrap().ends_with(".pi/agent/models.json"),
            "expected the agent path: {body}"
        );
    }
    {
        let home = pi_home();
        home.write_config(
            ".pi/models.json",
            r#"{"providers":{"custom":{"baseUrl":"http://127.0.0.1:20128/v1"}}}"#,
        );
        let (_, body) = send(&state, "GET", None).await;
        assert_eq!(body["has9Router"], true, "expected has9Router via the 20128 fallback: {body}");
    }
}

// go: internal/handlers/media/pi_settings_test.go::TestPiSettingsPost
#[tokio::test]
async fn pi_settings_post() {
    let (_dir, state) = state();
    {
        let _home = pi_home();
        let (status, _) = send(&state, "POST", Some("{}")).await;
        assert_eq!(status, 400, "baseUrl is required");
    }
    {
        let home = pi_home();
        let (status, body) =
            send(&state, "POST", Some(r#"{"baseUrl":"http://localhost:20130","apiKey":"sk-test"}"#)).await;
        assert_eq!(status, 200, "{body}");
        let config = home.written();
        let block = &config["providers"]["9router"];
        assert_eq!(block["baseUrl"], "http://localhost:20130/v1", "expected /v1 appended");
        assert!(block["apiKey"] == "sk-test" && block["api"] == "openai-completions", "{block}");
        let first = &nine_router_models(&config)[0];
        assert!(
            first["id"] == "provider/model-id" && first["contextWindow"] == 200000 && first["maxTokens"] == 64000,
            "unexpected default model entry: {first}"
        );
    }
    {
        let home = pi_home();
        home.write_config(
            ".pi/agent/models.json",
            r#"{
                "providers": {
                    "9router": {"baseUrl":"http://old:1/v1","apiKey":"sk-stored","api":"openai-responses","custom":"keep"},
                    "other": {"baseUrl":"http://elsewhere/v1"}
                }
            }"#,
        );
        send(&state, "POST", Some(r#"{"baseUrl":"http://new:20130"}"#)).await;
        let config = home.written();
        assert!(config["providers"].get("other").is_some(), "foreign provider block was dropped: {config}");
        let block = &config["providers"]["9router"];
        assert_eq!(block["baseUrl"], "http://new:20130/v1", "baseUrl not updated");
        assert!(
            block["apiKey"] == "sk-stored" && block["api"] == "openai-responses" && block["custom"] == "keep",
            "previous fields not merged: {block}"
        );
        // The models list is replaced, not merged.
        let models = nine_router_models(&config);
        assert!(models.len() == 1 && models[0]["id"] == "provider/model-id", "expected the default model list: {models:?}");
    }
    {
        let home = pi_home();
        let body = r#"{"baseUrl":"http://x","models":["m1",{"id":"m2","contextWindow":200000,"maxTokens":64000},{"id":"","name":"dropped"}]}"#;
        send(&state, "POST", Some(body)).await;
        let config = home.written();
        let models = nine_router_models(&config);
        assert_eq!(models.len(), 3, "expected every entry kept with upstream defaults: {models:?}");
        let first = &models[0];
        assert!(first["id"] == "m1" && first["name"] == "m1" && first["contextWindow"] == 200000, "{first}");
        let second = &models[1];
        assert!(
            second["id"] == "m2" && second["name"] == "m2" && second["contextWindow"] == 200000 && second["maxTokens"] == 64000,
            "{second}"
        );
        // An id-less object reads as the upstream default id, keeping the name.
        let third = &models[2];
        assert!(third["id"] == "provider/model-id" && third["name"] == "dropped", "{third}");
    }
    {
        let home = pi_home();
        for (id, key, active) in [("k-inactive", "sk-inactive", false), ("k-active", "sk-active", true)] {
            state
                .repo
                .create_api_key(nr_db::repo::CreateApiKeyParams {
                    id: id.into(),
                    key: key.into(),
                    name: None,
                    machine_id: None,
                    key_display: None,
                    token_quota: 0,
                    context_limit: 0,
                })
                .unwrap();
            state.repo.set_api_key_status(id, active).unwrap();
        }
        send(&state, "POST", Some(r#"{"baseUrl":"http://x"}"#)).await;
        assert_eq!(
            home.written()["providers"]["9router"]["apiKey"],
            "sk-active",
            "expected the active dashboard key"
        );
    }
}

// go: internal/handlers/media/pi_settings_test.go::TestPiSettingsPostCaps
#[tokio::test]
async fn pi_settings_post_caps() {
    let (_dir, state) = state();
    {
        let home = pi_home();
        home.write_config(
            ".pi/agent/models.json",
            r#"{"providers":{"9router":{"baseUrl":"http://x/v1","models":[{"id":"m1","name":"My Model","contextWindow":200000,"maxTokens":64000}]}}}"#,
        );
        let body = r#"{"baseUrl":"http://x","models":[{"id":"m1","name":"m1","contextWindow":200000,"maxTokens":64000}]}"#;
        send(&state, "POST", Some(body)).await;
        let config = home.written();
        assert_eq!(nine_router_models(&config)[0]["name"], "My Model", "hand-set name not preserved");
    }
    {
        let home = pi_home();
        let body = r#"{"baseUrl":"http://x","models":[{"id":"m1","input":["text","image","video","text"],"reasoning":true,"thinkingLevelMap":{"off":null,"minimal":"minimal","bogus":1,"high":{"nested":true}}}]}"#;
        send(&state, "POST", Some(body)).await;
        let config = home.written();
        let first = &nine_router_models(&config)[0];
        assert_eq!(first["input"].as_array().map(Vec::len), Some(2), "input not sanitized: {first}");
        assert_eq!(first["reasoning"], true, "reasoning not preserved");
        let levels = first["thinkingLevelMap"].as_object().expect("thinkingLevelMap kept");
        assert!(!levels.contains_key("bogus"), "bogus level not dropped: {levels:?}");
        assert!(!levels.contains_key("high"), "invalid high level not dropped: {levels:?}");
    }
    for (name, body) in [
        (
            "empty {} thinkingLevelMap is dropped",
            r#"{"baseUrl":"http://x","models":[{"id":"m1","reasoning":false,"thinkingLevelMap":{}}]}"#,
        ),
        (
            "reasoning false drops thinkingLevelMap",
            r#"{"baseUrl":"http://x","models":[{"id":"m1","reasoning":false,"thinkingLevelMap":{}}]}"#,
        ),
    ] {
        let home = pi_home();
        send(&state, "POST", Some(body)).await;
        let config = home.written();
        let first = &nine_router_models(&config)[0];
        assert!(first.get("thinkingLevelMap").is_none(), "{name}: {first}");
    }
}

// go: internal/handlers/media/pi_settings_test.go::TestPiSettingsDelete
#[tokio::test]
async fn pi_settings_delete() {
    let (_dir, state) = state();
    {
        let _home = pi_home();
        let (_, body) = send(&state, "DELETE", None).await;
        assert_eq!(body["message"], "No config file to reset", "{body}");
    }
    {
        let home = pi_home();
        let path = home.write_config(
            ".pi/models.json",
            r#"{"providers":{"9router":{"baseUrl":"http://x/v1"},"other":{"baseUrl":"http://y/v1"}}}"#,
        );
        let (_, body) = send(&state, "DELETE", None).await;
        assert_eq!(body["message"], "9Router removed from Pi", "{body}");
        let config: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(config["providers"].get("9router").is_none(), "9router block survived: {config}");
        assert!(config["providers"].get("other").is_some(), "foreign block was dropped: {config}");
    }
    {
        let home = pi_home();
        let path = home.write_config(
            ".pi/models.json",
            r#"{"providers":{"9router":{"baseUrl":"http://x/v1"}},"extra":true}"#,
        );
        let (_, body) = send(&state, "DELETE", None).await;
        assert_eq!(body["message"], "9Router removed from Pi", "{body}");
        let config: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert!(config.get("providers").is_none(), "empty providers map survived: {config}");
        assert_eq!(config["extra"], json!(true), "sibling keys must survive: {config}");
    }
}

// go: internal/handlers/media/settings_atomicwrite_test.go::TestPiSettingsPost_KeepsFileModeAndLeavesNoTemp
#[cfg(unix)]
#[tokio::test]
async fn pi_settings_post_keeps_file_mode_and_leaves_no_temp() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, state) = state();
    let home = pi_home();
    let path = home.write_config(".pi/agent/models.json", r#"{"providers":{}}"#);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    let (status, body) =
        send(&state, "POST", Some(r#"{"baseUrl":"http://127.0.0.1:20130","apiKey":"sk-test"}"#)).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640, "mode must be preserved");
    for entry in fs::read_dir(path.parent().unwrap()).unwrap() {
        let name = entry.unwrap().file_name();
        assert!(!name.to_string_lossy().starts_with(".tmp"), "temp file left behind: {name:?}");
    }
}
