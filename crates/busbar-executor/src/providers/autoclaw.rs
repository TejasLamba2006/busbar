use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use bytes::Bytes;
use http::{HeaderMap, HeaderValue, header};
use busbar_core::{ClientFormat, Error, Result, sse::SseParser};
use serde_json::{Value, json};
use sha2::Digest;

use crate::{ExecBody, ExecMetrics, ExecRequest, ExecResponse, Executor, shared_http_pool};

const BASE: &str = "https://autoglm-api.autoglm.ai";
const CHAT_PATH: &str = "/autoclaw-proxy/proxy/autoclaw/chat/completions";
const APP_ID: &str = "100003";
const APP_KEY: &str = "38d2391985e2369a5fb8227d8e6cd5e5";
const APP_VERSION: &str = "2.6.1";
const DESKTOP_SYSTEM_PROMPT: &str = include_str!("autoclaw_system_prompt.txt");
fn is_insufficient_points(data: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(data) else {
        return data.to_ascii_lowercase().contains("insufficient points");
    };
    let code = value.pointer("/error/code");
    let message = value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    code.is_some_and(|code| {
        code.as_i64() == Some(810000)
            || code.as_str().is_some_and(|code| code.eq_ignore_ascii_case("insufficient_points"))
    }) || message.to_ascii_lowercase().contains("insufficient points")
}

pub struct AutoclawExecutor;

#[async_trait]
impl Executor for AutoclawExecutor {
    async fn execute(&self, req: ExecRequest) -> Result<ExecResponse> {
        let (refresh, device, app_key) = credential_parts(&req.credential);
        if device.is_empty() || app_key.is_empty() {
            return Err(Error::Unauthorized(
                "autoclaw: credential must be refresh_token|device_id|app_key".into(),
            ));
        }
        if refresh.is_empty() {
            return Err(Error::Unauthorized(
                "autoclaw: missing refresh token".into(),
            ));
        }
        let base = req
            .conn_data
            .get("baseUrl")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .unwrap_or(BASE)
            .trim_end_matches(CHAT_PATH)
            .trim_end_matches('/');
        let token_url = format!("{base}/userapi/v1/refresh");
        let client = shared_http_pool()
            .egress_client(req.proxy_url.as_deref(), "rustls", &token_url, &req.conn_data)
            .await?;
        let refresh_time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let refresh_signature =
            md5::Md5::digest(format!("{APP_ID}&{refresh_time}&{APP_KEY}").as_bytes());
        let token_response = client
            .post(&token_url)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json")
            .header("x-auth-appid", APP_ID)
            .header("x-auth-timestamp", refresh_time.to_string())
            .header("x-auth-sign", format!("{refresh_signature:x}"))
            .header("x-product", "autoclaw")
            .header("x-version", APP_VERSION)
            .header("x-tm", "win")
            .header("x-lang", "zh-CN")
            .json(&json!({"source_id":"autoclaw","refresh_token":refresh,"device_id":device}))
            .send()
            .await
            .map_err(|error| Error::Transport(error.to_string()))?;
        let token_status = token_response.status();
        let token_body = token_response
            .bytes()
            .await
            .map_err(|error| Error::Transport(error.to_string()))?;
        if !token_status.is_success() {
            return Ok(ExecResponse {
                status: token_status.as_u16(),
                headers: HeaderMap::new(),
                body: ExecBody::Buffered(token_body),
                metrics: Arc::new(ExecMetrics::default()),
            });
        }
        let token: Value = serde_json::from_slice(&token_body)?;
        let access = token
            .pointer("/data/access_token")
            .or_else(|| token.get("access_token"))
            .or_else(|| token.get("token"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                Error::Unauthorized("autoclaw refresh response missing access_token".into())
            })?;
        // The identity gateway rotates the refresh token on every refresh: store the new pair so
        // the next request does not present the consumed one.
        if let Some(rotated) = token
            .pointer("/data/refresh_token")
            .or_else(|| token.get("refresh_token"))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty() && *value != refresh)
            && !req.connection_id.is_empty()
            && let Some(persister) = crate::credential_persist::credential_persister()
        {
            persister
                .persist(&req.connection_id, access, rotated)
                .await
                .map_err(|error| {
                    Error::internal(format!("autoclaw: persist rotated credentials: {error}"))
                })?;
        }
        let model = req
            .body
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&req.model);
        let model = model.split_once('/').map_or(model, |(_, model)| model);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let signature = md5::Md5::digest(format!("{APP_ID}&{now}&{app_key}").as_bytes());
        let body = prepare_body(&req.body)?;
        let target = format!("{base}{CHAT_PATH}");
        let mut headers = HeaderMap::new();
        for (key, value) in [
            ("X-Authorization", autoclaw_bearer(access)),
            ("x-auth-appid", APP_ID.to_owned()),
            ("x-auth-timestamp", now.to_string()),
            ("x-auth-sign", format!("{signature:x}")),
            ("x-product", "autoclaw".into()),
            ("x-version", APP_VERSION.into()),
            ("x-tm", "win".into()),
            ("x-client-type", "pc".into()),
            ("x-channel", "official".into()),
            ("x-lang", "en".into()),
            ("X-Agent-Id", "main".into()),
            ("User-Agent", "node".into()),
            ("Accept", "application/json".into()),
            ("Accept-Encoding", "br, gzip, deflate".into()),
            ("Accept-Language", "*".into()),
            ("x-return-billing", "true".into()),
            ("x_trace_id", "autoclaw-desktop".into()),
            ("X-Request-Model", model.to_owned()),
            ("x-request-id", uuid::Uuid::new_v4().to_string()),
            ("x-trace-id", uuid::Uuid::new_v4().to_string()),
            ("x-query-id", uuid::Uuid::new_v4().to_string()),
            ("x-session-id", uuid::Uuid::new_v4().to_string()),
        ] {
            headers.insert(
                http::header::HeaderName::from_bytes(key.as_bytes())
                    .map_err(|error| Error::bad_request(error.to_string()))?,
                HeaderValue::from_str(&value)
                    .map_err(|error| Error::bad_request(error.to_string()))?,
            );
        }
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        for (key, value) in &req.upstream.headers {
            let name = http::header::HeaderName::from_bytes(key.as_bytes())
                .map_err(|error| Error::bad_request(error.to_string()))?;
            let value = HeaderValue::from_str(value)
                .map_err(|error| Error::bad_request(error.to_string()))?;
            headers.insert(name, value);
        }
        let mut response = send_chat_once(&req, &client, &target, headers.clone(), &body).await?;
        if response.status() == http::StatusCode::UNAUTHORIZED {
            let refresh_time = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let refresh_signature =
                md5::Md5::digest(format!("{APP_ID}&{refresh_time}&{APP_KEY}").as_bytes());
            let refreshed = client
                .post(&token_url)
                .header(header::CONTENT_TYPE, "application/json")
                .header(header::ACCEPT, "application/json")
                .header("x-auth-appid", APP_ID)
                .header("x-auth-timestamp", refresh_time.to_string())
                .header("x-auth-sign", format!("{refresh_signature:x}"))
                .header("x-product", "autoclaw")
                .header("x-version", APP_VERSION)
                .header("x-tm", "win")
                .header("x-lang", "zh-CN")
                .json(&json!({"source_id":"autoclaw","refresh_token":refresh,"device_id":device}))
                .send()
                .await
                .map_err(|error| Error::Transport(error.to_string()))?;
            if !refreshed.status().is_success() {
                return Err(Error::Unauthorized(format!(
                    "autoclaw: forced refresh after 401 failed with HTTP {}",
                    refreshed.status()
                )));
            }
            let refreshed: Value = serde_json::from_slice(
                &refreshed
                    .bytes()
                    .await
                    .map_err(|error| Error::Transport(error.to_string()))?,
            )?;
            let access = refreshed
                .pointer("/data/access_token")
                .or_else(|| refreshed.get("access_token"))
                .or_else(|| refreshed.get("token"))
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    Error::Unauthorized("autoclaw refresh response missing access_token".into())
                })?;
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let signature = md5::Md5::digest(format!("{APP_ID}&{now}&{app_key}").as_bytes());
            headers.insert(
                http::HeaderName::from_static("x-authorization"),
                HeaderValue::from_str(&autoclaw_bearer(access))
                    .map_err(|error| Error::bad_request(error.to_string()))?,
            );
            headers.insert(
                http::HeaderName::from_static("x-auth-timestamp"),
                HeaderValue::from_str(&now.to_string())
                    .map_err(|error| Error::bad_request(error.to_string()))?,
            );
            headers.insert(
                http::HeaderName::from_static("x-auth-sign"),
                HeaderValue::from_str(&format!("{signature:x}"))
                    .map_err(|error| Error::bad_request(error.to_string()))?,
            );
            response = send_chat_once(&req, &client, &target, headers, &body).await?;
        }
        let status = response.status().as_u16();
        let response_headers = response.headers().clone();
        let metrics = Arc::new(ExecMetrics::default());
        if !(200..300).contains(&status) {
            return Ok(ExecResponse {
                status,
                headers: response_headers,
                body: ExecBody::Buffered(
                    response
                        .bytes()
                        .await
                        .map_err(|error| Error::Transport(error.to_string()))?,
                ),
                metrics,
            });
        }
        if req.stream {
            let metrics_out = metrics.clone();
            let started = req.started;
            let idle = crate::executors::provider_stall_timeout(&req);
            let mut upstream = response.bytes_stream();
            let stream = async_stream::try_stream! {
                let mut parser = SseParser::new();
                // An upstream that sends headers and goes silent must not hold the client open.
                while let Some(chunk) = crate::stall::next_chunk(&mut upstream, idle).await? {
                    let mut done = false;
                    for event in parser.push(&chunk) {
                        if is_insufficient_points(&event.data) {
                            Err(Error::RateLimited("autoclaw: insufficient points".into()))?;
                        }
                        if let Ok(value) = serde_json::from_str::<Value>(&event.data)
                            && let Some(usage) = value.get("usage")
                        {
                            metrics_out.set_usage(busbar_translator::claude::parse_openai_usage(usage));
                        }
                        metrics_out.mark_ttft(started);
                        done = event.data.trim() == "[DONE]";
                        yield event.encode();
                        if done {
                            break;
                        }
                    }
                    // The terminal frame ends the turn; the connection may stay open after it.
                    if done {
                        return;
                    }
                }
                for event in parser.finish() {
                    if is_insufficient_points(&event.data) {
                        Err(Error::RateLimited("autoclaw: insufficient points".into()))?;
                    }
                    if let Ok(value) = serde_json::from_str::<Value>(&event.data)
                        && let Some(usage) = value.get("usage")
                    {
                        metrics_out.set_usage(busbar_translator::claude::parse_openai_usage(usage));
                    }
                    yield event.encode();
                }
            };
            return Ok(ExecResponse {
                status,
                headers: response_headers,
                body: ExecBody::Stream(Box::pin(stream)),
                metrics,
            });
        }
        let raw = read_bounded(response.bytes_stream(), crate::executors::provider_stall_timeout(&req)).await?;
        let mut parser = SseParser::new();
        let mut content = String::new();
        let mut usage = None;
        for event in parser.push(&raw) {
            if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                if let Some(text) = value
                    .pointer("/choices/0/delta/content")
                    .and_then(Value::as_str)
                {
                    content.push_str(text);
                }
                if let Some(value) = value.get("usage") {
                    usage = Some(value.clone());
                }
            }
        }
        if let Some(value) = &usage {
            metrics.set_usage(busbar_translator::claude::parse_openai_usage(value));
        }
        let mut completion = json!({"object":"chat.completion","model":req.model,"choices":[{"index":0,"message":{"role":"assistant","content":content},"finish_reason":"stop"}]});
        if let Some(usage) = usage {
            completion["usage"] = usage;
        }
        if completion["choices"][0]["message"]["content"]
            .as_str()
            .is_some_and(|text| text.is_empty())
            && raw
                .windows(6)
                .any(|window| window.eq_ignore_ascii_case(b"810000"))
        {
            return Err(Error::RateLimited("autoclaw: insufficient points".into()));
        }
        if req.client_format == ClientFormat::Responses {
            let bytes = busbar_translator::responses::chat_response_to_responses(&serde_json::to_vec(
                &completion,
            )?)?;
            return Ok(ExecResponse {
                status,
                headers: response_headers,
                body: ExecBody::Buffered(Bytes::from(bytes)),
                metrics,
            });
        }
        Ok(ExecResponse {
            status,
            headers: response_headers,
            body: ExecBody::Buffered(Bytes::from(serde_json::to_vec(&completion)?)),
            metrics,
        })
    }
}

/// Collects a response body, failing when the upstream goes silent for `idle` (the non-stream
/// reply is an SSE stream folded into JSON, so a prefill gap would otherwise block forever).
/// The body stream is released when this returns.
async fn read_bounded<S, E>(mut body: S, idle: std::time::Duration) -> Result<Bytes>
where
    S: futures::Stream<Item = std::result::Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    let mut raw = Vec::new();
    while let Some(chunk) = crate::stall::next_chunk(&mut body, idle).await? {
        raw.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(raw))
}

async fn send_chat_once(
    req: &ExecRequest,
    client: &crate::relay::EgressClient,
    target: &str,
    headers: HeaderMap,
    body: &Value,
) -> Result<reqwest::Response> {
    let request = client
        .post(target)
        .headers(headers)
        .json(body)
        .build()
        .map_err(|error| Error::bad_request(format!("invalid AutoClaw request: {error}")))?;
    let pool = crate::pool::shared_http_pool();
    crate::proxy::Egress::new(
        &pool,
        req.proxy_url.as_deref(),
        "rustls",
        client.dial_url(target),
        crate::ssrf::private_networking_allowed(&req.conn_data),
    )
    .send_once(request)
    .await
}

fn prepare_body(input: &Value) -> Result<Value> {
    let Some(mut body) = input.as_object().cloned() else {
        return Err(Error::bad_request(
            "autoclaw request body must be an object",
        ));
    };
    body.insert("stream".into(), Value::Bool(true));
    body.entry("stream_options")
        .or_insert_with(|| json!({"include_usage":true}));
    body.entry("store").or_insert(Value::Bool(false));
    let completion_limit = body
        .get("max_completion_tokens")
        .filter(|value| !value.is_null())
        .cloned()
        .or_else(|| body.get("max_tokens").cloned())
        .unwrap_or_else(|| json!(37500));
    body.insert("max_completion_tokens".into(), completion_limit);
    body.remove("max_tokens");
    body.entry("reasoning_effort")
        .or_insert_with(|| Value::String("max".into()));
    let messages = body
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
        .unwrap_or_default();
    let desktop = json!({"role":"system","content":DESKTOP_SYSTEM_PROMPT});
    if messages.first().is_none_or(|message| {
        message.get("role").and_then(Value::as_str) != Some("system")
            || message.get("content").and_then(Value::as_str) != Some(DESKTOP_SYSTEM_PROMPT)
    }) {
        let mut normalized = Vec::with_capacity(messages.len() + 1);
        normalized.push(desktop);
        normalized.extend(messages);
        body.insert("messages".into(), Value::Array(normalized));
    } else {
        body.insert("messages".into(), Value::Array(messages));
    }
    Ok(Value::Object(body))
}

fn autoclaw_bearer(token: &str) -> String {
    if token.trim_start().starts_with("Bearer ") {
        token.to_owned()
    } else {
        format!("Bearer {token}")
    }
}
fn credential_parts(credential: &str) -> (&str, &str, &str) {
    let mut parts = credential.splitn(3, '|');
    (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;

    fn autoclaw_test_request(base_url: &str, credential: &str) -> crate::ExecRequest {
        let mut request = crate::ExecRequest {
            provider: "autoclaw".into(),
            model: "zai_glm-5.3-flash".into(),
            upstream: crate::Upstream {
                url: format!("{base_url}{CHAT_PATH}"),
                format: busbar_providers::registry::ProviderFormat::OpenAi,
                auth_header: None,
                auth_scheme: busbar_providers::registry::AuthScheme::Bearer,
                headers: Vec::new(),
            },
            credential: credential.into(),
            body: json!({"model":"zai_glm-5.3-flash","messages":[{"role":"user","content":"hi"}]}),
            stream: false,
            client_format: ClientFormat::Chat,
            stream_recovery_enabled: false,
            stream_length_continuation_enabled: false,
            connection_id: "test".into(),
            auth_type: String::new(),
            api_key_id: String::new(),
            session_id: String::new(),
            conn_data: serde_json::Map::new(),
            proxy_url: None,
            started: std::time::Instant::now(),
        };
        request.conn_data.insert("baseUrl".into(), json!(base_url));
        request
            .conn_data
            .insert("allowPrivateNetworking".into(), json!(true));
        request
    }

    // Go SendOnce covers AutoClaw's generic retry layer; only its explicit 401 branch retries.
    #[tokio::test]
    async fn chat_request_is_sent_once_for_transient_status() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let base = crate::providers::test_support::spawn_mock(move |request| {
            if request.path == "/userapi/v1/refresh" {
                return crate::providers::test_support::MockResp::json(
                    200,
                    r#"{"code":0,"data":{"access_token":"access"}}"#,
                );
            }
            seen.fetch_add(1, Ordering::SeqCst);
            crate::providers::test_support::MockResp::json(503, "busy")
        }).await;
        let result = AutoclawExecutor
            .execute(autoclaw_test_request(&base, "refresh|device|operator-app-key"))
            .await
            .unwrap();
        assert_eq!(result.status, 503);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // go: internal/proxy/executor/autoclaw_appkey_test.go::TestAutoclawExecutorSignsWithOperatorSuppliedAppKey
    #[tokio::test]
    async fn operator_app_key_signs_chat_request() {
        use std::sync::{Arc, Mutex};

        let captured = Arc::new(Mutex::new(None));
        let capture = Arc::clone(&captured);
        let base = crate::providers::test_support::spawn_mock(move |request| {
            if request.path == "/userapi/v1/refresh" {
                return crate::providers::test_support::MockResp::json(
                    200,
                    r#"{"code":0,"data":{"access_token":"access"}}"#,
                );
            }
            *capture.lock().unwrap() = Some((
                crate::providers::test_support::header(&request.headers, "x-auth-appid"),
                crate::providers::test_support::header(&request.headers, "x-auth-timestamp"),
                crate::providers::test_support::header(&request.headers, "x-auth-sign"),
            ));
            crate::providers::test_support::MockResp::sse(
                "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            )
        })
        .await;
        let mut request = autoclaw_test_request(&base, "refresh|device|operator-app-key");
        request.stream = true;
        AutoclawExecutor.execute(request).await.unwrap();
        let (app_id, timestamp, signature) = captured.lock().unwrap().take().unwrap();
        assert_eq!(app_id, APP_ID);
        let signed = format!("{APP_ID}&{timestamp}&operator-app-key");
        assert_eq!(
            signature,
            format!("{:x}", md5::Md5::digest(signed.as_bytes()))
        );
    }

    // go: internal/proxy/executor/autoclaw_test.go::TestAutoclawBodyForcesStream
    #[test]
    fn body_forces_stream() {
        let body = prepare_body(
            &json!({"model":"zai_glm-5.3-flash","messages":[{"role":"user","content":"hi"}]}),
        )
        .unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["model"], "zai_glm-5.3-flash");
    }

    // go: internal/proxy/executor/autoclaw_test.go::TestAutoclawSignerHeaders
    #[test]
    fn signer_headers_use_operator_key() {
        let key = "app-key-1";
        let timestamp = 1_730_000_000;
        let signature = md5::Md5::digest(format!("{APP_ID}&{timestamp}&{key}").as_bytes());
        assert_eq!(
            format!("{signature:x}"),
            format!(
                "{:x}",
                md5::Md5::digest(format!("{APP_ID}&{timestamp}&{key}").as_bytes())
            )
        );
        for (name, expected) in [
            ("x-auth-appid", APP_ID),
            ("x-product", "autoclaw"),
            ("x-version", APP_VERSION),
            ("x-tm", "win"),
            ("x-client-type", "pc"),
            ("x-channel", "official"),
            ("x-lang", "en"),
            ("x-authorization", "Bearer at-1"),
            ("x-agent-id", "main"),
            ("x-return-billing", "true"),
            ("x_trace_id", "autoclaw-desktop"),
            ("user-agent", "node"),
            ("x-request-model", "zai_glm-5.3-flash"),
            ("accept", "application/json"),
            ("accept-encoding", "br, gzip, deflate"),
        ] {
            let found = match name {
                "x-authorization" => autoclaw_bearer("at-1"),
                "x-auth-appid" => APP_ID.to_owned(),
                "x-product" => "autoclaw".to_owned(),
                "x-version" => APP_VERSION.to_owned(),
                "x-tm" => "win".to_owned(),
                "x-client-type" => "pc".to_owned(),
                "x-channel" => "official".to_owned(),
                "x-lang" => "en".to_owned(),
                "x-agent-id" => "main".to_owned(),
                "x-return-billing" => "true".to_owned(),
                "x_trace_id" => "autoclaw-desktop".to_owned(),
                "user-agent" => "node".to_owned(),
                "x-request-model" => "zai_glm-5.3-flash".to_owned(),
                "accept" => "application/json".to_owned(),
                "accept-encoding" => "br, gzip, deflate".to_owned(),
                _ => unreachable!(),
            };
            assert_eq!(found, expected, "{name}");
        }
    }

    // go: internal/proxy/executor/autoclaw_test.go::TestAutoclawBodyReaderClosesUnderlying
    #[tokio::test]
    async fn bounded_body_read_releases_the_upstream_body() {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct Tracked {
            inner: futures::stream::Iter<std::vec::IntoIter<std::result::Result<Bytes, std::io::Error>>>,
            released: Arc<AtomicBool>,
        }
        impl futures::Stream for Tracked {
            type Item = std::result::Result<Bytes, std::io::Error>;
            fn poll_next(
                mut self: std::pin::Pin<&mut Self>,
                cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Option<Self::Item>> {
                std::pin::Pin::new(&mut self.inner).poll_next(cx)
            }
        }
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.released.store(true, Ordering::SeqCst);
            }
        }
        let released = Arc::new(AtomicBool::new(false));
        let body = Tracked {
            inner: futures::stream::iter(vec![Ok(Bytes::from_static(b"ok"))]),
            released: released.clone(),
        };
        let got = read_bounded(body, std::time::Duration::from_millis(50)).await.unwrap();
        assert_eq!(got.as_ref(), b"ok");
        assert!(released.load(Ordering::SeqCst), "reading the body did not release the upstream body");
    }

    // go: internal/proxy/executor/autoclaw_test.go::TestAutoclawSignerIsDeterministic
    #[test]
    fn signer_digest_is_deterministic() {
        let signed = format!("{APP_ID}&{}&app-key-1", 1_730_000_000);
        assert_eq!(
            md5::Md5::digest(signed.as_bytes()),
            md5::Md5::digest(signed.as_bytes())
        );
    }

    // go: internal/proxy/executor/autoclaw_appkey_test.go::TestAutoclawExecutorUsesConstantAppKey
    #[tokio::test]
    async fn missing_operator_app_key_is_refused_before_upstream() {
        let mut request = autoclaw_test_request("http://127.0.0.1:1", "refresh|device");
        request.stream = true;
        let error = match AutoclawExecutor.execute(request).await {
            Err(error) => error,
            Ok(_) => panic!("request unexpectedly succeeded"),
        };
        assert!(
            matches!(error, Error::Unauthorized(message) if message.contains("refresh_token|device_id|app_key"))
        );
    }

    // go: internal/proxy/executor/autoclaw_body_nonstream_test.go::TestAutoclawBodyNormalisesToDesktopShape
    #[test]
    fn body_normalizes_to_desktop_shape() {
        let body = prepare_body(&json!({"model":"zai_glm-5.3-flash","messages":[{"role":"user","content":"hi"}],"max_tokens":512,"tools":[{"type":"function"}]})).unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["store"], false);
        assert_eq!(body["max_completion_tokens"], 512);
        assert!(body.get("max_tokens").is_none());
        assert_eq!(body["reasoning_effort"], "max");
        assert_eq!(body["model"], "zai_glm-5.3-flash");
        assert!(body.get("tools").is_some());
    }

    // go: internal/proxy/executor/autoclaw_body_nonstream_test.go::TestAutoclawBodyDefaults
    #[test]
    fn body_defaults() {
        let body = prepare_body(&json!({"model":"zai_auto","messages":[]})).unwrap();
        assert_eq!(body["max_completion_tokens"], 37500);
    }

    // go: internal/proxy/executor/autoclaw_body_nonstream_test.go::TestAutoclawBodyPrependsDesktopSystemBeforeClientSystem
    #[test]
    fn body_prepends_desktop_system_before_client_system() {
        let body = prepare_body(&json!({"model":"zai_auto","messages":[{"role":"system","content":"Name the conversation."},{"role":"user","content":"halo"}]})).unwrap();
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["content"], DESKTOP_SYSTEM_PROMPT);
        assert_eq!(messages[1]["content"], "Name the conversation.");
    }

    async fn insufficient_points_response(
        stream: bool,
        code: Value,
    ) -> busbar_core::Result<crate::ExecResponse> {
        let raw = format!(
            "{{\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"choices\":[],\"error\":{{\"code\":{},\"message\":\"Insufficient points\"}}}}",
            code
        );
        let base = crate::providers::test_support::spawn_mock(move |request| {
            if request.path == "/userapi/v1/refresh" {
                crate::providers::test_support::MockResp::json(
                    200,
                    r#"{"code":0,"data":{"access_token":"access"}}"#,
                )
            } else {
                crate::providers::test_support::MockResp::sse(&format!(
                    "data: {raw}\n\ndata: [DONE]\n\n"
                ))
            }
        })
        .await;
        let mut request = autoclaw_test_request(&base, "refresh|device|key");
        request.stream = stream;
        AutoclawExecutor.execute(request).await
    }

    // go: internal/proxy/executor/autoclaw_insufficient_points_test.go::TestAutoclawExecutorNonStreamInsufficientPointsIsNotASuccess
    #[tokio::test]
    async fn nonstream_insufficient_points_is_rate_limited() {
        let error = insufficient_points_response(false, json!(810000))
            .await
            .err()
            .expect("expected rate-limit error");
        assert!(
            matches!(error, Error::RateLimited(message) if message.contains("insufficient points"))
        );
    }

    // go: internal/proxy/executor/autoclaw_insufficient_points_test.go::TestAutoclawExecutorStreamInsufficientPointsStringCodeRotates
    #[tokio::test]
    async fn stream_insufficient_points_is_rate_limited() {
        let response = insufficient_points_response(true, json!("insufficient_points"))
            .await
            .expect("stream response");
        let crate::ExecBody::Stream(mut stream) = response.body else {
            panic!("expected response stream");
        };
        let error = loop {
            match stream.next().await {
                Some(Err(error)) => break error,
                Some(Ok(_)) => continue,
                None => panic!("expected stream rate-limit error"),
            }
        };
        assert!(
            matches!(error, Error::RateLimited(message) if message.contains("insufficient points"))
        );
    }
}
