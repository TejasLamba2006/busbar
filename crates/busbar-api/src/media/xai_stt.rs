//! xAI file transcription (Go `xai_stt.go`, upstream `transcribeXai`): multipart with the model part
//! first and the file part last, posted to the connection's base URL (or the registry's STT URL).

use axum::{
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::Value;

use super::{media_error, multipart_filename, parse_multipart};
use crate::ApiState;

const DEFAULT_URL: &str = "https://api.x.ai/v1/stt";
const MAX_AUDIO_BYTES: usize = 25 << 20;
const FAILED: &str = "xAI transcription request failed";
const NO_TRANSCRIPT: &str = "xAI did not return a transcript";
const FORMAT_REFUSAL: &str =
    "xAI file transcription supports json, text, and verbose_json without streaming";
/// Vendor fields forwarded upstream in upstream's append order; `keyterm` and `redact` repeat.
const PARAMS: [&str; 10] = [
    "language",
    "format",
    "multichannel",
    "channels",
    "diarize",
    "filler_words",
    "vad_threshold",
    "show_redacted_text",
    "keyterm",
    "redact",
];
/// Statuses that end the request instead of burning the remaining accounts.
const CLIENT_ERRORS: [u16; 5] = [400, 413, 415, 422, 504];

struct Form {
    response_format: String,
    stream: Vec<String>,
    timestamps: Vec<String>,
    values: Vec<(&'static str, String)>,
    file: Vec<u8>,
    filename: String,
}

fn parse(body: &[u8], content_type: &str) -> Result<Form, Response> {
    let fields = parse_multipart(body, content_type)
        .ok_or_else(|| media_error(StatusCode::BAD_REQUEST, "expected multipart/form-data"))?;
    let mut form = Form {
        response_format: "json".into(),
        stream: Vec::new(),
        timestamps: Vec::new(),
        values: Vec::new(),
        file: Vec::new(),
        filename: multipart_filename(body, content_type, "file").unwrap_or("audio.wav").to_owned(),
    };
    let text = |value: &[u8]| String::from_utf8_lossy(value).trim().to_owned();
    for (name, value) in &fields {
        match name.as_str() {
            "file" => form.file = value.clone(),
            "timestamp_granularities" | "timestamp_granularities[]" => form.timestamps.push(text(value)),
            "response_format" => form.response_format = text(value),
            "stream" => form.stream.push(text(value)),
            other => {
                if let Some(param) = PARAMS.iter().find(|param| **param == other) {
                    form.values.push((param, String::from_utf8_lossy(value).into_owned()));
                }
            }
        }
    }
    Ok(form)
}

fn validate(form: &Form) -> Result<(), Response> {
    let refuse = |message: String| Err(media_error(StatusCode::BAD_REQUEST, message));
    if !matches!(form.response_format.as_str(), "json" | "text" | "verbose_json") {
        return refuse(FORMAT_REFUSAL.into());
    }
    if form.stream.len() == 1 && form.stream[0] == "true" {
        return refuse(FORMAT_REFUSAL.into());
    }
    if form.timestamps.iter().any(|value| value != "word") {
        return refuse("xAI file transcription supports word timestamps".into());
    }
    for key in PARAMS {
        let values: Vec<&String> = form.values.iter().filter(|(name, _)| *name == key).map(|(_, value)| value).collect();
        let repeatable = matches!(key, "keyterm" | "redact");
        if (!repeatable && values.len() > 1) || values.iter().any(|value| value.trim().is_empty()) {
            return refuse(format!("Invalid xAI transcription parameter: {key}"));
        }
    }
    if form.file.is_empty() {
        return refuse("Expected a non-empty audio file".into());
    }
    if form.file.len() > MAX_AUDIO_BYTES {
        return Err(media_error(StatusCode::PAYLOAD_TOO_LARGE, "Audio exceeds 25 MiB"));
    }
    Ok(())
}

pub(super) async fn transcribe(
    state: &ApiState,
    body: &[u8],
    headers: &HeaderMap,
    content_type: &str,
    model: &str,
    target_connection: &str,
) -> Response {
    let Some(config) = busbar_providers::registry::get("xai") else {
        return media_error(StatusCode::BAD_GATEWAY, FAILED);
    };
    let connections = match crate::media::forward::media_connections(state, "xai", "stt", model) {
        Ok(connections) => connections,
        Err(message) => return media_error(StatusCode::NOT_FOUND, message),
    };
    let pinned = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .or_else(|| (!target_connection.is_empty()).then_some(target_connection));
    let connections: Vec<_> = connections
        .into_iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
        .collect();
    if connections.is_empty() {
        return media_error(StatusCode::NOT_FOUND, "no active connections for provider: xai");
    }
    let form = match parse(body, content_type).and_then(|form| validate(&form).map(|()| form)) {
        Ok(form) => form,
        Err(refusal) => return refusal,
    };

    let mut last = None;
    for connection in connections {
        let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        let key = data
            .get("apiKey")
            .and_then(Value::as_str)
            .or_else(|| data.get("accessToken").and_then(Value::as_str))
            .unwrap_or_default();
        if key.is_empty() {
            last = Some(media_error(StatusCode::UNAUTHORIZED, "no API key found for xai"));
            if pinned.is_some() {
                break;
            }
            continue;
        }
        let url = data
            .get("baseUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|custom| !custom.is_empty())
            .map(|custom| custom.trim_end_matches('/'))
            .or(config.stt_url)
            .unwrap_or(DEFAULT_URL)
            .to_owned();
        let boundary = "----busbar-xai-stt";
        let mut payload = Vec::new();
        let mut part = |name: &str, value: &str| {
            payload.extend_from_slice(
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
            );
        };
        part("model", model);
        for key in PARAMS {
            for (_, value) in form.values.iter().filter(|(name, _)| *name == key) {
                part(key, value);
            }
        }
        payload.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n",
                form.filename
            )
            .as_bytes(),
        );
        payload.extend_from_slice(&form.file);
        payload.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        crate::media::meter::note_connection(&connection);
        let client = match crate::media::forward_conn::connection_client(state, "xai", &data, config.local_by_design, &url) {
            Ok(client) => client,
            Err(message) => {
                last = Some(media_error(StatusCode::BAD_GATEWAY, message));
                continue;
            }
        };
        let mut request = client
            .post(&url)
            .timeout(std::time::Duration::from_secs(60))
            .header(header::CONTENT_TYPE, format!("multipart/form-data; boundary={boundary}"))
            .header(config.auth_header.unwrap_or("Authorization"), format!("Bearer {key}"));
        for (name, value) in config.static_headers {
            request = request.header(*name, *value);
        }
        let Ok(response) = request.body(payload).send().await else {
            last = Some(media_error(StatusCode::BAD_GATEWAY, FAILED));
            if pinned.is_some() {
                break;
            }
            continue;
        };
        let upstream_status = response.status().as_u16();
        let Ok(bytes) = response.bytes().await else {
            last = Some(media_error(StatusCode::BAD_GATEWAY, FAILED));
            if pinned.is_some() {
                break;
            }
            continue;
        };
        if !(200..300).contains(&upstream_status) {
            let status = if (400..600).contains(&upstream_status) { upstream_status } else { 502 };
            let client_error = CLIENT_ERRORS.contains(&upstream_status);
            if !client_error && !crate::media::is_probe() {
                let message = String::from_utf8_lossy(&bytes[..bytes.len().min(300)]).into_owned();
                let classification = busbar_providers::errors::classify_error_for_provider(
                    upstream_status,
                    &message,
                    0,
                    "xai",
                    Some(&bytes),
                );
                if classification.should_fallback {
                    let _ = state.repo.lock_connection_model(
                        &connection.id,
                        model,
                        (classification.cooldown_ms / 1000).max(1) as i64,
                        classification.new_backoff_level as i64,
                    );
                }
            }
            last = Some(media_error(StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY), FAILED));
            if pinned.is_some() || client_error {
                break;
            }
            continue;
        }
        let Some(mut data) = serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object) else {
            last = Some(media_error(StatusCode::BAD_GATEWAY, NO_TRANSCRIPT));
            if pinned.is_some() {
                break;
            }
            continue;
        };
        let Some(text) = data.get("text").and_then(Value::as_str).map(str::to_owned) else {
            last = Some(media_error(StatusCode::BAD_GATEWAY, NO_TRANSCRIPT));
            if pinned.is_some() {
                break;
            }
            continue;
        };
        crate::media::stt::finish_success(state, &connection, model);
        return match form.response_format.as_str() {
            "text" => (StatusCode::OK, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], text).into_response(),
            format => {
                if format == "verbose_json"
                    && let Some(words) = data.get_mut("words").and_then(Value::as_array_mut)
                {
                    for word in words {
                        if let Some(label) = word.get("text").and_then(Value::as_str).map(str::to_owned)
                            && let Some(object) = word.as_object_mut()
                        {
                            object.insert("word".into(), Value::String(label));
                        }
                    }
                }
                axum::Json(data).into_response()
            }
        };
    }
    last.unwrap_or_else(|| media_error(StatusCode::BAD_GATEWAY, FAILED))
}
