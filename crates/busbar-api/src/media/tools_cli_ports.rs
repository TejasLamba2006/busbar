//! Ports of `cli_tool_settings_test.go` and `cli_tool_compact_test.go`.

use std::path::Path;

use axum::{Router, routing::get as get_route};
use serde_json::Value;

use super::{ModelLimits, Options, attach_model_limits};
use crate::{
    ApiState,
    media::{
        clientconfig::{self, env},
        test_support::{call, state},
    },
};

/// The handlers, mounted on a catch-all so alias paths reach them the way Go's
/// direct handler calls do.
fn app() -> Router<ApiState> {
    Router::new().route(
        "/api/cli-tools/{slug}",
        get_route(super::get)
            .post(super::apply)
            .delete(super::reset),
    )
}

async fn send(
    state: &ApiState,
    method: &str,
    uri: &str,
    body: &str,
    host: Option<&str>,
) -> (u16, String) {
    let mut request = axum::http::Request::builder().method(method).uri(uri);
    if let Some(host) = host {
        request = request.header("host", host);
    }
    let request = request
        .body(axum::body::Body::from(body.to_owned()))
        .unwrap();
    let (status, _, bytes) = call(app(), state, request).await;
    (
        status.as_u16(),
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

fn decode(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("body {body:?}: {e}"))
}

/// `t.Setenv("HOME", home)` for the current thread; `extra` adds more vars.
fn home_env(home: &Path, extra: &[(&str, &str)]) -> env::Scope {
    let home = home.to_str().unwrap();
    let mut vars = vec![("HOME", home), ("USERPROFILE", home)];
    vars.extend_from_slice(extra);
    env::scoped(&vars)
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn settings_url(tool: &str) -> String {
    format!("/api/cli-tools/{tool}-settings")
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolGetResolvesEveryAdapter
#[tokio::test]
async fn get_resolves_every_adapter() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    let (_db, state) = state();
    for id in [
        "claude", "codex", "opencode", "droid", "crush", "kilo", "cline", "omp",
    ] {
        let (status, body) = send(&state, "GET", &settings_url(id), "", None).await;
        assert_eq!(status, 200, "{id}: {body}");
        let resp = decode(&body);
        assert_eq!(resp["tool"], id);
        assert!(
            !resp["files"].as_array().unwrap().is_empty(),
            "{id} resolved to no files"
        );
    }
}

#[tokio::test]
async fn a_tool_reads_as_connected_from_setup_to_reset() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[("ANTHROPIC_BASE_URL", ""), ("NINEROUTER_URL", ""), ("XDG_CONFIG_HOME", "")]);
    let (_db, state) = state();
    let setup = r#"{"baseUrl":"http://localhost:20128","apiKey":"sk-test","model":"cc/claude-sonnet-5"}"#;
    for id in ["claude", "codex", "opencode", "crush", "kilo", "cline", "omp"] {
        for (method, body, connected) in [("POST", setup, true), ("DELETE", "", false)] {
            let (status, text) = send(&state, method, &settings_url(id), body, None).await;
            assert_eq!(status, 200, "{method} {id}: {text}");
            let (_, now) = send(&state, "GET", &settings_url(id), "", None).await;
            assert_eq!(decode(&now)["hasBusbar"], connected, "{method} {id}");
        }
    }
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolGetAcceptsAliases
#[tokio::test]
async fn get_accepts_aliases() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    let (_db, state) = state();
    for (alias, want) in [
        ("claude-code", "claude"),
        ("kilocode", "kilo"),
        ("factory", "droid"),
    ] {
        let (status, body) = send(&state, "GET", &settings_url(alias), "", None).await;
        assert_eq!(status, 200, "{alias}: {body}");
        assert_eq!(decode(&body)["tool"], want, "{alias}");
    }
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolGetRefusesUnknownTool
#[tokio::test]
async fn get_refuses_unknown_tool() {
    let (_db, state) = state();
    let (status, body) = send(&state, "GET", &settings_url("not-a-client"), "", None).await;
    assert_eq!(status, 404, "{body}");
    assert!(
        body.contains("claude"),
        "error does not list accepted names: {body}"
    );
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolPostWritesTheClientFile
#[tokio::test]
async fn post_writes_the_client_file() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    let (_db, state) = state();
    let uri = format!("{}?home={}", settings_url("claude"), home.path().display());
    let (status, body) = send(
        &state,
        "POST",
        &uri,
        r#"{"baseUrl":"http://localhost:20128","apiKey":"sk-test","model":"cc/claude-sonnet-5"}"#,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let written = walkdir_has_file(home.path());
    assert!(
        written,
        "no file was written under the temp home {}",
        home.path().display()
    );
}

fn walkdir_has_file(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                walkdir_has_file(&path)
            } else {
                true
            }
        })
    })
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolPostRequiresBaseURL
#[tokio::test]
async fn post_requires_base_url() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    let (_db, state) = state();
    let (status, body) = send(
        &state,
        "POST",
        &settings_url("codex"),
        r#"{"apiKey":"x"}"#,
        None,
    )
    .await;
    assert_eq!(status, 400, "{body}");
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolGetDoesNotLeakTheAPIKey
#[tokio::test]
async fn get_does_not_leak_the_api_key() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    let (_db, state) = state();
    let uri = format!("{}?apiKey=sk-secret-value", settings_url("claude"));
    let (status, body) = send(&state, "GET", &uri, "", None).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.contains("sk-secret-value"),
        "GET leaked the API key: {body}"
    );
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolGetAnswersNotInstalledForAMissingConfigDir
#[tokio::test]
async fn get_answers_not_installed_for_a_missing_config_dir() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[("XDG_CONFIG_HOME", "")]);
    let (_db, state) = state();
    let (status, body) = send(&state, "GET", &settings_url("droid"), "", None).await;
    assert_eq!(status, 200, "{body}");
    let resp = decode(&body);
    assert_eq!(
        resp["installed"], false,
        "installed when ~/.factory does not exist"
    );
    assert!(
        !resp["files"].as_array().unwrap().is_empty(),
        "files is empty; the caller cannot see where settings would go"
    );
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolGetInstalledFollowsTheConfigFile
#[tokio::test]
async fn get_installed_follows_the_config_file() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[("XDG_CONFIG_HOME", "")]);
    write(&home.path().join(".factory/settings.json"), "{}");
    let (_db, state) = state();
    let (_, body) = send(&state, "GET", &settings_url("droid"), "", None).await;
    assert_eq!(decode(&body)["installed"], true, "{body}");
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestAttachModelLimitsResolvesThroughTheCatalog
#[tokio::test]
async fn attach_model_limits_resolves_through_the_catalog() {
    let (_db, state) = state();
    let (entries, _) =
        busbar_chat::model_list::build_models(&state.chat, busbar_chat::model_list::ModelListMode::Catalog, None)
            .unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry.context_length.is_some_and(|length| length > 0))
        .expect("catalog returned no model with a published context_length");
    let id = entry.id.clone();
    let want = ModelLimits {
        context_window: i64::from(entry.context_length.unwrap()),
        max_output: i64::from(entry.max_completion_tokens.unwrap_or(0)),
    };
    let bare = id.rsplit('/').next().unwrap().to_owned();
    let suffixed = format!("{id}(high)");
    let vendor = format!("vendor/{bare}");
    let mut opts = Options::default();
    attach_model_limits(
        &state,
        &mut opts,
        &[&id, &suffixed, &bare, "definitely/not-a-model", &vendor],
    );
    assert_eq!(opts.model_limits.get(&id), Some(&want), "exact id {id:?}");
    assert_eq!(opts.model_limits.get(&suffixed), Some(&want), "suffixed id");
    assert!(
        opts.model_limits.contains_key(&bare),
        "bare name {bare:?} did not resolve"
    );
    for absent in ["definitely/not-a-model", vendor.as_str()] {
        assert!(
            !opts.model_limits.contains_key(absent),
            "unknown id {absent:?} resolved to {:?}",
            opts.model_limits.get(absent)
        );
    }
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolGetReportsCurrentConfig
#[tokio::test]
async fn get_reports_current_config() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    write(
        &home.path().join(".claude/settings.json"),
        r#"{"model":"opus","autoCompactWindow":330000,"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:20130/v1","ANTHROPIC_DEFAULT_SONNET_MODEL":"sonnet-combo"}}"#,
    );
    let (_db, state) = state();
    let (_, body) = send(&state, "GET", &settings_url("claude"), "", None).await;
    let current = &decode(&body)["currentConfig"];
    assert_eq!(current["model"], "opus", "{body}");
    assert_eq!(
        current["autoCompactWindow"].as_f64(),
        Some(330000.0),
        "{body}"
    );
    assert_eq!(current["tiers"]["sonnet"], "sonnet-combo", "{body}");
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolGet_NeverLeaksStoredAnthropicToken
#[tokio::test]
async fn get_never_leaks_stored_anthropic_token() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    write(
        &home.path().join(".claude/settings.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:20130/v1","ANTHROPIC_AUTH_TOKEN":"sk-super-secret-token"}}"#,
    );
    let (_db, state) = state();
    let (_, body) = send(&state, "GET", &settings_url("claude"), "", None).await;
    assert!(
        !body.contains("sk-super-secret-token"),
        "stored credential leaked: {body}"
    );
    let current = &decode(&body)["currentConfig"];
    assert_eq!(current["hasApiKey"], true, "{body}");
    assert!(
        current.get("apiKey").is_none(),
        "apiKey must not be present: {body}"
    );
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolDelete_PassesGatewayURLAndResets
#[tokio::test]
async fn delete_passes_gateway_url_and_resets() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    let path = home.path().join(".claude/settings.json");
    write(
        &path,
        r#"{"model":"gateway-model","autoCompactWindow":200000,"env":{"ANTHROPIC_BASE_URL":"http://my-gateway.local:20130/v1","ANTHROPIC_AUTH_TOKEN":"tok"}}"#,
    );
    let (_db, state) = state();
    let uri = format!("{}?home={}", settings_url("claude"), home.path().display());
    let (status, body) = send(&state, "DELETE", &uri, "", Some("my-gateway.local:20130")).await;
    assert_eq!(status, 200, "{body}");
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(
        !content.contains("\"model\""),
        "model should be removed on DELETE reset:\n{content}"
    );
    assert!(
        !content.contains("autoCompactWindow"),
        "autoCompactWindow should be removed:\n{content}"
    );

    write(
        &path,
        r#"{"model":"foreign-model","env":{"ANTHROPIC_BASE_URL":"http://foreign-site.com:20130/v1"}}"#,
    );
    let _ = send(&state, "DELETE", &uri, "", Some("my-gateway.local:20130")).await;
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(
        content.contains("\"model\""),
        "foreign model must survive DELETE whose host is gateway:\n{content}"
    );
}

fn seed_keys(state: &ApiState) {
    for (id, key) in [("k-inactive", "sk-inactive"), ("k-active", "sk-active")] {
        state
            .repo
            .create_api_key(busbar_db::repo::CreateApiKeyParams {
                id: id.into(),
                key: key.into(),
                name: None,
                machine_id: None,
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .unwrap();
    }
    state.repo.set_api_key_status("k-inactive", false).unwrap();
}

/// Reads back every config file the adapter wrote under `home`.
fn written_files(home: &Path, id: &str) -> String {
    let tool = clientconfig::resolve(id).unwrap();
    let opts = Options {
        home: home.to_str().unwrap().to_owned(),
        ..Options::default()
    };
    tool.paths(&opts)
        .unwrap()
        .iter()
        .filter_map(|target| std::fs::read_to_string(&target.path).ok())
        .collect()
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolPostResolvesMissingKeyToTheFirstActiveKey
#[tokio::test]
async fn post_resolves_missing_key_to_the_first_active_key() {
    let cases: [(&str, &str, &str, &str, &str); 6] = [
        (
            "crush writes the active key",
            "crush",
            r#"{"baseUrl":"http://x"}"#,
            "",
            "sk-active",
        ),
        (
            "opencode writes the active key",
            "opencode",
            r#"{"baseUrl":"http://x"}"#,
            "",
            "sk-active",
        ),
        (
            "kilo writes the active key",
            "kilo",
            r#"{"baseUrl":"http://x"}"#,
            "",
            "sk-active",
        ),
        (
            "the placeholder is replaced",
            "crush",
            r#"{"baseUrl":"http://x","apiKey":"sk_busbar"}"#,
            "",
            "sk-active",
        ),
        (
            "a caller key wins",
            "crush",
            r#"{"baseUrl":"http://x","apiKey":"sk-caller"}"#,
            "",
            "sk-caller",
        ),
        (
            "droid writes the active key",
            "droid",
            r#"{"baseUrl":"http://x","model":"m1"}"#,
            "{\n  \"keepMe\": \"yes\"\n}\n",
            "sk-active",
        ),
    ];
    for (name, id, body, seed, want) in cases {
        let home = tempfile::tempdir().unwrap();
        let path_dir = tempfile::tempdir().unwrap();
        let _scope = home_env(
            home.path(),
            &[
                ("PATH", path_dir.path().to_str().unwrap()),
                ("XDG_CONFIG_HOME", ""),
            ],
        );
        if !seed.is_empty() {
            let tool = clientconfig::resolve(id).unwrap();
            let opts = Options {
                home: home.path().to_str().unwrap().to_owned(),
                ..Options::default()
            };
            write(&tool.paths(&opts).unwrap()[0].path, seed);
        }
        let (_db, state) = state();
        seed_keys(&state);
        let (status, resp) = send(&state, "POST", &settings_url(id), body, None).await;
        assert_eq!(status, 200, "{name}: {resp}");
        let written = written_files(home.path(), id);
        assert!(
            written.contains(want),
            "{name}: config does not carry {want:?}:\n{written}"
        );
        assert!(
            !written.contains("sk_busbar") && !written.contains("sk-inactive"),
            "{name}: config carries a placeholder or inactive key:\n{written}"
        );
        assert!(
            !resp.contains(want),
            "{name}: response echoed the resolved key: {resp}"
        );
    }
}

// go: internal/handlers/media/cli_tool_settings_test.go::TestCLIToolPostWithoutAnyKeyStillApplies
#[tokio::test]
async fn post_without_any_key_still_applies() {
    let home = tempfile::tempdir().unwrap();
    let path_dir = tempfile::tempdir().unwrap();
    let _scope = home_env(
        home.path(),
        &[
            ("PATH", path_dir.path().to_str().unwrap()),
            ("XDG_CONFIG_HOME", ""),
        ],
    );
    let (_db, state) = state();
    let (status, body) = send(
        &state,
        "POST",
        &settings_url("crush"),
        r#"{"baseUrl":"http://x"}"#,
        None,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        !written_files(home.path(), "crush").contains("sk_busbar"),
        "placeholder written with no key available"
    );
}

// --- cli_tool_compact_test.go

fn claude_settings(home: &Path) -> Value {
    let raw = std::fs::read_to_string(home.join(".claude/settings.json")).expect("read settings");
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("parse settings: {e}\n{raw}"))
}

async fn post_claude(state: &ApiState, body: &str) -> (u16, String) {
    send(state, "POST", &settings_url("claude"), body, None).await
}

// go: internal/handlers/media/cli_tool_compact_test.go::TestCLIToolPostWritesCompactModelHeader
#[tokio::test]
async fn post_writes_compact_model_header() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    let (_db, state) = state();
    let (status, body) = post_claude(
        &state,
        r#"{"baseUrl":"http://127.0.0.1:20128","apiKey":"sk-compact-test","compactModel":"groq/llama-3.3-70b"}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let cfg = claude_settings(home.path());
    let headers = cfg["env"]["ANTHROPIC_CUSTOM_HEADERS"]
        .as_str()
        .unwrap_or_default();
    assert!(
        headers.contains("x-busbar-compact-model: groq/llama-3.3-70b"),
        "{headers:?}"
    );
    assert_eq!(cfg["env"]["CLAUDE_CODE_GATEWAY_HINT_HEADERS"], "1");
    assert_eq!(cfg["precomputeCompactionEnabled"], false);
}

// go: internal/handlers/media/cli_tool_compact_test.go::TestCLIToolPostKeepsOtherCustomHeaders
#[tokio::test]
async fn post_keeps_other_custom_headers() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    write(
        &home.path().join(".claude/settings.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:20128","ANTHROPIC_CUSTOM_HEADERS":"x-keep-me: yes"}}"#,
    );
    let (_db, state) = state();
    let (status, body) = post_claude(
        &state,
        r#"{"baseUrl":"http://127.0.0.1:20128","compactModel":"groq/llama-3.3-70b"}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let cfg = claude_settings(home.path());
    let headers = cfg["env"]["ANTHROPIC_CUSTOM_HEADERS"]
        .as_str()
        .unwrap_or_default();
    assert!(
        headers.contains("x-keep-me: yes"),
        "user's own line dropped: {headers:?}"
    );
    assert!(
        headers.contains("x-busbar-compact-model: groq/llama-3.3-70b"),
        "{headers:?}"
    );
}

// go: internal/handlers/media/cli_tool_compact_test.go::TestCLIToolPostClearsCompactModelAndRestoresIt
#[tokio::test]
async fn post_clears_compact_model_and_restores_it() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    write(
        &home.path().join(".claude/settings.json"),
        r#"{
		"env": {
			"ANTHROPIC_BASE_URL": "http://127.0.0.1:20128",
			"ANTHROPIC_CUSTOM_HEADERS": "x-keep-me: yes\nx-busbar-compact-model: groq/llama-3.3-70b",
			"CLAUDE_CODE_GATEWAY_HINT_HEADERS": "1"
		},
		"precomputeCompactionEnabled": false,
		"_busbarCompactRestore": {"precompute": true}
	}"#,
    );
    let (_db, state) = state();
    let (status, body) = post_claude(
        &state,
        r#"{"baseUrl":"http://127.0.0.1:20128","compactModel":""}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let cfg = claude_settings(home.path());
    let headers = cfg["env"]["ANTHROPIC_CUSTOM_HEADERS"]
        .as_str()
        .unwrap_or_default();
    assert!(
        !headers.contains("x-busbar-compact-model"),
        "compact line survived: {headers:?}"
    );
    assert!(
        headers.contains("x-keep-me: yes"),
        "user's own line dropped: {headers:?}"
    );
    assert!(
        cfg["env"].get("CLAUDE_CODE_GATEWAY_HINT_HEADERS").is_none(),
        "{cfg}"
    );
    assert_eq!(cfg["precomputeCompactionEnabled"], true, "{cfg}");
    assert!(cfg.get("_busbarCompactRestore").is_none(), "{cfg}");
}

// go: internal/handlers/media/cli_tool_compact_test.go::TestCLIToolPostWithoutCompactModelLeavesItAlone
#[tokio::test]
async fn post_without_compact_model_leaves_it_alone() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    write(
        &home.path().join(".claude/settings.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:20128","ANTHROPIC_CUSTOM_HEADERS":"x-keep-me: yes"}}"#,
    );
    let (_db, state) = state();
    let (status, body) = post_claude(
        &state,
        r#"{"baseUrl":"http://127.0.0.1:20128","model":"opus"}"#,
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let cfg = claude_settings(home.path());
    assert_eq!(cfg["env"]["ANTHROPIC_CUSTOM_HEADERS"], "x-keep-me: yes");
    assert!(
        cfg["env"].get("CLAUDE_CODE_GATEWAY_HINT_HEADERS").is_none(),
        "{cfg}"
    );
}

// go: internal/handlers/media/cli_tool_compact_test.go::TestCLIToolPostRejectsInvalidCompactModel
#[tokio::test]
async fn post_rejects_invalid_compact_model() {
    for model in ["bad,model".to_owned(), "m".repeat(513), "[1m]".to_owned()] {
        let home = tempfile::tempdir().unwrap();
        let _scope = home_env(home.path(), &[]);
        let (_db, state) = state();
        let body = serde_json::json!({"baseUrl": "http://127.0.0.1:20128", "compactModel": model});
        let (status, resp) = post_claude(&state, &body.to_string()).await;
        assert_eq!(status, 400, "compactModel {model:?}: {resp}");
        assert!(
            resp.contains("Invalid compact model"),
            "compactModel {model:?}: {resp}"
        );
        assert!(
            !home.path().join(".claude/settings.json").exists(),
            "compactModel {model:?}: a refused apply still wrote the settings file"
        );
    }
}

// go: internal/handlers/media/cli_tool_compact_test.go::TestCLIToolGetReportsCompactModel
#[tokio::test]
async fn get_reports_compact_model() {
    let home = tempfile::tempdir().unwrap();
    let _scope = home_env(home.path(), &[]);
    write(
        &home.path().join(".claude/settings.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"http://127.0.0.1:20128","ANTHROPIC_CUSTOM_HEADERS":"x-keep-me: yes\nx-busbar-compact-model: groq/llama-3.3-70b"}}"#,
    );
    let (_db, state) = state();
    let (_, body) = send(&state, "GET", &settings_url("claude"), "", None).await;
    assert_eq!(
        decode(&body)["currentConfig"]["compactModel"],
        "groq/llama-3.3-70b",
        "{body}"
    );
}
