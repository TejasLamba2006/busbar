use super::super::{forward, gemini_native};
use crate::ApiState;

#[path = "xai_stt.rs"]
mod xai_stt;
use axum::{
    body::Body,
    http::{HeaderMap, StatusCode, header},
    Json,
    response::{IntoResponse, Response},
};
use base64::Engine;
use serde_json::{Value, json};
#[cfg(test)]
mod elevenlabs_stt_tests {
    use axum::{body::to_bytes, http::{header, StatusCode}};
    use serde_json::{Value, json};

    use super::{
        elevenlabs_additional_format, elevenlabs_additional_formats, elevenlabs_num_speakers,
        extract_elevenlabs_additional_format, elevenlabs_stt_form,
    };

    #[test]
    // go: internal/handlers/media/elevenlabs_stt_test.go::TestElevenLabsAdditionalFormatsMapping
    fn elevenlabs_additional_format_mapping_matches_response_contract() {
        let cases = [
            ("json", "", "", false),
            ("", "", "", false),
            ("ass", "", "", false),
            ("text", "", "", false),
            ("srt", "srt", "srt", true),
            ("vtt", "srt", "srt", true),
            ("SRT", "srt", "srt", true),
            ("verbose_json", "segmented_json", "segmented_json", false),
        ];
        for (input, want_wire, want_format, want_raw) in cases {
            let (format, raw) = elevenlabs_additional_format(input);
            let fields = [("response_format".to_owned(), input.as_bytes().to_vec())];
            let _form = elevenlabs_stt_form(&fields, "model", reqwest::multipart::Part::bytes(vec![1]));
            let wire = elevenlabs_additional_formats(input).unwrap_or_default();
            let expected_wire = if want_wire.is_empty() {
                String::new()
            } else {
                json!([{"format":want_wire}]).to_string()
            };
            assert_eq!(wire, expected_wire, "{input}");
            assert_eq!(format, want_format, "{input}");
            assert_eq!(raw, want_raw, "{input}");
        }
    }

    #[tokio::test]
    // go: internal/handlers/media/elevenlabs_stt_test.go::TestHandleSTT_ElevenLabs_ResponseFormats
    async fn elevenlabs_stt_formats_serve_real_renders_or_transcript_fallback() {
        let transcript = r#"{"text":"hello from scribe","language_code":"eng","language_probability":0.99,"words":[{"text":"hello"}]}"#;
        let cases = [
            ("srt", r#"{"additional_formats":[{"requested_format":"srt","content":"SUB"}]}"#, "text/plain", "SUB", false),
            ("srt", "{}", "text/plain", "hello from scribe", false),
            ("vtt", r#"{"additional_formats":[{"requested_format":"srt","content":"1\n00:00:00,100 --> 00:00:00,400\nhello, you\n"}]}"#, "text/plain", "WEBVTT\n\n1\n00:00:00.100 --> 00:00:00.400\nhello, you\n", false),
            ("verbose_json", r#"{"additional_formats":[{"requested_format":"segmented_json","content":"{\"segments\":[{\"text\":\"hello from scribe\",\"words\":[]}]}"}]}"#, "application/json", "hello from scribe", true),
            ("verbose_json", "{}", "application/json", "hello from scribe", false),
            ("text", "{}", "text/plain", "hello from scribe", false),
            ("json", "{}", "application/json", "hello from scribe", false),
        ];
        for (response_format, extras, content_type, expected_text, segments) in cases {
            let mut value: Value = serde_json::from_str(transcript).unwrap();
            let extra: Value = serde_json::from_str(extras).unwrap();
            if let Some(formats) = extra.get("additional_formats") {
                value["additional_formats"] = formats.clone();
            }
            let response = super::elevenlabs_stt_response(&value.to_string().into_bytes(), response_format);
            assert_eq!(response.status(), StatusCode::OK, "{response_format}");
            assert!(response.headers()[header::CONTENT_TYPE].to_str().unwrap().contains(content_type));
            let body = response.into_body();
            let bytes = to_bytes(body, usize::MAX).await.unwrap();
            if content_type == "text/plain" {
                assert_eq!(String::from_utf8(bytes.to_vec()).unwrap(), expected_text, "{response_format}");
            } else {
                let body: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(body["text"], expected_text, "{response_format}");
                assert_eq!(body.get("segments").is_some(), segments, "{response_format}");
                if segments {
                    assert_eq!(body["segments"][0]["text"], "hello from scribe");
                }
            }
        }
    }
    #[test]
    // go: internal/handlers/media/elevenlabs_stt_test.go::TestExtractElevenLabsAdditionalFormat
    fn elevenlabs_additional_format_extraction_matches_vendor_payloads() {
        for (body, format, expected) in [
            (r#"{}"#, "srt", None),
            (r#"{"additional_formats":[{"requested_format":"srt","content":"x"}]}"#, "", None),
            (r#"{"additional_formats":[{"requested_format":"srt","content":"SUB"}]}"#, "srt", Some(json!("SUB"))),
            (
                r#"{"additional_formats":[{"requested_format":"segmented_json","content":"{\"segments\":[{\"text\":\"hi you\",\"words\":[{\"text\":\"hi\",\"start\":0.1,\"end\":0.4},{\"text\":\"you\",\"start\":0.5,\"end\":0.9}]}]}"}]}"#,
                "segmented_json",
                Some(json!([{"id":0,"text":"hi you","start":0.1,"end":0.9}])),
            ),
            (r#"{"additional_formats":[{"requested_format":"segmented_json","content":"{oops"}]}"#, "segmented_json", None),
            (r#"{"additional_formats":[{"requested_format":"srt","content":5}]}"#, "srt", None),
        ] {
            let upstream: Value = serde_json::from_str(body).unwrap();
            assert_eq!(extract_elevenlabs_additional_format(&upstream, format), expected, "{body}");
        }
    }

    #[test]
    // go: internal/handlers/media/elevenlabs_stt_test.go::TestElevenLabsNumSpeakers
    fn elevenlabs_num_speakers_stays_within_vendor_bounds() {
        for (input, expected) in [
            ("", ""),
            ("0", ""),
            ("1", "1"),
            ("32", "32"),
            ("33", ""),
            ("-2", ""),
            ("2.5", ""),
            ("three", ""),
            ("1e3", ""),
        ] {
            assert_eq!(elevenlabs_num_speakers(input), expected, "{input}");
        }
    }
}

pub(super) async fn speech(
    state: &ApiState,
    body: &[u8],
    headers: &HeaderMap,
    query: Option<&str>,
) -> Option<Response> {
    let request: Value = serde_json::from_slice(body).ok()?;
    let requested = request.get("model").and_then(Value::as_str)?;
    let memo = state.chat.request_memo();
    let target = busbar_chat::resolution::resolve_model_for_request(&state.chat, requested, &memo).ok()?;
    let provider = busbar_providers::models::resolve_provider_alias(&target.provider);
    if provider == "gemini" {
        return gemini_native::dispatch(state, &memo, requested, "/v1/audio/speech", body, headers).await;
    }
    if !matches!(provider, "elevenlabs" | "fish-audio" | "xai") {
        return None;
    }
    let input = request
        .get("input")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if input.trim().is_empty() {
        return Some(media_error(
            StatusCode::BAD_REQUEST,
            "Missing required field: input",
        ));
    }
    let config = busbar_providers::registry::get(provider)?;
    if provider == "xai" {
        if target.model != "grok-tts" && !target.model.starts_with("grok-tts/") {
            return Some(media_error(StatusCode::BAD_REQUEST, "Unsupported Grok speech model"));
        }
        let codec = request
            .pointer("/output_format/codec")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|codec| !codec.is_empty())
            .or_else(|| {
                request
                    .get("response_format")
                    .and_then(Value::as_str)
                    .filter(|format| !format.is_empty() && *format != "json")
            })
            .unwrap_or("mp3");
        if !matches!(codec, "mp3" | "wav" | "pcm" | "mulaw" | "ulaw" | "alaw") {
            return Some(media_error(StatusCode::BAD_REQUEST, "Unsupported Grok speech output format"));
        }
    }
    let connections = match crate::media::forward::media_connections_for_request(state, &memo, provider, "tts", &target.model, crate::media::forward::pinned_header(headers)) {
        Ok(value) => value,
        Err(message) => return Some(media_error(StatusCode::NOT_FOUND, message)),
    };
    let pinned = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|v| v.to_str().ok())
        .filter(|v| !v.is_empty())
        .or_else(|| (!target.connection_id.is_empty()).then_some(target.connection_id.as_str()));
    let mut last = None;
    for connection in connections
        .iter()
        .filter(|c| pinned.is_none_or(|id| id == c.id))
    {
        if state
            .repo
            .is_connection_model_locked(&connection.id, &target.model)
            .unwrap_or(false)
        {
            continue;
        }
        let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        let key = data
            .get("apiKey")
            .and_then(Value::as_str)
            .or_else(|| data.get("accessToken").and_then(Value::as_str))
            .unwrap_or_default();
        if key.is_empty() && !config.no_auth {
            return Some(media_error(StatusCode::UNAUTHORIZED, "no API key found"));
        }
        let (url, payload, mime, format) =
            speech_request(provider, config, &data, &target.model, &request, input);
        if let Err(message) = forward::validate_target_url(&url).await {
            return Some(media_error(StatusCode::FORBIDDEN, message));
        }
        crate::media::meter::note_connection(connection);
        let client = match crate::media::forward_conn::connection_client(state, provider, &data, config.local_by_design, &url) {
            Ok(client) => client,
            Err(message) => {
                last = Some(media_error(StatusCode::BAD_GATEWAY, message));
                continue;
            }
        };
        let mut upstream = client.post(&url).json(&payload);
        if provider == "fish-audio" {
            let (model_id, _) = target.model.split_once('/').unwrap_or((&target.model, ""));
            let model_id = if matches!(model_id, "s2.1-pro-free" | "s2.1-pro" | "s2-pro" | "s1") {
                model_id
            } else {
                "s2.1-pro-free"
            };
            upstream = upstream.header("model", model_id);
        }
        if !key.is_empty() {
            let credential = if config.auth_scheme == Some(busbar_providers::registry::AuthScheme::Raw)
            {
                key.to_owned()
            } else {
                format!("Bearer {key}")
            };
            upstream = upstream.header(config.auth_header.unwrap_or("Authorization"), credential);
        }
        for (name, value) in config.static_headers {
            upstream = upstream.header(*name, *value);
        }
        let response = match upstream.send().await {
            Ok(v) => v,
            Err(e) => {
                last = Some(media_error(StatusCode::BAD_GATEWAY, e.to_string()));
                continue;
            }
        };
        let status = response.status();
        let bytes = match response.bytes().await {
            Ok(v) => v,
            Err(e) => {
                return Some(media_error(StatusCode::BAD_GATEWAY, e.to_string()));
            }
        };
        if !status.is_success() {
            let message = serde_json::from_slice::<Value>(&bytes)
                .ok()
                .and_then(|v| {
                    v.pointer("/detail/message")
                        .or_else(|| v.pointer("/error/message"))
                        .or_else(|| v.get("message"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_owned());
            let classification = busbar_providers::errors::classify_error_for_provider(
                status.as_u16(),
                &message,
                0,
                provider,
                Some(&bytes),
            );
            let retryable = provider != "elevenlabs"
                || !matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND | StatusCode::UNPROCESSABLE_ENTITY);
            if retryable && classification.should_fallback {
                let _ = state.repo.lock_connection_model(
                    &connection.id,
                    &target.model,
                    (classification.cooldown_ms / 1000).max(1) as i64,
                    classification.new_backoff_level as i64,
                );
            }
            last = Some(media_error(
                if provider == "elevenlabs" && status == StatusCode::UNPROCESSABLE_ENTITY {
                    StatusCode::BAD_REQUEST
                } else if status.is_client_error() {
                    status
                } else {
                    StatusCode::BAD_GATEWAY
                },
                if message.is_empty() {
                    format!("audio synthesis failed ({})", status.as_u16())
                } else {
                    message
                },
            ));
            if !retryable || pinned.is_some() {
                break;
            }
            continue;
        }
        let (audio, format, mime) = (bytes.to_vec(), format, mime);
        let query_response_format = query.and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find(|(key, _)| key == "response_format")
                .map(|(_, value)| value.into_owned())
        });
        let response_format = request
            .get("response_format")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or(query_response_format)
            .unwrap_or_default();
        let response = if response_format == "json" {
            (StatusCode::OK,[(header::CONTENT_TYPE,"application/json")],serde_json::to_vec(&json!({"audio":base64::engine::general_purpose::STANDARD.encode(&audio),"format":format})).unwrap_or_default()).into_response()
        } else {
            let length = audio.len().to_string();
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, mime),
                    (header::CONTENT_LENGTH, length.as_str()),
                ],
                Body::from(audio),
            )
                .into_response()
        };
        crate::media::stt::finish_success(state, connection, &target.model);
        return Some(response);
    }
    Some(last.unwrap_or_else(|| {
        media_error(
            StatusCode::NOT_FOUND,
            format!("no active connections for provider: {provider}"),
        )
    }))
}

fn elevenlabs_payload(input: &str, model_id: &str, request: &Value) -> Value {
    let mut payload = json!({"text": input, "model_id": model_id});
    if let Some(object) = payload.as_object_mut() {
        for field in [
            "language",
            "voice_settings",
            "seed",
            "apply_text_normalization",
            "previous_text",
            "next_text",
            "pronunciation_dictionary_locators",
        ] {
            if let Some(value) = request.get(field) {
                let target = if field == "language" {
                    "language_code"
                } else {
                    field
                };
                object.insert(target.to_owned(), value.clone());
            }
        }
    }
    payload
}

pub(super) fn speech_request(
    provider: &str,
    config: &busbar_providers::registry::ProviderConfig,
    data: &Value,
    model: &str,
    req: &Value,
    input: &str,
) -> (String, Value, &'static str, String) {
    let base = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .or(config.base_url)
        .unwrap_or("");
    match provider {
        "elevenlabs" => {
            let (mid, vid) = if let Some((mid, vid)) = model.split_once('/') {
                (mid, vid)
            } else if model.starts_with("eleven_") {
                (
                    model,
                    req.get("voice")
                        .and_then(Value::as_str)
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or("Rachel"),
                )
            } else {
                (
                    "eleven_flash_v2_5",
                    req.get("voice")
                        .and_then(Value::as_str)
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or(model),
                )
            };
            let fmt = req
                .get("response_format")
                .and_then(Value::as_str)
                .unwrap_or("mp3");
            // An ElevenLabs-native `output_format` (`pcm_16000`, `mp3_44100_128`, ...) goes upstream as sent.
            let native = req
                .get("output_format")
                .and_then(Value::as_str)
                .filter(|format| is_native_output_format(format));
            let (q, fmt, mime) = match (native, fmt) {
                (Some(native), _) => {
                    let codec = native.split('_').next().unwrap_or("mp3");
                    (native, codec, format_mime(codec))
                }
                (None, "wav") => ("wav_24000", "wav", "audio/wav"),
                (None, "opus") => ("opus_48000_128", "opus", "audio/opus"),
                (None, "pcm") => ("pcm_24000", "pcm", "audio/pcm"),
                _ => ("mp3_44100_128", "mp3", "audio/mpeg"),
            };
            let root = crate::media::speech_vendors::root("elevenlabs", data);
            let base = format!("{root}/v1/text-to-speech");
            (
                format!("{base}/{vid}?output_format={q}"),
                elevenlabs_payload(input, mid, req),
                mime,
                fmt.into(),
            )
        }
        "fish-audio" => {
            let (mid, voice) = model.split_once('/').unwrap_or((model, ""));
            let model_id = if matches!(mid, "s2.1-pro-free" | "s2.1-pro" | "s2-pro" | "s1") {
                mid
            } else {
                "s2.1-pro-free"
            };
            let fmt = req
                .get("response_format")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty() && *v != "json")
                .unwrap_or("mp3");
            let mut p = json!({"text":input,"format":fmt});
            if !voice.is_empty() {
                p["reference_id"] = json!(voice)
            } else if let Some(v) = req
                .get("voice")
                .and_then(Value::as_str)
                .filter(|v| !matches!(*v, "alloy" | "default" | ""))
            {
                p["reference_id"] = json!(v)
            }
            let url = if base.is_empty() {
                "https://api.fish.audio/v1/tts"
            } else {
                base
            };
            (
                url.trim_end_matches('/').into(),
                {
                    p["model"] = json!(model_id);
                    p
                },
                format_mime(fmt),
                fmt.into(),
            )
        }
        "xai" => {
            if !matches!(model, "grok-tts") && !model.starts_with("grok-tts/") {
                return (String::new(), Value::Null, "audio/mpeg", "mp3".into());
            }
            let voice = req
                .get("voice_id")
                .or_else(|| req.get("voice"))
                .and_then(Value::as_str)
                .or_else(|| model.strip_prefix("grok-tts/"))
                .unwrap_or("eve");
            let fmt = req
                .pointer("/output_format/codec")
                .and_then(Value::as_str)
                .or_else(|| req.get("response_format").and_then(Value::as_str))
                .filter(|v| !v.is_empty() && *v != "json")
                .unwrap_or("mp3");
            // Go `grokTTSURL`: a connection's base URL is the endpoint itself, else the registry's.
            let url = data
                .get("baseUrl")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|custom| !custom.is_empty())
                .map(|custom| custom.trim_end_matches('/'))
                .or(config.tts_url)
                .unwrap_or("https://api.x.ai/v1/tts");
            (
                url.into(),
                json!({"text":input,"voice_id":voice,"language":req.get("language").and_then(Value::as_str).unwrap_or("auto"),"output_format":{"codec":fmt}}),
                format_mime(fmt),
                fmt.into(),
            )
        }
        _ => unreachable!(),
    }
}
/// `codec_samplerate[_bitrate]`, e.g. `pcm_16000`, `mp3_44100_128`, `ulaw_8000`.
fn is_native_output_format(format: &str) -> bool {
    let mut parts = format.split('_');
    let numeric = |part: Option<&str>| part.is_some_and(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()));
    matches!(parts.next(), Some("mp3" | "pcm" | "wav" | "opus" | "ulaw" | "alaw"))
        && numeric(parts.next())
        && parts.next().is_none_or(|bitrate| numeric(Some(bitrate)))
        && parts.next().is_none()
}
fn format_mime(fmt: &str) -> &'static str {
    match fmt {
        "wav" => "audio/wav",
        "opus" => "audio/opus",
        "pcm" => "audio/pcm",
        "mulaw" | "ulaw" => "audio/basic",
        "alaw" => "audio/alaw",
        _ => "audio/mpeg",
    }
}

#[path = "elevenlabs_audio.rs"]
mod elevenlabs_audio;
pub(in crate::media) use elevenlabs_audio::connection_root;

/// ElevenLabs music (`prompt`) and sound-generation (`text`) lanes (Go `HandleAudioMusic`,
/// `HandleAudioSoundGeneration`); `None` leaves the request to the generic forwarder.
pub(super) async fn elevenlabs_sound(
    state: &ApiState,
    body: &[u8],
    headers: &HeaderMap,
    field: &str,
) -> Option<Response> {
    elevenlabs_audio::generate(state, body, headers, field).await
}

fn elevenlabs_stt_field<'a>(fields: &'a [(String, Vec<u8>)], name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(field, _)| field == name)
        .and_then(|(_, value)| std::str::from_utf8(value).ok())
        .map(str::trim)
}

fn elevenlabs_additional_formats(response_format: &str) -> Option<String> {
    let (format, _) = elevenlabs_additional_format(response_format);
    (!format.is_empty()).then(|| json!([{"format":format}]).to_string())
}

/// The format to ask ElevenLabs for, and whether the client gets it as it is. It has no VTT, which
/// is made from SRT.
fn elevenlabs_additional_format(response_format: &str) -> (&'static str, bool) {
    match response_format.trim().to_ascii_lowercase().as_str() {
        "srt" | "vtt" => ("srt", true),
        "verbose_json" => ("segmented_json", false),
        _ => ("", false),
    }
}

fn elevenlabs_num_speakers(raw: &str) -> String {
    let Ok(count) = raw.parse::<f64>() else {
        return String::new();
    };
    if !count.is_finite() || count.fract() != 0.0 || !(1.0..=32.0).contains(&count) {
        return String::new();
    }
    format!("{count:.0}")
}

fn elevenlabs_stt_form(fields: &[(String, Vec<u8>)], model: &str, audio: reqwest::multipart::Part) -> reqwest::multipart::Form {
    // ElevenLabs refuses an additional format without speakers and timestamps.
    let formats = elevenlabs_stt_field(fields, "response_format").and_then(elevenlabs_additional_formats);
    let mut form = reqwest::multipart::Form::new()
        .part("file", audio)
        .text("model_id", model.to_owned());
    if let Some(language) = elevenlabs_stt_field(fields, "language").filter(|value| !value.is_empty()) {
        form = form.text("language_code", language.to_owned());
    }
    if let Some(granularity) = elevenlabs_stt_field(fields, "timestamps_granularity")
        .filter(|value| matches!(*value, "word" | "character") || (*value == "none" && formats.is_none()))
    {
        form = form.text("timestamps_granularity", granularity.to_owned());
    }
    if elevenlabs_stt_field(fields, "tag_audio_events") == Some("true") {
        form = form.text("tag_audio_events", "true");
    }
    for name in ["no_verbatim", "numbers_format", "transcript_edit", "temperature", "seed"] {
        if let Some(value) = elevenlabs_stt_field(fields, name).filter(|value| !value.is_empty()) {
            form = form.text(name, value.to_owned());
        }
    }
    for term in crate::media::stt::key_terms(elevenlabs_stt_field(fields, "keyterms").unwrap_or_default()) {
        form = form.text("keyterms", term.to_owned());
    }
    if formats.is_some() || elevenlabs_stt_field(fields, "diarize") == Some("true") {
        form = form.text("diarize", "true");
    }
    if let Some(speakers) = elevenlabs_stt_field(fields, "num_speakers")
        .map(elevenlabs_num_speakers)
        .filter(|value| !value.is_empty())
    {
        form = form.text("num_speakers", speakers);
    }
    if let Some(formats) = formats {
        form = form.text("additional_formats", formats);
    }
    form
}

fn extract_elevenlabs_additional_format(upstream: &Value, format: &str) -> Option<Value> {
    if format.is_empty() {
        return None;
    }
    upstream
        .get("additional_formats")?
        .as_array()?
        .iter()
        .find(|entry| entry.get("requested_format").and_then(Value::as_str) == Some(format))?
        .get("content")?
        .as_str()
        .and_then(|content| {
            if format == "segmented_json" {
                let parsed: Value = serde_json::from_str(content).ok()?;
                let segments = parsed["segments"].as_array()?.iter().enumerate();
                Some(segments.map(|(id, segment)| json!({
                    "id": id, "text": segment["text"],
                    "start": segment.pointer("/words/0/start"),
                    "end": segment["words"].as_array().and_then(|words| words.last()).map(|word| &word["end"]),
                })).collect())
            } else {
                Some(Value::String(content.to_owned()))
            }
        })
}

fn srt_to_vtt(srt: &str) -> String {
    let mut vtt = String::from("WEBVTT\n\n");
    for line in srt.lines() {
        if line.contains(" --> ") {
            vtt.push_str(&line.replace(',', "."));
        } else {
            vtt.push_str(line);
        }
        vtt.push('\n');
    }
    vtt
}

fn elevenlabs_stt_response(bytes: &[u8], response_format: &str) -> Response {
    let Ok(upstream) = serde_json::from_slice::<Value>(bytes) else {
        return media_error(StatusCode::BAD_GATEWAY, "invalid elevenlabs stt response");
    };
    // `transcript_edit` leaves `text` as spoken and puts the edited text beside it.
    let text = upstream
        .pointer("/edited_transcript/edited_text")
        .or_else(|| upstream.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let normalized_format = response_format.trim().to_ascii_lowercase();
    let (format, raw) = elevenlabs_additional_format(&normalized_format);
    let rendered = extract_elevenlabs_additional_format(&upstream, format);
    if raw {
        let body = match rendered.as_ref().and_then(Value::as_str) {
            Some(srt) if normalized_format == "vtt" => srt_to_vtt(srt),
            Some(srt) => srt.to_owned(),
            None => text.to_owned(),
        };
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            body,
        )
            .into_response();
    }
    if normalized_format == "text" {
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            text.to_owned(),
        )
            .into_response();
    }
    if normalized_format == "verbose_json" {
        let mut envelope = json!({"text":text,"language":upstream.get("language_code")});
        if let Some(object) = envelope.as_object_mut() {
            for field in ["language_probability", "words", "num_speakers"] {
                if let Some(value) = upstream.get(field) {
                    object.insert(field.to_owned(), value.clone());
                }
            }
            if let Some(segments) = rendered.filter(Value::is_array) {
                object.insert("segments".into(), segments);
            }
        }
        return (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], Json(envelope)).into_response();
    }
    (StatusCode::OK, [(header::CONTENT_TYPE, "application/json")], Json(json!({"text":text}))).into_response()
}

pub(super) async fn transcription(
    state: &ApiState,
    model: &str,
    body: &[u8],
    headers: &HeaderMap,
    path: &str,
) -> Option<Response> {
    let content_type = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    let fields = parse_multipart(body, content_type)?;
    // The model is the one the gate judged; this parser only reads the other fields.
    let model = if model.trim().is_empty() { "whisper-1" } else { model };
    let target = busbar_chat::resolution::resolve_model(&state.chat, model).ok()?;
    let provider = busbar_providers::models::resolve_provider_alias(&target.provider);
    if !matches!(provider, "elevenlabs" | "xai") || !path.ends_with("transcriptions") {
        return None;
    }
    let config = busbar_providers::registry::get(provider)?;
    if provider == "xai" {
        return Some(
            xai_stt::transcribe(state, body, headers, content_type, &target.model, &target.connection_id)
                .await,
        );
    }
    let Some((_, audio)) = fields.iter().find(|(name, _)| name == "file") else {
        return Some(media_error(
            StatusCode::BAD_REQUEST,
            "missing required field: file",
        ));
    };
    if audio.is_empty() {
        return Some(media_error(
            StatusCode::BAD_REQUEST,
            "Expected a non-empty audio file",
        ));
    }
    let connections = match crate::media::forward::media_connections(state, provider, "stt", &target.model) {
        Ok(value) => value,
        Err(message) => return Some(media_error(StatusCode::NOT_FOUND, message)),
    };
    let pinned = headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .or_else(|| (!target.connection_id.is_empty()).then_some(target.connection_id.as_str()));
    let mut last = None;
    for connection in connections
        .iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
    {
        let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        let key = data
            .get("apiKey")
            .and_then(Value::as_str)
            .or_else(|| data.get("accessToken").and_then(Value::as_str))
            .unwrap_or_default();
        if key.is_empty() && !config.no_auth {
            return Some(media_error(StatusCode::UNAUTHORIZED, "no API key found"));
        }
        let filename = multipart_filename(body, content_type, "file").unwrap_or("audio.wav");
        let endpoint = if provider == "elevenlabs" {
            let root = crate::media::speech_vendors::root("elevenlabs", &data);
            format!("{root}/v1/speech-to-text")
        } else if provider == "xai" {
            data.get("baseUrl")
                .and_then(Value::as_str)
                .or(config.stt_url)
                .unwrap_or("https://api.x.ai/v1/stt")
                .to_owned()
        } else {
            let model_id = target
                .model
                .strip_prefix("gemini/")
                .unwrap_or(&target.model);
            let root = data
                .get("baseUrl")
                .and_then(Value::as_str)
                .unwrap_or("https://generativelanguage.googleapis.com/v1beta");
            format!(
                "{}/models/{}:generateContent",
                root.trim_end_matches('/'),
                model_id
            )
        };
        if let Err(message) = forward::validate_target_url(&endpoint).await {
            return Some(media_error(StatusCode::FORBIDDEN, message));
        }
        let form = if provider == "elevenlabs" {
            let mid = target.model.rsplit('/').next().unwrap_or(&target.model);
            elevenlabs_stt_form(&fields, mid, audio_part(body, content_type, filename, audio))
        } else {
            let mut form = reqwest::multipart::Form::new()
                .part("file", audio_part(body, content_type, filename, audio))
                .text("model", target.model.clone());
            for (name, value) in fields.iter().filter(|(name, _)| {
                matches!(
                    name.as_str(),
                    "language" | "format" | "diarize" | "filler_words" | "multichannel"
                        | "channels" | "keyterm" | "redact"
                )
            }) {
                if let Ok(value) = std::str::from_utf8(value) {
                    form = form.text(name.clone(), value.to_owned());
                }
            }
            form
        };
        crate::media::meter::note_connection(connection);
        let client = match crate::media::forward_conn::connection_client(state, provider, &data, config.local_by_design, &endpoint) {
            Ok(client) => client,
            Err(message) => {
                last = Some(media_error(StatusCode::BAD_GATEWAY, message));
                continue;
            }
        };
        let mut request = client.post(endpoint).multipart(form);
        if !key.is_empty() {
            request = if provider == "elevenlabs" {
                request.header(config.auth_header.unwrap_or("Authorization"), key)
            } else {
                request.header(config.auth_header.unwrap_or("Authorization"), format!("Bearer {key}"))
            };
        }
        let response = match request.send().await {
            Ok(response) => response,
            Err(e) => {
                last = Some(media_error(StatusCode::BAD_GATEWAY, e.to_string()));
                continue;
            }
        };
        let status = response.status();
        let bytes = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(e) => {
                last = Some(media_error(StatusCode::BAD_GATEWAY, e.to_string()));
                continue;
            }
        };
        if !status.is_success() {
            let message = String::from_utf8_lossy(&bytes).trim().to_owned();
            let classification = busbar_providers::errors::classify_error_for_provider(
                status.as_u16(),
                &message,
                0,
                provider,
                Some(&bytes),
            );
            if classification.should_fallback {
                let _ = state.repo.lock_connection_model(
                    &connection.id,
                    &target.model,
                    (classification.cooldown_ms / 1000).max(1) as i64,
                    classification.new_backoff_level as i64,
                );
            }
            last = Some(media_error(
                if status.is_client_error() {
                    status
                } else {
                    StatusCode::BAD_GATEWAY
                },
                message,
            ));
            if !classification.should_fallback || pinned.is_some() {
                break;
            }
            continue;
        }
        let response = if provider == "elevenlabs" {
            let response_format = elevenlabs_stt_field(&fields, "response_format").unwrap_or("json");
            elevenlabs_stt_response(&bytes, response_format)
        } else {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                Body::from(bytes),
            )
                .into_response()
        };
        crate::media::stt::finish_success(state, connection, &target.model);
        return Some(response);
    }
    Some(last.unwrap_or_else(|| {
        media_error(
            StatusCode::NOT_FOUND,
            format!("no active connections for provider: {provider}"),
        )
    }))
}

pub(super) fn parse_multipart(body: &[u8], content_type: &str) -> Option<Vec<(String, Vec<u8>)>> {
    let boundary = content_type.split(';').find_map(|part| {
        let (k, v) = part.trim().split_once('=')?;
        (k.trim().eq_ignore_ascii_case("boundary")).then(|| v.trim().trim_matches('"'))
    })?;
    let marker = format!("--{boundary}").into_bytes();
    let mut rest = body;
    let mut fields = Vec::new();
    while let Some(pos) = rest
        .windows(marker.len())
        .position(|window| window == marker.as_slice())
    {
        rest = &rest[pos + marker.len()..];
        if rest.starts_with(b"--") {
            break;
        }
        rest = rest.strip_prefix(b"\r\n")?;
        let end = rest.windows(4).position(|window| window == b"\r\n\r\n")?;
        let header = String::from_utf8_lossy(&rest[..end]);
        let disposition = header.lines().find(|line| {
            line.to_ascii_lowercase()
                .starts_with("content-disposition:")
        })?;
        // The `name` parameter itself: `filename="model"` is no field called `model`.
        let name = disposition
            .split(';')
            .find_map(|part| part.trim().strip_prefix("name=\""))?
            .split('"')
            .next()?
            .to_owned();
        let value_start = end + 4;
        let value_end = rest[value_start..]
            .windows(marker.len())
            .position(|window| window == marker.as_slice())?;
        let value = rest[value_start..value_start + value_end]
            .strip_suffix(b"\r\n")
            .unwrap_or(&rest[value_start..value_start + value_end])
            .to_vec();
        fields.push((name, value));
        rest = &rest[value_start + value_end..];
    }
    Some(fields)
}
pub(super) fn multipart_filename<'a>(
    body: &'a [u8],
    content_type: &str,
    wanted: &str,
) -> Option<&'a str> {
    multipart_headers(body, content_type, wanted)?.split("filename=\"").nth(1)?.split('"').next()
}

/// The audio as an upload part. Upstreams check its type (Sarvam refuses a part without one), so
/// the client's type is passed on, or the file name decides when the client sent none for audio.
fn audio_part(body: &[u8], content_type: &str, filename: &str, audio: &[u8]) -> reqwest::multipart::Part {
    let part = || reqwest::multipart::Part::bytes(audio.to_vec()).file_name(filename.to_owned());
    let sent = multipart_headers(body, content_type, "file")
        .into_iter()
        .flat_map(str::lines)
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.trim())
        .filter(|value| value.starts_with("audio/") || value.starts_with("video/"));
    sent.and_then(|mime| part().mime_str(mime).ok())
        .or_else(|| part().mime_str(crate::media::stt::detect_audio_mime(filename)).ok())
        .unwrap_or_else(part)
}

/// The header lines of the part named `wanted`.
fn multipart_headers<'a>(body: &'a [u8], content_type: &str, wanted: &str) -> Option<&'a str> {
    let boundary = content_type.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("boundary")
            .then(|| value.trim().trim_matches('"'))
    })?;
    let marker = format!("--{boundary}").into_bytes();
    let mut rest = body;
    while let Some(position) = rest
        .windows(marker.len())
        .position(|window| window == marker.as_slice())
    {
        rest = rest.get(position + marker.len()..)?;
        if rest.starts_with(b"--") {
            return None;
        }
        rest = rest.strip_prefix(b"\r\n")?;
        let header_end = rest.windows(4).position(|window| window == b"\r\n\r\n")?;
        let headers = std::str::from_utf8(&rest[..header_end]).ok()?;
        let value_start = header_end + 4;
        let value_end = rest
            .get(value_start..)?
            .windows(marker.len())
            .position(|window| window == marker.as_slice())?;
        if headers.contains(&format!("name=\"{wanted}\"")) {
            return Some(headers);
        }
        rest = rest.get(value_start + value_end..)?;
    }
    None
}
fn media_error(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        axum::Json(json!({"error":{"message":message.into(),"type":"invalid_request_error"}})),
    )
        .into_response()
}
