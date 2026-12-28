//! Self-service reads for the authenticated key: `/me/status`, `/me/sessions`
//! (and their `/v1` twins). Both answer about the calling key only.

use std::collections::HashMap;

use axum::{
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use busbar_auth::AuthenticatedApiKey;
use busbar_db::repo::{ApiKey, SelfServiceSessionQuery};
use serde_json::{Map, Value, json};

use crate::{ChatState, service::go_error};

const DEFAULT_SESSIONS_LIMIT: i64 = 50;

/// The authenticated key, or `None` for an unauthenticated caller or the env key (empty id).
fn me_key(request: &Request) -> Option<ApiKey> {
    request
        .extensions()
        .get::<AuthenticatedApiKey>()
        .map(|key| key.0.clone())
        .filter(|key| !key.id.is_empty())
}

/// The plaintext credential the caller presented; usage rows are attributed by it.
fn presented_key(request: &Request, row: &ApiKey) -> String {
    let headers = request.headers();
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, key)| scheme.eq_ignore_ascii_case("bearer") && !key.trim().is_empty())
        .map(|(_, key)| key.trim().to_owned())
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| row.key.clone())
}

fn extra_int(extra: &Map<String, Value>, name: &str) -> i64 {
    extra.get(name).and_then(Value::as_i64).unwrap_or(0)
}

fn limits_of(key: &ApiKey) -> Value {
    let extra = &key.extra;
    json!({
        "rateLimitRPM": extra_int(extra, "rateLimitRPM"),
        "rateLimitRPH": extra_int(extra, "rateLimitRPH"),
        "rateLimitRPD": extra_int(extra, "rateLimitRPD"),
        "rateLimitTPM": extra_int(extra, "rateLimitTPM"),
        "rateLimitConcurrency": extra_int(extra, "rateLimitConcurrency"),
        "tokenQuota": extra_int(extra, "tokenQuota"),
        "limitMicros": extra_int(extra, "limitMicros"),
        "limitTokens": extra_int(extra, "limitTokens"),
        "budgetPeriod": extra.get("budgetPeriod").and_then(Value::as_str).unwrap_or_default(),
        "alertPct": extra_int(extra, "alertPct"),
        "hardCutoff": extra.get("hardCutoff").is_some_and(|value| {
            value.as_bool().unwrap_or_else(|| value.as_i64().unwrap_or_default() != 0)
        }),
        "contextLimit": extra_int(extra, "contextLimit"),
    })
}

fn key_of(key: &ApiKey) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), json!(key.id));
    if let Some(name) = &key.name {
        out.insert("name".into(), json!(name));
    }
    out.insert("isActive".into(), json!(key.is_active));
    out.insert("createdAt".into(), json!(key.created_at));
    for (field, source) in [
        ("expiresAt", "expiresAt"),
        ("lastUsedAt", "lastUsedAt"),
        ("usedCount", "usedCount"),
    ] {
        if let Some(value) = key.extra.get(source).filter(|value| !value.is_null()) {
            out.insert(field.into(), value.clone());
        }
    }
    Value::Object(out)
}

fn utc_midnight(now: DateTime<Utc>) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
        .single()
        .unwrap_or(now)
}

fn rfc3339(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// `GET /me/status`: identity, limits, model allowlist and spend per UTC window.
pub async fn status_handler(State(state): State<ChatState>, request: Request) -> Response {
    let Some(key) = me_key(&request) else {
        return go_error(StatusCode::UNAUTHORIZED, "Unauthorized");
    };
    let plaintext = presented_key(&request, &key);
    let now = Utc::now();
    let today = utc_midnight(now);
    let this_week = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
    let this_month = Utc
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .unwrap_or(today);
    let result = tokio::task::spawn_blocking({
        let repo = state.repo.clone();
        let key_id = key.id.clone();
        move || {
            let windows = repo.get_api_key_usage_windows(
                &plaintext,
                &rfc3339(today),
                &rfc3339(this_week),
                &rfc3339(this_month),
            )?;
            let allowed = repo.get_allowed_models(&key_id)?;
            Ok::<_, busbar_core::Error>((windows, allowed))
        }
    })
    .await;
    let Ok(Ok((windows, allowed))) = result else {
        return go_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to build API key status",
        );
    };
    let [today, week, month, lifetime] = windows;
    let usage = json!({
        "today": today,
        "thisWeek": week,
        "thisMonth": month,
        "lifetime": lifetime,
    });
    let mut body = json!({
        "key": key_of(&key),
        "limits": limits_of(&key),
        "allowedModels": allowed,
        "usage": usage,
    });
    // An empty `allowedModels` reads as "every model", which a restricted key is not.
    if let Some(allow) = key.model_access() {
        body["modelAccess"] = json!({"restricted": true, "allow": allow});
    }
    (StatusCode::OK, axum::Json(body)).into_response()
}

/// Validates the query string; every failure is a 400 so a typo'd sort key is reported.
fn parse_sessions_query(query: &str) -> Result<SelfServiceSessionQuery, String> {
    let mut values: HashMap<String, String> = HashMap::new();
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        values.insert(name.into_owned(), value.into_owned());
    }
    let get = |name: &str| values.get(name).cloned().unwrap_or_default();
    let mut out = SelfServiceSessionQuery {
        from: get("from"),
        to: get("to"),
        sort: get("sort"),
        order: get("order"),
        limit: DEFAULT_SESSIONS_LIMIT,
        offset: 0,
    };
    if out.sort.is_empty() {
        out.sort = "lastSeen".into();
    }
    if out.order.is_empty() {
        out.order = "desc".into();
    }
    for (name, bound) in [("from", &mut out.from), ("to", &mut out.to)] {
        if bound.is_empty() {
            continue;
        }
        let parsed = DateTime::parse_from_rfc3339(bound)
            .map_err(|_| format!("{name} must be an RFC3339 timestamp with an offset"))?;
        *bound = rfc3339(parsed.with_timezone(&Utc));
    }
    if !out.from.is_empty() && !out.to.is_empty() && out.from > out.to {
        return Err("from must not be after to".into());
    }
    if !matches!(
        out.sort.as_str(),
        "lastSeen" | "firstSeen" | "requests" | "tokens" | "cost"
    ) {
        return Err("sort must be one of lastSeen|firstSeen|requests|tokens|cost".into());
    }
    if !matches!(out.order.as_str(), "asc" | "desc") {
        return Err("order must be asc or desc".into());
    }
    if let Some(raw) = values.get("limit").filter(|raw| !raw.is_empty()) {
        out.limit = raw
            .parse::<i64>()
            .ok()
            .filter(|limit| (1..=100).contains(limit))
            .ok_or("limit must be an integer between 1 and 100")?;
    }
    if let Some(raw) = values.get("offset").filter(|raw| !raw.is_empty()) {
        out.offset = raw
            .parse::<i64>()
            .ok()
            .filter(|offset| *offset >= 0)
            .ok_or("offset must be a non-negative integer")?;
    }
    Ok(out)
}

/// `GET /me/sessions`: one page of the key's (provider, model, endpoint) groups.
pub async fn sessions_handler(State(state): State<ChatState>, request: Request) -> Response {
    let Some(key) = me_key(&request) else {
        return go_error(StatusCode::UNAUTHORIZED, "Unauthorized");
    };
    let query = match parse_sessions_query(request.uri().query().unwrap_or_default()) {
        Ok(query) => query,
        Err(message) => return go_error(StatusCode::BAD_REQUEST, &message),
    };
    let plaintext = presented_key(&request, &key);
    let (limit, offset) = (query.limit, query.offset);
    let repo = state.repo.clone();
    let result =
        tokio::task::spawn_blocking(move || repo.get_api_key_sessions(&plaintext, &query)).await;
    let Ok(Ok((sessions, total))) = result else {
        return go_error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to list sessions");
    };
    (
        StatusCode::OK,
        axum::Json(json!({"sessions": sessions, "total": total, "limit": limit, "offset": offset})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/handlers/chat/me_status_test.go::TestMeStatusSecondRowEveryDayOfTheYear
    #[test]
    fn week_start_is_monday_for_every_day_of_the_year() {
        let mut day = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        while day.year() == 2026 {
            let week = day - Duration::days(i64::from(day.weekday().num_days_from_monday()));
            assert_eq!(week.weekday(), chrono::Weekday::Mon, "{day}");
            assert!(week <= day && day - week < Duration::days(7));
            day += Duration::days(1);
        }
    }

    #[test]
    fn sessions_query_validates_every_field() {
        let parsed = parse_sessions_query("").expect("defaults");
        assert_eq!(
            (
                parsed.sort.as_str(),
                parsed.order.as_str(),
                parsed.limit,
                parsed.offset
            ),
            ("lastSeen", "desc", 50, 0)
        );
        for (query, message) in [
            (
                "from=2026-01-01",
                "from must be an RFC3339 timestamp with an offset",
            ),
            (
                "from=2026-02-01T00:00:00Z&to=2026-01-01T00:00:00Z",
                "from must not be after to",
            ),
            (
                "sort=bogus",
                "sort must be one of lastSeen|firstSeen|requests|tokens|cost",
            ),
            ("order=up", "order must be asc or desc"),
            ("limit=0", "limit must be an integer between 1 and 100"),
            ("limit=101", "limit must be an integer between 1 and 100"),
            ("offset=-1", "offset must be a non-negative integer"),
        ] {
            assert_eq!(parse_sessions_query(query).unwrap_err(), message, "{query}");
        }
        let parsed =
            parse_sessions_query("from=2026-01-01T02:00:00%2B02:00&limit=5&offset=2").unwrap();
        assert_eq!(
            (parsed.from.as_str(), parsed.limit, parsed.offset),
            ("2026-01-01T00:00:00Z", 5, 2)
        );
    }
}
