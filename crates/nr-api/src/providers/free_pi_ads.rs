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
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use url::Url;

use crate::ApiState;

pub(super) const TTL: Duration = Duration::from_secs(900);
pub(super) static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
pub(super) const MAX_PENDING_ADS: usize = 64;
pub(super) const MAX_WARM_ADS: usize = 128;
pub(super) const WARM_TTL: Duration = Duration::from_secs(900);
static WARM: LazyLock<Mutex<HashMap<String, Warm>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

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
    pub(super) body: String,
    pub(super) cta: String,
    #[serde(rename = "imageUrl")]
    pub(super) image_url: String,
}
pub(super) struct Pending {
    pub(super) ad: Ad,
    pub(super) expires: Instant,
}

struct Warm {
    ad: Ad,
    fetched_at: Instant,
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
        .unwrap_or(nr_providers::free_pi::ORIGIN)
        .trim_end_matches('/');
    let origin = ["/v1/chat/completions", "/chat/completions", "/v1"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .unwrap_or(base);
    let session = free_pi_session_id(token);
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
    if let Some(ad) = take_warm_ad(&query.connection_id) {
        store_pending_ad(query.connection_id.clone(), ad.clone());
        return Json(json!({"ad":ad})).into_response();
    }
    let response = state
        .http
        .get(format!("{origin}/ads/next?slot=banner"))
        .bearer_auth(token)
        .header("Accept", "application/json")
        .header("x-session-id", session)
        .timeout(Duration::from_secs(8))
        .send()
        .await;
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
        click_url: field(&wire, "click_url"),
        source: field(&wire, "source"),
        creative: Creative {
            title: field(&wire["creative"], "title").unwrap_or_default(),
            body: field(&wire["creative"], "body").unwrap_or_default(),
            cta: field(&wire["creative"], "cta").unwrap_or_default(),
            image_url: field(&wire["creative"], "image_url").unwrap_or_default(),
        },
    };
    store_pending_ad(query.connection_id.clone(), ad.clone());
    store_warm_ad(query.connection_id, ad.clone());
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

fn store_warm_ad(connection_id: String, ad: Ad) {
    store_warm_at(connection_id, ad, Instant::now());
}

fn store_warm_at(connection_id: String, ad: Ad, fetched_at: Instant) {
    let mut warm = WARM.lock().unwrap();
    warm.retain(|_, entry| {
        fetched_at
            .checked_duration_since(entry.fetched_at)
            .is_some_and(|age| age <= WARM_TTL)
    });
    if warm.len() >= MAX_WARM_ADS
        && !warm.contains_key(&connection_id)
        && let Some(oldest) = warm
            .iter()
            .min_by_key(|(_, entry)| entry.fetched_at)
            .map(|(key, _)| key.clone())
    {
        warm.remove(&oldest);
    }
    warm.insert(connection_id, Warm { ad, fetched_at });
}

pub(super) fn take_warm_ad(connection_id: &str) -> Option<Ad> {
    let mut warm = WARM.lock().unwrap();
    let expired = warm
        .get(connection_id)
        .is_some_and(|entry| entry.fetched_at.elapsed() > WARM_TTL);
    if expired {
        warm.remove(connection_id);
    }
    warm.get(connection_id).map(|entry| entry.ad.clone())
}

pub(super) async fn prefetch_all_handler(State(state): State<ApiState>) -> impl IntoResponse {
    prefetch_all(&state).await;
    Json(json!({"started":true})).into_response()
}

pub(super) async fn prefetch_all(state: &ApiState) {
    let Ok(connections) = state.repo.get_provider_connections_in_scope("free-pi", true, None) else {
        return;
    };
    let mut active = 0usize;
    let mut tasks = Vec::new();
    for connection in connections {
        if active >= 4 {
            break;
        }
        let Ok(data) = serde_json::from_str::<Value>(&connection.data) else {
            continue;
        };
        let token = data
            .get("accessToken")
            .or_else(|| data.get("apiKey"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if token.is_empty() {
            continue;
        }
        let base = data.get("baseUrl").and_then(Value::as_str).unwrap_or("");
        let session = free_pi_session_id(token);
        let origin = ["/v1/chat/completions", "/chat/completions", "/v1"]
            .iter()
            .find_map(|suffix| base.trim_end_matches('/').strip_suffix(suffix))
            .unwrap_or(base.trim_end_matches('/'))
            .to_owned();
        let id = connection.id;
        let token = token.to_owned();
        let state = state.clone();
        tasks.push(tokio::spawn(async move {
            let response = state
                .http
                .get(format!("{origin}/ads/next?slot=banner"))
                .bearer_auth(&token)
                .header("Accept", "application/json")
                .header("x-session-id", &session)
                .timeout(Duration::from_secs(8))
                .send()
                .await;
            let Ok(response) = response else {
                return;
            };
            if !response.status().is_success() {
                return;
            }
            let Ok(value) = response.json::<Value>().await else {
                return;
            };
            let Some(ad_id) = value.get("ad_id").and_then(Value::as_str) else {
                return;
            };
            let ad = Ad {
                ad_id: ad_id.into(),
                click_token: field(&value, "click_token").unwrap_or_default(),
                imp_url: field(&value, "imp_url").unwrap_or_default(),
                click_url: field(&value, "click_url"),
                source: field(&value, "source"),
                creative: Creative {
                    title: field(&value["creative"], "title").unwrap_or_default(),
                    body: field(&value["creative"], "body").unwrap_or_default(),
                    cta: field(&value["creative"], "cta").unwrap_or_default(),
                    image_url: field(&value["creative"], "image_url").unwrap_or_default(),
                },
            };
            store_warm_ad(id, ad.clone());
            report_impression(&state, &token, &origin, &session, &ad).await;
        }));
        active += 1;
    }
    for task in tasks {
        let _ = task.await;
    }
}

async fn report_impression(state: &ApiState, token: &str, origin: &str, session: &str, ad: &Ad) {
    if !ad.imp_url.is_empty() {
        if !allowed_pixel(&ad.imp_url) {
            return;
        }
        let _ = state.http.get(&ad.imp_url).send().await;
    }
    let _ = state
        .http
        .post(format!("{origin}/ads/impression"))
        .bearer_auth(token)
        .header("x-session-id", session)
        .json(&json!({"ad_id":ad.ad_id,"click_token":ad.click_token,"imp_fired":true}))
        .send()
        .await;
}
#[cfg(test)]
pub(super) fn warm_count() -> usize {
    let mut warm = WARM.lock().unwrap();
    warm.retain(|_, entry| entry.fetched_at.elapsed() <= WARM_TTL);
    warm.len()
}

#[cfg(test)]
pub(super) fn test_take_warm(connection_id: &str) -> Option<Ad> {
    take_warm_ad(connection_id)
}

#[cfg(test)]
pub(super) fn store_warm_for_test(connection_id: String, ad: Ad, age: Duration) {
    store_warm_at(connection_id, ad, Instant::now() - age);
}

fn free_pi_session_id(token: &str) -> String {
    let payload = token
        .split('.')
        .nth(1)
        .and_then(|encoded| {
            base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, encoded).ok()
        })
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
    payload
        .as_ref()
        .and_then(|value| {
            value
                .get("session_id")
                .or_else(|| value.get("sessionId"))
                .and_then(Value::as_str)
        })
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| token.to_owned())
}
fn field(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}
async fn impression(
    State(state): State<ApiState>,
    body: axum::body::Bytes,
) -> impl IntoResponse {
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
    if !ad.imp_url.is_empty() {
        if !allowed_pixel(&ad.imp_url) {
            return(StatusCode::BAD_GATEWAY,Json(json!({"error":"free-pi ad: refused impression pixel on a non-allowlisted host"}))).into_response();
        }
        let _ = state
            .http
            .get(&ad.imp_url)
            .timeout(Duration::from_secs(8))
            .send()
            .await;
    }
    let response = state
        .http
        .post(format!("{origin}/ads/impression"))
        .bearer_auth(token)
        .header("x-session-id", session)
        .json(&json!({"ad_id":ad.ad_id,"click_token":ad.click_token,"imp_fired":true}))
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
        nr_providers::free_pi::IMPRESSION_HOSTS
            .iter()
            .any(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
    })
}
