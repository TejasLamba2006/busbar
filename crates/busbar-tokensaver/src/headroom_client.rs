use std::{
    sync::{Arc, LazyLock},
    time::Duration,
};

use reqwest::{Client, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::{
    RTKConfig,
    headroom::{
        BuiltinCompressResult, HeadroomDiagnostics, HeadroomSizes, HeadroomStats,
        compress_messages, format_phantom_warning, is_phantom_savings,
    },
    headroom_guard::unsafe_for_compression,
    headroom_memory::{HeadroomMemory, MemoryStore},
    headroom_native::{apply_projected, project_responses},
    headroom_process::normalize_engine,
    headroom_validate::validate_messages_preserved,
};

pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3);
pub const ENGINE_BUILTIN: &str = "builtin";
pub const ENGINE_EXTERNAL: &str = "external";

static BUILTIN_MEMORY: LazyLock<Arc<MemoryStore>> =
    LazyLock::new(|| Arc::new(MemoryStore::default()));

#[derive(Clone)]
pub struct HeadroomClient {
    base_url: String,
    api_key: String,
    http: Client,
    config: RTKConfig,
    engine: &'static str,
    memory: Arc<MemoryStore>,
    compress_user_messages: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompressionOutcome {
    pub body: Vec<u8>,
    pub compressed: bool,
}

#[derive(Deserialize)]
struct ExternalResponse {
    messages: Option<Vec<Value>>,
    /// Go `callCompress`: only a reported count that is zero or less refuses; absent is fine.
    tokens_saved: Option<Value>,
    #[serde(default)]
    compression_skipped: bool,
    #[serde(default)]
    ccr_hashes: Vec<String>,
}

impl HeadroomClient {
    pub fn new(base_url: &str, api_key: &str, engine: &str, config: RTKConfig) -> Self {
        Self::with_memory(
            base_url,
            api_key,
            engine,
            config,
            Client::new(),
            BUILTIN_MEMORY.clone(),
        )
    }

    /// Go `NewClientWithEngine` with a caller-supplied HTTP client (the SSRF-guarded pool).
    pub fn with_http(
        base_url: &str,
        api_key: &str,
        engine: &str,
        config: RTKConfig,
        http: Client,
    ) -> Self {
        Self::with_memory(base_url, api_key, engine, config, http, BUILTIN_MEMORY.clone())
    }

    pub fn with_memory(
        base_url: &str,
        api_key: &str,
        engine: &str,
        config: RTKConfig,
        http: Client,
        memory: Arc<MemoryStore>,
    ) -> Self {
        let base_url = base_url.trim().trim_end_matches('/').to_owned();
        let engine = normalize_engine(engine);
        let use_builtin = engine != ENGINE_EXTERNAL || base_url.is_empty();
        Self {
            base_url,
            api_key: api_key.trim().to_owned(),
            http,
            config,
            engine: if use_builtin {
                ENGINE_BUILTIN
            } else {
                ENGINE_EXTERNAL
            },
            memory,
            compress_user_messages: false,
        }
    }

    /// Lets the external proxy compress user messages too (Busbar `headroomCompressUserMessages`).
    pub fn compress_user_messages(mut self, on: bool) -> Self {
        self.compress_user_messages = on;
        self
    }

    pub fn engine(&self) -> &'static str {
        self.engine
    }

    pub async fn compress(
        &self,
        body: &[u8],
        model: &str,
        timeout: Duration,
        session_id: &str,
        cancel: &CancellationToken,
    ) -> Result<CompressionOutcome, String> {
        if cancel.is_cancelled() {
            return Err("request cancelled".into());
        }
        let original = || CompressionOutcome {
            body: body.to_vec(),
            compressed: false,
        };
        let Ok(mut request) = serde_json::from_slice::<Value>(body) else {
            return Ok(original());
        };
        let Some(messages) = request
            .get("messages")
            .and_then(Value::as_array)
            .cloned()
            .filter(|m| !m.is_empty())
        else {
            return Ok(self
                .compress_native(&mut request, body, model, timeout, session_id, cancel)
                .await?
                .unwrap_or_else(original));
        };
        if unsafe_for_compression(&request) {
            return Ok(original());
        }
        let model = if model.is_empty() {
            request
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
        } else {
            model
        };
        let candidate = if self.engine == ENGINE_BUILTIN {
            self.compress_builtin(session_id, &messages)
        } else {
            self.compress_external(&messages, model, timeout, session_id, cancel)
                .await?
        };
        let Some(candidate) = candidate else {
            return Ok(original());
        };
        if !validate_messages_preserved(&messages, &candidate.messages) {
            return Ok(original());
        }
        let original_message_bytes = serde_json::to_vec(&messages).map_or(0, |bytes| bytes.len());
        request["messages"] = Value::Array(candidate.messages);
        let compressed_message_bytes = serde_json::to_vec(&request["messages"])
            .map_or(0, |bytes| bytes.len());
        let Ok(out) = serde_json::to_vec(&request) else {
            return Ok(original());
        };
        let diagnostics = HeadroomDiagnostics {
            sizes: HeadroomSizes {
                original_messages_bytes: original_message_bytes,
                compressed_messages_bytes: compressed_message_bytes,
                original_body_bytes: body.len(),
                compressed_body_bytes: out.len(),
            },
        };
        // Go `compressBuiltin` keeps any smaller body; only the external proxy's own report of
        // savings has to be checked against the bytes (`Compress`).
        if self.engine == ENGINE_BUILTIN {
            if out.len() >= body.len() {
                return Ok(original());
            }
        } else {
            if is_phantom_savings(
                Some(&HeadroomStats {
                    tokens_saved: candidate.tokens_saved as i64,
                }),
                Some(&diagnostics),
                crate::headroom::DEFAULT_MIN_SHRINK_RATIO,
            ) {
                tracing::warn!("{}", format_phantom_warning(Some(&diagnostics)));
            }
            if out.len().saturating_mul(100) >= body.len().saturating_mul(95) {
                return Ok(original());
            }
        }
        Ok(CompressionOutcome {
            body: out,
            compressed: true,
        })
    }

    fn compress_builtin(&self, session: &str, messages: &[Value]) -> Option<BuiltinCompressResult> {
        if session.is_empty() {
            return compress_messages(messages, &self.config);
        }
        if let Some(entry) = self.memory.lookup(session, messages)
            && entry.length <= messages.len()
        {
            let suffix = &messages[entry.length..];
            let result = compress_messages(suffix, &self.config)?;
            let mut compressed = entry.compressed_messages;
            compressed.extend(result.messages);
            return Some(BuiltinCompressResult {
                messages: compressed,
                tokens_saved: entry.tokens_saved.max(0) as usize + result.tokens_saved,
                compressed: true,
            });
        }
        let result = compress_messages(messages, &self.config)?;
        self.memory.store(
            session,
            messages,
            &result.messages,
            result.tokens_saved as i64,
        );
        Some(result)
    }

    async fn compress_external(
        &self,
        messages: &[Value],
        model: &str,
        timeout: Duration,
        session: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<BuiltinCompressResult>, String> {
        let mut config = json!({"mode":"lossy_inline"});
        if self.compress_user_messages {
            config["compress_user_messages"] = json!(true);
        }
        let mut request = self
            .http
            .post(format!("{}/v1/compress", self.base_url))
            .timeout(if timeout.is_zero() {
                DEFAULT_TIMEOUT
            } else {
                timeout
            })
            .json(&json!({"messages":messages,"model":model,"config":config}));
        if !self.api_key.is_empty() {
            request = request.bearer_auth(&self.api_key);
        }
        if !session.is_empty() {
            request = request.header("x-headroom-session-id", session);
        }
        let future = request.send();
        tokio::select! {
            _ = cancel.cancelled() => Err("request cancelled".into()),
            result = future => {
                let Ok(response) = result else { return Ok(None) };
                if response.status() != StatusCode::OK { return Ok(None); }
                let Ok(bytes) = response.bytes().await else { return Ok(None) };
                if bytes.windows(6).any(|w| w == b"<<ccr:") { return Ok(None); }
                let Ok(parsed) = serde_json::from_slice::<ExternalResponse>(&bytes) else { return Ok(None) };
                let saved = parsed.tokens_saved.as_ref().and_then(Value::as_f64);
                if parsed.compression_skipped || !parsed.ccr_hashes.is_empty() || saved.is_some_and(|saved| saved <= 0.0) { return Ok(None); }
                let Some(messages) = parsed.messages.filter(|m| !m.is_empty()) else { return Ok(None) };
                Ok(Some(BuiltinCompressResult { messages, tokens_saved: saved.unwrap_or(0.0) as usize, compressed: true }))
            }
        }
    }

    async fn compress_native(
        &self,
        request: &mut Value,
        body: &[u8],
        model: &str,
        timeout: Duration,
        session: &str,
        cancel: &CancellationToken,
    ) -> Result<Option<CompressionOutcome>, String> {
        if self.engine != ENGINE_EXTERNAL {
            return Ok(None);
        }
        let Some(projection) = project_responses(request) else {
            return Ok(None);
        };
        let Some(candidate) = self
            .compress_external(&projection.messages, model, timeout, session, cancel)
            .await?
        else {
            return Ok(None);
        };
        if !apply_projected(&projection, &candidate.messages, request) {
            return Ok(None);
        }
        let Ok(out) = serde_json::to_vec(request) else {
            return Ok(None);
        };
        if out.len().saturating_mul(100) >= body.len().saturating_mul(95) {
            return Ok(None);
        }
        Ok(Some(CompressionOutcome {
            body: out,
            compressed: true,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn engine_defaults_to_builtin_and_unknown_choice() {
        assert_eq!(
            HeadroomClient::new("http://localhost", "", "", RTKConfig::default()).engine(),
            ENGINE_BUILTIN
        );
        assert_eq!(
            HeadroomClient::new("http://localhost", "", "nope", RTKConfig::default()).engine(),
            ENGINE_BUILTIN
        );
        assert_eq!(
            HeadroomClient::new("", "", ENGINE_EXTERNAL, RTKConfig::default()).engine(),
            ENGINE_BUILTIN
        );
        assert_eq!(
            HeadroomClient::new(
                "http://localhost",
                "",
                ENGINE_EXTERNAL,
                RTKConfig::default()
            )
            .engine(),
            ENGINE_EXTERNAL
        );
    }

    #[test]
    fn external_shape_and_fail_open_guard_basics() {
        assert!(unsafe_for_compression(
            &json!({"messages":[{"role":"tool","is_error":true,"content":"failed"}]})
        ));
    }
}
