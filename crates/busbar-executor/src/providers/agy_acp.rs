use std::{collections::HashMap, sync::LazyLock, time::Duration};

use async_trait::async_trait;
use busbar_core::{Error, Result};
use serde_json::{Value, json};

use crate::{ExecRequest, ExecResponse, Executor, acp};

pub struct AgyAcpExecutor;

#[async_trait]
impl Executor for AgyAcpExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let chat: acp::ChatRequest = serde_json::from_value(req.body.clone()).map_err(|error| {
            Error::bad_request(format!("agy-acp: invalid request body: {error}"))
        })?;
        let model = if chat.model.is_empty() {
            req.model.clone()
        } else {
            chat.model.clone()
        };
        if !is_model(&model) {
            return Err(Error::bad_request(format!(
                "agy-acp model is not in the agy catalogue: {model}"
            )));
        }
        let binary = req
            .conn_data
            .get("agyPath")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| std::env::var("AGY_PATH").ok())
            .unwrap_or_else(|| "agy".to_owned());
        let account = req
            .conn_data
            .get("accountRoot")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                std::env::temp_dir()
                    .join("busbar-agy-acp")
                    .join(sanitize_id(&req.connection_id))
                    .to_string_lossy()
                    .into_owned()
            });
        let permission = req
            .conn_data
            .get("permissionMode")
            .and_then(Value::as_str)
            .unwrap_or("accept-edits");
        let mut env = vec![
            ("HOME".into(), account.clone()),
            ("USERPROFILE".into(), account.clone()),
            ("XDG_CONFIG_HOME".into(), format!("{account}/.config")),
            ("XDG_CACHE_HOME".into(), format!("{account}/.cache")),
            ("XDG_STATE_HOME".into(), format!("{account}/.local/state")),
            ("SSH_CONNECTION".into(), "127.0.0.1 0 127.0.0.1 22".into()),
            ("BROWSER".into(), std::env::temp_dir().join("false").to_string_lossy().into_owned()),
            ("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "true".into()),
        ];
        if matches!(
            permission.to_ascii_lowercase().as_str(),
            "accept-edits" | "auto" | "bypass"
        ) {
            env.push(("AGY_DANGEROUSLY_SKIP_PERMISSIONS".into(), "true".into()));
        }
        env.extend(acp::proxy_env(req.proxy_url.as_deref()).await?);
        let prompt = acp::build_prompt(&chat, acp::AGY_PREAMBLE);
        let credentials = acp::Credentials {
            access_token: req.credential.clone(),
            refresh_token: req
                .conn_data
                .get("refreshToken")
                .and_then(Value::as_str)
                .unwrap_or(&req.credential)
                .to_owned(),
            expires_at: None,
        };
        let permit = MANAGER
            .acquire("agy-acp")
            .await
            .map_err(|error| Error::Upstream {
                status: 503,
                body: json!({"error":{"message":format!("agy-acp: {error}")}}).to_string(),
            })?;
        let mut turn = acp::start_turn_with_credentials(
            &binary,
            &[
                "acp".to_owned(),
                "--gemini-dir".to_owned(),
                format!("{account}/.gemini"),
                "--app-data-dir".to_owned(),
                "antigravity-cli".to_owned(),
            ],
            &mut env,
            json!({"mcpServers":[],"model":model}),
            Some(("session/set_model", json!({"modelId":model}))),
            prompt,
            acp::tools_from_openai(&chat.tools),
            seeded_tool_results(&chat.messages),
            Duration::from_secs(120),
            &account,
            &credentials,
        )
        .await
        .map_err(acp_error)?;
        turn.hold(permit);
        super::acp_turn::deliver(
            turn,
            &req,
            super::acp_turn::Lane {
                id_prefix: "agyacp",
                model,
            },
            acp_error,
        )
        .await
    }
}

/// Go `agy.DefaultManager()`: a bounded pool of agent workers.
static MANAGER: LazyLock<acp::Manager> = LazyLock::new(acp::Manager::new);

pub(crate) fn is_model(model: &str) -> bool {
    let m = model.trim();
    [
        "gemini-4-carbon-high",
        "gemini-4-carbon-medium",
        "gemini-4-carbon-low",
        "gemini-4-carbon",
        "gemini-4-argon-high",
        "gemini-4-argon-medium",
        "gemini-4-argon-low",
        "gemini-4-argon",
        "gemini-4-hydrogen-xhigh",
        "gemini-4-hydrogen-high",
        "gemini-4-hydrogen-medium",
        "gemini-4-hydrogen-low",
        "gemini-4-hydrogen",
        "gemini-4-neon-xhigh",
        "gemini-4-neon-high",
        "gemini-4-neon-medium",
        "gemini-4-neon-low",
        "gemini-4-neon",
        "gemini-3.8-flash-high",
        "gemini-3.8-flash-medium",
        "gemini-3.8-flash-low",
        "gemini-3.8-flash",
        "gemini-3.7-flash-high",
        "gemini-3.7-flash-medium",
        "gemini-3.7-flash-low",
        "gemini-3.1-pro-high",
        "gemini-pro-agent",
        "gemini-3.1-pro-low",
        "claude-sonnet-5-5-high",
        "claude-sonnet-5-5-medium",
        "claude-sonnet-5-5-low",
        "claude-sonnet-5-5",
        "claude-opus-5-5-high",
        "claude-opus-5-5-medium",
        "claude-opus-5-5-low",
        "claude-opus-5-5",
        "claude-sonnet-5-5-max",
        "claude-opus-5-5-max",
        "claude-sonnet-4-6",
        "claude-opus-4-6-thinking",
        "gpt-oss-120b-medium",
        "gpt-oss-120b",
        "claude-sonnet",
        "claude-opus",
    ]
    .contains(&m)
}
fn sanitize_id(value: &str) -> String {
    let clean: String = value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "default".to_owned()
    } else {
        clean
    }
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
pub(crate) fn acp_error(message: String) -> Error {
    let lower = message.to_ascii_lowercase();
    if lower.contains("authentication")
        || lower.contains("unauthorized")
        || lower.contains("401")
        || lower.contains("sign-in")
        || lower.contains("sign in")
    {
        Error::Unauthorized(format!("agy-acp: {message}"))
    } else if lower.contains("quota") || lower.contains("429") || lower.contains("rate_limit") {
        Error::RateLimited(format!("agy-acp: {message}"))
    } else if lower.contains("policy")
        || lower.contains("403")
        || lower.contains("terms of service")
        || lower.contains("license")
        || lower.contains("refusal")
    {
        Error::Forbidden(format!("agy-acp: {message}"))
    } else {
        Error::Upstream {
            status: 502,
            body: format!("agy-acp: {message}"),
        }
    }
}
