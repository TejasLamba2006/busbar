use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::ApiState;

pub(super) async fn maybe_generate(
    state: &ApiState,
    memo: &nr_db::repo::RequestMemo,
    requested_model: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Option<Response> {
    let target = nr_chat::resolution::resolve_model_for_request(&state.chat, requested_model, memo).ok()?;
    if nr_providers::models::resolve_provider_alias(&target.provider) != "codex" {
        return None;
    }
    let pinned = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| (!target.connection_id.is_empty()).then_some(target.connection_id));
    Some(generate(state, memo, &target.model, body, pinned.as_deref()).await)
}

async fn generate(
    state: &ApiState,
    memo: &nr_db::repo::RequestMemo,
    model: &str,
    body: &[u8],
    pinned: Option<&str>,
) -> Response {
    let request: CodexImageRequest = match serde_json::from_slice(body) {
        Ok(request) => request,
        Err(parse_error) => return error(format!("parse codex image request: {parse_error}")),
    };
    if request.prompt.trim().is_empty() {
        return error("missing required field: prompt");
    }
    let Some(config) = nr_providers::registry::get("codex") else {
        return error("unknown provider: codex");
    };
    let (clean_model, responses_model, tool_model) = codex_image_models(model);
    let connections = match crate::media::forward::media_connections_for_request(state, memo, "codex", "image", &clean_model, pinned.unwrap_or_default()) {
        Ok(connections) => connections,
        Err(message) => return error(message),
    };
    let native = codex_use_native_edit(model, &request);
    let mut last_error = None;
    let mut skipped_free = false;
    for connection in connections
        .into_iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
    {
        let stored: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        let credential = stored
            .get("apiKey")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .or_else(|| stored.get("accessToken").and_then(Value::as_str))
            .unwrap_or_default();
        // A Free ChatGPT account has the image tool stripped server-side and a 400 is not
        // fallback-eligible, so it is skipped without a lock; an unknown plan is allowed.
        if pinned.is_none()
            && nr_providers::codex_plan::seat(credential, stored.get("providerSpecificData")).plan
                == "free"
        {
            skipped_free = true;
            continue;
        }
        if state
            .repo
            .is_connection_model_locked(&connection.id, &clean_model)
            .unwrap_or(false)
        {
            continue;
        }
        let attempt = Attempt {
            state,
            config,
            connection: &connection,
            credential,
            request: &request,
            clean_model: &clean_model,
            model,
            responses_model: &responses_model,
            tool_model: &tool_model,
            native,
        };
        match attempt.run().await {
            Ok(response) => return response,
            Err(message) => {
                if pinned.is_some() {
                    return error(message);
                }
                last_error = Some(message);
            }
        }
    }
    if let Some(message) = last_error {
        return error(message);
    }
    if skipped_free {
        error("no ChatGPT account entitled to image generation (paid ChatGPT plan required)")
    } else {
        error("no active connections for provider: codex")
    }
}

/// One Codex image attempt against one connection (Go `tryCodexImageConn`).
struct Attempt<'a> {
    state: &'a ApiState,
    config: &'a nr_providers::registry::ProviderConfig,
    connection: &'a nr_db::repo::ProviderConnection,
    credential: &'a str,
    request: &'a CodexImageRequest,
    clean_model: &'a str,
    model: &'a str,
    responses_model: &'a str,
    tool_model: &'a str,
    native: bool,
}

impl Attempt<'_> {
    async fn run(&self) -> Result<Response, String> {
        let data = crate::media::forward_conn::refreshed_data(self.state, self.connection, false).await;
        let token = data
            .get("apiKey")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .or_else(|| data.get("accessToken").and_then(Value::as_str))
            .unwrap_or_default();
        if token.is_empty() {
            return Err(format!(
                "no API key found for codex connection {}",
                self.connection.id
            ));
        }
        let configured = data
            .get("baseUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .or(self.config.base_url)
            .unwrap_or("");
        let configured = configured.trim_end_matches('/');
        if configured.is_empty() {
            return Err("no Codex responses endpoint configured".to_owned());
        }
        let endpoint = if self.native {
            codex_native_edit_url(configured)
        } else {
            configured.to_owned()
        };
        crate::media::forward::validate_target_url(&endpoint).await?;
        let client = crate::media::forward_conn::connection_client(
            self.state, "codex", &data, false, &endpoint,
        )?;
        if self.native {
            return self.native_edit(&client, &endpoint, token).await;
        }
        let mut current_model = self.responses_model.to_owned();
        loop {
            let payload = codex_image_body(self.request, &current_model, self.tool_model);
            let response = self
                .post(&client, &endpoint, token, "text/event-stream, application/json", &payload)
                .send()
                .await
                .map_err(|send_error| format!("codex image request failed: {send_error}"))?;
            let status = response.status().as_u16();
            if status != 200 {
                let raw = response.bytes().await.unwrap_or_default();
                let raw = &raw[..raw.len().min(4096)];
                if status == 400
                    && current_model.starts_with(MAIN_MODEL)
                    && is_codex_gpt6_sol_unsupported(raw)
                {
                    current_model = FALLBACK_MODEL.to_owned();
                    continue;
                }
                return Err(self.upstream_error(status, raw));
            }
            let raw = response
                .bytes()
                .await
                .map_err(|read_error| format!("read codex image response: {read_error}"))?;
            let parsed = parse_codex_image_stream(&raw);
            if parsed.image.is_empty() {
                return Err(if parsed.error.is_empty() {
                    "codex did not return an image: the account may not be entitled (paid ChatGPT plan required)".to_owned()
                } else {
                    format!("codex image generation failed: {}", parsed.error)
                });
            }
            self.record_usage(parsed.usage.as_ref());
            self.finish();
            return Ok(image_json(&parsed.image, parsed.usage.as_ref()));
        }
    }

    /// The native Images edits attempt: a plain JSON answer, and no model fallback.
    async fn native_edit(
        &self,
        client: &nr_chat::egress_client::EgressClient,
        endpoint: &str,
        token: &str,
    ) -> Result<Response, String> {
        let payload = codex_native_edit_body(self.model, self.request);
        let response = self
            .post(client, endpoint, token, "application/json", &payload)
            .send()
            .await
            .map_err(|send_error| format!("codex image request failed: {send_error}"))?;
        let status = response.status().as_u16();
        let raw = response.bytes().await.unwrap_or_default();
        if status != 200 {
            return Err(self.upstream_error(status, &raw[..raw.len().min(8 << 20)]));
        }
        let image = codex_native_edit_json(&raw)?;
        let usage = codex_native_usage(&raw);
        self.record_usage(usage.as_ref());
        self.finish();
        Ok(image_json(&image, usage.as_ref()))
    }

    fn post(
        &self,
        client: &nr_chat::egress_client::EgressClient,
        endpoint: &str,
        token: &str,
        accept: &str,
        payload: &Value,
    ) -> reqwest::RequestBuilder {
        let mut upstream = client
            .post(endpoint)
            .header("content-type", "application/json")
            .header("accept", accept)
            .json(payload);
        for (name, value) in self.config.static_headers {
            upstream = upstream.header(*name, *value);
        }
        if let Some(name) = self.config.auth_header {
            let mut headers = HeaderMap::new();
            crate::handlerutil::set_auth_header(
                &mut headers,
                token,
                name,
                match self
                    .config
                    .auth_scheme
                    .unwrap_or(nr_providers::registry::AuthScheme::Bearer)
                {
                    nr_providers::registry::AuthScheme::Bearer => "bearer",
                    nr_providers::registry::AuthScheme::Raw => "raw",
                },
            );
            for (header, value) in headers {
                if let Some(header) = header {
                    upstream = upstream.header(header, value);
                }
            }
        }
        upstream
    }

    /// Classifies a failed upstream answer and locks the account so the rotation moves on.
    fn upstream_error(&self, status: u16, raw: &[u8]) -> String {
        let text = String::from_utf8_lossy(&raw[..raw.len().min(300)]).into_owned();
        crate::media::stt::lock_on_failure(
            self.state,
            self.connection,
            self.clean_model,
            status,
            &text,
            raw,
        );
        format!("codex image failed with status {status}: {text}")
    }

    /// Writes the token row the upstream reported; a turn with no usage records nothing at all.
    fn record_usage(&self, usage: Option<&CodexImageUsage>) {
        let Some(usage) = usage else {
            return;
        };
        let meta = format!(
            r#"{{"provider":"codex","model":"{}","connectionId":"{}"}}"#,
            self.clean_model, self.connection.id
        );
        let tokens = format!(
            r#"{{"prompt_tokens":{},"completion_tokens":{},"total_tokens":{},"cached_tokens":{},"reasoning_tokens":{}}}"#,
            usage.prompt_tokens,
            usage.completion_tokens,
            usage.total_tokens,
            usage.cached_tokens.unwrap_or(0),
            usage.reasoning_tokens.unwrap_or(0),
        );
        let _ = self
            .state
            .repo
            .insert_usage_history(&nr_db::usage::UsageHistoryWrite {
                provider: "codex".into(),
                model: self.clean_model.into(),
                connection_id: self.connection.id.clone(),
                api_key: mask_media_api_key(self.credential),
                endpoint: "/v1/images/generations".into(),
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
                status: "success".into(),
                tokens,
                meta,
                ..Default::default()
            });
    }

    /// Marks the account used and records the recent request the dashboard shows.
    fn finish(&self) {
        let _ = self
            .state
            .repo
            .update_connection_last_used(&self.connection.id);
        self.state.chat.tracker.push_recent_seeded(
            nr_policy::usagetracker::RecentRequest {
                timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                model: self.clean_model.to_owned(),
                provider: "codex".to_owned(),
                status: "ok".to_owned(),
                ..Default::default()
            },
            Some(self.state.repo.as_ref()),
        );
    }
}

/// Hides everything but the tail of a key before it reaches the usage table.
fn mask_media_api_key(key: &str) -> String {
    if key.len() <= 8 {
        return key.to_owned();
    }
    format!(
        "{}{}",
        "*".repeat(key.len() - 4),
        key.get(key.len() - 4..).unwrap_or_default()
    )
}

/// Answers in the OpenAI image shape, carrying the usage upstream reported as a `usage` member and
/// the `X-Usage-*` headers; no usage means neither appears.
fn image_json(image_b64: &str, usage: Option<&CodexImageUsage>) -> Response {
    let mut payload = json!({
        "created": chrono::Utc::now().timestamp(),
        "data": [{"b64_json": image_b64}],
    });
    if let Some(usage) = usage {
        payload["usage"] = usage.wire();
    }
    let mut response = Json(payload).into_response();
    if let Some(usage) = usage {
        let headers = response.headers_mut();
        for (name, count) in [
            ("x-usage-prompt-tokens", usage.prompt_tokens),
            ("x-usage-completion-tokens", usage.completion_tokens),
            ("x-usage-total-tokens", usage.total_tokens),
        ] {
            if let Ok(count) = axum::http::HeaderValue::from_str(&count.to_string()) {
                headers.insert(name, count);
            }
        }
        headers.insert(
            "access-control-expose-headers",
            axum::http::HeaderValue::from_static(
                "X-Usage-Prompt-Tokens, X-Usage-Completion-Tokens, X-Usage-Total-Tokens",
            ),
        );
    }
    response
}

/// Every failure of this lane answers 502 with the message (Go's media handler wraps the error).
fn error(message: impl Into<String>) -> Response {
    let message = message.into();
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({"error":{"message":message,"type":"invalid_request_error","code":"bad_request"}})),
    )
        .into_response()
}

#[path = "images_codex_wire.rs"]
mod wire;
use wire::{
    CodexImageRequest, CodexImageUsage, FALLBACK_MODEL, MAIN_MODEL, codex_image_body,
    codex_image_models, codex_native_edit_body, codex_native_edit_json, codex_native_edit_url,
    codex_native_usage, codex_use_native_edit, is_codex_gpt6_sol_unsupported,
    parse_codex_image_stream,
};
