use axum::{Json, Router, extract::State, http::StatusCode, response::IntoResponse, routing::post};
use serde_json::{Value, json};
use sha1::{Digest as Sha1Digest, Sha1};
use sha2::Sha256;
use std::{sync::LazyLock, time::Duration};

use crate::{ApiState, media::error_json::json_error};
const API: &str = "https://api.netlify.com/api/v1";
/// Digest-deployed functions run no build step, so the bundle is served verbatim by the
/// Lambda-compatible runtime: CommonJS `exports.handler` with a string body (Go `netlifyRelayCode`).
pub(super) const FUNCTION: &str = r#"exports.handler = async (event) => {
  const headers = {};
  for (const [k, v] of Object.entries(event.headers || {})) {
    headers[k.toLowerCase()] = v;
  }

  const target = headers["x-relay-target"];
  const relayPath = headers["x-relay-path"] || "/";

  if (!target) {
    return {
      statusCode: 400,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: "Missing x-relay-target header" }),
    };
  }

  const targetUrl = target.replace(/\/$/, "") + relayPath;
  // Hop-by-hop headers, and whatever the platform adds that names the caller.
  const DROP = /^(host|connection|keep-alive|proxy-authenticate|proxy-authorization|proxy-connection|te|trailer|transfer-encoding|upgrade|content-length|x-relay-target|x-relay-path|x-real-ip|true-client-ip|client-ip|forwarded|via|cdn-loop)$|^(cf-|x-forwarded-|x-nf-|x-vercel-(ip-|forwarded-|proxy|id$|deployment-url$))/i;
  const forwardHeaders = { ...event.headers };
  for (const k of Object.keys(forwardHeaders)) {
    if (DROP.test(k)) delete forwardHeaders[k];
  }

  try {
    const upstream = await fetch(targetUrl, {
      method: event.httpMethod,
      headers: forwardHeaders,
      body: event.httpMethod !== "GET" && event.httpMethod !== "HEAD" && event.body
        ? event.isBase64Encoded
          ? Buffer.from(event.body, "base64")
          : event.body
        : undefined,
    });
    // Lambda response body must be a string: returning the stream object
    // fails with cannot-unmarshal-object-into-Go-struct-field (live 502).
    // So buffer here: text for API payloads (JSON/SSE), base64 for binary.
    // Tradeoff vs the other relays: SSE arrives buffered, stays valid SSE.
    const responseHeaders = {};
    upstream.headers.forEach((value, key) => {
      responseHeaders[key] = value;
    });
    const contentType = upstream.headers.get("content-type") || "";
    const isText = new RegExp("^(text/|[^;]*json|[^;]*event-stream|[^;]*javascript|[^;]*xml|[^;]*urlencoded)", "i").test(contentType);
    const rawBody = await upstream.arrayBuffer();
    const responseBody = isText
      ? Buffer.from(rawBody).toString("utf8")
      : Buffer.from(rawBody).toString("base64");
    return {
      statusCode: upstream.status,
      headers: responseHeaders,
      body: responseBody,
      isBase64Encoded: !isText,
    };
  } catch (error) {
    return {
      statusCode: 502,
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ error: error.message || "Relay fetch failed" }),
    };
  }
};
"#;
const INDEX: &str = "<!doctype html>\n<html><head><meta charset=\"utf-8\"><title>Busbar Relay</title></head>\n<body><p>Busbar relay function lives at <code>/.netlify/functions/relay</code>.</p></body></html>\n";
static INVALID_NAME: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new("[^a-z0-9-]").expect("regex"));
static DASHES: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new("-+").expect("regex"));

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/proxy-pools/netlify-deploy", post(deploy))
}
fn site_name(input: &str) -> String {
    let normalized = input.trim().to_lowercase();
    let invalid = INVALID_NAME.replace_all(&normalized, "-");
    let name = DASHES.replace_all(&invalid, "-");
    let name = name.trim_matches('-');
    if name.is_empty() {
        format!("relay-{:x}", chrono::Utc::now().timestamp_millis())
    } else {
        name.to_owned()
    }
}
fn zip_function() -> Vec<u8> {
    let name = b"relay.js";
    let data = FUNCTION.as_bytes();
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                0xedb8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    let crc = !crc;
    let size = data.len() as u32;
    let mut zip = Vec::with_capacity(data.len() + 128);
    zip.extend_from_slice(&0x04034b50u32.to_le_bytes());
    zip.extend_from_slice(&20u16.to_le_bytes());
    zip.extend_from_slice(&0x0800u16.to_le_bytes());
    // Compression method (stored), then the DOS time and date.
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&crc.to_le_bytes());
    zip.extend_from_slice(&size.to_le_bytes());
    zip.extend_from_slice(&size.to_le_bytes());
    zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(name);
    zip.extend_from_slice(data);
    let central_start = zip.len() as u32;
    zip.extend_from_slice(&0x02014b50u32.to_le_bytes());
    zip.extend_from_slice(&20u16.to_le_bytes());
    zip.extend_from_slice(&20u16.to_le_bytes());
    zip.extend_from_slice(&0x0800u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&crc.to_le_bytes());
    zip.extend_from_slice(&size.to_le_bytes());
    zip.extend_from_slice(&size.to_le_bytes());
    zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u32.to_le_bytes());
    zip.extend_from_slice(&0u32.to_le_bytes());
    zip.extend_from_slice(name);
    let central_size = zip.len() as u32 - central_start;
    zip.extend_from_slice(&0x06054b50u32.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip.extend_from_slice(&1u16.to_le_bytes());
    zip.extend_from_slice(&1u16.to_le_bytes());
    zip.extend_from_slice(&central_size.to_le_bytes());
    zip.extend_from_slice(&central_start.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes());
    zip
}
fn sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn sha1(data: &[u8]) -> String {
    format!("{:x}", Sha1::digest(data))
}
/// The relay function zip and the SHA-256 the deploy announces for it.
fn relay_zip() -> (Vec<u8>, String) {
    let zip = zip_function();
    let digest = sha256(&zip);
    (zip, digest)
}
/// The site `index.html` and its SHA-1.
fn index_file() -> (&'static [u8], String) {
    (INDEX.as_bytes(), sha1(INDEX.as_bytes()))
}
fn relay_url(site_url: &str) -> String {
    format!("{}/.netlify/functions/relay", site_url.strip_suffix('/').unwrap_or(site_url))
}

/// A failure of the digest-deploy flow: an API rejection keeps the status Netlify gave, anything
/// else (transport fault, failed or timed-out poll) is a gateway fault.
#[derive(Debug)]
enum NetlifyError {
    Api(StatusCode, String),
    Failed(String),
}
impl NetlifyError {
    fn status(&self) -> StatusCode {
        match self {
            Self::Api(status, _) => *status,
            Self::Failed(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
    fn message(&self) -> &str {
        match self {
            Self::Api(_, message) | Self::Failed(message) => message,
        }
    }
}

/// API root and poll shape; tests aim these at a loopback fake.
struct Plan {
    api: String,
    interval: Duration,
    attempts: u32,
}
fn plan() -> Plan {
    #[cfg(test)]
    if let Some(plan) = tests::forced_plan() {
        return plan;
    }
    Plan {
        api: API.to_owned(),
        interval: Duration::from_secs(3),
        attempts: 40,
    }
}

#[cfg(test)]
#[path = "tools_netlify_test.rs"]
mod tests;
async fn api(
    state: &ApiState,
    method: reqwest::Method,
    url: &str,
    token: &str,
    body: Option<Vec<u8>>,
    content_type: &str,
) -> Result<(StatusCode, Vec<u8>), String> {
    let mut request = state
        .http
        .request(method, url)
        .timeout(Duration::from_secs(30))
        .bearer_auth(token)
        .header("User-Agent", "Busbar");
    if let Some(body) = body {
        request = request.header("Content-Type", content_type).body(body);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    Ok((status, bytes[..bytes.len().min(1 << 20)].to_vec()))
}
fn upstream_error(status: StatusCode, bytes: &[u8], fallback: &str) -> NetlifyError {
    let value: Value = serde_json::from_slice(bytes).unwrap_or(Value::Null);
    let message = value
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| value.get("error").and_then(Value::as_str))
        .unwrap_or(fallback)
        .to_owned();
    NetlifyError::Api(status, message)
}
async fn deploy(
    State(state): State<ApiState>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> axum::response::Response {
    let Ok(Json(body)) = body else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let token = body
        .get("netlifyToken")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if token.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Netlify API token is required");
    }
    let raw_name = body
        .get("projectName")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .or_else(|| body.get("siteName").and_then(Value::as_str))
        .unwrap_or("");
    let name = site_name(raw_name);
    let result = do_deploy(&state, token, &name).await;
    let url = match result {
        Ok(url) => url,
        Err(error) => return json_error(error.status(), error.message()),
    };
    let pool = match state
        .repo
        .insert_proxy_pool_data(&busbar_db::repo::ProxyPoolData {
            name: name.clone(),
            proxy_url: url.clone(),
            no_proxy: String::new(),
            r#type: "netlify".into(),
            strict_proxy: false,
            is_active: None,
            last_tested_at: None,
            last_error: None,
        }) {
        Ok(pool) => pool,
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    };
    (
        StatusCode::CREATED,
        Json(json!({"proxyPool": pool, "deployUrl": url})),
    )
        .into_response()
}
async fn do_deploy(
    state: &ApiState,
    token: &str,
    name: &str,
) -> Result<String, NetlifyError> {
    let plan = plan();
    let (status, bytes) = api(
        state,
        reqwest::Method::POST,
        &format!("{}/sites", plan.api),
        token,
        Some(json!({"name": name}).to_string().into_bytes()),
        "application/json",
    )
    .await
    .map_err(|e| NetlifyError::Failed(format!("createNetlifySite: {e}")))?;
    if !status.is_success() {
        let error = upstream_error(status, &bytes, "Failed to create Netlify site");
        return Err(match error {
            NetlifyError::Api(StatusCode::UNPROCESSABLE_ENTITY, msg) => NetlifyError::Api(
                StatusCode::CONFLICT,
                format!("{msg}. Site name \"{name}\" is taken — choose a different name."),
            ),
            other => other,
        });
    }
    let site: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let id = site
        .get("id")
        .or_else(|| site.get("site_id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(no_site_url)?;
    let site_url = site
        .get("ssl_url")
        .or_else(|| site.get("url"))
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .ok_or_else(no_site_url)?;
    let (zipped, function_digest) = relay_zip();
    let (index, index_digest) = index_file();
    let body = json!({"files":{"/index.html":index_digest},"functions":{"relay":function_digest}});
    let (status, bytes) = api(
        state,
        reqwest::Method::POST,
        &format!("{}/sites/{id}/deploys", plan.api),
        token,
        Some(body.to_string().into_bytes()),
        "application/json",
    )
    .await
    .map_err(|e| NetlifyError::Failed(format!("createNetlifyDeploy: {e}")))?;
    if !status.is_success() {
        return Err(upstream_error(
            status,
            &bytes,
            "Failed to create Netlify deploy",
        ));
    }
    let deploy: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let deploy_id = deploy
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| {
            NetlifyError::Api(
                StatusCode::BAD_GATEWAY,
                "Netlify deploy created but no deploy ID returned".into(),
            )
        })?;
    for sha in deploy
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if sha == index_digest {
            upload(
                state,
                token,
                &format!("{}/deploys/{deploy_id}/files/index.html", plan.api),
                index,
            )
            .await?;
        }
    }
    for sha in deploy
        .get("required_functions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if sha == function_digest {
            upload(
                state,
                token,
                &format!("{}/deploys/{deploy_id}/functions/relay?runtime=js", plan.api),
                &zipped,
            )
            .await?;
        }
    }
    let status_url = format!("{}/deploys/{deploy_id}", plan.api);
    for attempt in 0..plan.attempts {
        if attempt > 0 {
            tokio::time::sleep(plan.interval).await;
        }
        let (status, bytes) = api(state, reqwest::Method::GET, &status_url, token, None, "")
            .await
            .map_err(|e| NetlifyError::Failed(format!("awaitNetlifyDeploy: {e}")))?;
        if status == StatusCode::OK {
            let data: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            match data.get("state").and_then(Value::as_str).unwrap_or("") {
                "ready" => {
                    return Ok(relay_url(site_url));
                }
                "error" => {
                    return Err(NetlifyError::Failed(
                        data.get("error_message")
                            .and_then(Value::as_str)
                            .filter(|message| !message.is_empty())
                            .unwrap_or("Netlify deploy failed")
                            .into(),
                    ));
                }
                _ => (),
            }
        }
    }
    Err(NetlifyError::Failed("Netlify deploy timed out".into()))
}
fn no_site_url() -> NetlifyError {
    NetlifyError::Api(
        StatusCode::BAD_GATEWAY,
        "Netlify site created but no site URL returned".into(),
    )
}
async fn upload(
    state: &ApiState,
    token: &str,
    url: &str,
    body: &[u8],
) -> Result<(), NetlifyError> {
    let (status, bytes) = api(
        state,
        reqwest::Method::PUT,
        url,
        token,
        Some(body.to_vec()),
        "application/octet-stream",
    )
    .await
    .map_err(|e| NetlifyError::Failed(format!("uploadNetlifyAsset: {e}")))?;
    if status.is_success() {
        Ok(())
    } else {
        Err(upstream_error(
            status,
            &bytes,
            "Failed to upload Netlify asset",
        ))
    }
}
