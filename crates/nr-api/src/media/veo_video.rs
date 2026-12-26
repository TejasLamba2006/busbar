//! veoaifree-web video lane (Go `handleVeoFreeWebVideo`): submit, poll `final-video-results`, then
//! download the mp4 through the artifact guards in `veo_web.rs`.

use axum::{http::StatusCode, response::Response};
use base64::Engine;
use serde_json::Value;

use super::{
    uc_web::media_json,
    veo_web::{
        MAX_POLLS, Session, VeoEndpoints, aspect, download_with_retry, fetch_nonce, first_chars,
        post_ajax, rejected,
    },
};

/// `/v1/videos/generations` for veoaifree-web. Every failure answers 502, as in Go.
pub(super) async fn video_lane(endpoints: &VeoEndpoints, body: &[u8]) -> Response {
    match generate(endpoints, body).await {
        Ok(response) => response,
        Err(message) => crate::media::error_json::json_error(StatusCode::BAD_GATEWAY, message),
    }
}

async fn generate(endpoints: &VeoEndpoints, body: &[u8]) -> Result<Response, String> {
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let text = |key: &str| request.get(key).and_then(Value::as_str).unwrap_or_default();
    let prompt = text("prompt").trim();
    if prompt.is_empty() {
        return Err("missing required field: prompt".into());
    }
    let mut session = Session::default();
    let nonce = fetch_nonce(endpoints, &mut session).await?;
    let submitted = post_ajax(
        endpoints,
        &mut session,
        &nonce,
        &[
            ("prompt", prompt),
            ("totalVariations", "1"),
            ("aspectRatio", &aspect(text("size"), "VIDEO_ASPECT_RATIO")),
            ("actionType", "full-video-generate"),
        ],
    )
    .await?;
    if rejected(&submitted) {
        return Err(format!("veoaifree video submit failed: {}", first_chars(submitted.trim())));
    }
    let scene_data = submitted.trim();

    for poll in 0..MAX_POLLS {
        tokio::time::sleep(endpoints.poll_interval).await;
        let Ok(answer) = post_ajax(
            endpoints,
            &mut session,
            &nonce,
            &[("sceneData", scene_data), ("actionType", "final-video-results")],
        )
        .await
        else {
            continue;
        };
        if rejected(&answer) {
            continue;
        }
        let Some(artifact_url) = answer
            .split([',', '\n'])
            .map(str::trim)
            .find(|part| part.starts_with("http://") || part.starts_with("https://"))
        else {
            continue;
        };
        let bytes = download_with_retry(endpoints, &mut session, artifact_url).await?;
        tracing::info!(polls = poll + 1, "veoaifree video ready");
        return Ok(media_json(&base64::engine::general_purpose::STANDARD.encode(bytes), "video/mp4"));
    }
    Err("veoaifree video generation timed out after 10 minutes".into())
}
