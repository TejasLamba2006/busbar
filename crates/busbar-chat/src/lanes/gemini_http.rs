//! Native Gemini v1beta HTTP adapter over shared chat pipeline.

use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures::StreamExt;
use busbar_core::sse::{SseEvent, SseParser};
use busbar_executor::sse_error::{StreamErrorFormat, build_stream_error};
use busbar_executor::sse_inband::detect_inband_error;
use serde_json::{Value, json};
use std::time::Duration;

use crate::{ChatState, model_list::ModelListMode};

pub const GEMINI_KEEPALIVE_FRAME: &[u8] = b"\n\n";

/// Register Gemini SDK models and generation endpoints on v1beta routes.
pub fn gemini_routes() -> Router<ChatState> {
    Router::new()
        .route("/v1beta/models", get(list_models))
        .route("/v1beta/models/{*suffix}", post(generate_content))
}

async fn list_models(State(state): State<ChatState>, request: axum::extract::Request) -> Response {
    let mode = ModelListMode::from_query(&request.uri().to_string());
    let Some(key) = request
        .extensions()
        .get::<busbar_auth::AuthenticatedApiKey>()
        .map(|key| key.0.clone())
    else {
        return gemini_error(
            StatusCode::UNAUTHORIZED,
            "UNAUTHENTICATED",
            "Authentication required".into(),
        );
    };
    drop(request);
    crate::model_list::warm_live_catalogs(&state, Some(&key)).await;
    let listed =
        tokio::task::spawn_blocking(move || crate::model_list::visible_models(&state, mode, Some(&key)))
            .await;
    let entries = match listed {
        Ok(Ok((entries, _))) => entries,
        Ok(Err(crate::model_list::ListError::Build(error))) => {
            return gemini_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL",
                error.to_string(),
            );
        }
        Ok(Err(crate::model_list::ListError::Policy(unavailable))) => {
            return gemini_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE",
                unavailable.to_string(),
            );
        }
        Err(error) => {
            return gemini_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "INTERNAL",
                error.to_string(),
            );
        }
    };
    let models = entries
        .into_iter()
        .filter_map(|entry| crate::lanes::gemini::model_entry(&entry.id))
        .collect::<Vec<_>>();
    (StatusCode::OK, axum::Json(json!({"models": models}))).into_response()
}

async fn generate_content(
    State(state): State<ChatState>,
    Path(suffix): Path<String>,
    headers: HeaderMap,
    request: axum::extract::Request,
) -> Response {
    let Some((model, stream)) = crate::lanes::gemini::path_action(&suffix) else {
        return gemini_error(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            format!("unknown model action: {suffix}"),
        );
    };
    let authenticated = request
        .extensions()
        .get::<busbar_auth::AuthenticatedApiKey>()
        .cloned();
    let body_bytes = match to_bytes(request.into_body(), 10 * 1024 * 1024).await {
        Ok(body) => body,
        Err(_) => {
            return gemini_error(
                StatusCode::BAD_REQUEST,
                "INVALID_ARGUMENT",
                "failed to read body".into(),
            );
        }
    };
    let body: Value = match serde_json::from_slice(&body_bytes) {
        Ok(body) => body,
        Err(error) => {
            return gemini_error(
                StatusCode::BAD_REQUEST,
                "INVALID_ARGUMENT",
                error.to_string(),
            );
        }
    };
    let chat_body =
        match busbar_translator::gemini::client::gemini_client_to_chat_request(&body, &model, stream) {
            Ok(body) => body,
            Err(error) => {
                return gemini_error(
                    StatusCode::BAD_REQUEST,
                    "INVALID_ARGUMENT",
                    error.to_string(),
                );
            }
        };
    let mut chat_request = axum::extract::Request::new(Body::from(chat_body.to_string()));
    *chat_request.method_mut() = axum::http::Method::POST;
    *chat_request.uri_mut() = "/chat/completions".parse().expect("static URI");
    *chat_request.headers_mut() = headers;
    if let Some(authenticated) = authenticated {
        chat_request.extensions_mut().insert(authenticated);
    }
    chat_request.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/json".parse().expect("static header"),
    );
    let response = crate::service::handle_gemini_chat(state, chat_request).await;
    if response.status() != StatusCode::OK {
        return translate_gemini_error(response).await;
    }
    if stream {
        translate_gemini_stream(response, model, Duration::from_secs(15)).await
    } else {
        translate_gemini_response(response, model).await
    }
}

async fn translate_gemini_error(response: Response) -> Response {
    let status = response.status();
    let code = gemini_status_name(status);
    let (_, body) = response.into_parts();
    let bytes = match to_bytes(body, 64 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => bytes::Bytes::new(),
    };
    let message = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_owned());
    gemini_error(status, code, message)
}

fn gemini_status_name(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "INVALID_ARGUMENT",
        StatusCode::UNAUTHORIZED => "UNAUTHENTICATED",
        StatusCode::FORBIDDEN => "PERMISSION_DENIED",
        StatusCode::NOT_FOUND => "NOT_FOUND",
        StatusCode::TOO_MANY_REQUESTS => "RESOURCE_EXHAUSTED",
        StatusCode::SERVICE_UNAVAILABLE => "UNAVAILABLE",
        _ => "INTERNAL",
    }
}

async fn translate_gemini_response(response: Response, model: String) -> Response {
    let (parts, body) = response.into_parts();
    let bytes = match to_bytes(body, 10 * 1024 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return gemini_error(
                StatusCode::BAD_GATEWAY,
                "INTERNAL",
                "upstream response body failed".into(),
            );
        }
    };
    let chat_response: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => return gemini_error(StatusCode::BAD_GATEWAY, "INTERNAL", error.to_string()),
    };
    let converted = busbar_translator::gemini::client::chat_response_to_gemini(&chat_response, &model);
    let mut result = Response::from_parts(parts, Body::from(converted.to_string()));
    result.headers_mut().insert(
        header::CONTENT_TYPE,
        "application/json".parse().expect("static header"),
    );
    result
}

async fn translate_gemini_stream(
    response: Response,
    model: String,
    keepalive: Duration,
) -> Response {
    use bytes::Bytes;
    let (parts, body) = response.into_parts();
    let mut stream = body.into_data_stream();
    let output = async_stream::stream! {
        let mut parser = SseParser::new();
        let mut chat = busbar_translator::gemini::client::ChatStreamToGemini::default();
        let timer = tokio::time::sleep(keepalive);
        tokio::pin!(timer);
        loop {
            let chunk = tokio::select! {
                chunk = stream.next() => chunk,
                _ = &mut timer => {
                    timer.as_mut().reset(tokio::time::Instant::now() + keepalive);
                    yield Ok::<Bytes, std::io::Error>(Bytes::from_static(GEMINI_KEEPALIVE_FRAME));
                    continue;
                }
            };
            let Some(chunk) = chunk else { break };
            match chunk {
                Ok(bytes) => {
                    for event in parser.push(&bytes) {
                        match translate_gemini_event(event, &mut chat, &model) {
                            GeminiFrame::Chunk(frame) => yield Ok::<Bytes, std::io::Error>(frame),
                            GeminiFrame::Skip => {}
                            // The envelope is the last frame: nothing after it is written.
                            GeminiFrame::Terminal(frame) => {
                                yield Ok(frame);
                                // The failure follows the error frame; accounting must see it.
                                while let Some(Ok(_)) = stream.next().await {}
                                return;
                            }
                        }
                    }
                }
                // The 200 is already committed: the only error shape left is the bare Google RPC
                // object the SDK decodes as an API error.
                Err(error) => {
                    yield Ok(build_stream_error(502, &error.to_string(), StreamErrorFormat::Gemini));
                    return;
                }
            }
        }
        for event in parser.finish() {
            match translate_gemini_event(event, &mut chat, &model) {
                GeminiFrame::Chunk(frame) => yield Ok::<Bytes, std::io::Error>(frame),
                GeminiFrame::Skip => {}
                GeminiFrame::Terminal(frame) => { yield Ok(frame); return; }
            }
        }
        if let Some(chunk) = chat.finish(&model) {
            yield Ok(Bytes::from(format!("data: {chunk}\n\n")));
        }
    };
    let mut result = Response::from_parts(parts, Body::from_stream(output));
    result.headers_mut().insert(
        header::CONTENT_TYPE,
        "text/event-stream".parse().expect("static header"),
    );
    result
}

/// What one relayed OpenAI event becomes on the Gemini wire.
enum GeminiFrame {
    Chunk(bytes::Bytes),
    Skip,
    /// A provider-injected error event: the envelope ends the turn.
    Terminal(bytes::Bytes),
}

fn translate_gemini_event(
    event: SseEvent,
    chat: &mut busbar_translator::gemini::client::ChatStreamToGemini,
    model: &str,
) -> GeminiFrame {
    // The OpenAI sentinel is dropped: the envelope or the end of the stream is the only terminal.
    if event.is_done() {
        return GeminiFrame::Skip;
    }
    if let Some((status, message)) = detect_inband_error(event.data.as_bytes()) {
        return GeminiFrame::Terminal(build_stream_error(
            status,
            &message,
            StreamErrorFormat::Gemini,
        ));
    }
    if let Ok(value) = serde_json::from_str::<Value>(&event.data)
        && let Some(chunk) = chat.chunk(&value, model)
    {
        return GeminiFrame::Chunk(bytes::Bytes::from(format!("data: {chunk}\n\n")));
    }
    GeminiFrame::Skip
}

fn gemini_error(status: StatusCode, code: &str, message: String) -> Response {
    (
        status,
        axum::Json(json!({"error":{"code":status.as_u16(),"message":message,"status":code}})),
    )
        .into_response()
}

#[cfg(test)]
#[path = "gemini_http_ports_b.rs"]
mod ports_b;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use bytes::Bytes;
    use futures::StreamExt;

    // go: internal/handlers/chat/gemini_v1beta_test.go::TestGeminiStreamGenerateContent_KeepAliveIsEmptyFrame
    #[tokio::test]
    async fn keepalive_is_empty_sse_frame_during_stalled_stream() {
        let body = Body::from_stream(futures::stream::pending::<Result<Bytes, std::io::Error>>());
        let response = Response::new(body);
        let response =
            translate_gemini_stream(response, "gemini-test".into(), Duration::from_millis(1)).await;
        let mut stream = response.into_body().into_data_stream();
        let frame = tokio::time::timeout(Duration::from_millis(100), stream.next())
            .await
            .expect("keepalive arrives")
            .expect("stream stays open")
            .expect("stream chunk");
        assert_eq!(&frame[..], b"\n\n");
    }

    #[tokio::test]
    async fn a_failed_stream_reaches_a_gemini_client_as_an_error() {
        let body = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"half\"}}]}\n\n",
            "data: {\"error\":{\"message\":\"upstream stream ended before it finished\",\"type\":\"server_error\",\"code\":\"upstream_error\"}}\n\ndata: [DONE]\n\n",
        );
        let response = translate_gemini_stream(Response::new(Body::from(body)), "m".into(), Duration::from_secs(9)).await;
        let answer = axum::body::to_bytes(response.into_body(), 9999).await.expect("stream");
        let text = std::str::from_utf8(&answer).expect("text");
        assert!(text.contains("half") && text.contains("\"error\""), "{text}");
        assert!(!text.contains("finishReason"), "{text}");
    }
    /// OpenAI streams a call's arguments in pieces; a Gemini client gets one whole call, also from
    /// a provider that ends the stream without a finish reason.
    #[tokio::test]
    async fn a_streamed_tool_call_reaches_a_gemini_client_whole() {
        let pieces = [
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"weather","arguments":""}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"city\":"}},{"index":1,"id":"call_2","function":{"name":"time","arguments":"{}"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"Paris\"}"}}]}}]}"#,
        ];
        for end in [r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#, "data: [DONE]"] {
            let body: String = pieces.iter().map(|piece| format!("data: {piece}\n\n")).chain([format!("{end}\n\n")]).collect();
            let response = translate_gemini_stream(Response::new(Body::from(body)), "m".into(), Duration::from_secs(9)).await;
            let answer = axum::body::to_bytes(response.into_body(), 9999).await.expect("stream");
            let frames: Vec<Value> = std::str::from_utf8(&answer).expect("text").lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .map(|data| serde_json::from_str(data).expect("frame"))
                .collect();
            assert_eq!(frames.len(), 1, "{frames:?}");
            assert_eq!(frames[0]["candidates"][0]["content"]["parts"], serde_json::json!([
                {"functionCall": {"id": "call_1", "name": "weather", "args": {"city": "Paris"}}},
                {"functionCall": {"id": "call_2", "name": "time", "args": {}}},
            ]));
            assert_eq!(frames[0]["candidates"][0]["finishReason"], "STOP");
        }
    }
}
