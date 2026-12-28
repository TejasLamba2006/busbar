//! `/api/pricing` (Busbar `src/app/api/pricing/route.js`): the manual prices in kv scope
//! `pricing`, one row per provider holding `{model: rates}`, and the price each model resolves to.
//! The rows are the ones the cost calculator reads; `Repo::set_kv` reloads it after each write.

use std::collections::BTreeMap;

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use busbar_db::repo::{KvEntry, Repo};
use busbar_policy::pricing::{ModelPricing, PriceSource, get_pricing_with_source};
use serde_json::{Map, Value, json};

use crate::ApiState;

const MAX_MODEL_BATCH: usize = 1000;
const UNSAFE_KEYS: [&str; 3] = ["__proto__", "constructor", "prototype"];
const FIELDS: [&str; 5] = ["input", "output", "cached", "reasoning", "cache_creation"];
/// Version of the catalog file Busbar's pricing view reports.
const CATALOG_VERSION: u32 = 5;

pub(super) fn routes() -> Router<ApiState> {
    Router::new().route("/api/pricing", get(read).patch(update).delete(reset))
}

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({"error": message.into()}))).into_response()
}

/// The stored rows as Busbar's `getManualPricing`: provider key to `{model: rates}`.
fn manual_rows(repo: &Repo) -> Result<BTreeMap<String, Map<String, Value>>, busbar_core::Error> {
    Ok(repo
        .get_kv_scope("pricing")?
        .into_iter()
        .map(|(provider, raw)| {
            let models = match serde_json::from_str::<Value>(&raw) {
                Ok(Value::Object(models)) => models,
                _ => Map::new(),
            };
            (provider, models)
        })
        .collect())
}

fn rates_json(price: &ModelPricing) -> Value {
    let mut rates = json!({"input": price.input_per_1m, "output": price.output_per_1m});
    for (key, rate) in [
        ("cached", price.cached_per_1m),
        ("cache_creation", price.cache_creation_per_1m),
        ("reasoning", price.reasoning_per_1m),
    ] {
        if rate != 0.0 {
            rates[key] = json!(rate);
        }
    }
    rates
}

fn source_name(source: PriceSource) -> &'static str {
    match source {
        PriceSource::Manual => "manual",
        PriceSource::Catalog => "models.dev-provider",
        PriceSource::Hardcoded => "hardcoded",
    }
}

/// `{rates, source, syncedAt}` for one model, `null` when nothing prices it.
fn resolved(provider: &str, model: &str) -> Value {
    get_pricing_with_source(provider, model).map_or(Value::Null, |(price, source)| {
        json!({"rates": rates_json(&price), "source": source_name(source), "syncedAt": Value::Null})
    })
}

/// Busbar `buildPricingView`: the built-in rows, then the manual rows laid over them.
fn view(repo: &Repo) -> Result<Value, busbar_core::Error> {
    let manual = manual_rows(repo)?;
    let mut pricing: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for (provider, model, price) in busbar_policy::pricing::provider_pricing_rows() {
        pricing.entry(provider.to_owned()).or_default().insert(
            model.to_owned(),
            json!({"rates": rates_json(&price), "source": "hardcoded", "syncedAt": Value::Null}),
        );
    }
    for (provider, models) in &manual {
        for (model, over) in models {
            let mut rates = pricing
                .get(provider)
                .and_then(|row| row.get(model))
                .and_then(|entry| entry.get("rates"))
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            if let Some(over) = over.as_object() {
                rates.extend(over.iter().map(|(key, value)| (key.clone(), value.clone())));
            }
            pricing.entry(provider.clone()).or_default().insert(
                model.clone(),
                json!({"rates": rates, "source": "manual", "syncedAt": Value::Null}),
            );
        }
    }
    Ok(json!({
        "pricing": pricing,
        "manualOverrides": manual,
        "catalog": {"version": CATALOG_VERSION, "syncedAt": Value::Null},
    }))
}

#[derive(Default)]
struct PriceQuery {
    provider: Option<String>,
    model: Option<String>,
    models: Vec<String>,
}

fn parse_query(raw: Option<&str>) -> PriceQuery {
    let mut query = PriceQuery::default();
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        match key.as_ref() {
            "provider" => query.provider = Some(value.into_owned()),
            "model" => query.model = Some(value.into_owned()),
            "models" => query.models.push(value.into_owned()),
            _ => {}
        }
    }
    query
}

async fn read(State(state): State<ApiState>, uri: axum::http::Uri) -> Response {
    let query = parse_query(uri.query());
    match (query.provider.as_deref().filter(|p| !p.is_empty()), query.model.as_deref().filter(|m| !m.is_empty())) {
        (Some(provider), _) if !query.models.is_empty() => {
            if query.models.len() > MAX_MODEL_BATCH {
                return error(
                    StatusCode::BAD_REQUEST,
                    format!("At most {MAX_MODEL_BATCH} models per request"),
                );
            }
            let prices: Map<String, Value> = query
                .models
                .iter()
                .map(|model| (model.clone(), resolved(provider, model)))
                .collect();
            Json(prices).into_response()
        }
        (Some(provider), Some(model)) => Json(resolved(provider, model)).into_response(),
        _ => match view(&state.repo) {
            Ok(value) => Json(value).into_response(),
            Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch pricing"),
        },
    }
}

/// Busbar's checks on a PATCH body, with its messages.
fn validate(body: &Value) -> Result<&Map<String, Value>, String> {
    let providers = body
        .as_object()
        .ok_or_else(|| "Invalid pricing data format".to_owned())?;
    for (provider, models) in providers {
        if UNSAFE_KEYS.contains(&provider.as_str()) {
            return Err(format!("Invalid provider: {provider}"));
        }
        let models = models
            .as_object()
            .ok_or_else(|| format!("Invalid pricing for provider: {provider}"))?;
        for (model, rates) in models {
            if UNSAFE_KEYS.contains(&model.as_str()) {
                return Err(format!("Invalid model: {model}"));
            }
            let rates = rates
                .as_object()
                .ok_or_else(|| format!("Invalid pricing for model: {provider}/{model}"))?;
            for (field, value) in rates {
                if !FIELDS.contains(&field.as_str()) {
                    return Err(format!("Invalid pricing field: {field} for {provider}/{model}"));
                }
                if !value.as_f64().is_some_and(|rate| rate >= 0.0) {
                    return Err(format!(
                        "Invalid pricing value for {field} in {provider}/{model}: must be non-negative number"
                    ));
                }
            }
        }
    }
    Ok(providers)
}

fn manual_json(repo: &Repo) -> Response {
    match manual_rows(repo) {
        Ok(rows) => Json(rows).into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update pricing"),
    }
}

async fn update(State(state): State<ApiState>, body: Bytes) -> Response {
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::BAD_REQUEST, "Invalid pricing data format");
    };
    let updates = match validate(&body) {
        Ok(updates) => updates,
        Err(message) => return error(StatusCode::BAD_REQUEST, message),
    };
    let mut current = match manual_rows(&state.repo) {
        Ok(rows) => rows,
        Err(_) => return error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update pricing"),
    };
    let mut entries = Vec::new();
    for (provider, models) in updates {
        let row = current.entry(provider.clone()).or_default();
        for (model, rates) in models.as_object().into_iter().flatten() {
            let stored = row
                .entry(model.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if let (Some(stored), Some(rates)) = (stored.as_object_mut(), rates.as_object()) {
                stored.extend(rates.iter().map(|(key, value)| (key.clone(), value.clone())));
            } else {
                *stored = rates.clone();
            }
        }
        entries.push(KvEntry {
            key: provider.clone(),
            value: Value::Object(row.clone()).to_string(),
        });
    }
    if state.repo.set_kv_many("pricing", &entries).is_err() {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to update pricing");
    }
    manual_json(&state.repo)
}

async fn reset(State(state): State<ApiState>, uri: axum::http::Uri) -> Response {
    let query = parse_query(uri.query());
    let provider = query.provider.filter(|p| !p.is_empty());
    let model = query.model.filter(|m| !m.is_empty());
    let result = (|| -> Result<(), busbar_core::Error> {
        let rows = manual_rows(&state.repo)?;
        match (provider, model) {
            (Some(provider), Some(model)) => {
                let mut models = rows.get(&provider).cloned().unwrap_or_default();
                if models.remove(&model).is_some() {
                    write_row(&state.repo, &provider, &models)?;
                }
            }
            (Some(provider), None) => state.repo.delete_kv("pricing", &provider)?,
            (None, _) => {
                for provider in rows.keys() {
                    state.repo.delete_kv("pricing", provider)?;
                }
            }
        }
        Ok(())
    })();
    match result.and_then(|()| view(&state.repo)) {
        Ok(value) => Json(value).into_response(),
        Err(_) => error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to reset pricing"),
    }
}

/// Busbar `writeProviderSync`: an empty row is deleted, not stored.
fn write_row(repo: &Repo, provider: &str, models: &Map<String, Value>) -> Result<(), busbar_core::Error> {
    if models.is_empty() {
        repo.delete_kv("pricing", provider)
    } else {
        repo.set_kv("pricing", provider, &Value::Object(models.clone()).to_string())
    }
}
