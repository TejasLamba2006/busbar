use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{LazyLock, atomic::{AtomicU64, Ordering}},
    time::Duration,
};

use async_trait::async_trait;
use busbar_core::{Error, Result};
use serde_json::{Value, json};

use crate::{ExecRequest, ExecResponse, Executor, acp};

pub struct OpenCodeAcpExecutor;

#[async_trait]
impl Executor for OpenCodeAcpExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let chat: acp::ChatRequest = serde_json::from_value(req.body.clone()).map_err(|error| {
            Error::bad_request(format!("opencode-acp: invalid request body: {error}"))
        })?;
        let model = if chat.model.is_empty() {
            req.model.clone()
        } else {
            chat.model.clone()
        };
        let model = resolve_model(&model).ok_or_else(|| {
            Error::bad_request(format!(
                "opencode-acp model is not in the opencode catalogue: {model}"
            ))
        })?;
        let binary = req
            .conn_data
            .get("opencodePath")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| std::env::var("OPENCODE_PATH").ok())
            .unwrap_or_else(|| "opencode".to_owned());
        let home = req
            .conn_data
            .get("opencodeHome")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join("busbar-opencode-acp")
                    .to_string_lossy()
                    .into_owned()
            });
        let permit = MANAGER
            .acquire("opencode-acp")
            .await
            .map_err(|error| Error::Upstream {
                status: 503,
                body: json!({"error":{"message":format!("opencode-acp: {error}")}}).to_string(),
            })?;
        let options = TurnOptions {
            binary: &binary,
            home: &home,
            api_key: &req.credential,
            proxy_url: req.proxy_url.as_deref(),
        };
        let mut turn = start_turn(
            &options,
            &model,
            acp::build_prompt(&chat, acp::DEFAULT_PREAMBLE),
            acp::tools_from_openai(&chat.tools),
            seeded_tool_results(&chat.messages),
            Duration::from_secs(120),
        )
        .await
        .map_err(opencode_acp_error)?;
        turn.hold(permit);
        super::acp_turn::deliver(
            turn,
            &req,
            super::acp_turn::Lane {
                id_prefix: "ocacp",
                model,
            },
            opencode_acp_error,
        )
        .await
    }
}

const NO_MODEL: &str = "opencode-acp model is not in the opencode catalogue";

/// Go opencode `TurnOptions`.
pub(crate) struct TurnOptions<'a> {
    /// The opencode executable.
    pub binary: &'a str,
    /// The operator's home; every turn runs in a disposable copy seeded from it.
    pub home: &'a str,
    /// The connection's key, handed to the CLI as `OPENCODE_API_KEY` (empty: none).
    pub api_key: &'a str,
    /// The connection's egress proxy; the CLI inherits it, loopback bypassed.
    pub proxy_url: Option<&'a str>,
}

/// Go `runTurn`'s setup: a per-turn home seeded from the operator's, the gateway configuration in
/// it, the CLI spawned with the isolated environment, a session opened and the model switched to
/// what the CLI's own catalogue offers for `bare`. The answer is read with [`acp::Turn::next`].
pub(crate) async fn start_turn(
    options: &TurnOptions<'_>,
    bare: &str,
    prompt: Vec<Value>,
    tools: Vec<acp::McpTool>,
    seeded: HashMap<String, String>,
    timeout: Duration,
) -> std::result::Result<acp::Turn, String> {
    let (home, cleanup_home) = seed_turn_home(options.home)?;
    if let Err(error) = write_config(&home, "") {
        cleanup_home();
        return Err(error);
    }
    let mut env = match turn_env(&home, !tools.is_empty(), options.api_key, options.proxy_url).await {
        Ok(env) => env,
        Err(error) => {
            cleanup_home();
            return Err(error.to_string());
        }
    };
    // Go `resolveWireModel`: the CLI's own catalogue, published by `session/new`, decides which
    // id the session runs; a model it does not offer fails instead of being swapped.
    let resolve = |session: &Value, params: &mut Value| -> std::result::Result<(), String> {
        let wire = resolve_wire_model(bare, &session_models(session))
            .ok_or_else(|| format!("{NO_MODEL}: opencode does not offer {bare:?}"))?;
        params["value"] = json!(wire);
        Ok(())
    };
    let launch = acp::Launch { strip: acp::OPENCODE_STRIP, dir: Some(&home) };
    let started = acp::start_turn_resolving(
        options.binary,
        &["acp".to_owned()],
        &mut env,
        launch,
        json!({"cwd":home,"mcpServers":[]}),
        Some((
            "session/set_config_option",
            json!({"configId":"model","value":format!("opencode/{bare}")}),
        )),
        Some(&resolve),
        prompt,
        tools,
        seeded,
        timeout,
    )
    .await;
    match started {
        Ok(mut turn) => {
            turn.cleanup_on_close(cleanup_home);
            Ok(turn)
        }
        Err(error) => {
            cleanup_home();
            Err(error)
        }
    }
}

/// The environment of one turn's CLI: the isolation variables and gateway configuration, the
/// connection's key (empty: none; the ambient key is stripped either way) and, when the
/// connection has an egress proxy, that proxy with loopback bypassed so the tool bridge stays
/// direct.
pub(crate) async fn turn_env(home: &str, has_tools: bool, api_key: &str, proxy_url: Option<&str>) -> busbar_core::Result<Vec<(String, String)>> {
    let mut env = command_env(home, has_tools);
    if !api_key.is_empty() {
        env.push(("OPENCODE_API_KEY".to_owned(), api_key.to_owned()));
    }
    env.extend(acp::proxy_env(proxy_url).await?);
    Ok(env)
}

/// Go `sessionModels`: the model ids `session/new` advertises as the options of the `model`
/// config option, each namespaced by its provider (`opencode/big-pickle`).
fn session_models(session: &Value) -> Vec<String> {
    session
        .get("configOptions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|option| option.get("id").and_then(Value::as_str) == Some("model"))
        .flat_map(|option| option.get("options").and_then(Value::as_array).into_iter().flatten())
        .filter_map(|choice| choice.get("value").and_then(Value::as_str))
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Go `resolveWireModel`: this lane's own provider wins an ambiguous id; an empty catalogue means
/// the CLI published none and the lane's namespace applies.
pub(crate) fn resolve_wire_model(bare: &str, catalogue: &[String]) -> Option<String> {
    if catalogue.is_empty() {
        return Some(format!("opencode/{bare}"));
    }
    let base_id = |entry: &str| entry.split_once('/').map_or(entry, |(_, rest)| rest).to_owned();
    let matches: Vec<&String> = catalogue.iter().filter(|entry| base_id(entry) == bare).collect();
    match matches.as_slice() {
        [] => None,
        [only] => Some((*only).clone()),
        many => many.iter().find(|entry| entry.starts_with("opencode/")).map(|entry| (*entry).clone()),
    }
}

/// Go `opencode.DefaultManager()`: a bounded pool of agent workers.
static MANAGER: LazyLock<acp::Manager> = LazyLock::new(acp::Manager::new);

pub(crate) fn command_env(home: &str, has_tools: bool) -> Vec<(String, String)> {
    vec![
        ("HOME".to_owned(), home.to_owned()),
        ("USERPROFILE".to_owned(), home.to_owned()),
        ("XDG_CONFIG_HOME".to_owned(), format!("{home}/.config")),
        ("XDG_CACHE_HOME".to_owned(), format!("{home}/.cache")),
        ("XDG_DATA_HOME".to_owned(), format!("{home}/.local/share")),
        ("XDG_STATE_HOME".to_owned(), format!("{home}/.local/state")),
        ("OPENCODE_CONFIG_PROJECT_DISABLE".to_owned(), "true".to_owned()),
        ("OPENCODE_DISABLE_AUTOUPDATE".to_owned(), "true".to_owned()),
        (
            "OPENCODE_CONFIG_CONTENT".to_owned(),
            serde_json::to_string(&gateway_config(has_tools)).unwrap_or_else(|_| "{}".to_owned()),
        ),
    ]
}

static TURN_HOME_ID: AtomicU64 = AtomicU64::new(0);

pub(crate) fn config_dir(home: &str) -> PathBuf {
    Path::new(home).join(".config").join("opencode")
}

pub(crate) fn config_path(home: &str) -> PathBuf {
    config_dir(home).join("opencode.json")
}

pub(crate) fn write_config(home: &str, bridge_url: &str) -> Result<PathBuf, String> {
    let dir = config_dir(home);
    fs::create_dir_all(&dir).map_err(|error| format!("create opencode config dir: {error}"))?;
    let path = config_path(home);
    let mut config = match fs::read(&path) {
        Ok(raw) => serde_json::from_slice::<Value>(&raw)
            .map_err(|error| format!("parse opencode config {}: {error} (refusing to overwrite the operator's configuration)", path.display()))?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => json!({}),
        Err(error) => return Err(format!("read opencode config: {error}")),
    };
    if !config.is_object() {
        return Err(format!("parse opencode config {}: expected JSON object (refusing to overwrite the operator's configuration)", path.display()));
    }
    let gateway = gateway_config(!bridge_url.is_empty());
    let object = config.as_object_mut().expect("validated object");
    // Go `stripGatewayOwn`: the blanket rules an older gateway appended are not the operator's.
    if let Some(Value::Array(rules)) = object.get_mut("permissions") {
        rules.retain(|rule| !is_gateway_rule(rule));
    }
    // Go `mergeAgents`/`mergeMaps`: a member that is not an object is replaced, never fatal.
    let agents = object.entry("agents").or_insert_with(|| json!({}));
    if !agents.is_object() {
        *agents = json!({});
    }
    let agents = agents.as_object_mut().expect("agents is an object");
    agents.insert("busbar-gateway".into(), gateway["agents"]["busbar-gateway"].clone());
    object.insert("default_agent".into(), json!("busbar-gateway"));
    for key in ["update", "automations"] {
        object.insert(key.into(), gateway[key].clone());
    }
    if bridge_url.is_empty() {
        object.remove("mcp");
    } else {
        object.insert("mcp".into(), gateway["mcp"].clone());
    }
    let experimental = object.entry("experimental").or_insert_with(|| json!({}));
    if !experimental.is_object() {
        *experimental = json!({});
    }
    let existing = experimental.as_object_mut().expect("experimental is an object");
    for (key, value) in gateway["experimental"].as_object().expect("gateway experimental object") {
        existing.insert(key.clone(), value.clone());
    }
    let raw = serde_json::to_vec_pretty(&config).map_err(|error| format!("marshal opencode config: {error}"))?;
    let temp = dir.join(format!(".opencode.json.{}.tmp", TURN_HOME_ID.fetch_add(1, Ordering::Relaxed)));
    fs::write(&temp, raw).map_err(|error| {
        let _ = fs::remove_file(&temp);
        format!("write opencode config: {error}")
    })?;
    if let Err(error) = fs::rename(&temp, &path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("write opencode config: {error}"));
    }
    Ok(path)
}

/// Go `isGatewayRule`: one of the two top-level rules an older gateway version appended.
fn is_gateway_rule(rule: &Value) -> bool {
    let field = |name: &str| rule.get(name).and_then(Value::as_str).unwrap_or_default();
    let (action, resource, effect) = (field("action"), field("resource"), field("effect"));
    (action == "*" && resource == "*" && effect == "deny") || (action == "router_client_tools_*" && effect == "allow")
}

pub(crate) fn seed_turn_home(base: &str) -> Result<(String, impl FnOnce() + Send + 'static), String> {
    let base = Path::new(base);
    fs::create_dir_all(base).map_err(|error| format!("create opencode home: {error}"))?;
    let turn = loop {
        let candidate = base.join(format!(".turn-{}-{}", std::process::id(), TURN_HOME_ID.fetch_add(1, Ordering::Relaxed)));
        match fs::create_dir(&candidate) {
            Ok(()) => break candidate,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("create opencode turn home: {error}")),
        }
    };
    let copy_registration_dir = |relative: &str| -> Result<(), String> {
        let source = base.join(relative);
        let entries = match fs::read_dir(&source) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(format!("read opencode registrations: {error}")),
        };
        for entry in entries {
            let entry = entry.map_err(|error| format!("read opencode registration: {error}"))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with("service") && name.ends_with(".json") {
                let destination = turn.join(relative).join(name.as_ref());
                fs::create_dir_all(destination.parent().expect("registration parent"))
                    .map_err(|error| format!("create opencode registration dir: {error}"))?;
                fs::copy(entry.path(), destination)
                    .map_err(|error| format!("copy opencode registration: {error}"))?;
            }
        }
        Ok(())
    };
    let setup = (|| {
        let operator_config = config_path(base.to_string_lossy().as_ref());
        if operator_config.exists() {
            let destination = config_path(turn.to_string_lossy().as_ref());
            fs::create_dir_all(destination.parent().expect("config parent"))
                .map_err(|error| format!("create opencode config dir: {error}"))?;
            fs::copy(operator_config, destination)
                .map_err(|error| format!("copy opencode config: {error}"))?;
        }
        // Best effort (Go `copyServiceRegistrations`): a registration that cannot be copied leaves
        // the turn anonymous, as before this seeding existed.
        let _ = copy_registration_dir(".local/state/opencode");
        let _ = copy_registration_dir(".config/opencode");
        // The signed-in account state: a link keeps token refreshes landing in the operator's home
        // (Go `seedTurnHome`); where links are unavailable only auth.json is copied in.
        let data = base.join(".local/share/opencode");
        if data.is_dir() {
            let destination = turn.join(".local/share/opencode");
            fs::create_dir_all(destination.parent().expect("data parent"))
                .map_err(|error| format!("create opencode auth dir: {error}"))?;
            let linked = std::path::absolute(&data).ok().is_some_and(|source| link_dir(&source, &destination).is_ok());
            if !linked && data.join("auth.json").exists() {
                fs::create_dir_all(&destination).map_err(|error| format!("create opencode auth dir: {error}"))?;
                let _ = fs::copy(data.join("auth.json"), destination.join("auth.json"));
            }
        }
        Ok(())
    })();
    if let Err(error) = setup {
        let _ = fs::remove_dir_all(&turn);
        return Err(error);
    }
    let home = turn.to_string_lossy().into_owned();
    Ok((home, move || { let _ = fs::remove_dir_all(turn); }))
}
pub(crate) fn gateway_config(has_tools: bool) -> Value {
    let mut config = json!({"update":"disable","experimental":{"sqlite_fts":false,"machines":false,"home_memory":false,"project_overlay":false},"automations":false,"agents":{"busbar-gateway":{"mode":"primary","permissions":[{"action":"shell","resource":"*","effect":"deny"},{"action":"edit","resource":"*","effect":"deny"},{"action":"glob","resource":"*","effect":"deny"},{"action":"grep","resource":"*","effect":"deny"},{"action":"webfetch","resource":"*","effect":"deny"},{"action":"websearch","resource":"*","effect":"deny"},{"action":"subagent","resource":"*","effect":"deny"},{"action":"browser","resource":"*","effect":"deny"},{"action":"question","resource":"*","effect":"deny"},{"action":"skill","resource":"*","effect":"deny"},{"action":"external_directory","resource":"*","effect":"deny"},{"action":"read","resource":"*","effect":"deny"},{"action":"router_client_tools_*","resource":"*","effect":"allow"}]}},"default_agent":"busbar-gateway"});
    config["default_agent"] = json!("busbar-gateway");

    if has_tools {
        config["mcp"] = json!({"servers":{"router_client_tools":{"type":"remote","url":"bridge-url","codemode":false}}});
    }
    config
}

#[cfg(unix)]
fn link_dir(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(source, destination)
}

#[cfg(not(unix))]
fn link_dir(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("links are not available"))
}

pub(crate) fn resolve_model(model: &str) -> Option<String> {
    let mut value = model.trim();
    for prefix in ["opencode-acp/", "ocacp/", "opencode/"] {
        if let Some(rest) = value.strip_prefix(prefix) {
            value = rest.trim();
            break;
        }
    }
    (!value.is_empty() && !value.contains(['/', '#'])).then(|| value.to_owned())
}

fn seeded_tool_results(messages: &[acp::ChatMessage]) -> HashMap<String, String> {
    let mut names = HashMap::new();
    let mut results = HashMap::new();
    for message in messages {
        if message.role == "assistant" {
            if let Some(calls) = message.tool_calls.as_array() {
                for call in calls {
                    if let (Some(id), Some(name)) = (
                        call.get("id").and_then(Value::as_str),
                        call.pointer("/function/name").and_then(Value::as_str),
                    ) {
                        names.insert(id.to_owned(), name.to_owned());
                    }
                }
            }
        } else if message.role == "tool"
            && let Some(name) = names.get(&message.tool_call_id)
        {
            results.insert(name.clone(), message.text());
        }
    }
    results
}


/// Go `classifyError` then `opencodeACPError`: the HTTP status the router acts on. A free-tier
/// refusal keeps the gate's `FreeUsageLimitError` token in the body, because the proxy walk
/// recognises the refusal by it and moves to the next egress instead of parking the connection.
fn opencode_acp_error(message: String) -> Error {
    let lower = message.to_ascii_lowercase();
    let has = |markers: &[&str]| markers.iter().any(|marker| lower.contains(marker));
    let (status, text) = if lower.contains("free usage limit")
        || lower.contains("free tier limit reached for this egress")
    {
        (
            429,
            format!("opencode-acp: free tier refused this egress (FreeUsageLimitError): {message}"),
        )
    } else if has(&["invalid_grant", "unauthorized", "401", "login", "sign-in", "sign in", "authentication"]) {
        (401, format!("opencode-acp: {message}"))
    } else if has(&["quota", "429", "rate_limit", "rate limit"]) {
        (429, format!("opencode-acp: {message}"))
    } else if has(&["403", "policy", "disabled", "tos", "violation of terms of service", "refusal"]) {
        (403, format!("opencode-acp: {message}"))
    } else if lower.starts_with("acp start:") || lower.contains("opencode binary not found") {
        (503, format!("opencode-acp: opencode binary not found; set OPENCODE_PATH: {message}"))
    } else {
        (502, format!("opencode-acp: {message}"))
    };
    Error::Upstream {
        status,
        body: json!({"error":{"message":text,"type":"api_error"}}).to_string(),
    }
}

#[cfg(test)]
mod opencode_parity_tests {
    use super::*;
    use busbar_core::Error;

    // go: internal/acp/opencode/opencode_test.go::TestResolveModel
    #[test]
    fn resolve_model_matches_provider_contract() {
        for (input, want, accepted) in [
            ("big-pickle", "big-pickle", true),
            ("opencode/big-pickle", "big-pickle", true),
            ("ocacp/big-pickle", "big-pickle", true),
            ("opencode-acp/big-pickle", "big-pickle", true),
            ("muse-ember-1.1-free", "muse-ember-1.1-free", true),
            ("totally-unknown", "totally-unknown", true),
            ("", "", false),
            ("other/model", "", false),
            ("anthropic/claude-opus-5", "", false),
            ("model#variant", "", false),
        ] {
            assert_eq!(resolve_model(input).as_deref().unwrap_or(""), if accepted { want } else { "" }, "{input}");
        }
    }

    // go: internal/acp/opencode/opencode_test.go::TestAvailableModelsResolve
    #[test]
    fn every_published_model_resolves() {
        let published: Vec<String> = busbar_providers::models::provider_models_for("opencode-acp").expect("opencode-acp roster").iter().map(|model| model.to_string()).collect();
        // The free roster opencode 2.5.1 advertises (Go `freeTierModels`).
        assert_eq!(published.len(), 12, "{published:?}");
        for model in ["big-pickle", "deepseek-v4.1-flash-free", "flint-v1.1-free", "hy4-flash-free", "iceman-free", "mimo-v2.6-flash-free", "muse-ember-1.1-free", "nemotron-3.5-lightning-free", "nemotron-3.5-super-vl-free", "seaglass-alpha-free", "subq-savant-1.4-free", "tidepool-alpha-free"] {
            assert!(published.iter().any(|entry| entry == model), "{model} is not published");
        }
        for model in &published {
            assert_eq!(resolve_model(model).as_deref(), Some(model.as_str()), "published model {model} does not resolve to itself");
        }
    }

    // go: internal/acp/opencode/opencode_test.go::TestConfigDeniesEverythingButTheClientTools
    #[test]
    fn gateway_config_confines_tools_to_client_bridge() {
        let config = gateway_config(true);
        assert!(config.get("permissions").is_none(), "confinement is agent-scoped, not top-level");
        assert_eq!(config["default_agent"], "busbar-gateway");
        let agent = &config["agents"]["busbar-gateway"];
        assert_eq!(agent["mode"], "primary");
        let permissions = agent["permissions"].as_array().unwrap();
        assert!(permissions.len() >= 2, "denies and an allow");
        let mut denied = std::collections::HashSet::new();
        for rule in permissions {
            let (action, effect) = (rule["action"].as_str().unwrap(), rule["effect"].as_str().unwrap());
            // A blanket deny also blocks the reads the CLI does while resolving the signed-in connection.
            assert!(!(action == "*" && effect == "deny"), "blanket deny {rule}");
            if effect == "deny" {
                denied.insert(format!("{action} {}", rule["resource"].as_str().unwrap()));
            }
            // A later allow for read would restore dispatch and reopen the alias bypass.
            if action == "read" {
                assert_eq!(effect, "deny", "read must only ever be denied");
            }
        }
        for tool in ["shell", "edit", "glob", "grep", "webfetch", "websearch", "subagent", "browser", "question", "skill", "external_directory", "read"] {
            assert!(denied.contains(&format!("{tool} *")), "missing deny for {tool}");
        }
        let allow = permissions.last().unwrap();
        assert_eq!(allow["effect"], "allow");
        assert!(allow["action"].as_str().unwrap().starts_with("router_client_tools_"));
        let server = &config["mcp"]["servers"]["router_client_tools"];
        assert_eq!(server["url"], "bridge-url");
        assert_eq!(server["codemode"], false, "codemode would hide the declared tool names");
    }

    // go: internal/acp/opencode/opencode_test.go::TestMergeConfigKeepsOperatorExperimental
    #[test]
    fn operator_experimental_options_survive_gateway_merge() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().to_str().unwrap();
        fs::create_dir_all(config_dir(home)).unwrap();
        fs::write(config_path(home), r#"{"experimental":{"some_flag":true,"sqlite_fts":true}}"#).unwrap();
        write_config(home, "").unwrap();
        let merged: Value = serde_json::from_slice(&fs::read(config_path(home)).unwrap()).unwrap();
        assert_eq!(merged["experimental"]["some_flag"], true, "operator flag dropped: {merged}");
        assert_eq!(merged["experimental"]["sqlite_fts"], false, "gateway did not disable sqlite_fts: {merged}");
    }

    // go: internal/acp/opencode/opencode_test.go::TestGatewayConfigJSONIsGatewayOwnedOnly
    #[test]
    fn gateway_configuration_contains_only_gateway_agent() {
        let config = gateway_config(false);
        assert!(config.get("provider").is_none());
        assert_eq!(config["agents"].as_object().unwrap().len(), 1);
        assert!(config["agents"].get("busbar-gateway").is_some());
    }

    // go: internal/acp/opencode/opencode_test.go::TestBuildCommandDisablesProjectConfig
    #[test]
    fn opencode_project_configuration_is_disabled_in_child_environment() {
        let env = command_env("/tmp/opencode-test-home", false);
        let entries = env.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect::<std::collections::HashMap<_, _>>();
        assert_eq!(entries.get("OPENCODE_CONFIG_PROJECT_DISABLE"), Some(&"true"));
        assert_eq!(entries.get("XDG_DATA_HOME"), Some(&"/tmp/opencode-test-home/.local/share"));
        assert_eq!(entries.get("XDG_STATE_HOME"), Some(&"/tmp/opencode-test-home/.local/state"));
    }

    // go: internal/acp/opencode/opencode_test.go::TestConfigDisablesSharedStateFeatures
    #[test]
    fn gateway_disables_shared_state_features() {
        let config = gateway_config(false);
        assert_eq!(config["default_agent"], "busbar-gateway");
        assert_eq!(config["automations"], false);
        for key in ["sqlite_fts", "machines", "home_memory", "project_overlay"] {
            assert_eq!(config["experimental"][key], false, "{key}");
        }
    }

    // go: internal/acp/opencode/opencode_test.go::TestClassifyErrorFreeLimit
    #[test]
    fn free_limit_classification_preserves_distinct_error() {
        match opencode_acp_error("acp error -32603: Internal error: Free usage limit reached".into()) {
            Error::Upstream { status, body } => {
                assert_eq!(status, 429);
                assert!(body.contains("FreeUsageLimitError"), "{body}");
            }
            other => panic!("{other:?}"),
        }
    }

    // go: internal/proxy/executor/opencode_acp_test.go::TestOpenCodeACPErrorFreeLimitMarker
    #[test]
    fn free_limit_error_carries_the_gate_token() {
        // Go wraps `opencode.ErrFreeLimit`, whose text is this sentence.
        match opencode_acp_error("opencode-acp: opencode-acp free tier limit reached for this egress".into()) {
            Error::Upstream { status, body } => {
                assert_eq!(status, 429);
                assert!(body.contains("FreeUsageLimitError"), "body = {body}, want the FreeUsageLimitError token");
            }
            other => panic!("error = {other:?}, want an upstream error"),
        }
    }
}
