//! UC web (uncensored.com persona) image lane, ported from Go `uc_web.go` / `uc_web_handlers.go`:
//! the catalogs, the aspect mapping and `/v1/images/generations`. Video lives in `uc_web_video.rs`,
//! the Clerk session and artifact plumbing in `uc_web_session.rs`.

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};

use super::uc_web_session::{self as session, UcEndpoints, UcError};
use crate::ApiState;

const DEFAULT_IMAGE: &str = "seedream-v4.5";
const IMAGE_MODE: &str = "dev";
const MODERATION: &str = "SUPER_LIGHT";
const COUNTRY: &str = "US";

/// One image catalog entry; empty `aspects` means any ratio, non-empty `resolutions` pins the
/// `resolution` field.
pub(super) struct ImageModel {
    pub id: &'static str,
    /// The `model_version` when it differs from the catalog id.
    pub upstream: Option<&'static str>,
    pub aspects: &'static [&'static str],
    pub resolutions: &'static [&'static str],
}

const fn image(id: &'static str, aspects: &'static [&'static str]) -> ImageModel {
    ImageModel { id, upstream: None, aspects, resolutions: &[] }
}

const fn image_res(
    id: &'static str,
    aspects: &'static [&'static str],
    resolutions: &'static [&'static str],
) -> ImageModel {
    ImageModel { id, upstream: None, aspects, resolutions }
}

const ALL_RATIOS: &[&str] = &["1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9"];
const FLARE_RATIOS: &[&str] = &[
    "1:1", "3:2", "2:3", "3:4", "4:3", "4:5", "5:4", "9:16", "16:9", "21:9", "2:1", "1:2", "3:1", "1:3", "9:21",
];
const WIDE_SEVEN: &[&str] = &["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3"];

/// Mirrors upstream `UC_IMAGE_MODELS`: ids are the `model_version` values `/v2/image-gen` accepts.
pub(super) static IMAGE_CATALOG: &[ImageModel] = &[
    image("seedream-v4.5", &["1:1", "16:9", "9:16", "4:3", "3:4"]),
    image("seedream-v5", WIDE_SEVEN),
    image_res(
        "seedream-v5-flash",
        &["1:1", "16:9", "9:16", "4:3", "3:4", "3:2", "2:3", "4:5", "5:4", "21:9"],
        &["1k", "1.5k", "2k"],
    ),
    image_res("nano-banana-pro-ultra", ALL_RATIOS, &["4k", "8k"]),
    image_res("nano-banana-pro", ALL_RATIOS, &["1k", "2k", "4k"]),
    image("nano-banana", &["1:1", "9:16", "16:9", "3:4", "4:3", "3:2", "2:3", "5:4", "4:5", "21:9"]),
    image_res("nano-banana-2", ALL_RATIOS, &["1k", "2k", "4k"]),
    image("gpt-image", &["1:1", "2:3", "3:2"]),
    image("gpt-image-2", ALL_RATIOS),
    image("gpt-image-2.5-flare", FLARE_RATIOS),
    image("gpt-image-2.5-sunburst", FLARE_RATIOS),
    ImageModel {
        id: "wan-2.6-image",
        upstream: Some("wan-2.6"),
        aspects: &["1:1", "4:3", "3:4", "3:2", "2:3"],
        resolutions: &[],
    },
    image("wan-2.7-text-to-image", WIDE_SEVEN),
    image("wan-2.7-text-to-image-pro", WIDE_SEVEN),
    image("prefect-pony-xl", WIDE_SEVEN),
    image("1.0", &[]),
    image("1.1", &[]),
    image("2.0", &[]),
    image("flux-2-max", &[]),
    image("SDXL", &[]),
    image("realism", &[]),
    image("realism-2", &[]),
    image("z-image-turbo", &[]),
];

/// Pixel size `/v2/image-gen` accepts per aspect ratio.
const ASPECT_DIMS: &[(&str, &str, &str)] = &[
    ("1:1", "1024", "1024"),
    ("16:9", "1024", "576"),
    ("9:16", "576", "1024"),
    ("4:3", "1024", "768"),
    ("3:4", "768", "1024"),
    ("3:2", "1152", "768"),
    ("2:3", "768", "1152"),
    ("4:5", "896", "1120"),
    ("5:4", "1120", "896"),
    ("21:9", "1344", "576"),
];

/// Resolves the size parameter to an aspect ratio and pixel size, honouring the model's allowed
/// ratios (empty = any). A `WxH` size picks the closest allowed ratio; anything unrecognised falls
/// back to the first allowed ratio (or 1:1).
pub(super) fn aspect_for(size: &str, allowed: &[&str]) -> Option<Map<String, Value>> {
    let is_allowed = |aspect: &str| allowed.is_empty() || allowed.contains(&aspect);
    let pick = |aspect: &str| {
        let (name, width, height) = *ASPECT_DIMS.iter().find(|(name, ..)| *name == aspect)?;
        is_allowed(aspect).then(|| {
            let mut out = Map::new();
            out.insert("aspect_ratio".into(), json!(name));
            out.insert("imageWidth".into(), json!(width));
            out.insert("imageHeight".into(), json!(height));
            out
        })
    };
    let raw = size.trim();
    if let Some(direct) = pick(raw) {
        return Some(direct);
    }
    if let Some((w, h)) = raw.split_once('x')
        && let (Ok(width), Ok(height)) = (w.parse::<f64>(), h.parse::<f64>())
        && width > 0.0
        && height > 0.0
    {
        let mut best = None;
        let mut best_delta = 1e9;
        for (name, aw, ah) in ASPECT_DIMS {
            if !is_allowed(name) {
                continue;
            }
            let (aw, ah): (f64, f64) = (aw.parse().unwrap_or(0.0), ah.parse().unwrap_or(1.0));
            let delta = (aw / ah - width / height).abs();
            if delta < best_delta {
                best_delta = delta;
                best = Some(*name);
            }
        }
        if let Some(best) = best {
            return pick(best);
        }
    }
    pick(allowed.first().copied().unwrap_or("1:1")).or_else(|| pick("1:1"))
}

/// `/v1/images/generations` for uc-web. `model` is the resolved model id; the request's own
/// `model` field only matters when it is empty.
pub(super) async fn image_lane(
    state: &ApiState,
    endpoints: &UcEndpoints,
    model: &str,
    body: &[u8],
) -> Response {
    match generate_image(state, endpoints, model, body).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn generate_image(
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
    let model = if matches!(model, "" | "uc-web" | "uc") { DEFAULT_IMAGE } else { model };
    let Some(spec) = IMAGE_CATALOG.iter().find(|entry| entry.id == model) else {
        return Err(UcError::new(
            400,
            format!("Unknown UC image model {model:?} — see the provider's model list"),
        ));
    };

    let session = session::acquire(state, endpoints, "image").await?;
    let mut payload = json!({
        "prompt": prompt,
        "mode": IMAGE_MODE,
        "model_version": spec.upstream.unwrap_or(model),
        "m_n_user": true,
        "moderationMode": MODERATION,
        "country": COUNTRY,
        "vdiscount": false,
    });
    if let (Some(object), Some(aspect)) = (payload.as_object_mut(), aspect_for(text("size"), spec.aspects)) {
        object.extend(aspect);
    }
    if !spec.resolutions.is_empty() {
        let want = text("resolution").to_lowercase();
        let resolution = spec.resolutions.iter().find(|candidate| **candidate == want).unwrap_or(&spec.resolutions[0]);
        payload["resolution"] = json!(resolution);
    }
    let (url, timeout) = session::post_json(state, &endpoints.image_url, &session.api_headers(), &payload).await?;
    session::poll_result(state, endpoints, &url, timeout).await?;
    let (b64, mime) = session::download(state, &url).await?;
    Ok(media_json(&b64, &mime))
}

/// The OpenAI media shape with one base64 artifact (Go `writeUcMediaJSON`).
pub(super) fn media_json(b64: &str, mime: &str) -> Response {
    let mut entry = json!({"b64_json": b64});
    if !mime.is_empty() {
        entry["mime_type"] = json!(mime);
    }
    (
        StatusCode::OK,
        Json(json!({"created": chrono::Utc::now().timestamp(), "data": [entry]})),
    )
        .into_response()
}
