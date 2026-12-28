//! One adapter per CLI client (claude, codex, opencode, droid, crush, kilo,
//! cline, pi, omp): which files, which keys. Edits are format-preserving
//! (JSONC/TOML/YAML), applied through a path guard with a timestamped backup
//! and an atomic replace.

mod jsonc;
mod toml;
mod write;
mod yaml;

#[cfg(test)]
#[path = "api1_configpatch_tests.rs"]
mod api1_configpatch_tests;
#[cfg(test)]
#[path = "api1_matrix_tests.rs"]
mod api1_matrix_tests;
#[cfg(test)]
#[path = "api1_patch_tests.rs"]
mod api1_patch_tests;
#[cfg(test)]
#[path = "api1_paths_tests.rs"]
mod api1_paths_tests;
#[cfg(test)]
#[path = "api1_roundtrip_tests.rs"]
mod api1_roundtrip_tests;
#[cfg(test)]
#[path = "api1_scalar_tests.rs"]
mod api1_scalar_tests;
#[cfg(test)]
#[path = "api1_security_paths_tests.rs"]
mod api1_security_paths_tests;
#[cfg(test)]
#[path = "api1_yaml_toml_tests.rs"]
mod api1_yaml_toml_tests;

use std::{collections::BTreeMap, path::PathBuf};

use serde_json::{Value, json};

pub use write::{Result as ApplyResult, WriteError};

/// `handlerutil.AssertPublicURL` for callers outside this crate (connect step 8).
pub async fn assert_public_url(raw: &str) -> Result<(), String> {
    crate::media::guard::assert_public_url(raw).await
}

/// The key our entry has in every client's provider table.
const PROVIDER: &str = "busbar";
/// The key the 9Router builds used: status and reset still see it, apply replaces it.
const OLD_PROVIDER: &str = "9router";
const OPENCODE_PREFIX: &str = "busbar/";
const OLD_OPENCODE_PREFIX: &str = "9router/";
const KILO_PROVIDER: &str = "openai-compatible";
const CLINE_PROVIDER: &str = "openai";
const CLINE_NATIVE: &str = "cline";
const DROID_MARKER: &str = "custom:Busbar";
const OLD_DROID_MARKER: &str = "custom:9Router";
const DROID_MAX_OUTPUT: i64 = 131_072;
const CRUSH_CONTEXT: i64 = 128_000;
const PI_CONTEXT: i64 = 128_000;
const PI_MAX_TOKENS: i64 = 16_384;
const CLAUDE_DEFAULT_SONNET: &str = "cc/claude-sonnet-5-5";
const COMPACT_HEADER: &str = "x-busbar-compact-model";
const OLD_COMPACT_HEADER: &str = "x-9router-compact-model";
const CUSTOM_HEADERS_ENV: &str = "ANTHROPIC_CUSTOM_HEADERS";
const GATEWAY_HINTS_ENV: &str = "CLAUDE_CODE_GATEWAY_HINT_HEADERS";
const PRECOMPUTE_KEY: &str = "precomputeCompactionEnabled";
const COMPACT_RESTORE_KEY: &str = "_busbarCompactRestore";
const OLD_COMPACT_RESTORE_KEY: &str = "_9routerCompactRestore";

const CLAUDE_ENV_KEYS: [&str; 7] = [
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
];
const CLAUDE_TIERS: [(&str, &str); 4] = [
    ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
    ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
    ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
];

// ---------------------------------------------------------------- environment

/// Process environment as the adapters see it. Tests override per thread: the
/// tests run in parallel and mutating the real environment is unsound.
pub mod env {
    use std::{cell::RefCell, collections::BTreeMap, ffi::OsString};

    thread_local! {
        static OVERRIDE: RefCell<Option<BTreeMap<String, String>>> = const { RefCell::new(None) };
    }

    pub fn var(name: &str) -> Option<OsString> {
        let forced = OVERRIDE.with(|forced| {
            forced
                .borrow()
                .as_ref()
                .map(|vars| vars.get(name).map(OsString::from))
        });
        // An empty variable counts as unset (XDG base directory specification).
        forced.unwrap_or_else(|| std::env::var_os(name)).filter(|value| !value.is_empty())
    }

    /// Replaces the environment for the current thread until dropped.
    pub struct Scope(Option<BTreeMap<String, String>>);

    impl Drop for Scope {
        fn drop(&mut self) {
            OVERRIDE.with(|forced| *forced.borrow_mut() = self.0.take());
        }
    }

    pub fn scoped(vars: &[(&str, &str)]) -> Scope {
        let map = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        Scope(OVERRIDE.with(|forced| forced.borrow_mut().replace(map)))
    }
}

fn home_dir(home: &str) -> Result<PathBuf, String> {
    if !home.is_empty() {
        return Ok(PathBuf::from(home));
    }
    env::var("HOME")
        .or_else(|| env::var("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| "resolve home directory: empty result".to_owned())
}

fn xdg_config_home(home: &std::path::Path) -> PathBuf {
    env::var("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from)
}

/// Whether `binary` resolves on `PATH`.
pub(crate) fn on_path(binary: &str) -> bool {
    env::var("PATH").is_some_and(|path| {
        std::env::split_paths(&path)
            .any(|dir| busbar_core::platform::executable_in(&dir, binary).is_some())
    })
}

// ---------------------------------------------------------------------- model

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Jsonc,
    Toml,
    Yaml,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jsonc => "jsonc",
            Self::Toml => "toml",
            Self::Yaml => "yaml",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetFile {
    pub path: PathBuf,
    pub dir: PathBuf,
    pub format: Format,
    pub purpose: &'static str,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModelLimits {
    pub context_window: i64,
    pub max_output: i64,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub home: String,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub tiers: BTreeMap<String, String>,
    pub server_tiers: BTreeMap<String, String>,
    pub auto_compact_window: String,
    /// `None` leaves the compact-model setting alone; `Some("")` removes it.
    pub compact_model: Option<String>,
    pub model_limits: BTreeMap<String, ModelLimits>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Sets a string value.
    Str(String),
    /// Sets a JSON/YAML-flow literal.
    Literal(String),
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edit {
    pub path: Vec<String>,
    pub op: Op,
    /// A set of a key that is not there is an error unless this is set.
    pub create: bool,
}

fn set(path: &[&str], value: &str) -> Edit {
    Edit {
        path: path.iter().map(|part| (*part).to_owned()).collect(),
        op: Op::Str(value.to_owned()),
        create: true,
    }
}

fn set_literal(path: &[&str], literal: &str) -> Edit {
    Edit {
        path: path.iter().map(|part| (*part).to_owned()).collect(),
        op: Op::Literal(literal.to_owned()),
        create: true,
    }
}

fn replace(path: &[&str], value: &str) -> Edit {
    Edit {
        create: false,
        ..set(path, value)
    }
}

fn delete(path: &[&str]) -> Edit {
    Edit {
        path: path.iter().map(|part| (*part).to_owned()).collect(),
        op: Op::Delete,
        create: false,
    }
}

#[derive(Debug, Clone)]
pub struct FilePlan {
    pub file: TargetFile,
    pub edits: Vec<Edit>,
    pub remove_file: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    UnknownTool(String),
    BaseMissing(String),
    Other(String),
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownTool(name) => write!(
                f,
                "clientconfig: unsupported structure: unknown tool \"{name}\" (accepted: {})",
                accepted_names().join(", ")
            ),
            Self::BaseMissing(dir) => {
                write!(f, "clientconfig: base directory does not exist: {dir}")
            }
            Self::Other(detail) => f.write_str(detail),
        }
    }
}

impl From<WriteError> for ToolError {
    fn from(error: WriteError) -> Self {
        match error {
            WriteError::BaseMissing(dir) => Self::BaseMissing(dir),
            WriteError::BackupCollision(detail) | WriteError::Other(detail) => Self::Other(detail),
        }
    }
}

// ---------------------------------------------------------------------- tools

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Claude,
    Codex,
    OpenCode,
    Droid,
    Crush,
    Kilo,
    Cline,
    Pi,
    Omp,
}

pub const ALL: [Tool; 9] = [
    Tool::Claude,
    Tool::Codex,
    Tool::OpenCode,
    Tool::Droid,
    Tool::Crush,
    Tool::Kilo,
    Tool::Cline,
    Tool::Pi,
    Tool::Omp,
];

const ALIASES: [(&str, Tool); 15] = [
    ("claude", Tool::Claude),
    ("claude-code", Tool::Claude),
    ("claudecode", Tool::Claude),
    ("codex", Tool::Codex),
    ("opencode", Tool::OpenCode),
    ("droid", Tool::Droid),
    ("factory", Tool::Droid),
    ("crush", Tool::Crush),
    ("kilo", Tool::Kilo),
    ("kilocode", Tool::Kilo),
    ("cline", Tool::Cline),
    ("pi", Tool::Pi),
    ("pi-coding-agent", Tool::Pi),
    ("omp", Tool::Omp),
    ("oh-my-pi", Tool::Omp),
];

fn accepted_names() -> Vec<&'static str> {
    let mut names: Vec<&str> = ALIASES.iter().map(|(name, _)| *name).collect();
    names.sort_unstable();
    names
}

/// Turns a user-typed tool name into an adapter.
pub fn resolve(name: &str) -> Result<Tool, ToolError> {
    let lowered = name.trim().to_ascii_lowercase();
    ALIASES
        .iter()
        .find(|(alias, _)| *alias == lowered)
        .map(|(_, tool)| *tool)
        .ok_or_else(|| ToolError::UnknownTool(name.to_owned()))
}

fn file(dir: PathBuf, name: &str, format: Format, purpose: &'static str) -> TargetFile {
    TargetFile {
        path: dir.join(name),
        dir,
        format,
        purpose,
    }
}

/// An in-memory view of one config file, for the adapters' read-before-write rules.
struct Doc {
    text: String,
    root: Option<jsonc::Node>,
}

impl Doc {
    fn load(target: &TargetFile) -> Self {
        let text = std::fs::read_to_string(&target.path).unwrap_or_default();
        let root = (target.format == Format::Jsonc && !text.trim().is_empty())
            .then(|| jsonc::parse(&text).ok())
            .flatten();
        Self { text, root }
    }
    fn string(&self, path: &[&str]) -> Option<String> {
        jsonc::string_at(&self.text, self.root.as_ref()?, path)
    }
    fn raw(&self, path: &[&str]) -> Option<&str> {
        jsonc::raw_at(&self.text, self.root.as_ref()?, path)
    }
    fn has(&self, path: &[&str]) -> bool {
        self.root
            .as_ref()
            .is_some_and(|root| jsonc::find(root, path).is_some())
    }
    fn is_object(&self, path: &[&str]) -> bool {
        self.root.as_ref().is_some_and(|root| {
            jsonc::find(root, path).is_some_and(|node| node.kind == jsonc::Kind::Object)
        })
    }
}

pub fn with_v1(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/v1")
    }
}

fn origin_only(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    trimmed.strip_suffix("/v1").unwrap_or(trimmed).to_owned()
}

fn quote(value: &str) -> String {
    jsonc::quote(value)
}

impl Tool {
    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Droid => "droid",
            Self::Crush => "crush",
            Self::Kilo => "kilo",
            Self::Cline => "cline",
            Self::Pi => "pi",
            Self::Omp => "omp",
        }
    }

    /// Resolves the client's files against `opts.home`.
    pub(crate) fn paths(self, opts: &Options) -> Result<Vec<TargetFile>, ToolError> {
        let home = home_dir(&opts.home).map_err(ToolError::Other)?;
        Ok(match self {
            Self::Claude => vec![file(
                home.join(".claude"),
                "settings.json",
                Format::Jsonc,
                "settings",
            )],
            Self::Codex => vec![file(
                home.join(".codex"),
                "config.toml",
                Format::Toml,
                "config",
            )],
            Self::OpenCode => vec![file(
                xdg_config_home(&home).join("opencode"),
                "opencode.json",
                Format::Jsonc,
                "config",
            )],
            Self::Droid => vec![file(
                home.join(".factory"),
                "settings.json",
                Format::Jsonc,
                "settings",
            )],
            Self::Crush => vec![file(
                xdg_config_home(&home).join("crush"),
                "crush.json",
                Format::Jsonc,
                "config",
            )],
            Self::Kilo => vec![file(
                home.join(".local/share/kilo"),
                "auth.json",
                Format::Jsonc,
                "auth",
            )],
            Self::Cline => {
                let dir = home.join(".cline/data");
                vec![
                    file(dir.clone(), "globalState.json", Format::Jsonc, "state"),
                    file(dir, "secrets.json", Format::Jsonc, "secrets"),
                ]
            }
            Self::Pi => {
                let root = home.join(".pi");
                let agent = root.join("agent");
                if !agent.join("models.json").exists() && root.join("models.json").exists() {
                    vec![file(root, "models.json", Format::Jsonc, "models")]
                } else {
                    vec![file(agent, "models.json", Format::Jsonc, "models")]
                }
            }
            Self::Omp => vec![file(
                home.join(".omp/agent"),
                "models.yml",
                Format::Yaml,
                "models",
            )],
        })
    }

    /// The edits `apply` would make, without touching the disk.
    pub fn plan(self, opts: &Options) -> Result<Vec<FilePlan>, ToolError> {
        let files = self.paths(opts)?;
        let plan = |file: &TargetFile, edits: Vec<Edit>| FilePlan {
            file: file.clone(),
            edits,
            remove_file: false,
        };
        Ok(match self {
            Self::Claude => vec![plan(&files[0], claude_apply_edits(&files[0], opts))],
            Self::Codex => vec![plan(&files[0], codex_apply_edits(opts))],
            Self::OpenCode => vec![plan(&files[0], opencode_apply_edits(&files[0], opts))],
            Self::Droid => {
                if !files[0].dir.exists() {
                    return Err(ToolError::BaseMissing(files[0].dir.display().to_string()));
                }
                let entries = droid_entries(&files[0]);
                let kept = droid_without_ours(&entries);
                vec![plan(
                    &files[0],
                    vec![set_literal(
                        &["customModels"],
                        &droid_renumber(Some(droid_entry(opts)), &kept),
                    )],
                )]
            }
            Self::Crush => {
                let models = format!(
                    "[{{\"id\": {m}, \"name\": {m}, \"context_window\": {w}}}]",
                    m = quote(&opts.model),
                    w = opts
                        .model_limits
                        .get(&opts.model)
                        .map(|limits| limits.context_window)
                        .filter(|window| *window > 0)
                        .unwrap_or(CRUSH_CONTEXT)
                );
                let object = format!(
                    "{{\"type\": \"openai-compat\", \"base_url\": {}, \"api_key\": {}, \"models\": {models}}}",
                    quote(&with_v1(&opts.base_url)),
                    quote(&opts.api_key)
                );
                vec![plan(
                    &files[0],
                    vec![
                        delete(&["providers", OLD_PROVIDER]),
                        set_literal(&["providers", PROVIDER], &object),
                    ],
                )]
            }
            Self::Kilo => {
                let object = format!(
                    "{{\"type\": \"api-key\", \"apiKey\": {}, \"baseUrl\": {}, \"model\": {}}}",
                    quote(&opts.api_key),
                    quote(&with_v1(&opts.base_url)),
                    quote(&opts.model)
                );
                vec![plan(
                    &files[0],
                    vec![
                        delete(&["auth", OLD_PROVIDER]),
                        set_literal(&["auth", KILO_PROVIDER], &object),
                    ],
                )]
            }
            Self::Cline => {
                let base = origin_only(&opts.base_url);
                vec![
                    plan(
                        &files[0],
                        vec![
                            set(&["actModeApiProvider"], CLINE_PROVIDER),
                            set(&["planModeApiProvider"], CLINE_PROVIDER),
                            set(&["openAiBaseUrl"], &base),
                            set(&["openAiModelId"], &opts.model),
                            set(&["planModeOpenAiModelId"], &opts.model),
                        ],
                    ),
                    plan(&files[1], vec![set(&["openAiApiKey"], &opts.api_key)]),
                ]
            }
            Self::Pi => {
                let (window, max_tokens) = pi_limits(opts);
                let models = format!(
                    "[{{\"id\": {m}, \"name\": {m}, \"contextWindow\": {window}, \"maxTokens\": {max_tokens}}}]",
                    m = quote(&opts.model)
                );
                let base = ["providers", PROVIDER];
                let at = |leaf: &'static str| [base[0], base[1], leaf];
                vec![plan(
                    &files[0],
                    vec![
                        delete(&["providers", OLD_PROVIDER]),
                        set(&at("baseUrl"), &with_v1(&opts.base_url)),
                        set(&at("apiKey"), &opts.api_key),
                        set(&at("api"), "openai-completions"),
                        set_literal(&at("models"), &models),
                    ],
                )]
            }
            Self::Omp => {
                let (window, max_tokens) = pi_limits(opts);
                let entry = format!(
                    "{{id: {m}, name: {m}, contextWindow: {window}, maxTokens: {max_tokens}}}",
                    m = yaml_quote(&opts.model)
                );
                let object = format!(
                    "{{baseUrl: {}, apiKey: {}, api: openai-completions, authHeader: true, disableStrictTools: true, discovery: {{type: proxy}}, models: [{entry}]}}",
                    yaml_quote(&with_v1(&opts.base_url)),
                    yaml_quote(&opts.api_key)
                );
                vec![plan(
                    &files[0],
                    vec![
                        delete(&["providers", OLD_PROVIDER]),
                        set_literal(&["providers", PROVIDER], &object),
                    ],
                )]
            }
        })
    }

    pub fn apply(self, opts: &Options) -> Result<ApplyResult, ToolError> {
        let plans = self.plan(opts)?;
        write::apply_plans(&plans).map_err(Into::into)
    }

    /// Removes what `apply` wrote.
    pub fn reset(self, opts: &Options) -> Result<ApplyResult, ToolError> {
        let files = self.paths(opts)?;
        let plan = |file: &TargetFile, edits: Vec<Edit>| FilePlan {
            file: file.clone(),
            edits,
            remove_file: false,
        };
        let plans = match self {
            Self::Claude => {
                let mut edits: Vec<Edit> = CLAUDE_ENV_KEYS
                    .iter()
                    .map(|key| delete(&["env", key]))
                    .collect();
                edits.push(delete(&["autoCompactWindow"]));
                let doc = Doc::load(&files[0]);
                if claude_points_at_us(&doc, &opts.base_url) {
                    edits.push(delete(&["model"]));
                }
                edits.extend(claude_compact_clear_edits(&doc));
                vec![plan(&files[0], edits)]
            }
            Self::Codex => {
                let mut edits = codex_drop_provider(PROVIDER);
                edits.extend(codex_drop_provider(OLD_PROVIDER));
                edits.extend([
                    delete(&["agents", "default_subagent_model"]),
                    delete(&["model_context_window"]),
                    delete(&["model_auto_compact_token_limit"]),
                    delete(&["model_max_output_tokens"]),
                ]);
                let text = std::fs::read_to_string(&files[0].path).unwrap_or_default();
                let current = toml::string_at(&text, &["model_provider"]);
                if current.as_deref().is_some_and(|name| name == PROVIDER || name == OLD_PROVIDER) {
                    edits.push(delete(&["model_provider"]));
                    edits.push(delete(&["model"]));
                }
                vec![plan(&files[0], edits)]
            }
            Self::OpenCode => {
                let doc = Doc::load(&files[0]);
                let owned = |path: &[&str]| {
                    doc.string(path)
                        .is_some_and(|value| value.starts_with(OPENCODE_PREFIX) || value.starts_with(OLD_OPENCODE_PREFIX))
                };
                let mut edits = vec![delete(&["provider", PROVIDER]), delete(&["provider", OLD_PROVIDER])];
                if owned(&["model"]) {
                    edits.push(delete(&["model"]));
                }
                if owned(&["agent", "explorer", "model"]) {
                    edits.push(delete(&["agent", "explorer", "model"]));
                    edits.push(delete(&["agent", "explorer", "description"]));
                    edits.push(delete(&["agent", "explorer", "mode"]));
                }
                vec![plan(&files[0], edits)]
            }
            Self::Droid => {
                if !files[0].dir.exists() {
                    return Err(ToolError::BaseMissing(files[0].dir.display().to_string()));
                }
                let entries = droid_entries(&files[0]);
                let kept = droid_without_ours(&entries);
                if kept.len() == entries.len() {
                    return Ok(ApplyResult::default());
                }
                vec![plan(
                    &files[0],
                    vec![set_literal(&["customModels"], &droid_renumber(None, &kept))],
                )]
            }
            Self::Crush => vec![plan(
                &files[0],
                vec![delete(&["providers", PROVIDER]), delete(&["providers", OLD_PROVIDER])],
            )],
            Self::Kilo => vec![plan(
                &files[0],
                vec![
                    delete(&["auth", KILO_PROVIDER]),
                    delete(&["auth", OLD_PROVIDER]),
                ],
            )],
            Self::Cline => {
                let ours = Doc::load(&files[0])
                    .string(&["actModeApiProvider"])
                    .as_deref()
                    == Some(CLINE_PROVIDER);
                let mut edits = Vec::new();
                if ours {
                    edits.extend([
                        delete(&["openAiBaseUrl"]),
                        delete(&["openAiModelId"]),
                        delete(&["planModeOpenAiModelId"]),
                        replace(&["actModeApiProvider"], CLINE_NATIVE),
                        replace(&["planModeApiProvider"], CLINE_NATIVE),
                    ]);
                }
                vec![
                    plan(&files[0], edits),
                    plan(&files[1], vec![delete(&["openAiApiKey"])]),
                ]
            }
            Self::Pi => vec![plan(
                &files[0],
                vec![delete(&["providers", PROVIDER]), delete(&["providers", OLD_PROVIDER])],
            )],
            Self::Omp => {
                let mut result = write::apply_plans(&[plan(
                    &files[0],
                    vec![delete(&["providers", PROVIDER]), delete(&["providers", OLD_PROVIDER])],
                )])?;
                let text = std::fs::read_to_string(&files[0].path).unwrap_or_default();
                if matches!(text.trim(), "providers:" | "providers: {}" | "{}") {
                    result.changed |= write::remove_file(&files[0])?;
                }
                return Ok(result);
            }
        };
        write::apply_plans(&plans).map_err(Into::into)
    }

    /// What the client's file currently holds (no credentials).
    pub(crate) fn current(self, opts: &Options) -> Option<Value> {
        let files = self.paths(opts).ok()?;
        let target = files.first()?;
        if !target.dir.exists() {
            return None;
        }
        match self {
            Self::Claude => claude_current(&Doc::load(target)),
            Self::Codex => {
                let text = std::fs::read_to_string(&target.path).ok()?;
                let mut result = serde_json::Map::new();
                if let Some(model) = toml::string_at(&text, &["model"]) {
                    result.insert("model".into(), json!(model));
                }
                if let Some(base) = [PROVIDER, OLD_PROVIDER]
                    .iter()
                    .find_map(|name| toml::string_at(&text, &["model_providers", name, "base_url"]))
                {
                    result.insert("baseUrl".into(), json!(base));
                }
                (!result.is_empty()).then_some(Value::Object(result))
            }
            Self::OpenCode => {
                let doc = Doc::load(target);
                let mut result = serde_json::Map::new();
                if let Some(model) = doc.string(&["model"]) {
                    result.insert("model".into(), json!(model));
                }
                if let Some(base) = [PROVIDER, OLD_PROVIDER]
                    .iter()
                    .find_map(|name| doc.string(&["provider", name, "options", "baseURL"]))
                {
                    result.insert("baseUrl".into(), json!(base));
                }
                (!result.is_empty()).then_some(Value::Object(result))
            }
            _ => None,
        }
    }
}

fn yaml_quote(value: &str) -> String {
    let mut out = String::from("\"");
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 || (0x7f..=0x9f).contains(&(c as u32)) => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn pi_limits(opts: &Options) -> (i64, i64) {
    let mut window = PI_CONTEXT;
    let mut max_tokens = PI_MAX_TOKENS;
    if let Some(limits) = opts.model_limits.get(&opts.model) {
        if limits.context_window > 0 {
            window = limits.context_window;
        }
        if limits.max_output > 0 {
            max_tokens = limits.max_output;
        }
    }
    (window, max_tokens)
}

// ---------------------------------------------------------------------- codex

/// Innermost keys first, so the table is empty when it goes.
fn codex_drop_provider(name: &str) -> Vec<Edit> {
    vec![
        delete(&["model_providers", name, "http_headers", "Authorization"]),
        delete(&["model_providers", name, "wire_api"]),
        delete(&["model_providers", name, "base_url"]),
        delete(&["model_providers", name, "name"]),
        delete(&["model_providers", name]),
    ]
}

fn codex_apply_edits(opts: &Options) -> Vec<Edit> {
    let provider = ["model_providers", PROVIDER];
    let mut edits = codex_drop_provider(OLD_PROVIDER);
    edits.extend([
        set(&[provider[0], provider[1], "name"], "Busbar"),
        set(
            &[provider[0], provider[1], "base_url"],
            &with_v1(&opts.base_url),
        ),
        set(&[provider[0], provider[1], "wire_api"], "responses"),
        set(
            &[provider[0], provider[1], "http_headers", "Authorization"],
            &format!("Bearer {}", opts.api_key),
        ),
        set(&["model_provider"], PROVIDER),
    ]);
    if !opts.model.is_empty() {
        edits.push(set(&["model"], &opts.model));
    }
    edits.push(delete(&["agents", "subagent"]));
    if let Some(limits) = opts.model_limits.get(&opts.model)
        && limits.context_window > 0
    {
        let window = limits.context_window;
        edits.push(set_literal(&["model_context_window"], &window.to_string()));
        edits.push(set_literal(
            &["model_auto_compact_token_limit"],
            &(window - window / 10).to_string(),
        ));
        if limits.max_output > 0 {
            edits.push(set_literal(
                &["model_max_output_tokens"],
                &limits.max_output.to_string(),
            ));
        }
    }
    edits
}

// --------------------------------------------------------------------- claude

fn claude_points_at_us(doc: &Doc, base_url: &str) -> bool {
    doc.string(&["env", "ANTHROPIC_BASE_URL"])
        .is_some_and(|url| is_claude_gateway_url(&url, base_url))
}

fn is_claude_gateway_url(raw: &str, base_url: &str) -> bool {
    let url = raw.trim().trim_end_matches('/');
    if url.is_empty() || url.contains("api.anthropic.com") {
        return false;
    }
    if !base_url.is_empty() {
        let target = base_url.trim().trim_end_matches('/');
        let target_v1 = with_v1(base_url);
        let norm = |value: &str| value.replacen("127.0.0.1", "localhost", 1);
        let url = norm(url);
        return url == norm(target) || url == norm(&target_v1);
    }
    url.contains("20130") || url.contains("20128") || url.contains("busbar") || url.contains("9router")
}

fn claude_tier_value(opts: &Options, tier: &str) -> Option<String> {
    [&opts.tiers, &opts.server_tiers]
        .into_iter()
        .find_map(|source| {
            source
                .get(tier)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        })
}

fn claude_auto_compact_window(opts: &Options) -> i64 {
    let windows = std::iter::once(&opts.model)
        .chain(opts.tiers.values())
        .filter_map(|model| opts.model_limits.get(model))
        .map(|limits| limits.context_window)
        .filter(|window| *window > 0);
    match windows.min() {
        None => 0,
        Some(best) => best.clamp(100_000, 1_000_000),
    }
}

/// Splits the custom-headers env into the compact-model value and the other lines.
fn claude_split_headers(raw: &str) -> (String, String) {
    let mut model = String::new();
    let mut kept = Vec::new();
    let normalized = raw.replace("\r\n", "\n");
    for line in normalized.split('\n') {
        match line.split_once(':') {
            Some((name, value))
                if name.trim().eq_ignore_ascii_case(COMPACT_HEADER) || name.trim().eq_ignore_ascii_case(OLD_COMPACT_HEADER) =>
            {
                model = value.trim().to_owned();
            }
            _ => {
                if !line.trim().is_empty() {
                    kept.push(line);
                }
            }
        }
    }
    (model, kept.join("\n"))
}

fn claude_apply_edits(target: &TargetFile, opts: &Options) -> Vec<Edit> {
    let doc = Doc::load(target);
    let mut edits = vec![set(
        &["env", "ANTHROPIC_BASE_URL"],
        &with_v1(&opts.base_url),
    )];
    if doc
        .string(&["env", "ANTHROPIC_AUTH_TOKEN"])
        .unwrap_or_default()
        .is_empty()
        && !opts.api_key.trim().is_empty()
    {
        edits.push(set(&["env", "ANTHROPIC_AUTH_TOKEN"], opts.api_key.trim()));
    }
    for (tier, env_key) in CLAUDE_TIERS {
        let value = match claude_tier_value(opts, tier) {
            Some(value) => value,
            None if tier == "sonnet" && !doc.is_object_member("env", env_key) => {
                CLAUDE_DEFAULT_SONNET.to_owned()
            }
            None => continue,
        };
        edits.push(set(&["env", env_key], &value));
    }
    edits.push(set_literal(&["hasCompletedOnboarding"], "true"));
    let window = opts.auto_compact_window.trim();
    if window.is_empty() {
        edits.push(delete(&["autoCompactWindow"]));
        edits.push(delete(&["env", "CLAUDE_CODE_AUTO_COMPACT_WINDOW"]));
    } else {
        edits.push(set_literal(&["autoCompactWindow"], window));
    }
    let model = opts.model.trim();
    if !model.is_empty() {
        edits.push(set(&["model"], model));
    } else if claude_points_at_us(&doc, &opts.base_url) {
        edits.push(delete(&["model"]));
    }
    let compact = claude_auto_compact_window(opts);
    if compact > 0 {
        edits.push(set(
            &["env", "CLAUDE_CODE_AUTO_COMPACT_WINDOW"],
            &compact.to_string(),
        ));
    }
    if let Some(compact_model) = &opts.compact_model {
        let compact_model = compact_model.trim();
        if compact_model.is_empty() {
            edits.extend(claude_compact_clear_edits(&doc));
        } else {
            edits.extend(claude_compact_apply_edits(&doc, compact_model));
        }
    }
    edits
}

impl Doc {
    fn is_object_member(&self, object: &str, key: &str) -> bool {
        self.is_object(&[object]) && self.has(&[object, key])
    }
}

struct CompactState {
    custom_headers: String,
    hints: Option<String>,
    precompute: Option<bool>,
    compact_set: bool,
    restore: Option<(Option<String>, Option<bool>)>,
}

fn claude_compact_state(doc: &Doc) -> CompactState {
    let precompute = |path: &[&str]| match doc.raw(path) {
        Some("true") => Some(true),
        Some("false") => Some(false),
        _ => None,
    };
    let custom_headers = doc.string(&["env", CUSTOM_HEADERS_ENV]).unwrap_or_default();
    let restore = [COMPACT_RESTORE_KEY, OLD_COMPACT_RESTORE_KEY].into_iter().find(|key| doc.is_object(&[key])).map(|key| {
        (
            doc.string(&[key, "hints"]),
            precompute(&[key, "precompute"]),
        )
    });
    CompactState {
        compact_set: !claude_split_headers(&custom_headers).0.is_empty(),
        custom_headers,
        hints: doc.string(&["env", GATEWAY_HINTS_ENV]),
        precompute: precompute(&[PRECOMPUTE_KEY]),
        restore,
    }
}

fn claude_compact_apply_edits(doc: &Doc, model: &str) -> Vec<Edit> {
    let state = claude_compact_state(doc);
    let (_, other) = claude_split_headers(&state.custom_headers);
    let line = format!("{COMPACT_HEADER}: {model}");
    let headers = if other.is_empty() {
        line
    } else {
        format!("{other}\n{line}")
    };
    let mut edits = vec![
        set(&["env", CUSTOM_HEADERS_ENV], &headers),
        set(&["env", GATEWAY_HINTS_ENV], "1"),
        set_literal(&[PRECOMPUTE_KEY], "false"),
    ];
    // Saved under the old name: keep what it holds under the new one.
    if state.restore.is_some() && !doc.is_object(&[COMPACT_RESTORE_KEY]) {
        edits.push(delete(&[OLD_COMPACT_RESTORE_KEY]));
    }
    if state.restore.is_none() || !doc.is_object(&[COMPACT_RESTORE_KEY]) {
        let (hints, precompute) = match state.restore {
            Some(saved) => saved,
            None => (state.hints, state.precompute),
        };
        let mut parts = Vec::new();
        if let Some(hints) = &hints {
            parts.push(format!("\"hints\":{}", quote(hints)));
        }
        if let Some(precompute) = precompute {
            parts.push(format!("\"precompute\":{precompute}"));
        }
        if !parts.is_empty() {
            edits.push(set_literal(
                &[COMPACT_RESTORE_KEY],
                &format!("{{{}}}", parts.join(",")),
            ));
        }
    }
    edits
}

fn claude_compact_clear_edits(doc: &Doc) -> Vec<Edit> {
    let state = claude_compact_state(doc);
    if !state.compact_set && state.restore.is_none() {
        return Vec::new();
    }
    let (_, other) = claude_split_headers(&state.custom_headers);
    let mut edits = vec![if other.is_empty() {
        delete(&["env", CUSTOM_HEADERS_ENV])
    } else {
        replace(&["env", CUSTOM_HEADERS_ENV], &other)
    }];
    let Some((restore_hints, restore_precompute)) = &state.restore else {
        return edits;
    };
    if state.hints.as_deref() == Some("1") {
        edits.push(match restore_hints {
            Some(hints) => replace(&["env", GATEWAY_HINTS_ENV], hints),
            None => delete(&["env", GATEWAY_HINTS_ENV]),
        });
    }
    if state.precompute == Some(false) {
        edits.push(match restore_precompute {
            Some(flag) => Edit {
                create: false,
                ..set_literal(&[PRECOMPUTE_KEY], &flag.to_string())
            },
            None => delete(&[PRECOMPUTE_KEY]),
        });
    }
    edits.push(delete(&[COMPACT_RESTORE_KEY]));
    edits.push(delete(&[OLD_COMPACT_RESTORE_KEY]));
    edits
}

fn claude_current(doc: &Doc) -> Option<Value> {
    doc.root.as_ref()?;
    let mut result = serde_json::Map::new();
    let mut tiers = serde_json::Map::new();
    if let Some(base) = doc.string(&["env", "ANTHROPIC_BASE_URL"]) {
        result.insert("baseUrl".into(), json!(base));
    }
    if doc
        .string(&["env", "ANTHROPIC_AUTH_TOKEN"])
        .is_some_and(|token| !token.is_empty())
    {
        result.insert("hasApiKey".into(), json!(true));
    }
    for (tier, env_key) in CLAUDE_TIERS {
        if let Some(value) = doc.string(&["env", env_key]) {
            tiers.insert(tier.into(), json!(value));
        }
    }
    if let Some(headers) = doc.string(&["env", CUSTOM_HEADERS_ENV]) {
        let (model, _) = claude_split_headers(&headers);
        if !model.is_empty() {
            result.insert("compactModel".into(), json!(model));
        }
    }
    if !tiers.is_empty() {
        result.insert("tiers".into(), Value::Object(tiers));
    }
    if let Some(model) = doc.string(&["model"]) {
        result.insert("model".into(), json!(model));
    }
    if let Some(raw) = doc.raw(&["autoCompactWindow"]) {
        let raw = raw.trim();
        result.insert(
            "autoCompactWindow".into(),
            raw.parse::<i64>().map_or_else(|_| json!(raw), |n| json!(n)),
        );
    }
    Some(Value::Object(result))
}

// ------------------------------------------------------------------- opencode

fn opencode_apply_edits(target: &TargetFile, opts: &Options) -> Vec<Edit> {
    let model = opts
        .model
        .strip_prefix(OPENCODE_PREFIX)
        .or_else(|| opts.model.strip_prefix(OLD_OPENCODE_PREFIX))
        .unwrap_or(&opts.model);
    let mut entry = format!("{{\"name\": {}", quote(model));
    if let Some(variants) = opencode_effort_variants(target, opts, model) {
        entry.push_str(&format!(", \"variants\": {variants}"));
    }
    if let Some(limits) = opts.model_limits.get(&opts.model)
        && limits.context_window > 0
    {
        entry.push_str(&format!(
            ", \"limit\": {{\"context\": {}",
            limits.context_window
        ));
        if limits.max_output > 0 {
            entry.push_str(&format!(", \"output\": {}", limits.max_output));
        }
        entry.push('}');
    }
    entry.push('}');
    let provider = format!(
        "{{\"npm\": \"@ai-sdk/openai-compatible\", \"options\": {{\"baseURL\": {}, \"apiKey\": {}}}, \"models\": {{{}: {entry}}}}}",
        quote(&with_v1(&opts.base_url)),
        quote(&opts.api_key),
        quote(model)
    );
    let mut edits = vec![
        delete(&["provider", OLD_PROVIDER]),
        set_literal(&["provider", PROVIDER], &provider),
    ];
    if !opts.model.is_empty() {
        let prefixed = format!("{OPENCODE_PREFIX}{model}");
        edits.push(set(&["model"], &prefixed));
        edits.push(set(&["agent", "explorer", "model"], &prefixed));
        edits.push(set(
            &["agent", "explorer", "description"],
            "Explore the codebase",
        ));
        edits.push(set(&["agent", "explorer", "mode"], "subagent"));
    }
    edits
}

fn opencode_effort_variants(target: &TargetFile, opts: &Options, model: &str) -> Option<String> {
    if opts.model.is_empty() {
        return None;
    }
    let doc = Doc::load(target);
    if [PROVIDER, OLD_PROVIDER].iter().any(|name| doc.has(&["provider", name, "models", model, "variants"])) {
        return None;
    }
    let (alias, model_id) = model.split_once('/')?;
    if alias.is_empty() || model_id.is_empty() {
        return None;
    }
    let levels = busbar_providers::caps::get_thinking_levels(alias, model_id);
    if levels.is_empty() {
        return None;
    }
    let body: Vec<String> = levels
        .iter()
        .map(|level| {
            format!(
                "{}: {{\"reasoningEffort\": {}}}",
                quote(level),
                quote(level)
            )
        })
        .collect();
    Some(format!("{{{}}}", body.join(",")))
}

// ---------------------------------------------------------------------- droid

fn droid_entries(target: &TargetFile) -> Vec<Value> {
    let text = std::fs::read_to_string(&target.path).unwrap_or_default();
    let Ok(root) = jsonc::parse(&text) else {
        return Vec::new();
    };
    let Some(node) = jsonc::find(&root, &["customModels"]) else {
        return Vec::new();
    };
    if node.kind != jsonc::Kind::Array {
        return Vec::new();
    }
    serde_json::from_str(&text[node.start..node.end]).unwrap_or_default()
}

fn droid_is_ours(entry: &Value) -> bool {
    entry
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|id| id.starts_with(DROID_MARKER) || id.starts_with(OLD_DROID_MARKER))
}

fn droid_without_ours(entries: &[Value]) -> Vec<Value> {
    entries
        .iter()
        .filter(|entry| !droid_is_ours(entry))
        .cloned()
        .collect()
}

fn droid_entry(opts: &Options) -> Value {
    json!({
        "id": DROID_MARKER,
        "model": opts.model,
        "index": 0,
        "baseUrl": with_v1(&opts.base_url),
        "apiKey": opts.api_key,
        "displayName": "Busbar",
        "maxOutputTokens": DROID_MAX_OUTPUT,
        "noImageSupport": false,
        "provider": "openai",
    })
}

/// Our entry first, then the user's own, each carrying its position as `index`.
fn droid_renumber(first: Option<Value>, rest: &[Value]) -> String {
    let parts: Vec<String> = first
        .into_iter()
        .chain(rest.iter().cloned())
        .enumerate()
        .map(|(index, mut entry)| {
            if let Some(object) = entry.as_object_mut() {
                object.insert("index".into(), json!(index));
            }
            entry.to_string()
        })
        .collect();
    format!("[{}]", parts.join(", "))
}
