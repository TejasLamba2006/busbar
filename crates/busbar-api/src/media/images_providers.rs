use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::Engine;
use serde_json::{Value, json};

use crate::ApiState;

#[cfg(test)]
#[path = "images_providers_test.rs"]
mod images_providers_test;

thread_local! {
    static HF_ROUTER_BASE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// Points this thread's HuggingFace router image calls at a loopback fake (Go tests swap the registry's `ImageURL`).
#[doc(hidden)]
pub fn set_hf_router_base(base: Option<String>) {
    HF_ROUTER_BASE.with(|slot| *slot.borrow_mut() = base);
}

pub(super) async fn dispatch(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    requested_model: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Option<Response> {
    let target = busbar_chat::resolution::resolve_model_for_request(&state.chat, requested_model, memo).ok()?;
    let provider = busbar_providers::models::resolve_provider_alias(&target.provider);
    match provider {
        "gemini" => Some(gemini_image(state, memo, &target.model, body, headers).await),
        "huggingface" if is_hf_image_model(&target.provider, &target.model) => {
            Some(huggingface_image(state, memo, &target.model, body, headers).await)
        }
        "huggingface" => None,
        "antigravity" => Some(antigravity_image(state, memo, &target.model, body, headers).await),
        _ if is_cloudflare_image_model(&target.provider, &target.model) => {
            Some(cloudflare_image(state, memo, &target.model, body, headers).await)
        }
        "uc-web" => Some(
            super::uc_web::image_lane(state, &super::uc_web_session::UcEndpoints::production(), &target.model, body)
                .await,
        ),
        "veoaifree-web" => {
            Some(super::veo_web::image_lane(&super::veo_web::VeoEndpoints::production(), body).await)
        }
        "grok-web" => Some(super::grok_web::image(state, body, headers).await),
        _ => None,
    }
}

/// Go `handleGeminiImage`: every failure reaches the client as a 502 carrying the last message.
async fn gemini_image(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    model: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Response {
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let prompt = request
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if prompt.is_empty() {
        return image_error(StatusCode::BAD_GATEWAY, "missing required field: prompt");
    }
    let model = if model.is_empty() || matches!(model, "gemini" | "image") {
        "gemini-3.1-flash-image"
    } else {
        model
    };
    let connections = match crate::media::forward::media_connections_for_request(state, memo, "gemini", "image", model, pinned_connection(headers).unwrap_or_default()) {
        Ok(connections) => connections,
        Err(message) => return image_error(StatusCode::BAD_GATEWAY, message),
    };
    let mut parts = Vec::new();
    for reference in request
        .get("images")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(request.get("image"))
    {
        if let Some(image) = reference.as_str()
            && let Some(value) = gemini_image_reference(image)
        {
            parts.push(value);
        }
    }
    parts.push(json!({"text":prompt}));
    let payload = json!({"contents":[{"parts":parts}],"generationConfig":{"responseModalities":["TEXT","IMAGE"]}});
    let pinned = pinned_connection(headers);
    let mut last = None;
    for connection in connections
        .iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
    {
        if pinned.is_none()
            && state
                .repo
                .is_connection_model_locked(&connection.id, model)
                .unwrap_or(false)
        {
            continue;
        }
        match gemini_image_attempt(state, connection, model, prompt, &payload).await {
            Ok(response) => return response,
            Err(failure) => {
                let stop = failure.stop || pinned.is_some();
                last = Some(failure.message);
                if stop {
                    break;
                }
            }
        }
    }
    image_error(
        StatusCode::BAD_GATEWAY,
        last.unwrap_or_else(|| "no active connection for gemini".to_owned()),
    )
}

async fn gemini_image_attempt(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
    model: &str,
    prompt: &str,
    payload: &Value,
) -> Result<Response, ImageFailure> {
    let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
    // The chat base is the OpenAI-compat surface; this lane is the native one, so every stored
    // spelling is normalised to the `…/v1beta` root.
    let base = crate::media::embeddings::gemini_native_base_from(
        data.get("baseUrl").and_then(Value::as_str).unwrap_or_default(),
        busbar_providers::registry::get("gemini")
            .and_then(|config| config.base_url)
            .unwrap_or_default(),
    );
    let endpoint = format!(
        "{base}/models/{}:generateContent",
        url::form_urlencoded::byte_serialize(model.as_bytes()).collect::<String>()
    );
    crate::media::meter::note_connection(connection);
    let client = crate::media::forward_conn::connection_client(state, &connection.provider, &data, false, &endpoint)
        .map_err(ImageFailure::retry)?;
    let response = client
        .post(&endpoint)
        .header("content-type", "application/json")
        .header("x-goog-api-key", crate::media::stt::credential(&data))
        .json(payload)
        .send()
        .await
        .map_err(|error| ImageFailure::retry(format!("gemini image request failed: {error}")))?;
    let status = response.status().as_u16();
    let upstream = crate::media::forward_conn::read_capped(response, 32 << 20)
        .await
        .map_err(|error| ImageFailure::retry(format!("read gemini image response: {error}")))?;
    if status != 200 {
        let backoff = data
            .get("backoffLevel")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u32;
        // Go classifies with `ClassifyError`: no provider rules on this lane.
        let classification = busbar_providers::errors::classify_error(
            status,
            &String::from_utf8_lossy(&upstream[..upstream.len().min(500)]),
            backoff,
            Some(&upstream),
        );
        let reset = gemini_quota_reset_seconds(&upstream);
        let rotate = classification.should_fallback || reset.is_some();
        if rotate && !crate::media::is_probe() {
            let cooldown = reset.unwrap_or_else(|| (classification.cooldown_ms / 1000).max(1) as i64);
            let _ = state.repo.lock_connection_model(
                &connection.id,
                model,
                cooldown,
                classification.new_backoff_level as i64,
            );
        }
        return Err(ImageFailure {
            message: format!(
                "gemini image failed with status {status}: {}",
                String::from_utf8_lossy(&upstream[..upstream.len().min(300)])
            ),
            stop: !rotate,
        });
    }
    let Some(images) = gemini_response_images(&upstream) else {
        return Err(ImageFailure::stop("format gemini image response: gemini returned no image"));
    };
    crate::media::stt::finish_success(state, connection, model);
    Ok(Json(json!({"created":chrono::Utc::now().timestamp(),"prompt":prompt,"data":images,"output_format":"png"})).into_response())
}

async fn huggingface_image(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    model: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Response {
    let request: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(error) => return image_error(StatusCode::BAD_REQUEST, error.to_string()),
    };
    let prompt = request
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if prompt.is_empty() {
        return image_error(StatusCode::BAD_REQUEST, "Missing required field: prompt");
    }
    let Some((path, task, edit_field)) = hf_mapping(model) else {
        return image_error(
            StatusCode::BAD_REQUEST,
            format!("huggingface: {model:?} is not a mapped router image model"),
        );
    };
    let connections = match crate::media::forward::media_connections_for_request(state, memo, "huggingface", "image", model, pinned_connection(headers).unwrap_or_default()) {
        Ok(value) => value,
        Err(message) => return image_error(StatusCode::NOT_FOUND, message),
    };
    let forced_base = HF_ROUTER_BASE.with(|slot| slot.borrow().clone());
    let default_base = forced_base
        .as_deref()
        .or_else(|| busbar_providers::registry::get("huggingface").and_then(|config| config.image_url))
        .unwrap_or("https://router.huggingface.co")
        .trim_end_matches('/');
    let pinned = pinned_connection(headers);
    let refs = hf_source_refs(&request);
    let mut last = None;
    for connection in connections
        .into_iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
    {
        let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        let key = data
            .get("apiKey")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if key.is_empty() {
            return image_error(StatusCode::UNAUTHORIZED, "no API key found for huggingface");
        }
        let configured_base = data
            .get("baseUrl")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|base| !base.is_empty());
        let base = configured_base.unwrap_or(default_base).trim_end_matches('/');
        let self_hosted = configured_base
            .is_some_and(|configured| configured.trim_end_matches('/') != default_base);
        let endpoint = if self_hosted {
            format!("{base}/{model}")
        } else {
            format!("{base}/{path}")
        };
        let payload = if self_hosted {
            if task == "image-to-image" {
                let Some(image) = refs.first() else {
                    return image_error(
                        StatusCode::BAD_REQUEST,
                        "HuggingFace: an image-to-image model requires a source image",
                    );
                };
                let image = match super::vision_image_download::resolve_base64(image).await {
                    Ok(image) => image,
                    Err(error) => return image_error(StatusCode::BAD_GATEWAY, error),
                };
                json!({"inputs":image,"parameters":{"prompt":prompt}})
            } else {
                json!({"inputs":prompt})
            }
        } else {
            let mut payload = json!({"prompt":prompt,"sync_mode":true});
            if request
                .get("n")
                .and_then(Value::as_i64)
                .is_some_and(|n| n > 1)
            {
                payload["num_images"] = request["n"].clone();
            }
            if let Some(size) = request
                .get("size")
                .and_then(Value::as_str)
                .and_then(hf_size)
            {
                payload["image_size"] = size;
            }
            if task == "image-to-image" {
                let Some(_image) = refs.first() else {
                    return image_error(
                        StatusCode::BAD_REQUEST,
                        "HuggingFace: an image-to-image model requires a source image",
                    );
                };
                let images = refs
                    .iter()
                    .map(|image| {
                        if image.starts_with("http") || image.starts_with("data:") {
                            (*image).to_owned()
                        } else {
                            format!("data:image/png;base64,{image}")
                        }
                    })
                    .collect::<Vec<_>>();
                if edit_field == "image_url" {
                    payload["image_url"] = json!(images[0]);
                } else {
                    payload[edit_field] = json!(images);
                }
            }
            payload
        };
        let response = match state
            .http
            .post(&endpoint)
            .bearer_auth(key)
            .json(&payload)
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => {
                return image_error(StatusCode::BAD_GATEWAY, "huggingface image request failed");
            }
        };
        let status =
            StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let raw = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(_) => {
                return image_error(StatusCode::BAD_GATEWAY, "huggingface response read failed");
            }
        };
        if !status.is_success() {
            let message = String::from_utf8_lossy(&raw[..raw.len().min(300)]).into_owned();
            let retry = busbar_providers::errors::classify_error_for_provider(
                status.as_u16(),
                &message,
                0,
                "huggingface",
                Some(&raw),
            )
            .should_fallback;
            if retry && pinned.is_none() {
                last = Some(image_error(status, message));
                continue;
            }
            return image_error(status, message);
        }
        let images = if content_type.contains("application/json") {
            let result: Value = match serde_json::from_slice(&raw) {
                Ok(value) => value,
                Err(error) => {
                    return image_error(
                        StatusCode::BAD_GATEWAY,
                        format!("huggingface: provider returned invalid JSON: {error}"),
                    );
                }
            };
            let entries = result
                .get("images")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_else(|| result.get("image").cloned().into_iter().collect());
            let mut images = Vec::new();
            for entry in entries {
                let Some(value) = entry.get("url").and_then(Value::as_str) else {
                    continue;
                };
                if let Some((_, b64)) = value.split_once(',').filter(|_| value.starts_with("data:"))
                {
                    images.push(json!({"b64_json":b64}));
                } else if !value.starts_with("http") {
                    images.push(json!({"b64_json":value}));
                } else {
                    let image = match super::vision_image_download::download(value).await {
                        Ok(image) => image,
                        Err(error) => {
                            return image_error(
                                StatusCode::BAD_GATEWAY,
                                format!("huggingface: fetch provider image: {error}"),
                            );
                        }
                    };
                    images.push(
                        json!({"b64_json":base64::engine::general_purpose::STANDARD.encode(image)}),
                    );
                }
            }
            images
        } else {
            vec![json!({"b64_json":base64::engine::general_purpose::STANDARD.encode(&raw)})]
        };
        if images.is_empty() {
            return image_error(
                StatusCode::BAD_GATEWAY,
                "huggingface: provider returned no image",
            );
        }
        let _ = state.repo.update_connection_last_used(&connection.id);
        return Json(json!({"created":chrono::Utc::now().timestamp(),"data":images}))
            .into_response();
    }
    last.unwrap_or_else(|| {
        image_error(
            StatusCode::NOT_FOUND,
            "no active connections for provider: huggingface",
        )
    })
}

/// Why one account could not serve an antigravity or gemini image; `stop` ends the rotation (Go
/// `antigravityNonRetryableError` and the retryable flag of `tryGeminiImageConn`).
struct ImageFailure {
    message: String,
    stop: bool,
}

impl ImageFailure {
    fn retry(message: impl Into<String>) -> Self {
        Self { message: message.into(), stop: false }
    }

    fn stop(message: impl Into<String>) -> Self {
        Self { message: message.into(), stop: true }
    }
}

/// Go `handleAntigravityImage`: every failure reaches the client as a 502 carrying the last message.
async fn antigravity_image(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    model: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Response {
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let prompt = request
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if prompt.is_empty() {
        return image_error(StatusCode::BAD_GATEWAY, "Missing required field: prompt");
    }
    let mut model = if model.is_empty() || matches!(model, "antigravity" | "image") {
        "gemini-3.1-flash-image".to_owned()
    } else {
        model.to_owned()
    };
    if let Some(size) = request
        .get("size")
        .and_then(Value::as_str)
        .filter(|size| !matches!(*size, "" | "auto"))
    {
        let size = size.replace(':', "x");
        if !model.contains(&size) {
            model = format!("{model}-{size}");
        }
    }
    let (model, aspect) = busbar_translator::gemini::antigravity::image::parse_image_config(&model);
    let connections = match crate::media::forward::media_connections_for_request(state, memo, "antigravity", "image", &model, pinned_connection(headers).unwrap_or_default()) {
        Ok(value) => value,
        Err(message) => return image_error(StatusCode::NOT_FOUND, message),
    };
    let pinned = pinned_connection(headers);
    let mut last = None;
    for connection in connections
        .iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
    {
        if pinned.is_none()
            && (state
                .repo
                .is_connection_model_locked(&connection.id, &model)
                .unwrap_or(false)
                || busbar_db::repo::connection_blocked_until(&connection.data)
                    .is_some_and(|until| until > chrono::Utc::now()))
        {
            continue;
        }
        match antigravity_image_attempt(state, connection, &request, &model, &aspect, headers).await
        {
            Ok(response) => return response,
            Err(failure) => {
                let stop = failure.stop || pinned.is_some();
                last = Some(failure.message);
                if stop {
                    break;
                }
            }
        }
    }
    image_error(
        StatusCode::BAD_GATEWAY,
        last.unwrap_or_else(|| "no active connection for antigravity".to_owned()),
    )
}

async fn antigravity_image_attempt(
    state: &ApiState,
    connection: &busbar_db::repo::ProviderConnection,
    request: &Value,
    model: &str,
    aspect: &str,
    headers: &HeaderMap,
) -> Result<Response, ImageFailure> {
    let prompt = request
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let data = crate::media::forward_conn::refreshed_data(state, connection, false).await;
    // The OAuth access token wins: a login-time apiKey copy goes stale after a refresh.
    let token = data
        .get("accessToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .unwrap_or_else(|| crate::media::stt::credential(&data));
    if token.is_empty() {
        return Err(ImageFailure::retry(format!(
            "no API key found for antigravity connection {}",
            connection.id
        )));
    }
    let base = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .or_else(|| busbar_providers::registry::get("antigravity").and_then(|config| config.base_url))
        .unwrap_or("https://daily-cloudcode-pa.googleapis.com")
        .trim_end_matches('/');
    let endpoint = format!("{base}/v1internal:generateContent");
    crate::media::meter::note_connection(connection);
    let client = crate::media::forward_conn::connection_client(state, &connection.provider, &data, false, &endpoint)
        .map_err(ImageFailure::retry)?;
    let mut project = ["/projectId", "/providerSpecificData/projectId", "/providerSpecificData/project_id"]
        .into_iter()
        .find_map(|pointer| data.pointer(pointer)?.as_str().filter(|id| !id.is_empty()))
        .map(str::to_owned);
    if project.is_none()
        && let Some(found) =
            busbar_chat::lanes::antigravity_project::fetch_project_id(&client, token, Some(&data))
                .await
                .project_id
    {
        busbar_chat::lanes::antigravity_project::store_project_id(&state.repo, &connection.id, &found);
        project = Some(found);
    }
    let Some(project) = project else {
        return Err(ImageFailure::retry(
            "antigravity: no project ID — onboard the account in Antigravity (antigravity.google) then re-login",
        ));
    };
    let image = request
        .get("image")
        .and_then(Value::as_str)
        .filter(|image| !image.is_empty())
        .or_else(|| {
            request
                .get("images")
                .and_then(Value::as_array)
                .and_then(|images| images.first())
                .and_then(Value::as_str)
        })
        .unwrap_or_default();
    let session = headers
        .get("x-session-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .unwrap_or(&connection.id);
    let payload = busbar_translator::gemini::antigravity::image::wrap_antigravity_image_request(
        prompt, image, &project, model, aspect, session,
    );
    let response = client
        .post(&endpoint)
        .bearer_auth(token)
        .header(
            "user-agent",
            busbar_providers::antigravity_profile::ANTIGRAVITY_CLI_USER_AGENT,
        )
        .header("x-client-name", "antigravity")
        .header(
            "x-client-version",
            busbar_providers::antigravity_profile::ANTIGRAVITY_CLI_VERSION,
        )
        .json(&payload)
        .send()
        .await
        .map_err(|error| ImageFailure::retry(format!("antigravity request failed: {error}")))?;
    let status = response.status().as_u16();
    let raw = crate::media::forward_conn::read_capped(response, 32 << 20)
        .await
        .map_err(|error| ImageFailure::retry(format!("read antigravity response: {error}")))?;
    if status != 200 {
        let backoff = data
            .get("backoffLevel")
            .and_then(Value::as_u64)
            .unwrap_or_default() as u32;
        // Go classifies with `ClassifyError`: no provider rules on this lane.
        let classification = busbar_providers::errors::classify_error(
            status,
            &String::from_utf8_lossy(&raw[..raw.len().min(500)]),
            backoff,
            Some(&raw),
        );
        if classification.should_fallback && !crate::media::is_probe() {
            // Google's own quota window pins the lock better than the backoff curve.
            let cooldown = gemini_quota_reset_seconds(&raw)
                .unwrap_or_else(|| (classification.cooldown_ms / 1000).max(1) as i64);
            let raw_model = request.get("model").and_then(Value::as_str).unwrap_or_default();
            for locked in std::iter::once(model).chain(Some(raw_model).filter(|raw| !raw.is_empty() && *raw != model)) {
                let _ = state.repo.lock_connection_model(
                    &connection.id,
                    locked,
                    cooldown,
                    classification.new_backoff_level as i64,
                );
            }
        }
        return Err(ImageFailure {
            message: format!(
                "antigravity image failed with status {status}: {}",
                String::from_utf8_lossy(&raw[..raw.len().min(300)])
            ),
            stop: !classification.should_fallback,
        });
    }
    let response: Value = serde_json::from_slice(&raw)
        .map_err(|error| ImageFailure::retry(format!("format image response: {error}")))?;
    let formatted = busbar_translator::gemini::antigravity::image::format_antigravity_image_response(
        &response, prompt,
    );
    crate::media::stt::finish_success(state, connection, model);
    Ok(Json(formatted).into_response())
}

async fn cloudflare_image(
    state: &ApiState,
    memo: &busbar_db::repo::RequestMemo,
    model: &str,
    body: &[u8],
    headers: &HeaderMap,
) -> Response {
    let request: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(error) => {
            return image_error(
                StatusCode::BAD_REQUEST,
                format!("parse cloudflare image body: {error}"),
            );
        }
    };
    let prompt = request
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let model = model.strip_prefix("cf/").unwrap_or(model);
    let connections = match crate::media::forward::media_connections_for_request(state, memo, "cloudflare-ai", "image", model, pinned_connection(headers).unwrap_or_default()) {
        Ok(value) => value,
        Err(message) => return image_error(StatusCode::NOT_FOUND, message),
    };
    let pinned = pinned_connection(headers);
    let reference = request
        .get("image")
        .and_then(Value::as_str)
        .or_else(|| {
            request
                .get("images")
                .and_then(Value::as_array)
                .and_then(|images| images.first())
                .and_then(Value::as_str)
        })
        .unwrap_or_default();
    let mask = request
        .get("mask")
        .or_else(|| request.get("mask_image"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let reference = reference.trim();
    let reference = if reference.starts_with("http://") || reference.starts_with("https://") {
        match super::vision_image_download::resolve_base64(reference).await {
            Ok(value) => value,
            Err(error) => {
                return image_error(
                    StatusCode::BAD_GATEWAY,
                    format!("fetch cloudflare image: {error}"),
                );
            }
        }
    } else {
        reference.to_owned()
    };
    let mask = mask.trim();
    let mask = if mask.starts_with("http://") || mask.starts_with("https://") {
        match super::vision_image_download::resolve_base64(mask).await {
            Ok(value) => value,
            Err(error) => {
                return image_error(
                    StatusCode::BAD_GATEWAY,
                    format!("fetch cloudflare mask: {error}"),
                );
            }
        }
    } else {
        mask.to_owned()
    };
    let mut last = None;
    for connection in connections
        .into_iter()
        .filter(|connection| pinned.is_none_or(|id| id == connection.id))
    {
        if pinned.is_none()
            && (state
                .repo
                .is_connection_model_locked(&connection.id, model)
                .unwrap_or(false)
                || busbar_db::repo::connection_blocked_until(&connection.data)
                    .is_some_and(|until| until > chrono::Utc::now()))
        {
            continue;
        }
        let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
        let key = data
            .get("apiKey")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if key.is_empty() {
            return image_error(StatusCode::UNAUTHORIZED, "no API key found");
        }
        let base = data.get("baseUrl").and_then(Value::as_str).or_else(|| {
            busbar_providers::registry::get("cloudflare-ai").and_then(|config| config.systemone_url)
        });
        let Some(base) = base else {
            return image_error(
                StatusCode::BAD_REQUEST,
                "Cloudflare connection is missing an account URL",
            );
        };
        let endpoint = cloudflare_endpoint(base, model);
        if let Err(message) = crate::media::forward::validate_target_url(&endpoint).await {
            return image_error(StatusCode::FORBIDDEN, message);
        }
        let mut payload = cloudflare_payload(prompt, &request, model);
        if !reference.is_empty() {
            payload["image_b64"] = json!(reference);
        }
        if !mask.is_empty() {
            payload["mask_b64"] = json!(mask);
        }
        let multipart = matches!(
            model,
            "@cf/black-forest-labs/flux-2-dev"
                | "@cf/black-forest-labs/flux-2-klein-4b"
                | "@cf/black-forest-labs/flux-2-klein-9b"
        );
        crate::media::meter::note_connection(&connection);
        let client = match crate::media::forward_conn::connection_client(state, "cloudflare-ai", &data, false, &endpoint) {
            Ok(client) => client,
            Err(message) => return image_error(StatusCode::BAD_GATEWAY, message),
        };
        let mut upstream = client.post(&endpoint).bearer_auth(key);
        let response = if multipart {
            let boundary = format!("busbar-api-{}", uuid::Uuid::new_v4().simple());
            let mut fields = vec![("prompt", prompt.to_owned())];
            if let Some(width) = payload.get("width") {
                fields.push(("width", width.to_string()));
            }
            if let Some(height) = payload.get("height") {
                fields.push(("height", height.to_string()));
            }
            for name in [
                "negative_prompt",
                "guidance",
                "seed",
                "num_steps",
                "steps",
                "strength",
            ] {
                if let Some(value) = payload.get(name) {
                    fields.push((
                        name,
                        match value {
                            Value::String(value) => value.clone(),
                            _ => value.to_string(),
                        },
                    ));
                }
            }
            if !reference.is_empty() {
                fields.push(("image_b64", reference.clone()));
            }
            if !mask.is_empty() {
                fields.push(("mask_b64", mask.clone()));
            }
            let mut encoded = Vec::new();
            for (name, value) in fields {
                encoded.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes());
            }
            encoded.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
            upstream = upstream.header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            );
            upstream.body(encoded).send().await
        } else {
            upstream.json(&payload).send().await
        };
        let response = match response {
            Ok(value) => value,
            Err(_) => {
                last = Some(image_error(
                    StatusCode::BAD_GATEWAY,
                    "upstream cloudflare image request failed",
                ));
                continue;
            }
        };
        let status =
            StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let raw = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(_) => {
                return image_error(
                    StatusCode::BAD_GATEWAY,
                    "read cloudflare image response failed",
                );
            }
        };
        if !status.is_success() {
            let (retry, quota, message) = cloudflare_error(status, &raw);
            if !retry {
                return raw_response(status, &content_type, raw);
            }
            if !crate::media::is_probe() {
                let now = chrono::Utc::now();
                let cooldown = cloudflare_cooldown_until(now, quota);
                let until = cooldown.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                let _ = state.repo.lock_connection_rate_limit(
                    &connection.id,
                    &until,
                    status.as_u16() as i64,
                    &message,
                    1,
                );
            }
            if pinned.is_none() {
                last = Some(raw_response(status, &content_type, raw));
                continue;
            }
            return raw_response(status, &content_type, raw);
        }
        let normalized = normalize_cloudflare(&raw);
        let _ = state.repo.update_connection_last_used(&connection.id);
        return (
            StatusCode::OK,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            normalized,
        )
            .into_response();
    }
    last.unwrap_or_else(|| {
        image_error(
            StatusCode::NOT_FOUND,
            "no active connections for provider: cloudflare-ai",
        )
    })
}

fn cloudflare_endpoint(base: &str, model: &str) -> String {
    let base = base
        .trim_end_matches("/chat/completions")
        .trim_end_matches("/v1")
        .trim_end_matches("/ai")
        .trim_end_matches('/');
    let base = if base.ends_with("/ai/run") {
        base.to_owned()
    } else {
        format!("{base}/ai/run")
    };
    format!("{base}/{model}")
}

pub(super) fn cloudflare_dimensions(size: &str, width: Option<&Value>, height: Option<&Value>) -> (i64, i64) {
    if let Some((width, height)) = size.split_once('x')
        && let (Ok(width), Ok(height)) = (width.parse(), height.parse())
    {
        return (width, height);
    }
    match (
        width.and_then(cloudflare_dimension),
        height.and_then(cloudflare_dimension),
    ) {
        (Some(width), Some(height)) => (width, height),
        _ => (0, 0),
    }
}

fn cloudflare_dimension(value: &Value) -> Option<i64> {
    value
        .as_f64()
        .map(|number| number as i64)
        .or_else(|| value.as_str()?.trim().parse().ok())
}

pub(super) fn is_cloudflare_image_model(provider: &str, _model: &str) -> bool {
    busbar_providers::models::resolve_provider_alias(provider) == "cloudflare-ai"
}

pub(super) fn cloudflare_cooldown_until(
    now: chrono::DateTime<chrono::Utc>,
    quota: bool,
) -> chrono::DateTime<chrono::Utc> {
    if quota {
        (now.date_naive().succ_opt().expect("date within chrono range"))
            .and_hms_opt(0, 0, 0)
            .expect("midnight is valid")
            .and_utc()
    } else {
        now + chrono::Duration::minutes(5)
    }
}

pub(super) fn cloudflare_payload(prompt: &str, request: &Value, model: &str) -> Value {
    let (width, height) = cloudflare_dimensions(
        request.get("size").and_then(Value::as_str).unwrap_or_default(),
        request.get("width"),
        request.get("height"),
    );
    let dimensions = (width > 0 && height > 0).then_some((width, height));
    let mut payload = json!({"prompt":prompt});
    if !model.ends_with("flux-1-schnell")
        && let Some((width, height)) = dimensions
    {
        payload["width"] = json!(width);
        payload["height"] = json!(height);
    }

    if let Some(image) = request.get("image").and_then(Value::as_str).or_else(|| {
        request
            .get("images")
            .and_then(Value::as_array)
            .and_then(|images| images.first())
            .and_then(Value::as_str)
    }) {
        payload["image_b64"] = json!(image);
    }
    if let Some(mask) = request
        .get("mask")
        .and_then(Value::as_str)
        .or_else(|| request.get("mask_image").and_then(Value::as_str))
    {
        payload["mask_b64"] = json!(mask);
    }
    for key in [
        "negative_prompt",
        "guidance",
        "seed",
        "num_steps",
        "steps",
        "strength",
    ] {
        if let Some(value) = request
            .get(key)
            .filter(|value| !value.is_null() && *value != "")
        {
            payload[key] = value.clone();
        }
    }
    payload
}

pub(super) fn cloudflare_error(status: StatusCode, raw: &[u8]) -> (bool, bool, String) {
    let payload: Value = serde_json::from_slice(raw).unwrap_or(Value::Null);
    let mut quota = false;
    let mut route = false;
    let mut message = String::new();
    if let Some(errors) = payload.get("errors").and_then(Value::as_array) {
        for error in errors {
            match error.get("code").and_then(Value::as_i64) {
                Some(4006) => quota = true,
                Some(7003) => route = true,
                _ => {}
            }
            if message.is_empty() {
                message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
            }
        }
    }
    if message.is_empty() {
        message = String::from_utf8_lossy(&raw[..raw.len().min(300)])
            .trim()
            .to_owned();
    }
    (
        quota
            || status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::UNAUTHORIZED
            || status == StatusCode::FORBIDDEN
            || (status == StatusCode::BAD_REQUEST && route),
        quota,
        message,
    )
}

pub(super) fn normalize_cloudflare(raw: &[u8]) -> Vec<u8> {
    let now = chrono::Utc::now().timestamp();
    let Ok(payload) = serde_json::from_slice::<Value>(raw) else {
        return serde_json::to_vec(&json!({"created":now,"data":[{"b64_json":base64::engine::general_purpose::STANDARD.encode(raw)}]})).unwrap_or_default();
    };
    if payload.get("created").is_some() && payload.get("data").is_some() {
        return raw.to_vec();
    }
    let result = payload.get("result").unwrap_or(&payload);
    let result = result.get("result").unwrap_or(result);
    let entry = if let Some(image) = result.get("image").and_then(Value::as_str) {
        json!({"b64_json":image})
    } else if let Some(url) = result.as_str() {
        json!({"url":url})
    } else if let Some(data) = result
        .get("data")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
    {
        data.clone()
    } else {
        json!({"b64_json":base64::engine::general_purpose::STANDARD.encode(raw)})
    };
    serde_json::to_vec(&json!({"created":now,"data":[entry]})).unwrap_or_default()
}

fn raw_response(status: StatusCode, content_type: &str, bytes: bytes::Bytes) -> Response {
    let mut response = Response::new(axum::body::Body::from(bytes));
    *response.status_mut() = status;
    if let Ok(value) = axum::http::HeaderValue::from_str(content_type) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_TYPE, value);
    }
    response
}

fn pinned_connection(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-connection-id")
        .or_else(|| headers.get("x-provider-connection-id"))
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
}

fn gemini_image_reference(input: &str) -> Option<Value> {
    if let Some(uri) = input.strip_prefix("data:") {
        let (mime, data) = uri.split_once(";base64,")?;
        if mime.starts_with("image/") && !data.is_empty() {
            return Some(json!({"inlineData":{"mimeType":mime,"data":data}}));
        }
    }
    if !input.starts_with("http") && input.len() > 100 {
        return Some(json!({"inlineData":{"mimeType":"image/png","data":input}}));
    }
    None
}

fn gemini_quota_reset_seconds(body: &[u8]) -> Option<i64> {
    let payload: Value = serde_json::from_slice(body).ok()?;
    let now = chrono::Utc::now();
    payload.pointer("/error/details")?.as_array()?.iter().find_map(|detail| {
        let timestamp = detail.pointer("/metadata/quotaResetTimeStamp")?.as_str()?;
        let reset = chrono::DateTime::parse_from_rfc3339(timestamp).ok()?.with_timezone(&chrono::Utc);
        (reset > now).then(|| (reset - now).num_seconds() + 1)
    })
}

fn gemini_response_images(body: &[u8]) -> Option<Vec<Value>> {
    let payload: Value = serde_json::from_slice(body).ok()?;
    let images = payload
        .get("candidates")?
        .as_array()?
        .iter()
        .flat_map(|candidate| {
            candidate
                .pointer("/content/parts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
        .filter_map(|part| {
            let data = part.pointer("/inlineData/data")?.as_str()?;
            (!data.is_empty()).then(|| json!({"b64_json":data}))
        })
        .collect::<Vec<_>>();
    (!images.is_empty()).then_some(images)
}

pub(super) fn is_hf_image_model(provider: &str, model: &str) -> bool {
    busbar_providers::models::resolve_provider_alias(provider) == "huggingface"
        && hf_mapping(model).is_some()
}

pub(super) fn hf_mapping(model: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let normalized = model
        .trim_start_matches("huggingface/")
        .to_ascii_lowercase();
    match normalized.as_str() {
        "black-forest-labs/flux.1-dev" => Some(("fal-ai/fal-ai/flux/dev", "text-to-image", "")),
        "black-forest-labs/flux.1-krea-dev" => {
            Some(("fal-ai/fal-ai/flux/krea", "text-to-image", ""))
        }
        "black-forest-labs/flux.1-schnell" => {
            Some(("fal-ai/fal-ai/flux/schnell", "text-to-image", ""))
        }
        "black-forest-labs/flux.1-kontext-dev" => Some((
            "fal-ai/fal-ai/flux-kontext/dev",
            "image-to-image",
            "image_url",
        )),
        "black-forest-labs/flux.2-dev" => {
            Some(("fal-ai/fal-ai/flux-2/edit", "image-to-image", "image_urls"))
        }
        "black-forest-labs/flux.2-klein-9b" => Some((
            "fal-ai/fal-ai/flux-2/klein/9b/edit",
            "image-to-image",
            "image_urls",
        )),
        "black-forest-labs/flux.2-klein-4b" => Some((
            "fal-ai/fal-ai/flux-2/klein/4b/distilled/edit",
            "image-to-image",
            "image_urls",
        )),
        "black-forest-labs/flux.2-klein-base-9b" => Some((
            "fal-ai/fal-ai/flux-2/klein/9b/base/edit",
            "image-to-image",
            "image_urls",
        )),
        "black-forest-labs/flux.2-klein-base-4b" => Some((
            "fal-ai/fal-ai/flux-2/klein/4b/base/edit",
            "image-to-image",
            "image_urls",
        )),
        "stabilityai/stable-diffusion-xl-base-1.0" => {
            Some(("fal-ai/fal-ai/fast-sdxl", "text-to-image", ""))
        }
        "stabilityai/stable-diffusion-3.5-large" => Some((
            "fal-ai/fal-ai/stable-diffusion-v35-large",
            "text-to-image",
            "",
        )),
        "stabilityai/stable-diffusion-3.5-large-turbo" => Some((
            "fal-ai/fal-ai/stable-diffusion-v35-large/turbo",
            "text-to-image",
            "",
        )),
        "qwen/qwen-image" => Some(("fal-ai/fal-ai/qwen-image", "text-to-image", "")),
        "qwen/qwen-image-2512" => Some(("fal-ai/fal-ai/qwen-image-2512", "text-to-image", "")),
        "qwen/qwen-image-edit" => Some((
            "fal-ai/fal-ai/qwen-image-edit",
            "image-to-image",
            "image_urls",
        )),
        "qwen/qwen-image-edit-2509" => Some((
            "fal-ai/fal-ai/qwen-image-edit-2509",
            "image-to-image",
            "image_urls",
        )),
        "qwen/qwen-image-edit-2511" => Some((
            "fal-ai/fal-ai/qwen-image-edit-plus",
            "image-to-image",
            "image_urls",
        )),
        "ideogram-ai/ideogram-4-fp8" => Some(("fal-ai/ideogram/v4", "text-to-image", "")),
        "tencent/hunyuanimage-3.0" => Some((
            "fal-ai/fal-ai/hunyuan-image/v3/text-to-image",
            "text-to-image",
            "",
        )),
        "tongyi-mai/z-image-turbo" => Some(("fal-ai/fal-ai/z-image/turbo", "text-to-image", "")),
        "krea/krea-2-turbo" => Some(("fal-ai/fal-ai/krea-2/turbo", "text-to-image", "")),
        "hidream-ai/hidream-i1-fast" => {
            Some(("fal-ai/fal-ai/hidream-i1-fast", "text-to-image", ""))
        }
        "playgroundai/playground-v2.5-1024px-aesthetic" => {
            Some(("fal-ai/fal-ai/playground-v25", "text-to-image", ""))
        }
        _ => None,
    }
}

fn hf_source_refs(request: &Value) -> Vec<&str> {
    let mut refs = request
        .get("image")
        .and_then(Value::as_str)
        .into_iter()
        .collect::<Vec<_>>();
    if let Some(images) = request.get("images").and_then(Value::as_array) {
        refs.extend(images.iter().filter_map(|image| {
            image
                .as_str()
                .or_else(|| image.get("url").and_then(Value::as_str))
        }));
    }
    refs.into_iter()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect()
}

fn hf_size(size: &str) -> Option<Value> {
    let (width, height) = size.trim().split_once('x')?;
    Some(json!({"width":width.parse::<u32>().ok()?,"height":height.parse::<u32>().ok()?}))
}

fn image_error(status: StatusCode, message: impl Into<String>) -> Response {
    let message = message.into();
    (status, Json(json!({"error":{"message":message,"type":"invalid_request_error","code":"bad_request"}}))).into_response()
}

#[cfg(test)]
mod tests {
    use super::{
        cloudflare_error, cloudflare_payload, gemini_image_reference,
        gemini_quota_reset_seconds, gemini_response_images, hf_mapping, hf_size, normalize_cloudflare,
    };
    use axum::http::StatusCode;
    use serde_json::{Value, json};

    // go: internal/handlers/media/gemini_image_test.go::TestResolveGeminiImageInput
    #[test]
    fn gemini_image_input_resolution_matches_data_uri_bare_base64_and_rejections() {
        assert_eq!(gemini_image_reference("data:image/webp;base64,QUJD"), Some(json!({"inlineData":{"mimeType":"image/webp","data":"QUJD"}})));
        assert_eq!(gemini_image_reference(&"QUJDREVG".repeat(20)).unwrap()["inlineData"]["mimeType"], "image/png");
        for input in ["", "https://example.com/x.png", "short"] {
            assert_eq!(gemini_image_reference(input), None, "{input}");
        }
    }

    // go: internal/handlers/media/gemini_image_test.go::TestGeminiQuotaResetSeconds
    #[test]
    fn gemini_quota_reset_seconds_uses_future_timestamp_only() {
        let future = (chrono::Utc::now() + chrono::Duration::seconds(90)).to_rfc3339();
        let body = format!(r#"{{"error":{{"details":[{{"metadata":{{"quotaResetTimeStamp":"{future}"}}}}]}}}}"#);
        let seconds = gemini_quota_reset_seconds(body.as_bytes()).unwrap();
        assert!((60..=95).contains(&seconds), "{seconds}");
        let past = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let body = format!(r#"{{"error":{{"details":[{{"metadata":{{"quotaResetTimeStamp":"{past}"}}}}]}}}}"#);
        assert_eq!(gemini_quota_reset_seconds(body.as_bytes()), None);
        assert_eq!(gemini_quota_reset_seconds(br#"{"error":{}}"#), None);
    }

    // go: internal/handlers/media/gemini_image_test.go::TestGeminiImageResponseBody
    #[test]
    fn gemini_image_response_converts_inline_images_and_rejects_text_only() {
        let response = br#"{"candidates":[{"content":{"parts":[{"text":"here you go"},{"inlineData":{"mimeType":"image/png","data":"QUJD"}}]}}]}"#;
        let images = gemini_response_images(response).unwrap();
        assert_eq!(images, [json!({"b64_json":"QUJD"})]);
        assert_eq!(gemini_response_images(br#"{"candidates":[{"content":{"parts":[{"text":"no image"}]}}]}"#), None);
    }

    #[test]
    fn gemini_image_shapes_match_native_generate_content_contract() {
        assert_eq!(
            gemini_image_reference("data:image/jpeg;base64,AAAA").unwrap()["inlineData"]["mimeType"],
            "image/jpeg"
        );
        let response: Value = serde_json::from_slice(
            br#"{"candidates":[{"content":{"parts":[{"inlineData":{"data":"AAAA"}}]}}]}"#,
        )
        .unwrap();
        assert_eq!(
            gemini_response_images(&serde_json::to_vec(&response).unwrap()).unwrap()[0]["b64_json"],
            "AAAA"
        );
    }

    #[test]
    fn hf_mapping_resolves_router_models_and_size() {
        assert_eq!(
            hf_mapping("huggingface/black-forest-labs/FLUX.1-dev")
                .unwrap()
                .0,
            "fal-ai/fal-ai/flux/dev"
        );
        assert_eq!(
            hf_size("1024x768").unwrap(),
            json!({"width":1024,"height":768})
        );
    }

    #[test]
    fn hf_mapping_covers_router_catalog() {
        for model in [
            "black-forest-labs/FLUX.1-Krea-dev",
            "black-forest-labs/FLUX.2-klein-base-9B",
            "black-forest-labs/FLUX.2-klein-base-4B",
            "stabilityai/stable-diffusion-3.5-large-turbo",
            "Qwen/Qwen-Image",
            "Qwen/Qwen-Image-Edit-2511",
            "ideogram-ai/ideogram-4-fp8",
            "tencent/HunyuanImage-3.0",
            "Tongyi-MAI/Z-Image-Turbo",
            "krea/Krea-2-Turbo",
            "HiDream-ai/HiDream-I1-Fast",
            "playgroundai/playground-v2.5-1024px-aesthetic",
        ] {
            assert!(hf_mapping(model).is_some(), "{model}");
        }
    }

    #[test]
    fn cloudflare_image_payload_and_response_keep_openai_shape() {
        let input = json!({"width":512,"height":256,"seed":9,"image":"abc"});
        assert_eq!(
            cloudflare_payload("cat", &input, "flux")["image_b64"],
            "abc"
        );
        let output: Value =
            serde_json::from_slice(&normalize_cloudflare(br#"{"result":{"image":"AAAA"}}"#))
                .unwrap();
        assert_eq!(output["data"][0]["b64_json"], "AAAA");
        assert!(cloudflare_error(StatusCode::TOO_MANY_REQUESTS, b"{}").0);
    }
}
