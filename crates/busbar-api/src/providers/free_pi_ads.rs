use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::ApiState;

pub(super) const TTL: Duration = Duration::from_secs(900);
pub(super) static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
pub(super) const MAX_PENDING_ADS: usize = 64;
// A redirect would fetch a host outside the pixel allowlist.
static PIXEL: LazyLock<reqwest::Client> = LazyLock::new(|| {
    busbar_executor::egress::with_outbound_proxy(
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()),
    )
    .build()
    .unwrap_or_default()
});

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Ad {
    pub(super) ad_id: String,
    #[serde(skip)]
    pub(super) click_token: String,
    #[serde(skip)]
    pub(super) imp_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) click_url: Option<String>,
    pub(super) creative: Creative,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) source: Option<String>,
}
#[derive(Clone, Serialize)]
pub(super) struct Creative {
    pub(super) title: String,
    #[serde(rename = "brandName", skip_serializing_if = "String::is_empty")]
    pub(super) brand_name: String,
    pub(super) body: String,
    pub(super) cta: String,
    #[serde(rename = "imageUrl")]
    pub(super) image_url: String,
}
pub(super) struct Pending {
    pub(super) ad: Ad,
    pub(super) expires: Instant,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ConnectionQuery {
    #[serde(rename = "connectionId")]
    connection_id: String,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Impression {
    connection_id: String,
    ad_id: String,
}

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/free-pi/ad", get(get_ad))
        .route("/api/free-pi/ad/impression", post(impression))
}
async fn credentials(state: &ApiState, id: &str) -> Result<(String, String, String), StatusCode> {
    let Some(conn) = state
        .repo
        .get_provider_connection_by_id(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    else {
        return Err(StatusCode::NOT_FOUND);
    };
    if conn.provider != "free-pi" {
        return Err(StatusCode::NOT_FOUND);
    }
    let data: Value = serde_json::from_str(&conn.data).unwrap_or(Value::Null);
    let token = data
        .get("accessToken")
        .or_else(|| data.get("apiKey"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or(StatusCode::NOT_FOUND)?;
    let base = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or(busbar_providers::free_pi::ORIGIN)
        .trim_end_matches('/');
    let origin = ["/v1/chat/completions", "/chat/completions", "/v1"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .unwrap_or(base);
    let session = busbar_executor::free_pi_session_id(token);
    Ok((token.into(), origin.into(), session))
}
async fn get_ad(
    State(state): State<ApiState>,
    Query(query): Query<ConnectionQuery>,
) -> impl IntoResponse {
    let (token, origin, session) = match credentials(&state, &query.connection_id).await {
        Ok(value) => value,
        Err(status) => {
            return (
                status,
                Json(json!({"error":"no free-pi connection with a credential for that id"})),
            )
                .into_response();
        }
    };
    let turn_id = uuid::Uuid::new_v4().to_string();
    let gravity = gravity_context(&session, &token);
    let request = state
        .http
        .get(format!("{origin}/ads/next?slot=banner"))
        .bearer_auth(&token)
        .header("Accept", "application/json")
        .header("User-Agent", busbar_providers::free_pi::USER_AGENT)
        .header("Content-Type", "application/json")
        .header("x-ad-context", "none")
        .header("x-session-id", &session)
        .header(
            "x-client-version",
            busbar_providers::free_pi::CLIENT_VERSION,
        )
        .header("x-client-os", client_os())
        .header("x-client-arch", client_arch())
        .header("x-ad-layout", "2")
        .header("x-ad-trigger", "launch")
        .header("x-turn-id", turn_id)
        .header("x-gravity-context", gravity);
    let mut request = request;
    if let Some(timezone) = timezone() {
        request = request.header("x-client-timezone", timezone);
    }
    if let Some(locale) = locale() {
        request = request.header("x-client-locale", locale);
    }
    let response = request.timeout(Duration::from_secs(8)).send().await;
    let Ok(response) = response else {
        return Json(json!({"ad":null})).into_response();
    };
    if !response.status().is_success() {
        return Json(json!({"ad":null})).into_response();
    }
    let Ok(wire) = response.json::<Value>().await else {
        return Json(json!({"ad":null})).into_response();
    };
    let Some(ad_id) = wire
        .get("ad_id")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return Json(json!({"ad":null})).into_response();
    };
    let ad = Ad {
        ad_id: ad_id.into(),
        click_token: wire
            .get("click_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into(),
        imp_url: wire
            .get("imp_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .into(),
        // Own ads carry their click token inside the URL, so it is passed on unchanged.
        click_url: field(&wire, "click_url").filter(|url| url.starts_with("https://")),
        source: field(&wire, "source"),
        creative: Creative {
            title: field(&wire["creative"], "headline").unwrap_or_default(),
            brand_name: field(&wire["creative"], "brand_name").unwrap_or_default(),
            body: field(&wire["creative"], "body").unwrap_or_default(),
            cta: field(&wire["creative"], "cta").unwrap_or_default(),
            image_url: field(&wire["creative"], "image_url")
                .or_else(|| field(&wire["creative"], "icon_url"))
                .unwrap_or_default(),
        },
    };
    store_pending_ad(query.connection_id, ad.clone());
    Json(json!({"ad":ad})).into_response()
}

pub(super) fn store_pending_ad(connection_id: String, ad: Ad) {
    let mut pending = PENDING.lock().unwrap();
    let now = Instant::now();
    pending.retain(|_, entry| entry.expires > now);
    if pending.len() >= MAX_PENDING_ADS
        && !pending.contains_key(&connection_id)
        && let Some(key) = pending
            .iter()
            .min_by_key(|(_, entry)| entry.expires)
            .map(|(key, _)| key.clone())
    {
        pending.remove(&key);
    }
    pending.insert(
        connection_id,
        Pending {
            ad,
            expires: now + TTL,
        },
    );
}

fn field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}
async fn impression(State(state): State<ApiState>, body: axum::body::Bytes) -> impl IntoResponse {
    let input: Impression = serde_json::from_slice(&body).unwrap_or_default();
    if input.connection_id.is_empty() || input.ad_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"connectionId and adId are required"})),
        )
            .into_response();
    }
    let ad = {
        let mut cache = PENDING.lock().unwrap();
        let Some(entry) = cache.get(&input.connection_id) else {
            return(StatusCode::CONFLICT,Json(json!({"error":"no matching unreported ad for this connection; an impression requires a creative served by this gateway"}))).into_response();
        };
        if entry.expires <= Instant::now() || entry.ad.ad_id != input.ad_id {
            return(StatusCode::CONFLICT,Json(json!({"error":"no matching unreported ad for this connection; an impression requires a creative served by this gateway"}))).into_response();
        }
        cache.remove(&input.connection_id).unwrap().ad
    };
    let (token, origin, session) = match credentials(&state, &input.connection_id).await {
        Ok(value) => value,
        Err(status) => {
            return (
                status,
                Json(json!({"error":"no free-pi connection with a credential for that id"})),
            )
                .into_response();
        }
    };
    // Only Gravity ads carry a pixel of their own.
    let pixel = ad.source.as_deref() == Some("gravity") && allowed_pixel(&ad.imp_url);
    let imp_fired = if pixel {
        let _ = PIXEL
            .get(&ad.imp_url)
            .timeout(Duration::from_secs(8))
            .send()
            .await;
        true
    } else {
        false
    };
    let mut report = json!({"ad_id":ad.ad_id,"click_token":ad.click_token});
    if imp_fired {
        report["imp_fired"] = json!(true);
    }
    let response = state
        .http
        .post(format!("{origin}/ads/impression"))
        .bearer_auth(token)
        .header("User-Agent", busbar_providers::free_pi::USER_AGENT)
        .header("x-session-id", session)
        .json(&report)
        .timeout(Duration::from_secs(8))
        .send()
        .await;
    match response{Ok(response)if response.status().is_success()=>(StatusCode::OK,Json(json!({"recorded":true}))).into_response(),Ok(response)=>(StatusCode::BAD_GATEWAY,Json(json!({"error":format!("free-pi ad: impression HTTP {}",response.status().as_u16())}))).into_response(),Err(error)=>(StatusCode::BAD_GATEWAY,Json(json!({"error":error.to_string()}))).into_response()}
}

pub(super) fn allowed_pixel(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https" {
        return false;
    }
    url.host_str().is_some_and(|host| {
        busbar_providers::free_pi::IMPRESSION_HOSTS
            .iter()
            .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
    })
}

fn client_os() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "win32"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        std::env::consts::OS
    }
}

fn client_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        arch => arch,
    }
}

fn timezone() -> Option<String> {
    std::env::var("TZ")
        .ok()
        .filter(|tz| !tz.trim().is_empty() && !tz.contains(".."))
        .or_else(|| {
            std::fs::read_link("/etc/localtime")
                .ok()
                .and_then(|path| {
                    path.to_string_lossy()
                        .split_once("zoneinfo/")
                        .map(|(_, zone)| zone.to_owned())
                })
                .filter(|zone| !zone.contains(".."))
                .or_else(|| {
                    std::fs::read_to_string("/etc/timezone")
                        .ok()
                        .map(|zone| zone.trim().to_owned())
                        .filter(|zone| !zone.is_empty() && !zone.contains(".."))
                })
        })
}

fn locale() -> Option<String> {
    ["LC_ALL", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
}

fn gravity_context(session: &str, token: &str) -> String {
    let user_id = token
        .split('.')
        .nth(1)
        .and_then(|payload| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload.trim_end_matches('='))
                .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
                .ok()
        })
        .and_then(|payload| serde_json::from_slice::<Value>(&payload).ok())
        .and_then(|claims| {
            claims
                .get("sub")
                .and_then(Value::as_str)
                .map(|sub| format!("{:x}", Sha256::digest(sub.as_bytes())))
        });
    let mut context = json!({"sessionId": session});
    if let Some(user_id) = user_id {
        context["userId"] = json!(user_id);
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(context.to_string())
}
