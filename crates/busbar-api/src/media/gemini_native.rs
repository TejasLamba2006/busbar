use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::ApiState;

pub(crate) async fn dispatch(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    model: &str,
    endpoint: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Option<Response> {
    let target = busbar_chat::resolution::resolve_model_for_request(&state.chat, model, memo).ok()?;
    if busbar_providers::models::resolve_provider_alias(&target.provider) != "gemini"
        || !matches!(
            endpoint,
            "/v1/images/edits"
                | "/images/edits"
                | "/v1/audio/speech"
                | "/audio/speech"
        )
    {
        return None;
    }
    Some(native_request(state, memo, &target.model, endpoint, body, headers).await)
}

async fn native_request(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    model: &str,
    endpoint: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Response {
    let Some(payload) = native_payload(endpoint, model, body).await else {
        if endpoint.contains("images/") || endpoint.contains("audio/speech") {
            return native_error(
                StatusCode::BAD_REQUEST,
                "missing required field: prompt or input",
            );
        }
        return native_error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let (path, payload) = match payload {
        Ok(payload) => payload,
        Err(message) => return native_error(StatusCode::BAD_REQUEST, message),
    };
    let service_kind = if endpoint.contains("audio/speech") {
        "tts"
    } else {
        "image"
    };
    let connections = match crate::media::forward::media_connections_for_request(state, memo, "gemini", service_kind, model, crate::media::forward::pinned_header(headers)) {
        Ok(connections) => connections,
        Err(message) => return native_error(StatusCode::NOT_FOUND, message),
    };
    let pinned = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty());
    let mut last_error = None;
    for connection in connections
        .into_iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
    {
        let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        let api_key = data
            .get("apiKey")
            .and_then(Value::as_str)
            .or_else(|| data.get("accessToken").and_then(Value::as_str))
            .unwrap_or_default();
        if api_key.is_empty() {
            last_error = Some(native_error(StatusCode::UNAUTHORIZED, "no API key found"));
            if pinned.is_some() {
                break;
            }
            continue;
        }
        let config = busbar_providers::registry::get("gemini");
        let conn_base = data
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let cfg_base = config.and_then(|value| value.base_url).unwrap_or_default();
        let base = super::embeddings::gemini_native_base_from(conn_base, cfg_base);
        let model = super::embeddings::strip_gemini_provider_prefix(model);
        let model = if endpoint.contains("audio/speech") {
            tts_model_id(model)
        } else {
            model
        };
        let model = if model.is_empty() {
            "gemini-2.5-flash-preview-tts"
        } else {
            model
        };
        let url = format!(
            "{base}/models/{}:{path}",
            url::form_urlencoded::byte_serialize(model.as_bytes()).collect::<String>()
        );
        if let Err(message) = super::forward::validate_target_url(&url).await {
            return native_error(StatusCode::FORBIDDEN, message);
        }
        let local_by_design = config.is_some_and(|value| value.local_by_design);
        crate::media::meter::note_connection(&connection);
        let client = match crate::media::forward_conn::connection_client(state, "gemini", &data, local_by_design, &url) {
            Ok(client) => client,
            Err(message) => {
                last_error = Some(native_error(StatusCode::BAD_GATEWAY, message));
                if pinned.is_some() {
                    break;
                }
                continue;
            }
        };
        let response = client
            .post(&url)
            .header("content-type", "application/json")
            .header("x-goog-api-key", api_key)
            .json(&payload)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(_) => {
                last_error = Some(native_error(
                    StatusCode::BAD_GATEWAY,
                    "Gemini native request failed",
                ));
                if pinned.is_some() {
                    break;
                }
                continue;
            }
        };
        let status =
            StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let bytes = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(_) => {
                return native_error(
                    StatusCode::BAD_GATEWAY,
                    "Gemini native response read failed",
                );
            }
        };
        if !status.is_success() {
            let message = String::from_utf8_lossy(&bytes[..bytes.len().min(500)]).into_owned();
            let classification = busbar_providers::errors::classify_error_for_provider(
                status.as_u16(),
                &message,
                0,
                "gemini",
                Some(&bytes),
            );
            if classification.should_fallback && pinned.is_none() {
                let _ = state.repo.lock_connection_model(
                    &connection.id,
                    &target_model_for_lock(endpoint, model),
                    classification.cooldown_ms.div_ceil(1000).max(1) as i64,
                    classification.new_backoff_level as i64,
                );
                last_error = Some(native_error(
                    status,
                    format!(
                        "gemini media failed with status {}: {message}",
                        status.as_u16()
                    ),
                ));
                continue;
            }
            return native_error(
                status,
                format!(
                    "gemini media failed with status {}: {message}",
                    status.as_u16()
                ),
            );
        }
        let result = gemini_result(&bytes, endpoint);
        crate::media::stt::finish_success(
            state,
            &connection,
            &target_model_for_lock(endpoint, model),
        );
        return result;
    }
    last_error
        .unwrap_or_else(|| native_error(StatusCode::NOT_FOUND, "no active connection for gemini"))
}

async fn native_payload(
    endpoint: &str,
    model: &str,
    body: &[u8],
) -> Option<Result<(&'static str, Value), String>> {
    let request: Value = serde_json::from_slice(body).ok()?;
    match endpoint {
        "/v1/images/edits" | "/images/edits" => {
            let prompt = request.get("prompt")?.as_str()?.trim();
            if prompt.is_empty() {
                return None;
            }
            let mut parts = Vec::new();
            for reference in request
                .get("images")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .chain(request.get("image"))
            {
                let Some(reference) = reference.as_str() else {
                    continue;
                };
                if let Some(value) = reference
                    .strip_prefix("data:")
                    .and_then(gemini_image_reference)
                {
                    parts.push(value);
                } else if reference.starts_with("https://") || reference.starts_with("http://") {
                    let encoded =
                        match super::images::vision_image_download::resolve_base64(reference).await
                        {
                            Ok(value) => value,
                            Err(message) => return Some(Err(message)),
                        };
                    let mime = reference
                        .split('?')
                        .next()
                        .unwrap_or(reference)
                        .rsplit_once('.')
                        .map(|(_, ext)| match ext.to_ascii_lowercase().as_str() {
                            "jpg" | "jpeg" => "image/jpeg",
                            "webp" => "image/webp",
                            "gif" => "image/gif",
                            _ => "image/png",
                        })
                        .unwrap_or("image/png");
                    parts.push(json!({"inlineData":{"mimeType":mime,"data":encoded}}));
                } else if let Some(value) = gemini_image_reference(reference) {
                    parts.push(value);
                }
            }
            parts.push(json!({"text":prompt}));
            Some(Ok((
                "generateContent",
                json!({"contents":[{"parts":parts}],"generationConfig":{"responseModalities":["TEXT","IMAGE"]}}),
            )))
        }
        "/v1/audio/speech" | "/audio/speech" => {
            let input = request.get("input")?.as_str()?;
            if input.trim().is_empty() {
                return None;
            }
            let voice = tts_voice(
                request
                    .get("voice")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
                model,
            );
            Some(Ok(("generateContent", tts_payload(input, &voice))))
        }
        _ => None,
    }
}

/// The voice used when the client names none: the vendor's documented example voice.
const TTS_DEFAULT_VOICE: &str = "Kore";

/// The prebuilt voice for one request: the OpenAI `voice` wins unless it is a placeholder
/// (alloy/default/empty), in which case the model id's voice segment (`model/voice`) is honoured,
/// then the default (Go `geminiTTSVoice`).
fn tts_voice(voice: &str, model: &str) -> String {
    let voice = voice.trim();
    if !matches!(voice, "" | "alloy" | "default") {
        return voice.to_owned();
    }
    match model.split_once('/') {
        Some((_, after)) if !after.trim().is_empty() => after.trim().to_owned(),
        _ => TTS_DEFAULT_VOICE.to_owned(),
    }
}

/// A `model/voice` id back to the bare model the native route addresses (Go `geminiTTSModelID`).
fn tts_model_id(model: &str) -> &str {
    match model.split_once('/') {
        Some((before, _)) if !before.is_empty() => before,
        _ => model,
    }
}

/// The native generateContent body for one utterance (Go `geminiTTSPayload`).
fn tts_payload(input: &str, voice: &str) -> Value {
    json!({"contents":[{"parts":[{"text":input}]}],"generationConfig":{"responseModalities":["AUDIO"],"speech_config":{"voice_config":{"prebuilt_voice_config":{"voice_name":voice}}}}})
}

fn target_model_for_lock(endpoint: &str, model: &str) -> String {
    if endpoint.contains("audio/speech") {
        tts_model_id(model).to_owned()
    } else {
        model.to_owned()
    }
}

fn gemini_image_reference(value: &str) -> Option<Value> {
    if let Some(data) = value.strip_prefix("data:") {
        let (mime, data) = data.split_once(";base64,")?;
        return (mime.starts_with("image/") && !data.is_empty())
            .then(|| json!({"inlineData":{"mimeType":mime,"data":data}}));
    }
    if !value.starts_with("http") && value.len() > 100 {
        return Some(json!({"inlineData":{"mimeType":"image/png","data":value}}));
    }
    None
}

fn gemini_result(body: &[u8], endpoint: &str) -> Response {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return native_error(StatusCode::BAD_GATEWAY, "invalid Gemini native response");
    };
    let parts = value
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if endpoint.contains("audio/speech") {
        let encoded = parts
            .iter()
            .find_map(|part| part.pointer("/inlineData/data").and_then(Value::as_str));
        let Some(encoded) = encoded else {
            return native_error(StatusCode::BAD_GATEWAY, "gemini returned no audio");
        };
        use base64::Engine;
        let audio = match base64::engine::general_purpose::STANDARD.decode(encoded) {
            Ok(audio) => audio,
            Err(error) => {
                return native_error(
                    StatusCode::BAD_GATEWAY,
                    format!("decode gemini audio: {error}"),
                );
            }
        };
        return ([(axum::http::header::CONTENT_TYPE, "audio/wav")], audio).into_response();
    }
    let data: Vec<Value> = parts.iter().filter_map(|part| {
        let image = part.get("inlineData")?;
        let encoded = image.get("data")?.as_str()?;
        (!encoded.is_empty()).then(|| json!({"b64_json":encoded,"mime_type":image.get("mimeType").and_then(Value::as_str)}))
    }).collect();
    Json(json!({"created":chrono::Utc::now().timestamp(),"data":data,"output_format":"png"}))
        .into_response()
}

fn native_error(status: StatusCode, message: impl Into<String>) -> Response {
    let message = message.into();
    (status, Json(json!({"error":{"message":message,"type":"invalid_request_error","code":"bad_request"}}))).into_response()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{Router, body::Bytes, extract::State, http::Uri, routing::post};

    use super::*;
    use crate::media::{
        embeddings::{gemini_native_base, gemini_openai_embeddings_url},
        test_support::{post as post_to, seed_connection, serve, state},
    };

    type Seen = Arc<Mutex<Option<(String, HeaderMap, Vec<u8>)>>>;

    /// Serves `reply` (JSON) on every path and records the last request's path, headers and body.
    async fn upstream(reply: &'static str) -> (std::net::SocketAddr, Seen) {
        let seen: Seen = Arc::default();
        let address = serve(
            Router::new()
                .fallback(post(
                    move |State(seen): State<Seen>, uri: Uri, headers: HeaderMap, body: Bytes| async move {
                        *seen.lock().unwrap() = Some((uri.path().to_owned(), headers, body.to_vec()));
                        ([("content-type", "application/json")], reply)
                    },
                ))
                .with_state(seen.clone()),
        )
        .await;
        (address, seen)
    }

    // go: internal/handlers/media/gemini_native_test.go::TestGeminiNativeBaseNormalization
    #[test]
    fn native_base_normalizes_every_stored_spelling() {
        const HOST: &str = "https://generativelanguage.googleapis.com";
        let cases = [
            ("registry chat base", format!("{HOST}/v1beta/openai/chat/completions"), format!("{HOST}/v1beta")),
            ("bare host", HOST.to_owned(), format!("{HOST}/v1beta")),
            ("slash v1", format!("{HOST}/v1"), format!("{HOST}/v1beta")),
            ("slash v1beta", format!("{HOST}/v1beta"), format!("{HOST}/v1beta")),
            ("v1beta openai", format!("{HOST}/v1beta/openai"), format!("{HOST}/v1beta")),
            ("v1beta chat completions (chat-lane completed)", format!("{HOST}/v1beta/chat/completions"), format!("{HOST}/v1beta")),
            ("v1 chat completions (chat-lane completed)", format!("{HOST}/v1/chat/completions"), format!("{HOST}/v1beta")),
            ("embeddings stored", format!("{HOST}/v1beta/openai/embeddings"), format!("{HOST}/v1beta")),
            ("trailing slash", format!("{HOST}/v1beta/openai/chat/completions/"), format!("{HOST}/v1beta")),
            ("empty", String::new(), String::new()),
            ("relay prefix kept", "https://relay.example.com/proxy/v1beta/openai/chat/completions".into(), "https://relay.example.com/proxy/v1beta".into()),
            ("relay version forced to v1beta", "https://relay.example.com/v1/chat/completions".into(), "https://relay.example.com/v1beta".into()),
            ("relay bare host", "https://relay.example.com".into(), "https://relay.example.com/v1beta".into()),
        ];
        for (name, input, want) in cases {
            assert_eq!(gemini_native_base(&input), want, "{name}: {input:?}");
        }
    }

    // go: internal/handlers/media/gemini_native_test.go::TestGeminiOpenAIEmbeddingsURLNormalization
    #[test]
    fn openai_embeddings_url_normalizes_every_stored_spelling() {
        const HOST: &str = "https://generativelanguage.googleapis.com";
        let want = format!("{HOST}/v1beta/openai/embeddings");
        for (name, input) in [
            ("registry chat base", format!("{HOST}/v1beta/openai/chat/completions")),
            ("bare host", HOST.to_owned()),
            ("slash v1", format!("{HOST}/v1")),
            ("embeddings stored (no doubling)", format!("{HOST}/v1beta/openai/embeddings")),
        ] {
            assert_eq!(gemini_openai_embeddings_url(&input), want, "{name}: {input:?}");
        }
    }

    // go: internal/handlers/media/gemini_native_test.go::TestGeminiTTSHelpers
    #[test]
    fn tts_helpers_resolve_voice_model_and_payload() {
        assert_eq!(tts_voice("Kore", "gemini-2.5-flash-preview-tts"), "Kore");
        assert_eq!(
            tts_voice("alloy", "gemini-2.5-flash-preview-tts"),
            TTS_DEFAULT_VOICE,
            "alloy is a placeholder"
        );
        assert_eq!(tts_voice("", "gemini-2.5-flash-preview-tts/Puck"), "Puck");
        assert_eq!(tts_model_id("gemini-2.5-flash-preview-tts/Puck"), "gemini-2.5-flash-preview-tts");
        let body = tts_payload("hello", "Kore");
        assert_eq!(body["generationConfig"]["responseModalities"], json!(["AUDIO"]), "{body}");
        assert_eq!(
            body["generationConfig"]["speech_config"]["voice_config"]["prebuilt_voice_config"]["voice_name"],
            "Kore",
            "{body}"
        );
    }

    // go: internal/handlers/media/gemini_native_test.go::TestHandleGeminiImage_NativePathFromHostOnlyBase
    #[tokio::test]
    async fn image_native_path_from_host_only_base() {
        let (address, seen) = upstream(
            r#"{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"image/png","data":"QUJD"}}]}}]}"#,
        )
        .await;
        let (_dir, state) = state();
        seed_connection(
            &state,
            "conn-gm-host",
            "gemini",
            "apikey",
            1,
            json!({"apiKey": "key-host", "baseUrl": format!("http://{address}")}),
        );
        let (status, _, body) = post_to(
            crate::media::images::routes(),
            &state,
            "/images/generations",
            "application/json",
            br#"{"model":"gemini/gemini-3.1-flash-image-preview","prompt":"a cat"}"#.to_vec(),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let (path, headers, _) = seen.lock().unwrap().clone().unwrap();
        assert_eq!(path, "/v1beta/models/gemini-3.1-flash-image-preview:generateContent");
        assert_eq!(headers["x-goog-api-key"], "key-host");
        assert!(headers.get("authorization").is_none(), "no Authorization on the native lane");
    }

    // go: internal/handlers/media/gemini_native_test.go::TestHandleGeminiTTS_NativeLane
    #[tokio::test]
    async fn tts_native_lane() {
        // "hello" base64 = aGVsbG8=
        let (address, seen) = upstream(
            r#"{"candidates":[{"content":{"parts":[{"inlineData":{"mimeType":"audio/wav","data":"aGVsbG8="}}]}}]}"#,
        )
        .await;
        let (_dir, state) = state();
        seed_connection(
            &state,
            "conn-gm-tts",
            "gemini",
            "apikey",
            1,
            json!({"apiKey": "key-tts", "baseUrl": format!("http://{address}/v1beta/openai/chat/completions")}),
        );
        let (status, _, body) = post_to(
            crate::media::audio::routes(),
            &state,
            "/v1/audio/speech",
            "application/json",
            br#"{"model":"gemini/gemini-2.5-flash-preview-tts","input":"hello world","voice":"Kore"}"#.to_vec(),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        assert_eq!(body, b"hello", "decoded audio");
        let (path, headers, sent) = seen.lock().unwrap().clone().unwrap();
        assert_eq!(path, "/v1beta/models/gemini-2.5-flash-preview-tts:generateContent");
        assert_eq!(headers["x-goog-api-key"], "key-tts");
        let sent: Value = serde_json::from_slice(&sent).expect("upstream body is JSON");
        assert_eq!(
            sent["generationConfig"]["speech_config"]["voice_config"]["prebuilt_voice_config"]["voice_name"],
            "Kore"
        );
    }

    // go: internal/handlers/media/gemini_native_test.go::TestHandleGeminiEmbeddings_SpellingsReachCorrectLane
    #[tokio::test]
    async fn embeddings_spellings_reach_the_openai_lane() {
        for (name, suffix) in [
            ("host only", ""),
            ("slash v1", "/v1"),
            ("already embeddings (no doubling)", "/v1beta/openai/embeddings"),
            ("registry chat base", "/v1beta/openai/chat/completions"),
        ] {
            let (address, seen) = upstream(
                r#"{"object":"list","data":[{"object":"embedding","index":0,"embedding":[0.1]}],"model":"text-embedding-004","usage":{"prompt_tokens":1,"total_tokens":1}}"#,
            )
            .await;
            let (_dir, state) = state();
            seed_connection(
                &state,
                "conn-gemini-sp",
                "gemini",
                "apikey",
                1,
                json!({"apiKey": "gemini-key", "baseUrl": format!("http://{address}{suffix}")}),
            );
            let (status, _, body) = post_to(
                crate::media::search::routes(),
                &state,
                "/v1/embeddings",
                "application/json",
                br#"{"model":"gemini/text-embedding-004","input":"hi"}"#.to_vec(),
                &[],
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{name}: {}", String::from_utf8_lossy(&body));
            let (path, _, _) = seen.lock().unwrap().clone().unwrap();
            assert_eq!(path, "/v1beta/openai/embeddings", "{name}");
        }
    }
}
