//! Antigravity transcription: audio goes up as an `inlineData` part of a Cloud
//! Code `generateContent` request and the transcript comes back as the first
//! text part.

use axum::response::Response;
use base64::Engine;
use busbar_db::repo::ProviderConnection;
use serde_json::{Value, json};

use super::stt::{
    self, ANTIGRAVITY_USER_AGENT, ANTIGRAVITY_VERSION, SttError, TRANSCRIBE_INSTRUCTION,
    credential, detect_audio_mime, finish_success, first_candidate_text, lock_on_failure,
    parse_form, rotation, transcript_response,
};
use crate::ApiState;

const DEFAULT_BASE: &str = "https://daily-cloudcode-pa.googleapis.com";
const DEFAULT_MODEL: &str = "gemini-2.5-flash";
const MAX_RESPONSE: usize = 16 << 20;

pub(super) async fn transcribe(
    state: &ApiState,
    body: &[u8],
    content_type: &str,
    target_model: &str,
    pinned: Option<&str>,
) -> Result<Response, SttError> {
    let form = parse_form(body, content_type).await?;
    if form.audio.is_empty() {
        return Err(SttError::bad_gateway("missing required field: file"));
    }
    let model = if form.model.is_empty() {
        target_model
    } else {
        &form.model
    };
    let model = if matches!(model, "" | "antigravity" | "stt") {
        DEFAULT_MODEL
    } else {
        model
    };
    let model = busbar_translator::gemini::antigravity::normalize_antigravity_model(
        model.rsplit('/').next().unwrap_or(model),
    );
    let connections = rotation(state, "antigravity", "stt", pinned, &model)?;
    if connections.is_empty() {
        return Err(SttError::bad_gateway(
            "no active connection for antigravity",
        ));
    }
    let mut last = None;
    for connection in &connections {
        match try_connection(state, connection, &form, &model).await {
            Ok(response) => return Ok(response),
            Err(error) => {
                let stop = error.stop || pinned.is_some();
                last = Some(error);
                if stop {
                    break;
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| SttError::bad_gateway("no active connection for antigravity")))
}

async fn try_connection(
    state: &ApiState,
    connection: &ProviderConnection,
    form: &stt::Form,
    model: &str,
) -> Result<Response, SttError> {
    let data = super::forward_conn::refreshed_data(state, connection, false).await;
    let token = credential(&data);
    if token.is_empty() {
        return Err(SttError::bad_gateway(format!(
            "no API key found for antigravity connection {}",
            connection.id
        )));
    }
    let project = data
        .get("projectId")
        .and_then(Value::as_str)
        .or_else(|| {
            data.pointer("/providerSpecificData/projectId")
                .and_then(Value::as_str)
        })
        .filter(|project| !project.is_empty())
        .ok_or_else(|| {
            SttError::bad_gateway(
                "antigravity: no project ID — onboard the account in Antigravity (antigravity.google) then re-login",
            )
        })?;
    let mime = detect_audio_mime(&form.filename);
    let mut instruction = if form.field("prompt").is_empty() {
        TRANSCRIBE_INSTRUCTION.to_owned()
    } else {
        form.field("prompt").to_owned()
    };
    if !form.field("language").is_empty() {
        instruction.push_str(&format!(" Language: {}.", form.field("language")));
    }
    let payload = json!({
        "project": project,
        "model": model,
        "userAgent": "antigravity",
        "requestId": format!("stt-{}", chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()),
        "request": {
            "contents": [{"role": "user", "parts": [
                {"text": instruction},
                {"inlineData": {
                    "mimeType": mime,
                    "data": base64::engine::general_purpose::STANDARD.encode(&form.audio),
                }},
            ]}],
            "generationConfig": {"temperature": 0.0},
        },
    });
    let base = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .or_else(|| busbar_providers::registry::get("antigravity").and_then(|config| config.base_url))
        .unwrap_or(DEFAULT_BASE)
        .trim_end_matches('/');
    let endpoint = format!("{base}/v1internal:generateContent");
    crate::media::meter::note_connection(connection);
    let client = super::forward_conn::connection_client(state, &connection.provider, &data, false, &endpoint)
        .map_err(SttError::bad_gateway)?;
    let response = client
        .post(&endpoint)
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .header("User-Agent", ANTIGRAVITY_USER_AGENT)
        .header("X-Client-Name", "antigravity")
        .header("X-Client-Version", ANTIGRAVITY_VERSION)
        .body(payload.to_string())
        .send()
        .await
        .map_err(|error| {
            SttError::bad_gateway(format!("antigravity stt request failed: {error}"))
        })?;
    let status = response.status().as_u16();
    let raw = response
        .bytes()
        .await
        .map_err(|error| SttError::bad_gateway(format!("read response: {error}")))?;
    let raw = &raw[..raw.len().min(MAX_RESPONSE)];
    if status != 200 {
        let text = String::from_utf8_lossy(&raw[..raw.len().min(500)]);
        let retryable = lock_on_failure(state, connection, model, status, &text, raw);
        let error = SttError::bad_gateway(format!(
            "antigravity stt failed with status {status}: {}",
            String::from_utf8_lossy(&raw[..raw.len().min(300)])
        ));
        return Err(if retryable { error } else { error.stopping() });
    }
    let parsed: Value = serde_json::from_slice(raw).map_err(|error| {
        SttError::bad_gateway(format!("unmarshal gemini stt response: {error}"))
    })?;
    let unwrapped = busbar_translator::gemini::antigravity::unwrap_antigravity_response(&parsed);
    let transcript = first_candidate_text(&unwrapped);
    finish_success(state, connection, model);
    Ok(transcript_response(
        &transcript,
        form.field("response_format"),
    ))
}

#[cfg(test)]
#[path = "stt_antigravity_test.rs"]
mod stt_antigravity_test;
