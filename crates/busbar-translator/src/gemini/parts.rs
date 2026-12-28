//! OpenAI content -> Gemini parts, and `contents` normalisation.

use serde_json::{Map, Value};

use super::types::{Content, FileData, FuncResp, FunctionResponse, InlineData, Part};

/// Base64 images above this size are dropped: Claude under Antigravity rejects them.
const MAX_INLINE_IMAGE_BASE64: usize = 5_242_880;

/// Hard-coded placeholder text injected when a conversation would not start on a user turn.
const LEADING_USER_PLACEHOLDER: &str = "...";

/// Text of an OpenAI message content: a string, or the space-joined text blocks of an array.
pub fn extract_content_string(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// Maps a remote image URL extension onto a concrete MIME type.
///
/// The result comes from a fixed set, never from the URL, so a caller-supplied
/// URL cannot inject anything into the emitted MIME string.
pub fn remote_image_mime_type(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rfind('.').map(|i| name[i..].to_ascii_lowercase());
    match ext.as_deref() {
        Some(".jpg" | ".jpeg") => "image/jpeg",
        Some(".webp") => "image/webp",
        Some(".gif") => "image/gif",
        Some(".bmp") => "image/bmp",
        _ => "image/png",
    }
}

/// Splits `data:<mime>;...,<data>` the way the Go port does: the MIME ends at the
/// first `;` (which must sit past `data:`), the payload starts after the first `,`.
fn parse_data_url(url: &str) -> Option<(&str, &str)> {
    let semi = url.find(';').filter(|&i| i > 5)?;
    let comma = url.find(',').filter(|&i| i > 0)?;
    Some((url.get(5..semi)?, url.get(comma + 1..)?))
}

fn inline(mime: &str, data: &str) -> Part {
    Part {
        inline_data: Some(InlineData {
            mime_type: mime.to_string(),
            data: data.to_string(),
        }),
        ..Part::default()
    }
}

/// OpenAI message content -> Gemini parts.
pub fn convert_content_to_parts(content: &Value) -> Vec<Part> {
    match content {
        Value::String(s) if !s.is_empty() => vec![Part::text(s.clone())],
        Value::Array(items) => {
            let mut parts = Vec::new();
            for item in items.iter().filter_map(Value::as_object) {
                push_block_parts(item, &mut parts);
            }
            parts
        }
        _ => Vec::new(),
    }
}

fn push_block_parts(block: &Map<String, Value>, parts: &mut Vec<Part>) {
    if let Some(text) = block
        .get("text")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    {
        parts.push(Part::text(text));
    }
    if let Some(url) = block
        .get("image_url")
        .and_then(|i| i.get("url"))
        .and_then(Value::as_str)
    {
        if url.starts_with("data:") {
            if let Some((mime, data)) =
                parse_data_url(url).filter(|(_, d)| d.len() <= MAX_INLINE_IMAGE_BASE64)
            {
                parts.push(inline(mime, data));
            }
        } else if url.starts_with("http://") || url.starts_with("https://") {
            // Antigravity rejects the wildcard image/* (400), so a concrete type is inferred.
            parts.push(Part {
                file_data: Some(FileData {
                    file_uri: url.to_string(),
                    mime_type: remote_image_mime_type(url).to_string(),
                }),
                ..Part::default()
            });
        }
    }
    if let Some(audio) = block.get("input_audio").filter(|a| a.is_object())
        && let Some(data) = audio
            .get("data")
            .and_then(Value::as_str)
            .filter(|d| !d.is_empty())
    {
        let mime = match audio.get("format").and_then(Value::as_str).unwrap_or("") {
            "mp3" => "audio/mpeg".to_string(),
            "" => "audio/wav".to_string(),
            other => format!("audio/{other}"),
        };
        parts.push(inline(&mime, data));
    }
    if let Some(url) = block
        .get("audio_url")
        .and_then(|a| a.get("url"))
        .and_then(Value::as_str)
        && url.starts_with("data:")
        && let Some((mime, data)) = parse_data_url(url)
    {
        parts.push(inline(mime, data));
    }
    if let Some(data) = block
        .get("file")
        .and_then(|f| f.get("file_data"))
        .and_then(Value::as_str)
        && data.starts_with("data:")
        && let Some((mime, payload)) = parse_data_url(data)
    {
        parts.push(inline(mime, payload));
    }
}

/// Binary blocks of a tool result, so they ride along with the `functionResponse`.
///
/// Text is left out on purpose: it already travels inside `response.result`.
pub fn tool_media_parts(content: &Value) -> Vec<Part> {
    convert_content_to_parts(content)
        .into_iter()
        .filter(|p| p.inline_data.is_some() || p.file_data.is_some())
        .collect()
}

/// True for Gemini 4 models, which reject sampling parameters and want responses last.
pub fn is_gemini4_model(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    m.contains("gemini-4") || m.contains("gemini-argon")
}

fn move_function_responses_last(parts: Vec<Part>) -> Vec<Part> {
    if !parts.iter().any(|p| p.function_response.is_some()) {
        return parts;
    }
    let (responses, mut rest): (Vec<_>, Vec<_>) = parts
        .into_iter()
        .partition(|p| p.function_response.is_some());
    rest.extend(responses);
    rest
}

/// Gemini reads `$ref` inside a functionResponse payload as a pointer into
/// `functionResponse.parts` and rejects the request, so the key is renamed.
const RESERVED_RESPONSE_KEYS: [(&str, &str); 1] = [("$ref", "_ref")];

/// Renames reserved keys throughout a tool-result payload, in place.
pub fn sanitize_function_response_payload(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (from, to) in RESERVED_RESPONSE_KEYS {
                if let Some(v) = map.remove(from) {
                    map.insert(to.to_string(), v);
                }
            }
            map.values_mut()
                .for_each(sanitize_function_response_payload);
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(sanitize_function_response_payload),
        _ => {}
    }
}

fn sanitize_function_response_part(part: &mut Part) {
    if let Some(resp) = part
        .function_response
        .as_mut()
        .and_then(|r| r.response.as_mut())
    {
        sanitize_function_response_payload(&mut resp.result);
    }
}

/// Merges adjacent same-role turns, strips empty parts and brackets the
/// conversation with user turns.
///
/// Gemini rejects a `contents` array that does not start on a user turn and
/// equally one that ends on a model turn (a prefill, a truncated stream, or
/// tool calls the client never answered).
pub fn normalize_contents_for_model(contents: Vec<Content>, model: &str) -> Vec<Content> {
    let gemini4 = is_gemini4_model(model);
    let mut out: Vec<Content> = Vec::with_capacity(contents.len() + 2);
    for content in contents {
        let mut valid: Vec<Part> = content
            .parts
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect();
        if valid.is_empty() {
            continue;
        }
        valid.iter_mut().for_each(sanitize_function_response_part);
        // A roleless item carrying parts is still content; Vertex rejects an empty role.
        let role = if content.role.trim().is_empty() {
            "user".to_string()
        } else {
            content.role
        };
        match out.last_mut() {
            Some(last) if last.role == role => {
                last.parts.extend(valid);
                if role == "user" && gemini4 {
                    last.parts = move_function_responses_last(std::mem::take(&mut last.parts));
                }
            }
            _ => {
                let parts = if role == "user" && gemini4 {
                    move_function_responses_last(valid)
                } else {
                    valid
                };
                out.push(Content { role, parts });
            }
        }
    }
    let Some(first) = out.first() else { return out };
    if first.role != "user" {
        out.insert(
            0,
            Content {
                role: "user".into(),
                parts: vec![Part::text(LEADING_USER_PLACEHOLDER)],
            },
        );
    }
    if let Some(last) = out.last().filter(|c| c.role == "model") {
        let parts = terminal_user_parts(&last.parts);
        out.push(Content {
            role: "user".into(),
            parts,
        });
    }
    out
}

/// Answers a terminal model turn: one functionResponse per unanswered call, or a nudge.
fn terminal_user_parts(model_parts: &[Part]) -> Vec<Part> {
    let responses: Vec<Part> = model_parts
        .iter()
        .filter_map(|p| p.function_call.as_ref())
        .map(|call| Part {
            function_response: Some(FunctionResponse {
                name: if call.name.is_empty() {
                    "tool".into()
                } else {
                    call.name.clone()
                },
                id: call.id.clone(),
                response: Some(FuncResp {
                    result: Value::String("Continue.".into()),
                }),
            }),
            ..Part::default()
        })
        .collect();
    if responses.is_empty() {
        vec![Part::text("Continue.")]
    } else {
        responses
    }
}

/// Gemini finishReason -> OpenAI finish_reason, shared by the stream and non-stream paths.
pub fn finish_to_openai(reason: &str) -> &'static str {
    match reason.to_ascii_uppercase().as_str() {
        "MAX_TOKENS" => "length",
        "SAFETY"
        | "RECITATION"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "LANGUAGE"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "IMAGE_RECITATION" => "content_filter",
        _ => "stop",
    }
}

/// Raises a small client `max_tokens` on the OpenAI-compat wire for Gemini 4 Hydrogen to the
/// native lane's per-level output floor (capped by the model's own maxOutput): Hydrogen thinks
/// by default and a small budget is spent before any output, answering empty with
/// `finish_reason=length`. `None` when nothing changes, so untouched bodies keep their bytes.
pub fn ensure_openai_hydrogen_output_floor(body: &[u8]) -> Option<Vec<u8>> {
    let mut request: Value = serde_json::from_slice(body).ok()?;
    let model = request.get("model")?.as_str()?.to_owned();
    if !super::antigravity::is_hydrogen_model(&model) {
        return None;
    }
    let max_output = i64::from(busbar_providers::caps::get_model_token_limits(&model).1);
    let level = request
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut floor = crate::thinking::gemini_level_output_floor(level);
    if max_output > 0 && max_output < floor {
        floor = max_output;
    }
    let object = request.as_object_mut()?;
    let mut changed = false;
    let mut saw_field = false;
    for key in ["max_tokens", "max_completion_tokens"] {
        if let Some(current) = object.get(key).and_then(Value::as_f64) {
            saw_field = true;
            if current < floor as f64 {
                object.insert(key.into(), floor.into());
                changed = true;
            }
        }
    }
    if !saw_field {
        object.insert("max_tokens".into(), floor.into());
        changed = true;
    }
    changed.then(|| serde_json::to_vec(&request).ok()).flatten()
}
