//! Go `internal/acp/opencode/opencode_test.go`: the OpenCode CLI lane (config, environment, turn).

use std::{collections::HashMap, path::Path, time::Duration};

use serde_json::{Value, json};

use crate::{
    acp::{self, Launch, OPENCODE_STRIP, UpdateKind, build_command},
    providers::opencode_acp::{self, TurnOptions},
};

/// A stand-in for the OpenCode CLI. `session/new` advertises `catalogue` (comma separated wire
/// ids) as the options of the `model` config option; a prompt answers with `PONG` and what the CLI
/// can see: the tool bridge URL of its config, its proxy and whether it holds an API key.
#[cfg(unix)]
fn fake_opencode(catalogue: &str) -> (tempfile::TempDir, String) {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let binary = dir.path().join("fakeopencode");
    let script = r##"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  case "$method" in
    initialize) result='{"protocolVersion":1,"agentInfo":{"name":"fake","version":"1"}}' ;;
    session/new)
      options=""
      oldifs=$IFS; IFS=,
      for model in @CATALOGUE@; do options="${options:+$options,}{\"value\":\"$model\"}"; done
      IFS=$oldifs
      result="{\"sessionId\":\"s-1\",\"configOptions\":[{\"id\":\"model\",\"options\":[$options]}]}" ;;
    session/set_config_option) result='{}' ;;
    session/prompt)
      url=$(printf '%s' "${OPENCODE_CONFIG_CONTENT-}" | sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
      keyset=no; [ -n "${OPENCODE_API_KEY-}" ] && keyset=yes
      text="PONG URL:${url} PROXY:${HTTPS_PROXY-} KEYSET:${keyset}"
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"%s"}}}}\n' "$text"
      result="{\"stopReason\":\"end_turn\",\"content\":[{\"type\":\"text\",\"text\":\"$text\"}]}" ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"##
    .replace("@CATALOGUE@", catalogue);
    std::fs::write(&binary, script).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    (dir, binary.to_string_lossy().into_owned())
}

struct Turn<'a> {
    binary: &'a str,
    home: &'a Path,
    model: &'a str,
    tools: &'a [&'a str],
    api_key: &'a str,
    proxy: Option<&'a str>,
}

impl<'a> Turn<'a> {
    fn new(binary: &'a str, home: &'a Path, model: &'a str) -> Self {
        Self { binary, home, model, tools: &[], api_key: "", proxy: None }
    }

    /// Runs the turn; returns what the CLI said and the tools its bridge served while the turn was open.
    async fn run(&self) -> Result<(String, Vec<String>), String> {
        let options = TurnOptions { binary: self.binary, home: self.home.to_str().unwrap(), api_key: self.api_key, proxy_url: self.proxy };
        let tools = self
            .tools
            .iter()
            .map(|name| acp::McpTool { name: (*name).into(), description: String::new(), input_schema: json!({"type": "object"}) })
            .collect();
        let mut turn = opencode_acp::start_turn(
            &options,
            self.model,
            vec![json!({"type": "text", "text": "hi"})],
            tools,
            HashMap::new(),
            Duration::from_secs(5),
        )
        .await?;
        let (mut text, mut served) = (String::new(), Vec::new());
        loop {
            match turn.next().await {
                Ok(Some(event)) if event.kind == UpdateKind::Text => {
                    text.push_str(&event.text);
                    if served.is_empty()
                        && let Some(url) = text.split("URL:").nth(1).and_then(|rest| rest.split_whitespace().next()).filter(|url| url.starts_with("http"))
                    {
                        served = bridge_tools(url).await;
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => {
                    turn.close().await;
                    return Err(error);
                }
            }
        }
        turn.close().await;
        Ok((text, served))
    }
}

/// What the bridge at `url` offers a client that asks `tools/list`, as the CLI would.
async fn bridge_tools(url: &str) -> Vec<String> {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let reply: Value = client
        .post(url)
        .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}}))
        .send()
        .await
        .expect("tools/list")
        .json()
        .await
        .expect("tools/list reply");
    reply["result"]["tools"].as_array().unwrap().iter().map(|tool| tool["name"].as_str().unwrap().to_owned()).collect()
}

fn utf8(path: &Path) -> &str {
    path.to_str().unwrap()
}

/// The value(s) the command sets for `key`: `Some` when it sets it, `None` when it removes the
/// ambient value; an empty list when it leaves the ambient value alone.
fn env_of(command: &tokio::process::Command, key: &str) -> Vec<Option<String>> {
    command
        .as_std()
        .get_envs()
        .filter(|(name, _)| *name == key)
        .map(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
        .collect()
}

async fn command_for(home: &str, has_tools: bool, api_key: &str, proxy: Option<&str>) -> tokio::process::Command {
    let env = opencode_acp::turn_env(home, has_tools, api_key, proxy).await.expect("proxy env");
    build_command("opencode", &["acp".to_owned()], &env, Launch { strip: OPENCODE_STRIP, dir: Some(home) })
}

// go: internal/acp/opencode/opencode_test.go::TestRunTurnStreamsAnswer
#[cfg(unix)]
#[tokio::test]
async fn run_turn_streams_answer() {
    let (_dir, binary) = fake_opencode("");
    let home = tempfile::tempdir().unwrap();
    let (text, _) = Turn::new(&binary, home.path(), "big-pickle").run().await.unwrap();
    assert!(text.contains("PONG"), "turn text = {text:?}");
}

// go: internal/acp/opencode/opencode_test.go::TestRunTurnRejectsModelTheCLIDoesNotOffer
#[cfg(unix)]
#[tokio::test]
async fn run_turn_rejects_model_the_cli_does_not_offer() {
    let (_dir, binary) = fake_opencode("opencode/big-pickle");
    let home = tempfile::tempdir().unwrap();
    let error = Turn::new(&binary, home.path(), "muse-ember-1.1-free").run().await.unwrap_err();
    assert!(error.contains("opencode-acp model is not in the opencode catalogue"), "{error}");
    // The turn home is disposable: a refused turn leaves nothing behind.
    let leftovers: Vec<_> = std::fs::read_dir(home.path()).unwrap().collect();
    assert!(leftovers.is_empty(), "turn home survived a refused turn: {leftovers:?}");
}

// go: internal/acp/opencode/opencode_test.go::TestRunTurnServesModelOutsideTheFreeRoster
#[cfg(unix)]
#[tokio::test]
async fn run_turn_serves_model_outside_the_free_roster() {
    let (_dir, binary) = fake_opencode("opencode/paid-model");
    let home = tempfile::tempdir().unwrap();
    let (text, _) = Turn::new(&binary, home.path(), "paid-model").run().await.expect("a model the CLI offers was refused");
    assert!(text.contains("PONG"), "turn text = {text:?}");
}

// go: internal/acp/opencode/opencode_test.go::TestWriteConfigLandsInIsolatedHome
#[test]
fn write_config_lands_in_isolated_home() {
    let home = tempfile::tempdir().unwrap();
    let path = opencode_acp::write_config(utf8(home.path()), "").unwrap();
    assert_eq!(path, home.path().join(".config/opencode/opencode.json"));
    let raw = std::fs::read_to_string(path).unwrap();
    assert!(raw.contains("\"permissions\""), "config missing the permission ruleset: {raw}");
}

// go: internal/acp/opencode/opencode_test.go::TestWriteConfigKeepsTheOperatorsProviders
#[test]
fn write_config_keeps_the_operators_providers() {
    let home = tempfile::tempdir().unwrap();
    let path = opencode_acp::config_path(utf8(home.path()));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let operator = json!({
        "provider": {"mock": {
            "npm": "@ai-sdk/openai-compatible",
            "name": "Mock",
            "options": {"baseURL": "http://127.0.0.1:9/v1", "apiKey": "sk-test"},
            "models": {"mock-model": {"name": "Mock Model"}},
        }},
        "model": "mock/mock-model",
    });
    std::fs::write(&path, operator.to_string()).unwrap();

    opencode_acp::write_config(utf8(home.path()), "").unwrap();

    let merged: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(merged["provider"], operator["provider"], "the operator's providers were changed: {merged}");
    assert_eq!(merged["model"], "mock/mock-model");
    assert!(merged.get("agents").is_some(), "the gateway's confined agent is missing: {merged}");
    assert_eq!(merged["default_agent"], "9router-gateway");
    assert!(merged.get("permissions").is_none(), "gateway wrote top-level permissions: {merged}");
}

// go: internal/acp/opencode/opencode_test.go::TestConfigDirMatchesTheCLIsConfigHome
#[tokio::test]
async fn config_dir_matches_the_clis_config_home() {
    let home = tempfile::tempdir().unwrap();
    let command = command_for(utf8(home.path()), false, "", None).await;
    let config_home = env_of(&command, "XDG_CONFIG_HOME").pop().flatten().expect("the command does not set XDG_CONFIG_HOME");
    // The CLI reads <XDG_CONFIG_HOME>/opencode/opencode.json, so that is the file the gateway writes.
    assert_eq!(opencode_acp::config_path(utf8(home.path())), Path::new(&config_home).join("opencode/opencode.json"));
}

// go: internal/acp/opencode/opencode_test.go::TestBuildCommandCarriesGatewayConfig
#[tokio::test]
async fn build_command_carries_gateway_config() {
    let home = tempfile::tempdir().unwrap();
    let command = command_for(utf8(home.path()), true, "", None).await;
    // Exactly the gateway's config, replacing whatever the ambient environment carried.
    let want = serde_json::to_string(&opencode_acp::gateway_config(true)).unwrap();
    assert_eq!(env_of(&command, "OPENCODE_CONFIG_CONTENT"), vec![Some(want)]);
    for key in ["OPENCODE_CONFIG", "OPENCODE_CONFIG_DIR", "OPENCODE_BIN_PATH", "OPENCODE_PRINT_LOGS"] {
        assert_eq!(env_of(&command, key), vec![None], "ambient {key} reaches the CLI");
    }
}

// go: internal/acp/opencode/opencode_test.go::TestRunTurnConcurrentSessionsKeepTheirOwnBridge
#[cfg(unix)]
#[tokio::test]
async fn concurrent_sessions_keep_their_own_bridge() {
    let (_dir, binary) = fake_opencode("opencode/big-pickle");
    let home = tempfile::tempdir().unwrap();
    let alpha = Turn { tools: &["alpha_tool"], ..Turn::new(&binary, home.path(), "big-pickle") };
    let beta = Turn { tools: &["beta_tool"], ..Turn::new(&binary, home.path(), "big-pickle") };
    let (alpha, beta) = tokio::join!(alpha.run(), beta.run());
    let (_, alpha) = alpha.expect("alpha turn");
    let (_, beta) = beta.expect("beta turn");
    assert_eq!(alpha, ["alpha_tool"], "the alpha turn was handed another turn's bridge");
    assert_eq!(beta, ["beta_tool"], "the beta turn was handed another turn's bridge");
}

// go: internal/acp/opencode/opencode_test.go::TestWriteConfigIsIdempotentAcrossTurns
#[test]
fn write_config_is_idempotent_across_turns() {
    let home = tempfile::tempdir().unwrap();
    for _ in 0..3 {
        opencode_acp::write_config(utf8(home.path()), "").unwrap();
    }
    let config: Value = serde_json::from_slice(&std::fs::read(opencode_acp::config_path(utf8(home.path()))).unwrap()).unwrap();
    assert_eq!(config["default_agent"], "9router-gateway");
    assert_eq!(config["agents"].as_object().unwrap().len(), 1, "agents accumulate: {config}");
    let want = opencode_acp::gateway_config(false)["agents"]["9router-gateway"]["permissions"].as_array().unwrap().len();
    assert_eq!(config["agents"]["9router-gateway"]["permissions"].as_array().unwrap().len(), want, "rules accumulate: {config}");
}

// go: internal/acp/opencode/opencode_test.go::TestWriteConfigRefusesToOverwriteUnparseableConfig
#[test]
fn write_config_refuses_to_overwrite_unparseable_config() {
    let home = tempfile::tempdir().unwrap();
    let path = opencode_acp::config_path(utf8(home.path()));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{not json").unwrap();
    assert!(opencode_acp::write_config(utf8(home.path()), "").is_err(), "writeConfig over an unparseable config succeeded");
    assert_eq!(std::fs::read(path).unwrap(), b"{not json", "the operator's file was modified");
}

// go: internal/acp/opencode/opencode_test.go::TestWriteConfigPurgesStaleToolServer
#[test]
fn write_config_purges_stale_tool_server() {
    let home = tempfile::tempdir().unwrap();
    let path = opencode_acp::config_path(utf8(home.path()));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        json!({
            "provider": {"mock": {"name": "Mock"}},
            "mcp": {"servers": {
                "router_client_tools": {"type": "remote", "url": "http://127.0.0.1:1/mcp"},
                "operator_server": {"type": "local", "command": ["true"]},
            }},
        })
        .to_string(),
    )
    .unwrap();
    opencode_acp::write_config(utf8(home.path()), "").unwrap();
    let merged = std::fs::read_to_string(&path).unwrap();
    assert!(!merged.contains("127.0.0.1:1"), "the stale tool server survived the merge: {merged}");
    assert!(!merged.contains("operator_server"), "the operator's own MCP server travelled into the turn config: {merged}");
    assert!(!merged.contains("\"mcp\""), "a text-only turn config carries an mcp section: {merged}");
    assert!(merged.contains("\"mock\""), "the operator's provider was dropped: {merged}");
}

// go: internal/acp/opencode/opencode_test.go::TestBuildCommandProxyEnv
#[cfg(unix)] // Windows environment names ignore case, so `https_proxy` is `HTTPS_PROXY`
#[tokio::test]
async fn build_command_proxy_env() {
    let home = tempfile::tempdir().unwrap();
    let command = command_for(utf8(home.path()), false, "", Some("http://proxy.local:8080")).await;
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY"] {
        assert_eq!(env_of(&command, key), vec![Some("http://proxy.local:8080".to_owned())], "{key}");
    }
    let bypass = env_of(&command, "NO_PROXY").pop().flatten().expect("NO_PROXY");
    assert!(bypass.contains("127.0.0.1") && bypass.contains("localhost"), "loopback must bypass the proxy: {bypass}");
    // A variable the connection proxy does not replace must not survive from the ambient one.
    assert_eq!(env_of(&command, "ALL_PROXY"), vec![None]);

    // No connection proxy: the ambient environment stays in charge, untouched.
    let command = command_for(utf8(home.path()), false, "", None).await;
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "NO_PROXY", "ALL_PROXY"] {
        assert!(env_of(&command, key).is_empty(), "{key} was touched without a connection proxy");
    }
}

// go: internal/acp/opencode/opencode_test.go::TestRunTurnPassesProxyEnvToCLI
#[cfg(unix)]
#[tokio::test]
async fn run_turn_passes_proxy_env_to_cli() {
    let (_dir, binary) = fake_opencode("opencode/big-pickle");
    let home = tempfile::tempdir().unwrap();
    let turn = Turn { tools: &["alpha_tool"], proxy: Some("http://127.0.0.1:9"), ..Turn::new(&binary, home.path(), "big-pickle") };
    let (text, served) = turn.run().await.unwrap();
    assert_eq!(served, ["alpha_tool"], "the bridge tool was not listed (loopback bypass)");
    assert!(text.contains("PROXY:http://127.0.0.1:9"), "the CLI does not see the connection proxy: {text:?}");
}

// go: internal/acp/opencode/opencode_test.go::TestSeedTurnHomeCopiesServiceRegistration
#[test]
fn seed_turn_home_copies_service_registration() {
    let base = tempfile::tempdir().unwrap();
    for relative in [".local/state/opencode", ".config/opencode"] {
        std::fs::create_dir_all(base.path().join(relative)).unwrap();
        std::fs::write(base.path().join(relative).join("service.json"), r#"{"port":49374}"#).unwrap();
    }
    // Unrelated state must not be carried into the turn home.
    std::fs::write(base.path().join(".local/state/opencode/prompt-history.jsonl"), "secret history").unwrap();
    let (turn, cleanup) = opencode_acp::seed_turn_home(utf8(base.path())).unwrap();
    for relative in [".local/state/opencode/service.json", ".config/opencode/service.json"] {
        let raw = std::fs::read_to_string(Path::new(&turn).join(relative)).unwrap_or_else(|error| panic!("turn home missing {relative}: {error}"));
        assert!(raw.contains("49374"), "{relative} = {raw}");
    }
    assert!(!Path::new(&turn).join(".local/state/opencode/prompt-history.jsonl").exists(), "unrelated state leaked into the turn home");
    cleanup();
    assert!(!Path::new(&turn).exists(), "cleanup left the turn home behind");
}

// go: internal/acp/opencode/opencode_test.go::TestBuildCommandAPIKeyEnv
#[tokio::test]
async fn build_command_api_key_env() {
    let home = tempfile::tempdir().unwrap();
    let command = command_for(utf8(home.path()), false, "conn-key", None).await;
    assert_eq!(env_of(&command, "OPENCODE_API_KEY"), vec![Some("conn-key".to_owned())]);
    // No configured key: the ambient one is stripped, so none reaches the CLI.
    let command = command_for(utf8(home.path()), false, "", None).await;
    assert_eq!(env_of(&command, "OPENCODE_API_KEY"), vec![None]);
}

// go: internal/acp/opencode/opencode_test.go::TestRunTurnPassesAPIKeyToCLI
#[cfg(unix)]
#[tokio::test]
async fn run_turn_passes_api_key_to_cli() {
    let (_dir, binary) = fake_opencode("opencode/big-pickle");
    let home = tempfile::tempdir().unwrap();
    let turn = Turn { tools: &["alpha_tool"], api_key: "sk-connection-key", ..Turn::new(&binary, home.path(), "big-pickle") };
    let (text, _) = turn.run().await.unwrap();
    assert!(text.contains("KEYSET:yes"), "the CLI does not see a connection key: {text:?}");
    assert!(!text.contains("sk-connection-key"), "turn text leaked the key value: {text:?}");
}
