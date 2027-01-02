use axum::{
    Json, Router,
    body::to_bytes,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use base64::Engine;
use busbar_providers::registry;
use serde_json::{Map, Value, json};

use crate::ApiState;

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/images/edits", post(image_edits))
}

async fn image_edits(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let (parts, body) = request.into_parts();
    let key = parts
        .extensions
        .get::<busbar_auth::AuthenticatedApiKey>()
        .map(|key| key.0.clone());
    let state = state.scoped(key.as_ref());
    let content_type = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/json");
    let limit = if content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        128 * 1024 * 1024
    } else {
        10 * 1024 * 1024
    };
    let body = match to_bytes(body, limit).await {
        Ok(body) => body,
        Err(_) => return edit_error(StatusCode::PAYLOAD_TOO_LARGE, "media body too large"),
    };
    let payload = if content_type
        .to_ascii_lowercase()
        .starts_with("multipart/form-data")
    {
        match multipart_edit(&body, content_type) {
            Ok(payload) => payload,
            Err(message) => return edit_error(StatusCode::BAD_REQUEST, message),
        }
    } else {
        match json_edit(&body) {
            Ok(payload) => payload,
            Err(message) => return edit_error(StatusCode::BAD_REQUEST, message),
        }
    };
    // Gate before the lanes, which resolve the model and edit without the forwarder.
    if let Some(model) = serde_json::from_slice::<Value>(&payload)
        .ok()
        .and_then(|payload| payload.get("model").and_then(Value::as_str).map(str::to_owned))
        .filter(|model| !model.is_empty())
        && let Some(response) = crate::media::forward::model_access_denied(
            &state,
            &state.chat.request_memo(),
            key.as_ref(),
            "image",
            &model,
        )
    {
        return response;
    }
    forward_edit(&state, &payload, &body, &parts.headers).await
}

fn json_edit(body: &[u8]) -> Result<Vec<u8>, String> {
    let mut payload: Value =
        serde_json::from_slice(body).map_err(|error| format!("invalid JSON body: {error}"))?;
    let object = payload
        .as_object_mut()
        .ok_or_else(|| "invalid JSON body: expected object".to_owned())?;
    let prompt = object
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    if prompt.is_empty() {
        return Err("Missing required field: prompt".into());
    }
    object.insert("prompt".into(), json!(prompt));
    let primary = object
        .get("image")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|image| !image.is_empty())
        .map(str::to_owned);
    let uses_first_list_image = primary.is_none();
    let image = match primary {
        Some(image) => Some(image),
        None => object
            .get("images")
            .and_then(Value::as_array)
            .and_then(|images| images.first())
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|image| !image.is_empty())
            .map(str::to_owned),
    };
    let Some(image) = image else {
        return Err("Missing required field: image".into());
    };
    let images = object.get("images").and_then(Value::as_array).cloned();
    let mut normalized = Map::new();
    normalized.insert("prompt".into(), json!(prompt));
    normalized.insert("image".into(), json!(image));
    if let Some(images) = images {
        let rest = if uses_first_list_image {
            images.into_iter().skip(1).collect::<Vec<_>>()
        } else {
            images
        };
        if !rest.is_empty() {
            normalized.insert("images".into(), Value::Array(rest));
        }
    }
    normalized.insert(
        "model".into(),
        json!(
            object
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .unwrap_or("dall-e-2")
        ),
    );
    for key in ["size", "response_format", "background", "quality", "mask"] {
        if let Some(value) = object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            normalized.insert(key.into(), json!(value));
        }
    }
    if let Some(n) = object.get("n").and_then(Value::as_i64).filter(|n| *n > 0) {
        normalized.insert("n".into(), json!(n));
    }
    serde_json::to_vec(&Value::Object(normalized))
        .map_err(|error| format!("marshal request: {error}"))
}

fn multipart_edit(body: &[u8], content_type: &str) -> Result<Vec<u8>, String> {
    let boundary = content_type
        .split(';')
        .skip(1)
        .find_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            key.trim()
                .eq_ignore_ascii_case("boundary")
                .then(|| value.trim().trim_matches('"'))
        })
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "invalid multipart form: missing boundary".to_owned())?;
    let delimiter = format!("--{boundary}").into_bytes();
    let mut fields = Map::new();
    let mut images = Vec::new();
    let mut masks = Vec::new();
    let mut rest = body;
    while let Some(start) = find_bytes(rest, &delimiter) {
        rest = &rest[start + delimiter.len()..];
        if rest.starts_with(b"--") {
            break;
        }
        rest = rest.strip_prefix(b"\r\n").unwrap_or(rest);
        let header_end = find_bytes(rest, b"\r\n\r\n")
            .ok_or_else(|| "invalid multipart form: malformed headers".to_owned())?;
        let headers = String::from_utf8_lossy(&rest[..header_end]);
        let data_start = header_end + 4;
        let data_end = find_bytes(&rest[data_start..], &delimiter)
            .ok_or_else(|| "invalid multipart form: unterminated part".to_owned())?;
        let data = rest[data_start..data_start + data_end]
            .strip_suffix(b"\r\n")
            .unwrap_or(&rest[data_start..data_start + data_end]);
        let disposition = headers
            .lines()
            .find(|line| {
                line.to_ascii_lowercase()
                    .starts_with("content-disposition:")
            })
            .ok_or_else(|| "invalid multipart form: missing content-disposition".to_owned())?;
        let name = disposition
            .split(';')
            .find_map(|part| {
                let (key, value) = part.trim().split_once('=')?;
                key.eq_ignore_ascii_case("name")
                    .then(|| value.trim().trim_matches('"'))
            })
            .ok_or_else(|| "invalid multipart form: missing field name".to_owned())?;
        let filename = disposition.split(';').find_map(|part| {
            let (key, value) = part.trim().split_once('=')?;
            key.eq_ignore_ascii_case("filename")
                .then(|| value.trim().trim_matches('"'))
        });
        if (name == "image" || name == "mask") && filename.is_some() {
            let mime = headers
                .lines()
                .find_map(|line| {
                    let (key, value) = line.split_once(':')?;
                    key.eq_ignore_ascii_case("content-type")
                        .then(|| value.trim())
                })
                .unwrap_or("");
            // Go fileToDataURI: sniff when untyped, and anything that is not an image becomes image/png.
            let sniffed = if mime.is_empty() || mime == "application/octet-stream" {
                match data {
                    [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => "image/png",
                    [0xff, 0xd8, 0xff, ..] => "image/jpeg",
                    [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => "image/gif",
                    [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
                    [b'B', b'M', ..] => "image/bmp",
                    [0, 0, 1 | 2, 0, ..] => "image/x-icon",
                    _ => "",
                }
            } else {
                mime
            };
            let detected = if sniffed.starts_with("image/") { sniffed } else { "image/png" };
            let encoded = base64::engine::general_purpose::STANDARD.encode(data);
            let image = format!("data:{detected};base64,{encoded}");
            if name == "image" {
                images.push(image);
            } else {
                masks.push(image);
            }
        } else {
            let value = String::from_utf8_lossy(data).trim().to_owned();
            match name {
                "image" => images.push(value),
                "mask" => masks.push(value),
                _ => {
                    fields.insert(name.to_owned(), Value::String(value));
                }
            }
        }
        rest = &rest[data_start + data_end..];
    }
    let prompt = fields
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if prompt.is_empty() {
        return Err("Missing required field: prompt".into());
    }
    fields.insert("prompt".into(), json!(prompt));
    if !fields
        .get("model")
        .is_some_and(|model| model.as_str().is_some_and(|model| !model.is_empty()))
    {
        fields.insert("model".into(), json!("dall-e-2"));
    }
    if images.is_empty() {
        return Err("Missing required field: image (upload at least one image file)".into());
    }
    fields.insert("image".into(), json!(images.remove(0)));
    if !images.is_empty() {
        fields.insert(
            "images".into(),
            Value::Array(images.into_iter().map(Value::String).collect()),
        );
    }
    if let Some(mask) = masks.into_iter().next() {
        fields.insert("mask".into(), json!(mask));
    }
    if let Some(n) = fields
        .get("n")
        .and_then(Value::as_str)
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value > 0)
    {
        fields.insert("n".into(), json!(n));
    } else {
        fields.remove("n");
    }
    serde_json::to_vec(&Value::Object(fields)).map_err(|error| format!("marshal request: {error}"))
}

/// `body` is the edit as JSON, `sent` what the client sent.
async fn forward_edit(state: &ApiState, body: &[u8], sent: &[u8], headers: &HeaderMap) -> Response {
    let payload: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(error) => return edit_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let requested_model = payload
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty());
    let Some(requested_model) = requested_model else {
        return edit_error(StatusCode::BAD_REQUEST, "missing model");
    };
    let memo = state.chat.request_memo();
    let target = match busbar_chat::resolution::resolve_model_for_request(&state.chat, requested_model, &memo) {
        Ok(target) => target,
        Err(resolve_error) => {
            return edit_error(StatusCode::BAD_REQUEST, resolve_error.to_string());
        }
    };
    // Go forwards a codex edit through the same lane as a generation: references, native-scope
    // routing and usage accounting live there.
    if let Some(response) =
        super::images_codex::maybe_generate(state, &memo, requested_model, body, headers).await
    {
        return response;
    }
    if let Some(response) = crate::media::gemini_native::dispatch(
        state,
        &memo,
        requested_model,
        "/images/edits",
        body,
        headers,
    )
    .await
    {
        return response;
    }
    if let Some(response) =
        super::images_providers::dispatch(state, &memo, requested_model, body, headers).await
    {
        return response;
    }
    let Some(config) = registry::get(&target.provider) else {
        return edit_error(
            StatusCode::BAD_REQUEST,
            format!("unknown provider: {}", busbar_chat::resolution::public_provider_name(&state.repo, &target.provider)),
        );
    };
    let edit_route = match config.image_url {
        Some(image_url) => edit_endpoint(image_url),
        None => crate::media::forward::base_lane_url(config, "/v1/images/edits"),
    };
    let Some((url, method)) = edit_route else {
        return edit_error(
            StatusCode::BAD_REQUEST,
            format!(
                "provider {} does not support this endpoint",
                busbar_chat::resolution::public_provider_name(&state.repo, &target.provider)
            ),
        );
    };
    // OpenAI takes an upload only as the form the client sent; the other providers take JSON.
    let is_form = |value: &header::HeaderValue| {
        value.to_str().is_ok_and(|value| value.to_ascii_lowercase().starts_with("multipart/form-data"))
    };
    let form = headers.get(header::CONTENT_TYPE).filter(|value| target.provider == "openai" && is_form(value));
    let upload = form.and_then(|value| value.to_str().ok()).map(|value| form_with_model(sent, value, requested_model));
    let request = axum::http::Request::builder()
        .method(method)
        .uri(url.as_ref())
        .body(axum::body::Body::from(upload.unwrap_or_else(|| body.to_vec())));
    let mut request = match request {
        Ok(request) => request,
        Err(error) => return edit_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let mut request_headers = headers.clone();
    if form.is_none() {
        request_headers.insert(
            header::CONTENT_TYPE,
            axum::http::HeaderValue::from_static("application/json"),
        );
    }
    *request.headers_mut() = request_headers;
    request.extensions_mut().insert(memo);
    crate::media::forward::forward_request(state, request, "image", |_, _| {
        Some((std::borrow::Cow::Owned(url.to_string()), method))
    })
    .await
}

/// The form as sent, with a `model` part in front when it names none: the forwarder routes by it.
fn form_with_model(sent: &[u8], content_type: &str, model: &str) -> Vec<u8> {
    let named = crate::media::forward::multipart_model(sent, content_type).is_some_and(|model| !model.is_empty());
    let boundary = content_type.split(';').find_map(|part| {
        let (key, value) = part.trim().split_once('=')?;
        key.trim().eq_ignore_ascii_case("boundary").then(|| value.trim().trim_matches('"'))
    });
    let mut form = match boundary {
        Some(boundary) if !named => {
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n").into_bytes()
        }
        _ => Vec::new(),
    };
    form.extend_from_slice(sent);
    form
}

fn edit_endpoint(image_url: &str) -> Option<(std::borrow::Cow<'static, str>, &'static str)> {
    let mut parsed = url::Url::parse(image_url).ok()?;
    let path = parsed.path().trim_end_matches('/');
    let edits_path = if path.ends_with("/generations") {
        format!("{}/edits", path.trim_end_matches("/generations"))
    } else if path.ends_with("/v1") {
        format!("{path}/images/edits")
    } else if path.ends_with("/images") {
        format!("{path}/edits")
    } else {
        format!("{path}/v1/images/edits")
    };
    parsed.set_path(&edits_path);
    Some((std::borrow::Cow::Owned(parsed.to_string()), "POST"))
}

fn edit_error(status: StatusCode, message: impl Into<String>) -> Response {
    let message = message.into();
    (status, Json(json!({"error":{"message":message,"type":"invalid_request_error","code":"bad_request"}}))).into_response()
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::{edit_endpoint, json_edit, multipart_edit};
    use serde_json::Value;

    #[tokio::test]
    async fn openai_gets_an_uploaded_edit_as_the_form_the_client_sent() {
        use crate::media::test_support;
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = axum::Router::new().fallback(move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
            log.lock().unwrap().push((headers["content-type"].clone(), body));
            async { r#"{"data":[]}"# }
        });
        let base = format!("http://{}/v1", test_support::serve(app).await);
        let (_dir, state) = test_support::state();
        let data = serde_json::json!({"apiKey": "sk-1", "baseUrl": base, "allowPrivateNetworking": true});
        test_support::seed_connection(&state, "conn-1", "openai", "apikey", 1, data);
        let form = |model: &str| {
            test_support::multipart(&[("model", None, model.as_bytes()), ("prompt", None, b"edit"), ("image", Some("a.png"), b"\x89PNG\0\xff")])
        };
        let (content_type, body) = form("openai/gpt-image-1");
        let (status, _, answer) = test_support::post(super::routes(), &state, "/images/edits", &content_type, body, &[]).await;
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&answer));
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].0, content_type.as_str());
        assert_eq!(seen[0].1, form("gpt-image-1").1);
    }

    #[test]
    fn json_image_edit_requires_prompt_and_image_and_preserves_options() {
        assert_eq!(
            json_edit(br#"{"prompt":" "}"#).unwrap_err(),
            "Missing required field: prompt"
        );
        assert_eq!(
            json_edit(br#"{"prompt":"cat"}"#).unwrap_err(),
            "Missing required field: image"
        );
        let value: Value = serde_json::from_slice(
            &json_edit(br#"{"prompt":" cat ","images":["first","second"],"quality":"high"}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(value["prompt"], "cat");
        assert_eq!(value["image"], "first");
        assert_eq!(value["images"][0], "second");
        assert_eq!(value["quality"], "high");
        let primary: Value = serde_json::from_slice(
            &json_edit(br#"{"prompt":"cat","image":"main","images":["ref"]}"#).unwrap(),
        )
        .unwrap();
        assert_eq!(primary["images"][0], "ref");
    }

    #[test]
    fn multipart_edit_encodes_upload_and_selects_edits_endpoint() {
        let body = b"--abc\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\ncat\r\n--abc\r\nContent-Disposition: form-data; name=\"image\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\nPNG\r\n--abc--\r\n";
        let value: Value = serde_json::from_slice(
            &multipart_edit(body, "multipart/form-data; boundary=abc").unwrap(),
        )
        .unwrap();
        assert_eq!(value["image"], "data:image/png;base64,UE5H");
        assert_eq!(
            edit_endpoint("https://api.example/v1/images/generations")
                .unwrap()
                .0,
            "https://api.example/v1/images/edits"
        );
    }
}
