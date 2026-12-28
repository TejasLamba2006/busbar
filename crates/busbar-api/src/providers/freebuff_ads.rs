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
use sha2::{Digest, Sha256};

use crate::ApiState;

pub(super) const TTL: Duration = Duration::from_secs(900);
pub(super) const MAX_PENDING_ADS: usize = 64;
pub(super) static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Ad {
    pub(super) ad_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) click_url: Option<String>,
    pub(super) creative: Creative,
    #[serde(skip)]
    pub(super) imp_url: String,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Creative {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) cta: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) image_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) sponsor_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) brand_color: Option<String>,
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
        .route("/api/freebuff/ad", get(get_ad))
        .route("/api/freebuff/ad/impression", post(impression))
}

async fn credentials(state: &ApiState, id: &str) -> Result<(String, String), StatusCode> {
    let Some(conn) = state
        .repo
        .get_provider_connection_by_id(id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    else {
        return Err(StatusCode::NOT_FOUND);
    };
    if conn.provider != "freebuff" {
        return Err(StatusCode::NOT_FOUND);
    }
    let data: Value = serde_json::from_str(&conn.data).unwrap_or(Value::Null);
    let token = ["accessToken", "apiKey", "authToken"]
        .into_iter()
        .filter_map(|key| data.get(key).and_then(Value::as_str))
        .find(|token| !token.is_empty())
        .ok_or(StatusCode::NOT_FOUND)?;
    let base = data
        .get("baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("https://www.codebuff.com")
        .trim_end_matches('/');
    let origin = ["/v1/chat/completions", "/chat/completions", "/v1"]
        .iter()
        .find_map(|suffix| base.strip_suffix(suffix))
        .unwrap_or(base);
    Ok((token.to_owned(), origin.to_owned()))
}

pub(super) fn store_pending_ad(connection_id: String, ad: Ad) {
    let mut pending = PENDING.lock().unwrap();
    let now = Instant::now();
    pending.retain(|_, entry| entry.expires > now);
    if pending.len() >= MAX_PENDING_ADS
        && !pending.contains_key(&connection_id)
        && let Some(oldest) = pending
            .iter()
            .min_by_key(|(_, entry)| entry.expires)
            .map(|(key, _)| key.clone())
    {
        pending.remove(&oldest);
    }
    pending.insert(
        connection_id,
        Pending {
            ad,
            expires: now + TTL,
        },
    );
}

async fn get_ad(
    State(state): State<ApiState>,
    Query(query): Query<ConnectionQuery>,
) -> impl IntoResponse {
    let (token, origin) = match credentials(&state, &query.connection_id).await {
        Ok(value) => value,
        Err(status) => {
            return (
                status,
                Json(json!({"error":"no freebuff connection with a credential for that id"})),
            )
                .into_response();
        }
    };
    let response = state
        .http
        .post(format!("{origin}/api/v1/ads"))
        .bearer_auth(token)
        .header("User-Agent", "Freebuff-CLI/0.2.36")
        .json(&json!({"surface":"cli_chat","placementId":"CLI-Statusline"}))
        .timeout(Duration::from_secs(8))
        .send()
        .await;
    let Ok(response) = response else {
        return (Json(json!({"ad":null}))).into_response();
    };
    if response.status() == StatusCode::NO_CONTENT {
        return Json(json!({"ad":null})).into_response();
    }
    if !response.status().is_success() {
        return Json(json!({"ad":null})).into_response();
    }
    let Ok(payload) = response.json::<Value>().await else {
        return Json(json!({"ad":null})).into_response();
    };
    let Some(first) = payload.pointer("/ads/0") else {
        return Json(json!({"ad":null})).into_response();
    };
    let imp_url = first.get("impUrl").and_then(Value::as_str).unwrap_or("");
    if imp_url.is_empty() {
        return Json(json!({"ad":null})).into_response();
    }
    let id = format!(
        "fb-ad-{}",
        hex::encode(&Sha256::digest(imp_url.as_bytes())[..8])
    );
    let creative = Creative {
        title: field(first, "title"),
        body: field(first, "adText"),
        cta: field(first, "cta"),
        image_url: field(first, "favicon"),
        sponsor_name: field(first, "sponsorName"),
        brand_color: field(first, "brandColor"),
    };
    let ad = Ad {
        ad_id: id,
        click_url: field(first, "clickUrl").or_else(|| field(first, "url")),
        creative,
        imp_url: imp_url.to_owned(),
    };
    store_pending_ad(query.connection_id, ad.clone());
    Json(json!({"ad":ad})).into_response()
}
pub(super) fn field(value: &Value, key: &str) -> Option<String> {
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
        let mut pending = PENDING.lock().unwrap();
        let Some(entry) = pending.get(&input.connection_id) else {
            return(StatusCode::CONFLICT,Json(json!({"error":"no matching unreported ad for this connection; an impression requires a creative served by this gateway"}))).into_response();
        };
        if entry.expires <= Instant::now() || entry.ad.ad_id != input.ad_id {
            return(StatusCode::CONFLICT,Json(json!({"error":"no matching unreported ad for this connection; an impression requires a creative served by this gateway"}))).into_response();
        }
        pending.remove(&input.connection_id).unwrap().ad
    };
    let (token, origin) = match credentials(&state, &input.connection_id).await {
        Ok(value) => value,
        Err(status) => {
            return (
                status,
                Json(json!({"error":"no freebuff connection with a credential for that id"})),
            )
                .into_response();
        }
    };
    let response = state
        .http
        .post(format!("{origin}/api/v1/ads/impression"))
        .bearer_auth(token)
        .header("User-Agent", "Freebuff-CLI/0.2.36")
        .json(&json!({"impUrl":ad.imp_url,"mode":"LITE","surface":"cli_chat"}))
        .timeout(Duration::from_secs(8))
        .send()
        .await;
    match response{Ok(response)if response.status().is_success()=>(StatusCode::OK,Json(json!({"recorded":true}))).into_response(),Ok(response)=>(StatusCode::BAD_GATEWAY,Json(json!({"error":format!("freebuff ad: impression HTTP {}",response.status().as_u16())}))).into_response(),Err(error)=>(StatusCode::BAD_GATEWAY,Json(json!({"error":format!("freebuff ad: impression {error}")}))).into_response()}
}
