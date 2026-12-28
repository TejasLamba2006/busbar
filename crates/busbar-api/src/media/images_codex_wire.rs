//! Codex image wire shapes: the Responses request body, the native Images edits body, and the
//! readers for the Responses event stream and its usage object (Go `codex_image_payload.go` and
//! `codex_image_stream.go`).

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};

pub(super) const IMAGE_MODEL_SUFFIX: &str = "-image";
pub(super) const IMAGE_REF_DETAIL: &str = "high";
/// The main model that answers a Responses call carrying a gpt-image tool.
pub(super) const MAIN_MODEL: &str = "gpt-6-sol";
/// The model used when a ChatGPT account rejects [`MAIN_MODEL`].
pub(super) const FALLBACK_MODEL: &str = "gpt-5.6-terra";
const DEFAULT_RESPONSES_BASE: &str = "https://chatgpt.com/backend-api/codex/responses";

const TOOL_IMAGE_MODELS: [&str; 7] = [
    "gpt-image-1.5",
    "gpt-image-2",
    "gpt-image-2.5",
    "gpt-image-2.5-flare",
    "gpt-image-2.5-sunburst",
    "gpt-image-2.6-flare",
    "gpt-image-2.6-sunburst",
];

pub(super) fn is_tool_image_model(model: &str) -> bool {
    TOOL_IMAGE_MODELS.contains(&model)
}

/// A JSON `null` decodes to the zero value, as in Go.
fn zero_on_null<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// The OpenAI image shape a caller posts, plus the reference images the Responses content carries.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub(super) struct CodexImageRequest {
    #[serde(deserialize_with = "zero_on_null")]
    pub prompt: String,
    #[serde(deserialize_with = "zero_on_null")]
    pub image: String,
    #[serde(deserialize_with = "zero_on_null")]
    pub images: Vec<String>,
    #[serde(deserialize_with = "zero_on_null")]
    pub image_detail: String,
    #[serde(deserialize_with = "zero_on_null")]
    pub size: String,
    #[serde(deserialize_with = "zero_on_null")]
    pub quality: String,
    #[serde(deserialize_with = "zero_on_null")]
    pub background: String,
    #[serde(deserialize_with = "zero_on_null")]
    pub output_format: String,
    /// Parsed only so the field is not silently dropped: upstream answers with one image regardless.
    #[serde(deserialize_with = "zero_on_null")]
    pub n: i64,
    /// Any explicit value is outside the native edit scope.
    #[serde(deserialize_with = "zero_on_null")]
    pub output_compression: i64,
}

/// `(clean model, Responses model, tool model)`; the tool model is empty for a plain model.
pub(super) fn codex_image_models(model: &str) -> (String, String, String) {
    let model = model.trim();
    if is_tool_image_model(model) {
        return (model.to_owned(), MAIN_MODEL.to_owned(), model.to_owned());
    }
    let stripped = model.strip_suffix(IMAGE_MODEL_SUFFIX).unwrap_or(model);
    (stripped.to_owned(), stripped.to_owned(), String::new())
}

/// Passes an addressable input through untouched and wraps bare base64; blank input is dropped.
pub(super) fn codex_image_data_url(input: &str) -> String {
    let input = input.trim();
    if input.is_empty() {
        String::new()
    } else if input.starts_with("data:image/")
        || input.starts_with("http://")
        || input.starts_with("https://")
    {
        input.to_owned()
    } else {
        format!("data:image/png;base64,{input}")
    }
}

/// The caller's reference images: `images` first, then the single `image`.
pub(super) fn codex_image_refs(request: &CodexImageRequest) -> Vec<String> {
    request
        .images
        .iter()
        .map(String::as_str)
        .chain(std::iter::once(request.image.as_str()))
        .map(codex_image_data_url)
        .filter(|url| !url.is_empty())
        .collect()
}

/// Each reference is bracketed by a text marker so the model can tell the images apart, then the prompt.
fn codex_image_content(prompt: &str, refs: &[String], detail: &str) -> Vec<Value> {
    let mut content = Vec::with_capacity(refs.len() * 3 + 1);
    for (index, reference) in refs.iter().enumerate() {
        content.push(json!({"type":"input_text","text":format!("<image name=image{}>", index + 1)}));
        content.push(json!({"type":"input_image","image_url":reference,"detail":detail}));
        content.push(json!({"type":"input_text","text":"</image>"}));
    }
    content.push(json!({"type":"input_text","text":prompt}));
    content
}

/// The Responses request upstream sends for an image turn.
pub(super) fn codex_image_body(
    request: &CodexImageRequest,
    responses_model: &str,
    tool_model: &str,
) -> Value {
    let detail = if request.image_detail.is_empty() {
        IMAGE_REF_DETAIL
    } else {
        request.image_detail.as_str()
    };
    let output_format = if request.output_format.is_empty() {
        "png".to_owned()
    } else {
        request.output_format.to_lowercase()
    };
    let refs = codex_image_refs(request);
    let mut tool = json!({"type":"image_generation","output_format":output_format});
    let mut tool_choice = json!("auto");
    if !tool_model.is_empty() {
        tool["action"] = json!(if refs.is_empty() { "generate" } else { "edit" });
        tool["model"] = json!(tool_model);
        tool_choice = json!({"type":"image_generation"});
    }
    for (key, value) in [
        ("size", &request.size),
        ("quality", &request.quality),
        ("background", &request.background),
    ] {
        if !value.is_empty() {
            tool[key] = json!(value);
        }
    }
    json!({
        "model": responses_model,
        "instructions": "",
        "input": [{"type":"message","role":"user","content":codex_image_content(&request.prompt, &refs, detail)}],
        "tools": [tool],
        "tool_choice": tool_choice,
        "parallel_tool_calls": false,
        "prompt_cache_key": uuid::Uuid::new_v4().to_string(),
        "stream": true,
        "store": false,
    })
}

/// The native Images edits endpoint, the base's `images/edits` sibling whatever shape the base takes.
pub(super) fn codex_native_edit_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return codex_native_edit_url(DEFAULT_RESPONSES_BASE);
    }
    if trimmed.ends_with("/images/edits") {
        return trimmed.to_owned();
    }
    format!(
        "{}/images/edits",
        trimmed.strip_suffix("/responses").unwrap_or(trimmed)
    )
}

/// Whether the output controls stay inside the scope the native endpoint honours.
fn codex_has_native_output_controls(model: &str, request: &CodexImageRequest) -> bool {
    is_tool_image_model(model)
        && matches!(request.n, 0 | 1)
        && matches!(request.size.as_str(), "" | "auto")
        && (request.output_format.is_empty() || request.output_format.eq_ignore_ascii_case("png"))
        && matches!(request.background.as_str(), "" | "auto" | "opaque")
        && matches!(request.quality.as_str(), "" | "auto" | "low" | "medium" | "high")
        && request.output_compression == 0
}

/// A reference-image request for a gpt-image model with default output controls goes native.
pub(super) fn codex_use_native_edit(model: &str, request: &CodexImageRequest) -> bool {
    !codex_image_refs(request).is_empty() && codex_has_native_output_controls(model, request)
}

/// Codex CLI's `ImageEditRequest`.
pub(super) fn codex_native_edit_body(model: &str, request: &CodexImageRequest) -> Value {
    let images: Vec<Value> = codex_image_refs(request)
        .into_iter()
        .map(|reference| json!({"image_url":reference}))
        .collect();
    let or_auto = |value: &str| if value.is_empty() { "auto".to_owned() } else { value.to_owned() };
    json!({
        "model": model,
        "prompt": request.prompt,
        "images": images,
        "n": 1,
        "size": "auto",
        "quality": or_auto(&request.quality),
        "background": or_auto(&request.background),
    })
}

/// The image of a native Images response, a plain JSON body.
pub(super) fn codex_native_edit_json(payload: &[u8]) -> Result<String, String> {
    let body: Value = serde_json::from_slice(payload)
        .map_err(|error| format!("codex images API returned invalid JSON: {error}"))?;
    let image = body
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find_map(|item| {
            item.get("b64_json")
                .and_then(Value::as_str)
                .filter(|image| !image.is_empty())
        });
    if let Some(image) = image {
        return Ok(image.to_owned());
    }
    if let Some(message) = body.pointer("/error/message") {
        return Err(format!(
            "codex images API error: {}",
            message.as_str().unwrap_or_default()
        ));
    }
    if body.get("error").is_some_and(Value::is_object) {
        return Err("codex images API error: ".to_owned());
    }
    Err("codex images API returned no image".to_owned())
}

/// The token row a native Images response carried, if any.
pub(super) fn codex_native_usage(payload: &[u8]) -> Option<CodexImageUsage> {
    let body: Value = serde_json::from_slice(payload).ok()?;
    normalize_codex_image_usage(body.get("usage")?)
}

/// Whether an upstream 400 says the ChatGPT account rejects gpt-6-sol.
pub(super) fn is_codex_gpt6_sol_unsupported(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body).to_lowercase();
    text.contains("gpt-6-sol") && (text.contains("not supported") || text.contains("unsupported"))
}

/// The recorded usage shape. Cached and reasoning tokens are carried only when upstream sent usable integers.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct CodexImageUsage {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub cached_tokens: Option<i64>,
    pub reasoning_tokens: Option<i64>,
    /// The upstream usage object exactly as it arrived.
    pub reported: Map<String, Value>,
}

impl CodexImageUsage {
    /// The `usage` member of the client response: the upstream object, or this struct's own shape.
    pub(super) fn wire(&self) -> Value {
        if !self.reported.is_empty() {
            return Value::Object(self.reported.clone());
        }
        let mut wire = json!({
            "prompt_tokens": self.prompt_tokens,
            "completion_tokens": self.completion_tokens,
            "total_tokens": self.total_tokens,
        });
        if let Some(cached) = self.cached_tokens {
            wire["cached_tokens"] = json!(cached);
        }
        if let Some(reasoning) = self.reasoning_tokens {
            wire["reasoning_tokens"] = json!(reasoning);
        }
        wire
    }
}

/// A non-negative integer counter: a JSON number without a fraction, or a numeric string.
fn json_int(raw: &Value) -> Option<i64> {
    match raw {
        Value::Number(number) => {
            let value = number.as_f64()?;
            (value >= 0.0 && value == value.trunc() && value <= f64::from(i32::MAX))
                .then_some(value as i64)
        }
        Value::String(text) => text.trim().parse::<i64>().ok().filter(|value| *value >= 0),
        _ => None,
    }
}

/// One counter under the first present key; an unusable value rejects the lookup.
fn token_count(object: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| object.get(*key).filter(|raw| !raw.is_null()))
        .and_then(json_int)
}

fn token_details(object: &Map<String, Value>, containers: &[&str], key: &str) -> Option<i64> {
    containers.iter().find_map(|container| {
        let raw = object
            .get(*container)?
            .as_object()?
            .get(key)
            .filter(|raw| !raw.is_null())?;
        Some(json_int(raw))
    })?
}

/// Validates the upstream counters: a missing, fractional or negative input/output count discards the
/// whole object rather than recording a half-true row.
pub(super) fn normalize_codex_image_usage(raw: &Value) -> Option<CodexImageUsage> {
    let object = raw.as_object()?;
    let input = token_count(object, &["input_tokens", "prompt_tokens"])?;
    let output = token_count(object, &["output_tokens", "completion_tokens"])?;
    Some(CodexImageUsage {
        prompt_tokens: input,
        completion_tokens: output,
        total_tokens: token_count(object, &["total_tokens"]).unwrap_or(input + output),
        cached_tokens: token_details(
            object,
            &["input_tokens_details", "prompt_tokens_details"],
            "cached_tokens",
        ),
        reasoning_tokens: token_details(
            object,
            &["output_tokens_details", "completion_tokens_details"],
            "reasoning_tokens",
        ),
        reported: object.clone(),
    })
}

/// The item a frame carries, nested under `response` or flat.
fn response_item(payload: &str) -> Option<Map<String, Value>> {
    let frame: Value = serde_json::from_str(payload).ok()?;
    let frame = frame.as_object()?;
    if let Some(item) = frame.get("item").and_then(Value::as_object)
        && !item.is_empty()
    {
        return Some(item.clone());
    }
    frame
        .get("response")?
        .as_object()?
        .get("item")?
        .as_object()
        .cloned()
}

/// The usage object of a completion frame, under `response` or at the top level.
fn response_usage(payload: &str) -> Option<Value> {
    let frame: Value = serde_json::from_str(payload).ok()?;
    let frame = frame.as_object()?;
    if let Some(usage) = frame.get("usage").filter(|usage| !usage.is_null()) {
        return Some(usage.clone());
    }
    frame
        .get("response")?
        .as_object()?
        .get("usage")
        .cloned()
}

fn item_message_text(item: &Map<String, Value>) -> String {
    let Some(content) = item.get("content").and_then(Value::as_array) else {
        return String::new();
    };
    content
        .iter()
        .filter_map(|part| match part {
            Value::String(text) => Some(text.as_str()),
            Value::Object(object) => ["text", "output_text"]
                .iter()
                .filter_map(|key| object.get(*key).and_then(Value::as_str))
                .find(|text| !text.is_empty()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn output_text_delta(payload: &str) -> String {
    serde_json::from_str::<Value>(payload)
        .ok()
        .and_then(|frame| frame.get("delta").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default()
}

/// The result of the last `image_generation_call` in an output array.
fn last_image_in_output(output: Option<&Value>) -> String {
    output
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|item| item.get("type").and_then(Value::as_str) == Some("image_generation_call"))
        .filter_map(|item| item.get("result").and_then(Value::as_str))
        .rfind(|result| !result.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// The image a completion frame's output carries, under `response` or at the top level.
fn completion_image(payload: &str) -> String {
    let Ok(frame) = serde_json::from_str::<Value>(payload) else {
        return String::new();
    };
    let top = last_image_in_output(frame.get("output"));
    if !top.is_empty() {
        return top;
    }
    last_image_in_output(frame.pointer("/response/output"))
}

fn nested_error_message(object: &Value, key: &str) -> String {
    match object.get(key) {
        Some(Value::Object(nested)) => nested
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned(),
        Some(Value::String(text)) => text.trim().to_owned(),
        _ => String::new(),
    }
}

/// The error message of a failure frame, in the order upstream reads them.
fn stream_error_message(payload: &str) -> String {
    let Ok(top) = serde_json::from_str::<Value>(payload) else {
        return String::new();
    };
    if let Value::String(text) = &top {
        return text.trim().to_owned();
    }
    if !top.is_object() {
        return String::new();
    }
    let mut candidates = vec![nested_error_message(&top, "error")];
    if let Some(response) = top.get("response").filter(|response| response.is_object()) {
        candidates.push(nested_error_message(response, "error"));
        if let Some(details) = response.get("status_details").filter(|value| value.is_object()) {
            candidates.push(nested_error_message(details, "error"));
        }
    }
    if let Some(item) = top.get("item").filter(|item| item.is_object()) {
        candidates.push(nested_error_message(item, "error"));
    }
    if let Some(message) = candidates.into_iter().find(|message| !message.is_empty()) {
        return message;
    }
    top.get("message")
        .and_then(Value::as_str)
        .map(|message| message.trim().to_owned())
        .unwrap_or_default()
}

/// What a Responses event stream carried: the image (empty when none), the usage, and the failure message.
#[derive(Debug, Default)]
pub(super) struct ParsedStream {
    pub image: String,
    pub usage: Option<CodexImageUsage>,
    pub error: String,
}

/// Reads the Responses event stream frame by frame (Go `parseCodexImageStream`).
pub(super) fn parse_codex_image_stream(raw: &[u8]) -> ParsedStream {
    let text = String::from_utf8_lossy(raw);
    let mut parsed = ParsedStream::default();
    let mut assistant_text = String::new();
    let mut event = String::new();
    let mut data = String::new();
    let mut flush = |event: &mut String, data: &mut String, parsed: &mut ParsedStream| {
        let name = std::mem::take(event);
        let payload = std::mem::take(data);
        if name.is_empty() || payload.trim().is_empty() {
            return;
        }
        match name.as_str() {
            "response.output_item.done" => {
                let Some(item) = response_item(&payload) else {
                    return;
                };
                match item.get("type").and_then(Value::as_str) {
                    Some("image_generation_call") => {
                        if let Some(result) = item
                            .get("result")
                            .and_then(Value::as_str)
                            .filter(|result| !result.is_empty())
                        {
                            parsed.image = result.to_owned();
                        }
                    }
                    Some("message") => assistant_text = item_message_text(&item),
                    _ => {}
                }
            }
            "response.output_text.delta" => assistant_text.push_str(&output_text_delta(&payload)),
            "response.completed" | "response.done" => {
                if let Some(usage) = response_usage(&payload)
                    .as_ref()
                    .and_then(normalize_codex_image_usage)
                {
                    parsed.usage = Some(usage);
                }
                if parsed.image.is_empty() {
                    parsed.image = completion_image(&payload);
                }
            }
            "response.failed" | "error" => {
                let message = stream_error_message(&payload);
                if !message.is_empty() {
                    parsed.error = message;
                } else if parsed.error.is_empty() {
                    parsed.error = "image generation failed".to_owned();
                }
            }
            _ => {}
        }
    };
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("event:") {
            flush(&mut event, &mut data, &mut parsed);
            event = name.trim().to_owned();
        } else if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.trim());
        } else if line.trim().is_empty() {
            flush(&mut event, &mut data, &mut parsed);
        }
    }
    flush(&mut event, &mut data, &mut parsed);
    if parsed.image.is_empty() && parsed.error.is_empty() {
        let text = assistant_text.trim();
        if !text.is_empty() {
            let clipped: String = text.chars().take(300).collect();
            parsed.error = format!("codex returned text instead of an image: \"{clipped}\"");
        }
    }
    parsed
}

#[cfg(test)]
#[path = "images_codex_wire_test.rs"]
mod tests;
