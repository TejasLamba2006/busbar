#![allow(clippy::too_many_arguments, clippy::type_complexity)]

use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use busbar_auth::AuthenticatedApiKey;
use busbar_chat::{ChatState, routes};
use busbar_db::{
    Db,
    repo::{CreateApiKeyParams, Repo},
    schema::ensure_core_schema,
};
use rusqlite::params;
use serde_json::Value;
use std::sync::Arc;
use tempfile::NamedTempFile;
use tower::ServiceExt;

struct Fixture {
    _file: NamedTempFile,
    db: Db,
    repo: Arc<Repo>,
}

fn fixture() -> Fixture {
    let file = NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open");
    ensure_core_schema(&db).expect("schema");
    let repo = Arc::new(Repo::new(db.clone()));
    Fixture {
        _file: file,
        db,
        repo,
    }
}

/// Masked spelling usage rows carry for a raw key (first 8, `***`, last 4).
fn masked(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    format!(
        "{}***{}",
        chars[..8].iter().collect::<String>(),
        chars[chars.len() - 4..].iter().collect::<String>()
    )
}

impl Fixture {
    fn key(&self, id: &str, raw: &str) -> busbar_db::repo::ApiKey {
        self.repo
            .create_api_key(CreateApiKeyParams {
                id: id.into(),
                key: raw.into(),
                name: Some(id.into()),
                machine_id: Some("m".into()),
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .expect("create key");
        self.repo.get_api_key_by_id(id).expect("get").expect("row")
    }

    fn usage(
        &self,
        raw: &str,
        ts: &str,
        provider: &str,
        model: &str,
        prompt: i64,
        completion: i64,
        cost: f64,
    ) {
        let owner = masked(raw);
        self.db
            .with(|conn| {
                conn.execute(
                    "INSERT INTO usageHistory (timestamp, provider, model, connectionId, apiKey, clientKey, endpoint, promptTokens, completionTokens, cost, status, tokens, meta) VALUES (?, ?, ?, 'c1', ?, ?, '/v1/chat/completions', ?, ?, ?, 'success', '{}', '{}')",
                    params![ts, provider, model, owner, owner, prompt, completion, cost],
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
                Ok(())
            })
            .expect("seed usage");
    }

    /// The router as the auth middleware would leave it: key in extensions, bearer presented.
    fn app(&self, key: Option<busbar_db::repo::ApiKey>) -> Router {
        let router = routes().with_state(ChatState::new(self.db.clone(), self.repo.clone()));
        match key {
            Some(key) => router.layer(Extension(AuthenticatedApiKey(key))),
            None => router,
        }
    }
}

async fn get(app: &Router, uri: &str, raw: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", format!("Bearer {raw}"))
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("route");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn rfc3339(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

// go: internal/handlers/chat/me_status_test.go::TestHandleMeStatusUnauthorized
#[tokio::test]
async fn me_status_without_a_key_is_unauthorized() {
    let fx = fixture();
    let (status, body) = get(&fx.app(None), "/v1/me/status", "none").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|text| !text.is_empty()),
        "{body}"
    );
}

// go: internal/handlers/chat/me_status_test.go::TestHandleMeStatusPayload
#[tokio::test]
async fn me_status_reports_key_limits_allowlist_and_windows() {
    let fx = fixture();
    let raw = "sk-me-status-0000000001";
    fx.key("kstatus", raw);
    fx.db
        .with(|conn| {
            conn.execute(
                "UPDATE apiKeys SET rateLimitRPM=60, rateLimitRPH=600, rateLimitRPD=6000, rateLimitTPM=90000, rateLimitConcurrency=4, tokenQuota=1000, limitMicros=2000000, limitTokens=500, budgetPeriod='monthly', alertPct=80, hardCutoff=1, contextLimit=128000 WHERE id='kstatus'",
                [],
            )
            .map_err(|error| busbar_db::Error::Db(error.to_string()))?;
            Ok(())
        })
        .expect("limits");
    fx.repo
        .set_allowed_models("kstatus", &["gpt-4o".to_owned(), "claude-*".to_owned()])
        .expect("allowlist");

    let now = Utc::now();
    let today = Utc
        .with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
        .unwrap();
    let week_start = today - Duration::days(i64::from(today.weekday().num_days_from_monday()));
    let month_start = Utc
        .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .unwrap();
    // A second row inside exactly one of the week and month windows.
    let second = if month_start < week_start {
        month_start + Duration::hours(1)
    } else if week_start < month_start {
        week_start + Duration::hours(1)
    } else {
        week_start - Duration::days(1)
    };
    fx.usage(
        raw,
        &rfc3339(today + Duration::hours(2)),
        "openai",
        "gpt-4o",
        100,
        50,
        0.5,
    );
    fx.usage(raw, &rfc3339(second), "openai", "gpt-4o", 7, 3, 0.07);
    let want_week = if second >= week_start { 2 } else { 1 };
    let want_month = if second >= month_start { 2 } else { 1 };

    let key = fx.repo.get_api_key_by_id("kstatus").unwrap().unwrap();
    let (status, body) = get(&fx.app(Some(key)), "/v1/me/status", raw).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["key"]["id"], "kstatus");
    assert_eq!(body["key"]["isActive"], 1);
    for (field, want) in [
        ("rateLimitRPM", 60),
        ("rateLimitRPH", 600),
        ("rateLimitRPD", 6000),
        ("rateLimitTPM", 90000),
        ("rateLimitConcurrency", 4),
        ("tokenQuota", 1000),
        ("limitMicros", 2_000_000),
        ("limitTokens", 500),
        ("alertPct", 80),
        ("contextLimit", 128000),
    ] {
        assert_eq!(body["limits"][field], want, "limits.{field}");
    }
    assert_eq!(body["limits"]["budgetPeriod"], "monthly");
    assert_eq!(body["limits"]["hardCutoff"], true);
    assert_eq!(
        body["allowedModels"],
        serde_json::json!(["claude-*", "gpt-4o"])
    );
    let today_totals = &body["usage"]["today"];
    assert_eq!(today_totals["requests"], 1);
    assert_eq!(today_totals["totalTokens"], 150);
    assert_eq!(today_totals["costUsd"], 0.5);
    assert_eq!(body["usage"]["thisWeek"]["requests"], want_week);
    assert_eq!(body["usage"]["thisMonth"]["requests"], want_month);
    assert_eq!(body["usage"]["lifetime"]["requests"], 2);
}

// go: internal/handlers/chat/me_status_test.go::TestHandleMeSessionsValidation
#[tokio::test]
async fn me_sessions_rejects_every_malformed_query() {
    let fx = fixture();
    let raw = "sk-me-sessions-00000001";
    fx.key("ksess", raw);
    let key = fx.repo.get_api_key_by_id("ksess").unwrap().unwrap();
    let app = fx.app(Some(key));
    for target in [
        "/v1/me/sessions?from=yesterday",
        "/v1/me/sessions?to=2026-13-45T00:00:00Z",
        "/v1/me/sessions?sort=latency",
        "/v1/me/sessions?order=random",
        "/v1/me/sessions?limit=0",
        "/v1/me/sessions?limit=101",
        "/v1/me/sessions?offset=-1",
        "/v1/me/sessions?limit=abc",
        "/v1/me/sessions?from=2026-11-01",
        "/v1/me/sessions?to=2026-11-01T00:00:00",
        "/v1/me/sessions?from=2026-11-05T00:00:00Z&to=2026-11-01T00:00:00Z",
    ] {
        let (status, body) = get(&app, target, raw).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{target}: {body}");
        assert!(
            body["error"]["message"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "{target}"
        );
    }
    let (status, _) = get(&fx.app(None), "/v1/me/sessions?sort=nope", raw).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "no key is 401 before validation"
    );
}

// go: internal/handlers/chat/me_status_test.go::TestHandleMeSessionsRFC3339Bounds
#[tokio::test]
async fn me_sessions_accepts_offset_and_fractional_bounds() {
    let fx = fixture();
    let raw = "sk-me-sessions-00000003";
    fx.key("kbounds", raw);
    fx.usage(raw, "2026-10-31T22:30:00Z", "openai", "gpt-4o", 10, 5, 0.1);
    let key = fx.repo.get_api_key_by_id("kbounds").unwrap().unwrap();
    let app = fx.app(Some(key));
    for target in [
        "/v1/me/sessions?from=2026-11-01T05:00:00%2B07:00&to=2026-11-01T04:00:00Z",
        "/v1/me/sessions?from=2026-11-01T00:00:00.123Z&to=2026-11-02T00:00:00Z",
    ] {
        let (status, body) = get(&app, target, raw).await;
        assert_eq!(status, StatusCode::OK, "{target}: {body}");
    }
}

// go: internal/handlers/chat/me_status_test.go::TestHandleMeSessionsPagination
#[tokio::test]
async fn me_sessions_paginates_newest_first() {
    let fx = fixture();
    let raw = "sk-me-sessions-00000002";
    fx.key("kpage", raw);
    let now = Utc::now();
    for (index, provider) in ["openai", "anthropic", "gemini"].into_iter().enumerate() {
        fx.usage(
            raw,
            &rfc3339(now + Duration::hours(index as i64)),
            provider,
            &format!("{provider}-model"),
            10 * (index as i64 + 1),
            5,
            0.1 * (index as f64 + 1.0),
        );
    }
    let key = fx.repo.get_api_key_by_id("kpage").unwrap().unwrap();
    let app = fx.app(Some(key));
    let (status, body) = get(
        &app,
        "/v1/me/sessions?sort=lastSeen&order=desc&limit=2&offset=0",
        raw,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["total"], &body["limit"], &body["offset"]),
        (&Value::from(3), &Value::from(2), &Value::from(0))
    );
    let sessions = body["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0]["provider"], "gemini", "newest first");
    let (status, body) = get(&app, "/v1/me/sessions?limit=2&offset=2", raw).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["sessions"].as_array().map(Vec::len), Some(1));
}
