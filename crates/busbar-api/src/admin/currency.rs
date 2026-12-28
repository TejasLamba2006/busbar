//! Display currency: normalisation of the stored shape and the live-rate refresh.

use axum::{
    Json, Router,
    body::to_bytes,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use busbar_db::repo::Repo;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::ApiState;

const SETTING_KEY: &str = "displayCurrency";
const MAX_RATES: usize = 24;
const RATE_SOURCES: [&str; 2] = [
    "https://open.er-api.com/v6/latest/USD",
    "https://api.frankfurter.app/latest?from=USD",
];

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/settings/currency/refresh", post(refresh))
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

/// Three-letter ISO code in any case, upper-cased.
pub(super) fn normalize_code(value: &Value) -> Option<String> {
    let code = value.as_str()?.trim().to_ascii_uppercase();
    (code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase())).then_some(code)
}

/// Positive, finite and below 1e9; the original JSON number is kept.
fn usable_rate(value: &Value) -> bool {
    value
        .as_f64()
        .is_some_and(|rate| rate.is_finite() && rate > 0.0 && rate <= 1e9)
}

/// Valid codes with valid rates, first spelling wins, capped after sorting.
pub(super) fn normalize_rates(value: &Value) -> Map<String, Value> {
    let Some(raw) = value.as_object() else {
        return Map::new();
    };
    let mut valid = std::collections::BTreeMap::new();
    for (key, candidate) in raw {
        if let Some(code) = normalize_code(&Value::String(key.clone()))
            && usable_rate(candidate)
        {
            valid.entry(code).or_insert_with(|| candidate.clone());
        }
    }
    valid.into_iter().take(MAX_RATES).collect()
}

/// `None` when the payload carries no usable code and no usable rate (clear).
pub(super) fn normalize_display_currency(value: &Value) -> Option<Value> {
    let container = value.as_object()?;
    let code = container.get("code").and_then(normalize_code);
    let rates = normalize_rates(container.get("rates").unwrap_or(&Value::Null));
    if code.is_none() && rates.is_empty() {
        return None;
    }
    let show_both = container
        .get("showBoth")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut out = Map::new();
    out.insert("code".into(), json!(code.unwrap_or_else(|| "USD".into())));
    out.insert("rates".into(), Value::Object(rates));
    out.insert("showBoth".into(), json!(show_both));
    if let Some(stamp) = container.get("updatedAt").and_then(Value::as_str)
        && chrono::DateTime::parse_from_rfc3339(stamp).is_ok()
    {
        out.insert("updatedAt".into(), json!(stamp));
    }
    Some(Value::Object(out))
}

/// Write path: an unusable payload becomes an explicit null so the merge clears it.
pub(super) fn apply_display_currency_update(updates: &mut Map<String, Value>) {
    if let Some(value) = updates.get_mut(SETTING_KEY) {
        *value = normalize_display_currency(value).unwrap_or(Value::Null);
    }
}

pub(super) fn sanitize_display_currency(settings: &mut Map<String, Value>) {
    let Some(value) = settings.get(SETTING_KEY) else {
        return;
    };
    match normalize_display_currency(value) {
        Some(normalized) => settings.insert(SETTING_KEY.into(), normalized),
        None => settings.remove(SETTING_KEY),
    };
}

fn stored_display_currency(repo: &Repo) -> Option<Option<Value>> {
    let raw = repo.get_settings_raw().ok()?;
    Some(raw.get(SETTING_KEY).and_then(normalize_display_currency))
}

/// Overlays fetched rates on the stored table; manual rates for codes the
/// provider did not publish survive. `None` means the stored row was unreadable.
pub(super) fn merge_refreshed_rates(
    repo: &Repo,
    fetched: &Map<String, Value>,
    codes: &[String],
) -> Option<(Map<String, Value>, Vec<String>)> {
    let stored = stored_display_currency(repo)?;
    let mut merged = stored
        .as_ref()
        .and_then(|value| value.get("rates"))
        .map(normalize_rates)
        .unwrap_or_default();
    let mut overlaid: Vec<&String> = fetched.keys().collect();
    overlaid.sort();
    for code in overlaid {
        let Some(normalized) = normalize_code(&Value::String(code.clone())) else {
            continue;
        };
        let rate = &fetched[code];
        if !usable_rate(rate) {
            continue;
        }
        if !merged.contains_key(&normalized) && merged.len() >= MAX_RATES {
            continue;
        }
        merged.insert(normalized, rate.clone());
    }
    let missing = codes
        .iter()
        .filter(|code| !fetched.contains_key(*code))
        .cloned()
        .collect();
    Some((normalize_rates(&Value::Object(merged)), missing))
}

fn requested_codes(raw: &[String]) -> Vec<String> {
    let mut codes: Vec<String> = Vec::new();
    for candidate in raw {
        let Some(code) = normalize_code(&Value::String(candidate.clone())) else {
            continue;
        };
        if codes.len() == MAX_RATES {
            break;
        }
        if !codes.contains(&code) {
            codes.push(code);
        }
    }
    codes
}

async fn read_rates(
    client: &reqwest::Client,
    source: &str,
    wanted: &[String],
) -> Result<Map<String, Value>, String> {
    let response = client
        .get(source)
        .header(header::USER_AGENT, "Busbar")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
        .map_err(|err| err.to_string())?;
    if response.status() != StatusCode::OK {
        return Err(format!("unexpected status {}", response.status().as_u16()));
    }
    let bytes = response.bytes().await.map_err(|err| err.to_string())?;
    let payload: Value = serde_json::from_slice(&bytes[..bytes.len().min(1 << 20)])
        .map_err(|err| err.to_string())?;
    let mut rates = Map::new();
    if let Some(table) = payload.get("rates").and_then(Value::as_object) {
        for (code, value) in table {
            if let Some(normalized) = normalize_code(&Value::String(code.clone()))
                && wanted.contains(&normalized)
                && usable_rate(value)
            {
                rates.insert(normalized, value.clone());
            }
        }
    }
    Ok(rates)
}

async fn fetch_rates(
    client: &reqwest::Client,
    sources: &[String],
    wanted: &[String],
) -> Result<(Map<String, Value>, String), String> {
    let mut attempts = Vec::new();
    for source in sources {
        match read_rates(client, source, wanted).await {
            Err(err) => attempts.push(format!("{source}: {err}")),
            Ok(rates) if rates.is_empty() => {
                attempts.push(format!("{source}: no requested currency in the response"));
            }
            Ok(rates) => return Ok((rates, source.clone())),
        }
    }
    Err(format!(
        "no rate provider answered ({})",
        attempts.join("; ")
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RefreshRequest {
    code: Value,
    #[serde(rename = "showBoth")]
    show_both: Option<bool>,
    codes: Vec<String>,
}

async fn refresh(State(state): State<ApiState>, request: axum::extract::Request) -> Response {
    let sources: Vec<String> = RATE_SOURCES.iter().map(|s| (*s).to_owned()).collect();
    refresh_from(&state, request, &sources).await
}

pub(super) async fn refresh_from(
    state: &ApiState,
    request: axum::extract::Request,
    sources: &[String],
) -> Response {
    let bytes = match to_bytes(request.into_body(), 1 << 20).await {
        Ok(value) => value,
        Err(_) => return error(StatusCode::BAD_REQUEST, "failed to read body"),
    };
    let Ok(payload) = serde_json::from_slice::<RefreshRequest>(&bytes) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let Some(code) = normalize_code(&payload.code) else {
        return error(
            StatusCode::BAD_REQUEST,
            "code must be a three-letter currency code",
        );
    };
    let codes = requested_codes(&payload.codes);
    if codes.is_empty() {
        return error(
            StatusCode::BAD_REQUEST,
            "codes must list at least one three-letter currency code",
        );
    }
    let (rates, source) = match fetch_rates(&state.http, sources, &codes).await {
        Ok(value) => value,
        Err(message) => return error(StatusCode::BAD_GATEWAY, message),
    };
    let repo = state.repo.clone();
    let result = tokio::task::spawn_blocking(move || {
        let show_both = match payload.show_both {
            Some(flag) => flag,
            None => stored_display_currency(&repo)
                .ok_or("failed to read the stored rates")?
                .and_then(|stored| stored.get("showBoth").and_then(Value::as_bool))
                .unwrap_or(false),
        };
        let (merged, missing) = merge_refreshed_rates(&repo, &rates, &codes)
            .ok_or_else(|| "failed to read the stored rates".to_owned())?;
        let stored_count = rates.keys().filter(|key| merged.contains_key(*key)).count();
        let stored = json!({
            "code": code,
            "rates": merged,
            "showBoth": show_both,
            "updatedAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        });
        let mut update = Map::new();
        update.insert(SETTING_KEY.into(), stored.clone());
        repo.update_settings_raw(&update)
            .map_err(|err| err.to_string())?;
        let mut raw = repo.get_settings_raw().unwrap_or_default();
        sanitize_display_currency(&mut raw);
        Ok::<_, String>((
            stored_count,
            missing,
            raw.remove(SETTING_KEY).unwrap_or(stored),
        ))
    })
    .await;
    match result {
        Ok(Ok((stored_count, missing, display))) => (
            StatusCode::OK,
            Json(json!({
                "source": source,
                "ratesStored": stored_count,
                "ratesMissing": missing,
                "displayCurrency": display,
            })),
        )
            .into_response(),
        Ok(Err(message)) => error(StatusCode::INTERNAL_SERVER_ERROR, message),
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}
