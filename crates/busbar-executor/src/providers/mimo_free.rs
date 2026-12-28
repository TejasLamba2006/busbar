//! Go `mimofree.go`: the MiMo free tier needs a bootstrap JWT, a system-message marker and a
//! `reasoning_effort` its backend accepts.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::StreamExt as _;
use busbar_core::{Error, Result};
use serde_json::{Value, json};
use busbar_translator::thinking::clamp_disable_to_minimal;
use sha2::{Digest, Sha256};

use crate::{ExecRequest, ExecResponse, Executor, OpenAiExecutor};

/// The free endpoint answers 403 "Illegal access" unless a system message carries this signature.
const SYSTEM_MARKER: &str = "You are MiMoCode, an interactive CLI tool that helps users with software engineering tasks.";
const PROVIDER_ID: &str = "mimo-free";
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const MAX_BOOTSTRAP_BYTES: usize = 1 << 20;
const JWT_LIFETIME: Duration = Duration::from_secs(50 * 60);
const JWT_REFRESH_MARGIN: Duration = Duration::from_secs(5 * 60);
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(15);

/// (bootstrap url, jwt, expiry): one process-wide token, like Go's `mimoJWT`.
static JWT: tokio::sync::Mutex<Option<(String, String, Instant)>> =
    tokio::sync::Mutex::const_new(None);
static SESSION: LazyLock<String> = LazyLock::new(|| {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let random = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()];
    let id: String = random
        .iter()
        .flat_map(|uuid| uuid.as_bytes().iter())
        .take(24)
        .map(|byte| char::from(CHARS[usize::from(*byte) % CHARS.len()]))
        .collect();
    format!("ses_{id}")
});

/// Stable per-process session ID sent with MiMo free-tier chat requests.
pub fn session_id() -> &'static str {
    &SESSION
}

pub struct MimoFreeExecutor;

#[async_trait]
impl Executor for MimoFreeExecutor {
    async fn execute(&self, mut req: ExecRequest) -> Result<ExecResponse> {
        clamp_free_reasoning(&mut req.body, &req.model);
        prepare_body(&mut req.body, &req.model);
        req.upstream.headers.retain(|(name, _)| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "x-mimo-source" | "x-session-affinity" | "user-agent"
            )
        });
        req.upstream.headers.extend([
            ("X-Mimo-Source".into(), "mimocode-cli-free".into()),
            ("x-session-affinity".into(), session_id().to_owned()),
            ("User-Agent".into(), USER_AGENT.into()),
        ]);
        req.credential = bootstrap_jwt(&req, false).await?;
        let response = OpenAiExecutor.execute(req.clone()).await?;
        // An auth failure re-bootstraps and retries once.
        if !matches!(response.status, 401 | 403) {
            return Ok(response);
        }
        req.credential = bootstrap_jwt(&req, true).await?;
        OpenAiExecutor.execute(req).await
    }
}

pub fn fingerprint() -> String {
    let host = std::fs::read_to_string("/etc/hostname").unwrap_or_default();
    let user = std::env::var("USER")
        .ok()
        .filter(|user| !user.is_empty())
        .unwrap_or_else(|| "unknown".into());
    hex::encode(Sha256::digest(
        format!("{}|{PROVIDER_ID}|{user}", host.trim()).as_bytes(),
    ))
}

/// `…/free-ai/openai/chat` is served next to `…/free-ai/bootstrap`.
fn bootstrap_url(chat_url: &str) -> String {
    format!("{}/bootstrap", chat_url.trim_end_matches("/openai/chat"))
}

async fn bootstrap_jwt(req: &ExecRequest, force: bool) -> Result<String> {
    let url = bootstrap_url(&req.upstream.url);
    let mut cached = JWT.lock().await;
    if force {
        *cached = None;
    }
    if let Some((cached_url, jwt, expires)) = cached.as_ref()
        && *cached_url == url
        && expires.saturating_duration_since(Instant::now()) > JWT_REFRESH_MARGIN
    {
        return Ok(jwt.clone());
    }
    let transport = |error: &dyn std::fmt::Display| Error::Transport(format!("mimo bootstrap: {error}"));
    let client = crate::pool::shared_http_pool()
        .egress_client(req.proxy_url.as_deref(), "rustls", &url, &req.conn_data)
        .await?;
    let response = client
        .post(&url)
        .timeout(BOOTSTRAP_TIMEOUT)
        .json(&json!({"client": fingerprint()}))
        .send()
        .await
        .map_err(|error| transport(&error))?;
    if response.status().as_u16() != 200 {
        return Err(transport(&format!("status: {}", response.status().as_u16())));
    }
    // Go `io.LimitReader(resp.Body, maxMimoBootstrapBytes)`: the document is read no further than the cap.
    let mut stream = response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.map_err(|error| transport(&error))?);
        if bytes.len() >= MAX_BOOTSTRAP_BYTES {
            bytes.truncate(MAX_BOOTSTRAP_BYTES);
            break;
        }
    }
    let jwt = serde_json::from_slice::<Value>(&bytes)
        .map_err(|error| transport(&error))?
        .get("jwt")
        .and_then(Value::as_str)
        .filter(|jwt| !jwt.is_empty())
        .ok_or_else(|| transport(&"returned empty JWT"))?
        .to_owned();
    *cached = Some((url, jwt.clone(), Instant::now() + JWT_LIFETIME));
    Ok(jwt)
}

/// Go `clampMimoFreeReasoning`: a model whose reasoning cannot be switched off gets "minimal" for
/// an explicit disable, instead of the provider's 400.
pub fn clamp_free_reasoning(body: &mut Value, model: &str) {
    clamp_disable_to_minimal(
        body,
        busbar_providers::caps::get_capabilities_for_model(PROVIDER_ID, model).can_disable_thinking(),
    );
}

/// Go `injectMimoMarker`: clamps the reasoning effort and makes sure a system message carries the
/// marker. A body with no `messages` array goes through untouched.
pub fn prepare_body(body: &mut Value, model: &str) {
    if !body.get("messages").is_some_and(Value::is_array) {
        return;
    }
    clamp_effort(body, model);
    let Some(Value::Array(messages)) = body.get_mut("messages") else {
        return;
    };
    let marked = messages.iter().any(|message| {
        message.get("role").and_then(Value::as_str) == Some("system")
            && message
                .get("content")
                .and_then(Value::as_str)
                .is_some_and(|content| content.contains(SYSTEM_MARKER))
    });
    if !marked {
        messages.insert(0, json!({"role": "system", "content": SYSTEM_MARKER}));
    }
}

/// Go `clampMimoEffort`: "max" becomes "high" for models whose declared levels lack it.
fn clamp_effort(body: &mut Value, model: &str) {
    if model.is_empty() {
        return;
    }
    let effort = if body
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .is_some_and(|effort| !effort.is_empty())
    {
        body.get_mut("reasoning_effort")
    } else {
        body.get_mut("reasoning").and_then(|reasoning| reasoning.get_mut("effort"))
    };
    if let Some(effort) = effort
        && let Some(level) = effort.as_str().filter(|level| !level.is_empty())
    {
        *effort = Value::String(busbar_providers::caps::clamp_deepseek_effort(PROVIDER_ID, model, level));
    }
}

#[cfg(test)]
#[path = "mimo_free_go_test.rs"]
mod go_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_is_prepended_once() {
        let mut body = json!({"messages": [{"role": "user", "content": "hi"}]});
        prepare_body(&mut body, "mimo-v2.5");
        prepare_body(&mut body, "mimo-v2.5");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["content"], SYSTEM_MARKER);
    }

    #[test]
    fn body_without_messages_is_untouched() {
        let mut body = json!({"reasoning_effort": "max"});
        prepare_body(&mut body, "mimo-v2.5");
        assert_eq!(body, json!({"reasoning_effort": "max"}));
    }

    #[test]
    fn effort_follows_declared_levels() {
        // An undeclared model has no "max" level: both spellings of the field downgrade.
        let mut flat = json!({"messages": [], "reasoning_effort": "max"});
        prepare_body(&mut flat, "no-such-model");
        assert_eq!(flat["reasoning_effort"], "high");
        let mut nested = json!({"messages": [], "reasoning": {"effort": "xhigh"}});
        prepare_body(&mut nested, "no-such-model");
        assert_eq!(nested["reasoning"]["effort"], "high");
    }

    #[test]
    fn bootstrap_sits_next_to_the_chat_endpoint() {
        assert_eq!(
            bootstrap_url("https://api.xiaomimimimo.com/api/free-ai/openai/chat"),
            "https://api.xiaomimimimo.com/api/free-ai/bootstrap"
        );
    }
}
