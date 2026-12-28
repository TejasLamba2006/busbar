//! Relay deploys to Vercel, Deno Deploy and Cloudflare Workers; each registers
//! the deployed URL as a proxy pool (`POST /api/proxy-pools/{vercel,deno,cloudflare}-deploy`).

use std::time::Duration;

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Map, Value, json};

use crate::ApiState;
use crate::media::error_json::json_error;

const VERCEL_API: &str = "https://api.vercel.com";
const DENO_API: &str = "https://api.deno.com/v2";
const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4";
/// Cap on platform API response bodies.
const MAX_BODY: usize = 1 << 20;
const DENO_POLL_INTERVAL: Duration = Duration::from_secs(2);
const DENO_POLL_ATTEMPTS: usize = 30;

const VERCEL_RELAY_CODE: &str = r#"
export const config = { runtime: "edge" };

export default async function handler(req) {
  const target = req.headers.get("x-relay-target");
  const relayPath = req.headers.get("x-relay-path") || "/";
  if (!target) {
    return new Response(JSON.stringify({ error: "Missing x-relay-target header" }), {
      status: 400,
      headers: { "content-type": "application/json" },
    });
  }

  const targetUrl = target.replace(/\/$/, "") + relayPath;

  // Lossless forwarding (upstream 6af26a9): copy to a plain object
  // first so no header is dropped by accident.
  // Hop-by-hop headers, and whatever the platform adds that names the caller.
  const DROP = /^(host|connection|keep-alive|proxy-authenticate|proxy-authorization|proxy-connection|te|trailer|transfer-encoding|upgrade|content-length|x-relay-target|x-relay-path|x-real-ip|true-client-ip|client-ip|forwarded|via|cdn-loop)$|^(cf-|x-forwarded-|x-nf-|x-vercel-(ip-|forwarded-|proxy|id$|deployment-url$))/i;
  const headers = {};
  for (const [k, v] of req.headers.entries()) if (!DROP.test(k)) headers[k] = v;

  const response = await fetch(targetUrl, {
    method: req.method,
    headers,
    body: req.method !== "GET" && req.method !== "HEAD" ? req.body : undefined,
    duplex: "half",
  });

  return new Response(response.body, {
    status: response.status,
    headers: response.headers,
  });
}
"#;

const CLOUDFLARE_RELAY_CODE: &str = r#"
export default {
  async fetch(request, env, ctx) {
    const target = request.headers.get("x-relay-target");
    const relayPath = request.headers.get("x-relay-path") || "/";

    if (!target) {
      return new Response(JSON.stringify({ error: "Missing x-relay-target header" }), {
        status: 400,
        headers: { "content-type": "application/json" },
      });
    }

    const targetUrl = target.replace(/\/$/, "") + relayPath;
  // Hop-by-hop headers, and whatever the platform adds that names the caller.
  const DROP = /^(host|connection|keep-alive|proxy-authenticate|proxy-authorization|proxy-connection|te|trailer|transfer-encoding|upgrade|content-length|x-relay-target|x-relay-path|x-real-ip|true-client-ip|client-ip|forwarded|via|cdn-loop)$|^(cf-|x-forwarded-|x-nf-|x-vercel-(ip-|forwarded-|proxy|id$|deployment-url$))/i;
    const headers = new Headers();
    for (const [k, v] of request.headers) if (!DROP.test(k)) headers.append(k, v);
    const newRequestInit = {
      method: request.method,
      headers,
    };

    if (request.method !== "GET" && request.method !== "HEAD") {
      newRequestInit.body = request.body;
      newRequestInit.duplex = "half";
    }

    try {
      const response = await fetch(targetUrl, newRequestInit);
      return new Response(response.body, {
        status: response.status,
        headers: response.headers,
      });
    } catch (error) {
      return new Response(JSON.stringify({ error: error.message }), {
        status: 502,
        headers: { "content-type": "application/json" },
      });
    }
  },
};
"#;

const DENO_RELAY_CODE: &str = r#"Deno.serve(async (request) => {
  const target = request.headers.get("x-relay-target");
  const relayPath = request.headers.get("x-relay-path") || "/";

  if (!target) {
    return new Response(JSON.stringify({ error: "Missing x-relay-target header" }), {
      status: 400,
      headers: { "content-type": "application/json" },
    });
  }

  const targetUrl = target.replace(/\/$/, "") + relayPath;
  // Hop-by-hop headers, and whatever the platform adds that names the caller.
  const DROP = /^(host|connection|keep-alive|proxy-authenticate|proxy-authorization|proxy-connection|te|trailer|transfer-encoding|upgrade|content-length|x-relay-target|x-relay-path|x-real-ip|true-client-ip|client-ip|forwarded|via|cdn-loop)$|^(cf-|x-forwarded-|x-nf-|x-vercel-(ip-|forwarded-|proxy|id$|deployment-url$))/i;
  const newHeaders = new Headers();
  for (const [k, v] of request.headers) if (!DROP.test(k)) newHeaders.append(k, v);

  const init = {
    method: request.method,
    headers: newHeaders,
  };

  if (request.method !== "GET" && request.method !== "HEAD") {
    init.body = request.body;
    init.duplex = "half";
  }

  try {
    const response = await fetch(targetUrl, init);
    return new Response(response.body, {
      status: response.status,
      headers: response.headers,
    });
  } catch (error) {
    return new Response(JSON.stringify({ error: error.message }), {
      status: 502,
      headers: { "content-type": "application/json" },
    });
  }
});"#;

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/proxy-pools/vercel-deploy", post(vercel))
        .route("/api/proxy-pools/deno-deploy", post(deno))
        .route("/api/proxy-pools/cloudflare-deploy", post(cloudflare))
}

/// `body.projectName?.trim() || relay-<base36 millis>`.
fn relay_project_name(name: &str) -> String {
    let name = name.trim();
    if !name.is_empty() {
        return name.to_owned();
    }
    let mut millis = chrono::Utc::now().timestamp_millis().unsigned_abs();
    let mut digits = Vec::new();
    while millis > 0 {
        digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(millis % 36) as usize]);
        millis /= 36;
    }
    digits.reverse();
    format!("relay-{}", String::from_utf8_lossy(&digits))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Authenticated JSON API call; the body is capped at [`MAX_BODY`].
async fn platform_request(
    client: &reqwest::Client,
    method: reqwest::Method,
    url: &str,
    token: &str,
    body: Option<Vec<u8>>,
) -> Result<(u16, Vec<u8>), String> {
    let mut request = client.request(method, url);
    if !token.is_empty() {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
    }
    let response = request.send().await.map_err(|error| error.to_string())?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(|error| error.to_string())?;
    Ok((status, bytes[..bytes.len().min(MAX_BODY)].to_vec()))
}

/// Polls a deployment status endpoint every `interval` until `check` returns
/// `Ok(true)` or an error, or `attempts` are exhausted. Returns the last
/// parsed JSON body.
pub(super) async fn poll_deploy_status(
    client: &reqwest::Client,
    url: &str,
    token: &str,
    interval: Duration,
    attempts: usize,
    mut check: impl FnMut(&Map<String, Value>) -> Result<bool, String>,
) -> Result<Map<String, Value>, String> {
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(interval).await;
        }
        let (status, raw) =
            platform_request(client, reqwest::Method::GET, url, token, None).await?;
        let data = if status == 200 {
            serde_json::from_slice::<Map<String, Value>>(&raw).unwrap_or_default()
        } else {
            Map::new()
        };
        if check(&data)? {
            return Ok(data);
        }
    }
    Err("deployment timed out".into())
}

/// A revision has stopped moving; an absent status is not terminal.
pub(super) fn is_deno_terminal_status(status: &str) -> bool {
    matches!(
        status,
        "succeeded" | "failed" | "cancelled" | "canceled" | "error"
    )
}

/// Resolves a Deno revision to a terminal status, polling only while the work
/// is in flight; a status the deploy call already reported as terminal costs
/// no request.
pub(super) async fn await_deno_revision(
    client: &reqwest::Client,
    revision_url: &str,
    token: &str,
    upstream_status: &str,
    interval: Duration,
    attempts: usize,
) -> Result<String, String> {
    if is_deno_terminal_status(upstream_status) {
        return Ok(upstream_status.to_owned());
    }
    let revision = poll_deploy_status(client, revision_url, token, interval, attempts, |data| {
        Ok(is_deno_terminal_status(
            data.get("status")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        ))
    })
    .await
    .map_err(|error| format!("deploy did not finish: {error}"))?;
    Ok(revision
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned())
}

async fn created_pool(state: &ApiState, name: String, url: String, kind: &str) -> Response {
    match state
        .repo
        .insert_proxy_pool_data(&busbar_db::repo::ProxyPoolData {
            name,
            proxy_url: url.clone(),
            no_proxy: String::new(),
            r#type: kind.into(),
            strict_proxy: false,
            is_active: None,
            last_tested_at: None,
            last_error: None,
        }) {
        Ok(pool) => (
            StatusCode::CREATED,
            Json(json!({"proxyPool": pool, "deployUrl": url})),
        )
            .into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    }
}

type JsonBody = axum::body::Bytes;

fn parse_body(body: &JsonBody) -> Option<Value> {
    serde_json::from_slice::<Value>(body)
        .ok()
        .filter(Value::is_object)
}

fn status_of(code: u16) -> StatusCode {
    StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY)
}

fn upstream_failure(error: String) -> Response {
    json_error(StatusCode::BAD_GATEWAY, format!("upstream error: {error}"))
}

async fn vercel(State(state): State<ApiState>, body: JsonBody) -> Response {
    let Some(request) = parse_body(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let token = text(&request, "vercelToken").trim();
    if token.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Vercel API token is required");
    }
    let name = relay_project_name(text(&request, "projectName"));
    let deploy_body = json!({
        "name": name,
        "files": [
            {"file": "api/relay.js", "data": VERCEL_RELAY_CODE},
            {"file": "package.json", "data": json!({"name": name, "version": "1.0.0"}).to_string()},
            {"file": "vercel.json", "data": json!({"rewrites":[{"source":"/(.*)","destination":"/api/relay"}]}).to_string()},
        ],
        "projectSettings": {"framework": null},
        "target": "production",
    });
    let (status, raw) = match platform_request(
        &state.http,
        reqwest::Method::POST,
        &format!("{VERCEL_API}/v13/deployments"),
        token,
        Some(deploy_body.to_string().into_bytes()),
    )
    .await
    {
        Ok(response) => response,
        Err(error) => return upstream_failure(error),
    };
    if !(200..300).contains(&status) {
        let message = serde_json::from_slice::<Value>(&raw)
            .ok()
            .and_then(|value| {
                value
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| "Failed to create Vercel deployment".into());
        return json_error(status_of(status), message);
    }
    let deployment: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let deployment_id = Some(text(&deployment, "id"))
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| text(&deployment, "uid"));
    let project_id = Some(text(&deployment, "projectId"))
        .filter(|id| !id.is_empty())
        .unwrap_or(&name);

    // Disable deployment protection (Vercel Authentication): best effort.
    let _ = platform_request(
        &state.http,
        reqwest::Method::PATCH,
        &format!("{VERCEL_API}/v9/projects/{project_id}"),
        token,
        Some(json!({"ssoProtection": null}).to_string().into_bytes()),
    )
    .await;

    let ready = match poll_deploy_status(
        &state.http,
        &format!("{VERCEL_API}/v13/deployments/{deployment_id}"),
        token,
        Duration::from_secs(3),
        40,
        |data| match data
            .get("readyState")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "READY" => Ok(true),
            state @ ("ERROR" | "CANCELED") => Err(format!("Deployment failed: {state}")),
            _ => Ok(false),
        },
    )
    .await
    {
        Ok(ready) => ready,
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, error),
    };
    let url = format!(
        "https://{}",
        ready.get("url").and_then(Value::as_str).unwrap_or_default()
    );
    created_pool(&state, name, url, "vercel").await
}

async fn delete_deno_app(client: &reqwest::Client, token: &str, app_id: &str) {
    let _ = client
        .delete(format!("{DENO_API}/apps/{app_id}"))
        .bearer_auth(token)
        .send()
        .await;
}

async fn deno(State(state): State<ApiState>, body: JsonBody) -> Response {
    let Some(request) = parse_body(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let org_domain = text(&request, "orgDomain").trim();
    if org_domain.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Organization domain is required");
    }
    let token = text(&request, "denoToken").trim();
    if token.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "Deno Deploy API token is required");
    }
    let name = relay_project_name(text(&request, "projectName"));
    let create = json!({
        "slug": name,
        "labels": {"custom.kind": "busbar-relay"},
        "config": {
            "install": "deno install",
            "runtime": {"type": "dynamic", "entrypoint": "main.ts"},
        },
    });
    let (status, raw) = match platform_request(
        &state.http,
        reqwest::Method::POST,
        &format!("{DENO_API}/apps"),
        token,
        Some(create.to_string().into_bytes()),
    )
    .await
    {
        Ok(response) => response,
        Err(error) => return upstream_failure(error),
    };
    if !(200..300).contains(&status) {
        if status == 409 {
            return json_error(
                StatusCode::CONFLICT,
                format!("App \"{name}\" already exists. Choose a different name."),
            );
        }
        return json_error(
            status_of(status),
            format!(
                "Failed to create app ({status}): {}",
                String::from_utf8_lossy(&raw)
            ),
        );
    }
    let app: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let app_id = text(&app, "id");

    let deploy = json!({"assets": {"main.ts": {"kind": "file", "content": DENO_RELAY_CODE, "encoding": "utf-8"}}});
    let (status, raw) = match platform_request(
        &state.http,
        reqwest::Method::POST,
        &format!("{DENO_API}/apps/{app_id}/deploy"),
        token,
        Some(deploy.to_string().into_bytes()),
    )
    .await
    {
        Ok(response) => response,
        Err(error) => return upstream_failure(error),
    };
    if !(200..300).contains(&status) {
        delete_deno_app(&state.http, token, app_id).await;
        return json_error(
            status_of(status),
            format!(
                "Deploy failed ({status}): {}",
                String::from_utf8_lossy(&raw)
            ),
        );
    }
    let revision: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let final_status = match await_deno_revision(
        &state.http,
        &format!("{DENO_API}/revisions/{}", text(&revision, "id")),
        token,
        text(&revision, "status"),
        DENO_POLL_INTERVAL,
        DENO_POLL_ATTEMPTS,
    )
    .await
    {
        Ok(status) => status,
        Err(error) => {
            delete_deno_app(&state.http, token, app_id).await;
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, error);
        }
    };
    if final_status != "succeeded" {
        delete_deno_app(&state.http, token, app_id).await;
        return json_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Deploy failed with status: {final_status}"),
        );
    }
    let org_slug = org_domain.split('.').next().unwrap_or(org_domain);
    let url = format!("https://{name}.{org_slug}.deno.net");
    created_pool(&state, name, url, "deno").await
}

async fn cloudflare(State(state): State<ApiState>, body: JsonBody) -> Response {
    let Some(request) = parse_body(&body) else {
        return json_error(StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let account_id = text(&request, "accountId").trim();
    let token = text(&request, "apiToken").trim();
    if account_id.is_empty() || token.is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Cloudflare Account ID and API Token are required",
        );
    }
    let name = relay_project_name(text(&request, "projectName"));
    let script_url = format!("{CLOUDFLARE_API}/accounts/{account_id}/workers/scripts/{name}");

    // Cloudflare requires multipart/form-data for the Worker upload.
    let part = |bytes: Vec<u8>, file: &str, mime: &str| {
        reqwest::multipart::Part::bytes(bytes)
            .file_name(file.to_owned())
            .mime_str(mime)
    };
    let metadata = json!({
        "main_module": "index.js",
        "compatibility_date": "2024-03-20",
        "observability": {"enabled": true},
    });
    let form = match (
        part(
            CLOUDFLARE_RELAY_CODE.as_bytes().to_vec(),
            "index.js",
            "application/javascript+module",
        ),
        part(
            metadata.to_string().into_bytes(),
            "metadata.json",
            "application/json",
        ),
    ) {
        (Ok(index), Ok(meta)) => reqwest::multipart::Form::new()
            .part("index.js", index)
            .part("metadata", meta),
        _ => return json_error(StatusCode::INTERNAL_SERVER_ERROR, "invalid multipart part"),
    };
    let upload = match state
        .http
        .put(&script_url)
        .bearer_auth(token)
        .multipart(form)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return upstream_failure(error.to_string()),
    };
    let upload_status = upload.status().as_u16();
    let raw = upload.bytes().await.unwrap_or_default();
    if !(200..300).contains(&upload_status) {
        let message = serde_json::from_slice::<Value>(&raw[..raw.len().min(MAX_BODY)])
            .ok()
            .and_then(|value| {
                value
                    .pointer("/errors/0/message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|message| !message.is_empty())
            .unwrap_or_else(|| "Failed to upload Worker to Cloudflare".into());
        return json_error(status_of(upload_status), message);
    }

    // Enable the workers.dev subdomain for the script: best effort.
    let _ = platform_request(
        &state.http,
        reqwest::Method::POST,
        &format!("{script_url}/subdomain"),
        token,
        Some(json!({"enabled": true}).to_string().into_bytes()),
    )
    .await;

    let subdomain = match platform_request(
        &state.http,
        reqwest::Method::GET,
        &format!("{CLOUDFLARE_API}/accounts/{account_id}/workers/subdomain"),
        token,
        None,
    )
    .await
    {
        Ok((200, raw)) => serde_json::from_slice::<Value>(&raw)
            .ok()
            .and_then(|value| {
                value
                    .pointer("/result/subdomain")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .filter(|subdomain| !subdomain.is_empty()),
        _ => None,
    };
    let Some(subdomain) = subdomain else {
        return json_error(
            StatusCode::BAD_REQUEST,
            "Worker deployed but failed to retrieve workers.dev subdomain. Make sure you have setup a workers.dev subdomain in Cloudflare Dashboard.",
        );
    };
    let url = format!("https://{name}.{subdomain}.workers.dev");
    created_pool(&state, name, url, "cloudflare").await
}

#[cfg(test)]
#[path = "tools_deploy_test.rs"]
mod tools_deploy_test;
