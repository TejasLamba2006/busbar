use base64::Engine;
use serde_json::{Value, json};

use crate::relay::Dial;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrokMediaResult {
    pub b64: String,
    pub mime: String,
}

fn valid_aspect_ratio(size: &str) -> bool {
    let Some((width, height)) = size.split_once(':') else {
        return false;
    };
    !width.is_empty()
        && width.len() <= 2
        && !height.is_empty()
        && height.len() <= 2
        && width.bytes().all(|byte| byte.is_ascii_digit())
        && height.bytes().all(|byte| byte.is_ascii_digit())
        && !height.contains(':')
}

fn video_payload(prompt: &str, size: &str, duration: f64) -> Value {
    let aspect = if size.is_empty() || !valid_aspect_ratio(size) {
        "16:9"
    } else {
        size
    };
    json!({
        "temporary":true,"modelName":"imagine-video-gen",
        "message":format!("{prompt} --mode=custom"),"fileAttachments":[],"imageAttachments":[],
        "disableSearch":false,"enableImageStreaming":true,"enableSideBySide":true,
        "sendFinalMetadata":true,"toolOverrides":{},"isReasoning":false,
        "disableTextFollowUps":false,"disableMemory":true,"forceSideBySide":false,
        "isAsyncChat":false,"disableSelfHarmShortCircuit":false,
        "deviceEnvInfo":{"darkModeEnabled":false,"devicePixelRatio":2,"screenWidth":2056,"screenHeight":1329,"viewportWidth":2056,"viewportHeight":1083},
        "responseMetadata":{"experiments":[],"modelConfigOverride":{"modelMap":{}}},
        "mediaGenInput":{"textToVideo":{"prompt":prompt,"aspectRatio":aspect,"duration":if duration <= 0.0 {6.0} else {duration},"resolutionName":"480p"}},
        "kind":"CONVERSATION_KIND_IMAGINE"
    })
}

fn image_payload(prompt: &str, size: &str) -> Value {
    let message = if size.is_empty() {
        format!("Generate an image: {prompt}")
    } else {
        format!("Generate an image ({size}): {prompt}")
    };
    let mut payload = super::payload::payload("grok-4.1-fast", message);
    payload["enableImageGeneration"] = json!(true);
    payload["enableImageStreaming"] = json!(true);
    payload["imageGenerationCount"] = json!(1);
    payload
}

pub(super) fn find_video_url(text: &str) -> String {
    fn visit(value: &Value, last: &mut String) {
        match value {
            // Go `grokMp4URLRE` (`\.mp4(\?|#|$)`): the whole string is the hit, relative paths included.
            Value::String(text) => {
                if text
                    .match_indices(".mp4")
                    .any(|(index, _)| matches!(text.as_bytes().get(index + 4), None | Some(b'?' | b'#')))
                {
                    *last = text.clone();
                    return;
                }
                let trimmed = text.trim();
                if trimmed.starts_with(['{', '['])
                    && let Ok(nested) = serde_json::from_str::<Value>(trimmed)
                {
                    visit(&nested, last);
                }
            }
            Value::Array(items) => items.iter().for_each(|item| visit(item, last)),
            Value::Object(items) => items.values().for_each(|item| visit(item, last)),
            _ => {}
        }
    }
    let mut last = String::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
    {
        if let Ok(value) = serde_json::from_str::<Value>(line) {
            visit(&value, &mut last);
        }
    }
    last
}

fn final_image(body: &str) -> Option<(String, String)> {
    let mut final_image = None;
    for line in body
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
    {
        let Ok(event) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(raw) = event
            .pointer("/result/response/cardAttachment/jsonData")
            .and_then(Value::as_str)
        else {
            continue;
        };
        let Ok(data) = serde_json::from_str::<Value>(raw) else {
            continue;
        };
        let Some(chunk) = data.get("image_chunk") else {
            continue;
        };
        let progress = chunk.get("progress").and_then(Value::as_f64).or_else(|| {
            chunk
                .get("progress")
                .and_then(Value::as_str)
                .and_then(|value| value.parse().ok())
        });
        let Some(url) = chunk
            .get("imageUrl")
            .and_then(Value::as_str)
            .filter(|_| progress.is_some_and(|value| value >= 100.0))
        else {
            continue;
        };
        final_image = Some((
            url.to_owned(),
            chunk
                .get("mimeType")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        ));
    }
    final_image
}

pub(super) struct GenerateRequest<'a, C: Dial> {
    pub client: &'a C,
    pub chat_url: &'a str,
    pub assets_base: &'a str,
    pub cookie: &'a str,
    pub prompt: &'a str,
    pub kind: &'a str,
    pub size: &'a str,
    pub duration: f64,
    pub count: usize,
}

pub(super) async fn generate<C: Dial>(
    request: GenerateRequest<'_, C>,
) -> busbar_core::Result<Vec<GrokMediaResult>> {
    let GenerateRequest {
        client,
        chat_url,
        assets_base,
        cookie,
        prompt,
        kind,
        size,
        duration,
        count,
    } = request;
    if kind != "image" && kind != "video" {
        return Err(busbar_core::Error::bad_request(
            "grok-web supports image and video generation only",
        ));
    }
    if prompt.trim().is_empty() {
        return Err(busbar_core::Error::bad_request(
            "prompt is required for media generation",
        ));
    }
    let cookie = cookie_header(cookie);
    if cookie.is_empty() {
        return Err(busbar_core::Error::bad_request(
            "grok-web requires the grok.com Cookie header (sso) pasted into the connection",
        ));
    }
    let iterations = if kind == "image" { count.max(1) } else { 1 };
    let payload = if kind == "image" {
        image_payload(prompt, size)
    } else {
        video_payload(prompt, size, duration)
    };
    let mut results = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let response = client
            .post(chat_url)
            .header("cookie", &cookie)
            .header("accept", "text/event-stream")
            .json(&payload)
            .send()
            .await
            .map_err(|error| busbar_core::Error::Transport(error.to_string()))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| busbar_core::Error::Transport(error.to_string()))?;
        if status != reqwest::StatusCode::OK {
            let body = String::from_utf8_lossy(&bytes);
            if ["just a moment", "attention required", "cf-mitigated"]
                .iter()
                .any(|marker| body.to_ascii_lowercase().contains(marker))
            {
                return Err(busbar_core::Error::Upstream {
                    status: status.as_u16(),
                    body: "grok-web returned a Cloudflare challenge — re-copy the full Cookie header (with cf_clearance) from a logged-in grok.com browser on this machine".into(),
                });
            }
            return Err(busbar_core::Error::Upstream {
                status: status.as_u16(),
                body: format!(
                    "grok-web {kind} request failed: HTTP {} {}",
                    status.as_u16(),
                    body.chars().take(200).collect::<String>()
                ),
            });
        }
        let text = String::from_utf8_lossy(&bytes);
        let (url, mime) = if kind == "image" {
            final_image(&text).ok_or_else(|| busbar_core::Error::Upstream { status: 502, body: "grok-web returned no completed image chunk — the prompt may have been moderated or image generation is unavailable for this account".into() })?
        } else {
            let url = find_video_url(&text);
            if url.is_empty() {
                return Err(busbar_core::Error::Upstream { status: 502, body: "grok-web returned no video asset — quota may be exhausted (1 video/day) or the prompt was moderated".into() });
            }
            (url, String::new())
        };
        let url = if url.starts_with("http") {
            url
        } else {
            format!(
                "{}/{}",
                assets_base.trim_end_matches('/'),
                url.trim_start_matches('/')
            )
        };
        let asset = client
            .get(url)
            .header("cookie", &cookie)
            .header("referer", "https://grok.com/")
            .send()
            .await
            .map_err(|error| busbar_core::Error::Transport(error.to_string()))?;
        if asset.status() != reqwest::StatusCode::OK {
            return Err(busbar_core::Error::Upstream {
                status: asset.status().as_u16(),
                body: format!("HTTP {}", asset.status().as_u16()),
            });
        }
        let asset_mime = asset
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let bytes = asset
            .bytes()
            .await
            .map_err(|error| busbar_core::Error::Transport(error.to_string()))?;
        let mime = if asset_mime.is_empty() {
            if mime.is_empty() {
                "image/jpeg".into()
            } else {
                mime
            }
        } else {
            asset_mime
        };
        results.push(GrokMediaResult {
            b64: base64::engine::general_purpose::STANDARD.encode(bytes),
            mime,
        });
    }
    Ok(results)
}

use super::cookie_header;
