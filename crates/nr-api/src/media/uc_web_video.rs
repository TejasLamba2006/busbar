//! UC web video lane, ported from Go `handleUcWebVideo`: text-to-video posts a null media blob;
//! image-to-video uploads the input image through the signed-URL endpoint first.

use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use super::{
    uc_web::media_json,
    uc_web_session::{self as session, Session, UcEndpoints, UcError},
};
use crate::ApiState;

const DEFAULT_VIDEO: &str = "default";

/// One video catalog entry; `t2v` / `i2v` gate the input image.
struct VideoModel {
    id: &'static str,
    t2v: bool,
    i2v: bool,
    aspects: &'static [&'static str],
    resolutions: &'static [&'static str],
    seconds: &'static [i64],
}

const fn video(id: &'static str) -> VideoModel {
    VideoModel { id, t2v: true, i2v: true, aspects: &[], resolutions: &[], seconds: &[] }
}

const STANDARD_ASPECTS: &[&str] = &["auto", "16:9", "9:16", "1:1"];

const fn standard(id: &'static str, resolutions: &'static [&'static str]) -> VideoModel {
    VideoModel { id, t2v: true, i2v: true, aspects: STANDARD_ASPECTS, resolutions, seconds: &[5, 8] }
}

const RES_480_720: &[&str] = &["480p", "720p"];

/// Mirrors upstream `UC_VIDEO_MODELS`: ids are the `model` values `/image_to_video` accepts.
static VIDEO_CATALOG: &[VideoModel] = &[
    standard("default", RES_480_720),
    standard("turbo", RES_480_720),
    standard("wan-2.2-uncensored-v2", RES_480_720),
    standard("wan-2.2-uncensored", RES_480_720),
    standard("wan-2.6", &[]),
    video("wan-2.6-ultra"),
    video("wan-2.7"),
    video("wan-2.7-pro"),
    video("wan-2.7-uncensored"),
    video("wan-2.7-uncensored-v2"),
    video("wan-3.0"),
    video("wan-3.0-uncensored"),
    video("wan-3.0-uncensored-pro"),
    VideoModel { seconds: &[4, 8, 12], ..video("sora-2") },
    VideoModel { seconds: &[4, 8, 12], ..video("sora-2-pro") },
    video("grok-imagine-video"),
    video("bytedance-seedance-2.0"),
    video("seedance-2.0-fast"),
    video("seedance-2.0-uncensored"),
    video("seedance-2.0-fast-uncensored"),
    video("seedance-2.0-mini-uncensored"),
    video("seedance-2.0-mini-turbo"),
    video("seedance-v1.5-pro-uncensored"),
    video("seedance-2.5-uncensored"),
    video("seedance-2.5"),
    video("vidu-q3-uncensored"),
    video("av-gen-v2"),
    video("cosmos-predict"),
    video("minimax-h3"),
    video("happyhorse-1.0"),
    video("wan/v2.2-a14b"),
];

/// The video aspect for the model's allowed list.
fn video_aspect(spec: &VideoModel) -> &'static str {
    if spec.aspects.contains(&"auto") {
        "auto"
    } else {
        spec.aspects.first().copied().unwrap_or("9:16")
    }
}

/// A positive whole second count from a JSON number or numeric string.
fn positive_seconds(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number.as_f64().filter(|n| *n > 0.0).map(|n| n as i64),
        Value::String(text) => text.parse::<i64>().ok().filter(|n| *n > 0),
        _ => None,
    }
}

/// `/v1/videos/generations` for uc-web. `model` is the resolved model id.
pub(super) async fn video_lane(
    state: &ApiState,
    endpoints: &UcEndpoints,
    model: &str,
    body: &[u8],
) -> Response {
    match generate(state, endpoints, model, body).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn generate(
    state: &ApiState,
    endpoints: &UcEndpoints,
    model: &str,
    body: &[u8],
) -> Result<Response, UcError> {
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let prompt = text("prompt").trim();
    if prompt.is_empty() {
        return Err(UcError::plain("missing required field: prompt"));
    }
    let model = if model.is_empty() {
        text("model").trim_start_matches("uc-web/").trim_start_matches("uc/")
    } else {
        model
    };
    let model = if model.is_empty() { DEFAULT_VIDEO } else { model };
    let Some(spec) = VIDEO_CATALOG.iter().find(|entry| entry.id == model) else {
        return Err(UcError::new(
            400,
            format!("Unknown UC video model {model:?} — see the provider's model list"),
        ));
    };
    let input_image = Some(text("image"))
        .filter(|image| !image.is_empty())
        .or_else(|| {
            request
                .get("images")
                .and_then(Value::as_array)
                .and_then(|images| images.first())
                .and_then(Value::as_str)
        })
        .unwrap_or_default();
    if !input_image.is_empty() && !spec.i2v {
        return Err(UcError::new(400, format!("UC video model {model:?} does not accept an input image")));
    }
    if input_image.is_empty() && !spec.t2v {
        return Err(UcError::new(400, format!("UC video model {model:?} requires an input image")));
    }
    let seconds = positive_seconds(request.get("seconds"))
        .or_else(|| spec.seconds.first().copied())
        .unwrap_or(5);

    let session = session::acquire(state, endpoints, "video").await?;
    let headers = session.api_headers();
    let requested_resolution = text("resolution");
    let resolution = spec
        .resolutions
        .iter()
        .find(|candidate| **candidate == requested_resolution)
        .or(spec.resolutions.first())
        .copied()
        .unwrap_or("480p");
    let mut payload = json!({
        "prompt": prompt,
        "media_blob_name": null,
        "num_frames": seconds * 16 + 1,
        "frames_per_second": 16,
        "num_inference_steps": 30,
        "guide_scale": 5,
        "shift": 5,
        "aspect_ratio": video_aspect(spec),
        "pro_mode": model == "wan-3.0-uncensored-pro",
        "turbo": model == "turbo",
        "resolution": resolution,
        "sora_resolution": resolution,
        "end_frame_blob_name": null,
        "model": model,
        "seconds": seconds,
        "video_to_video_duration": seconds,
        "vdiscount": false,
    });
    if !input_image.is_empty() {
        payload["media_blob_name"] = json!(upload_input_image(state, endpoints, &session, &headers, input_image).await?);
    }
    let (url, timeout) = session::post_json(state, &endpoints.video_url, &headers, &payload).await?;
    session::poll_result(state, endpoints, &url, timeout).await?;
    let (b64, mime) = session::download(state, &url).await?;
    Ok(media_json(&b64, &mime))
}

/// Stores the input image in UC's bucket through a signed URL and returns its blob name.
async fn upload_input_image(
    state: &ApiState,
    endpoints: &UcEndpoints,
    session: &Session,
    headers: &axum::http::HeaderMap,
    reference: &str,
) -> Result<String, UcError> {
    if session.uid.is_empty() {
        return Err(UcError::new(401, "Could not derive the account uid — re-paste the full Cookie header"));
    }
    let image = session::resolve_image_bytes(reference).await?;
    let signed = session::post_json_into(
        state,
        &endpoints.signed_url,
        headers,
        &json!({"content_type": "image/png", "user_identifier": session.uid}),
    )
    .await?;
    let field = |key: &str| signed.get(key).and_then(Value::as_str).filter(|value| !value.is_empty());
    let (Some(signed_url), Some(blob_name)) = (field("signed_url"), field("blob_name")) else {
        return Err(UcError::new(502, "UC signed-url response missing signed_url or blob_name"));
    };
    let put = state
        .http
        .put(signed_url)
        .header("content-type", "image/png")
        .body(image)
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
        .map_err(|cause| UcError::new(502, format!("UC input-image upload failed: {cause}")))?;
    if put.status() != reqwest::StatusCode::OK {
        let status = put.status().as_u16();
        return Err(UcError::new(status, format!("UC input-image upload failed (HTTP {status})")));
    }
    Ok(blob_name.to_owned())
}
