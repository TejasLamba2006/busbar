use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex},
    time::{Duration as StdDuration, Instant},
};

use crate::ApiState;

#[derive(Deserialize, Default)]
struct WindowQuery {
    period: Option<String>,
    since: Option<String>,
}

pub(super) fn dashboard_routes() -> Router<ApiState> {
    Router::new()
        .route("/api/analytics/compression", get(compression_analytics))
        .route("/api/jobs", get(jobs))
        .route("/api/agent-sessions", get(agent_sessions))
        .route("/api/audit", get(audit_list))
        .route("/api/audit/export", get(audit_export))
        .route("/api/audit/verify", get(super::audit_verify::audit_verify))
        .route("/api/audit/status", get(audit_status))
        .route("/api/resilience", get(resilience))
        .route("/api/resilience/reset", post(resilience_reset))
        .route("/api/monitoring", get(monitoring))
        .route("/debug/traces", get(debug_traces))
}

fn error(status: StatusCode, error: impl ToString) -> Response {
    let message = error.to_string();
    let (error_type, code) = match status {
        StatusCode::UNAUTHORIZED => ("authentication_error", "invalid_api_key".to_owned()),
        StatusCode::FORBIDDEN => ("permission_error", "insufficient_quota".to_owned()),
        StatusCode::NOT_FOUND => ("invalid_request_error", "model_not_found".to_owned()),
        StatusCode::TOO_MANY_REQUESTS => ("rate_limit_error", "rate_limit_exceeded".to_owned()),
        StatusCode::INTERNAL_SERVER_ERROR => ("server_error", "internal_server_error".to_owned()),
        StatusCode::BAD_REQUEST => ("invalid_request_error", "bad_request".to_owned()),
        _ => ("invalid_request_error", status.as_u16().to_string()),
    };
    (
        status,
        Json(json!({"error":{"message":message,"type":error_type,"code":code}})),
    )
        .into_response()
}

/// The window every analytics section shares (`analyticsrange.Resolve`): the label echoed in the
/// response and the RFC3339 cutoff the ledger compares against; `None` when unbounded.
pub(super) fn window(raw: &str, now: DateTime<Utc>) -> (String, Option<String>) {
    let resolved = busbar_policy::analytics_range::resolve(raw, now);
    (
        resolved.label(raw).to_owned(),
        resolved
            .cutoff()
            .map(|cutoff| cutoff.to_rfc3339_opts(SecondsFormat::Secs, true)),
    )
}

async fn compression_analytics(
    State(state): State<ApiState>,
    Query(query): Query<WindowQuery>,
) -> Response {
    let raw = query
        .period
        .as_deref()
        .or(query.since.as_deref())
        .unwrap_or("");
    let (period, cutoff) = window(raw, Utc::now());
    let usage_window = busbar_db::usage::UsageWindow::new(period.clone(), cutoff);
    let price = |_: &str, _: &str| None;
    match state
        .repo
        .get_compression_analytics_summary(&usage_window, &price)
    {
        Ok(mut summary) => {
            summary.period = period;
            Json(summary).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// go: internal/handlers/dashboard/jobs_test.go::TestJobsHandlerContract
#[cfg(test)]
#[tokio::test]
async fn api_jobs_route_returns_registry_and_last_run() {
    use axum::{body::Body, http::Request};
    use chrono::Utc;
    use busbar_db::repo::{JobRow, JobRunRow};
    use tower::ServiceExt;

    let (_dir, state) = crate::usage::test_support::state();
    state
        .repo
        .upsert_job(&JobRow {
            id: "auto_backup".into(),
            job_type: "interval".into(),
            interval_ms: Some(3_600_000),
            enabled: true,
            config: "{}".into(),
            created_at: "2026-03-15T09:00:00Z".into(),
            updated_at: "2026-03-15T09:00:00Z".into(),
            ..Default::default()
        })
        .unwrap();
    let app = dashboard_routes().with_state(state.clone());
    let get = || {
        app.clone()
            .oneshot(Request::get("/api/jobs").body(Body::empty()).unwrap())
    };
    let response = get().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    let job = &payload["data"][0];
    for field in [
        "id",
        "type",
        "cron",
        "intervalMs",
        "enabled",
        "envFlag",
        "config",
        "createdAt",
        "updatedAt",
        "lastRun",
    ] {
        assert!(job.get(field).is_some(), "missing {field}: {job}");
    }
    assert_eq!(job["id"], "auto_backup");
    assert_eq!(job["intervalMs"], 3_600_000);
    assert!(job["lastRun"].is_null());

    let started = Utc::now().to_rfc3339();
    let finished = started.clone();
    state
        .repo
        .record_job_run(&JobRunRow {
            job_id: "auto_backup".into(),
            started_at: started.clone(),
            finished_at: Some(finished),
            status: "success".into(),
            records_affected: 1,
            duration_ms: Some(1),
            ..Default::default()
        })
        .unwrap();
    let response = get().await.unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let payload: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(payload["data"][0]["lastRun"]["status"], "success");
    assert_eq!(payload["data"][0]["lastRun"]["startedAt"], started);
}

async fn jobs(State(state): State<ApiState>) -> Response {
    let rows = match state.repo.list_jobs() {
        Ok(rows) => rows,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let mut data = Vec::with_capacity(rows.len());
    for row in rows {
        let last = match state.repo.latest_job_run(&row.id) {
            Ok(run) => run,
            Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
        };
        let config =
            serde_json::from_str::<serde_json::Value>(&row.config).unwrap_or_else(|_| json!({}));
        data.push(json!({"id":row.id,"type":row.job_type,"cron":row.cron,"intervalMs":row.interval_ms,"enabled":row.enabled,"envFlag":row.env_flag,"config":config,"createdAt":row.created_at,"updatedAt":row.updated_at,"lastRun":last.map(|run|json!({"id":run.id,"jobId":run.job_id,"startedAt":run.started_at,"finishedAt":run.finished_at,"status":run.status,"errorMessage":run.error_message,"recordsAffected":run.records_affected,"durationMs":run.duration_ms}))}));
    }
    Json(json!({"data":data})).into_response()
}

#[derive(Deserialize, Default)]
struct SessionsQuery {
    #[serde(rename = "clientKey")]
    client_key: Option<String>,
    sort: Option<String>,
    order: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
}

// go: internal/handlers/dashboard/agent_sessions_test.go::TestAgentSessionsRouteAnswersDataEnvelope
#[cfg(test)]
#[tokio::test]
async fn api2_test_agent_sessions_route_answers_data_envelope() {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    let (_dir, state) = crate::usage::test_support::state();
    state.db.with(|conn| {
        conn.execute_batch("CREATE TABLE IF NOT EXISTS agent_sessions (
        id TEXT PRIMARY KEY, client_key TEXT NOT NULL DEFAULT '', client_session_id TEXT,
        first_seen_at TEXT NOT NULL, last_seen_at TEXT NOT NULL, request_count INTEGER NOT NULL DEFAULT 0,
        error_count INTEGER NOT NULL DEFAULT 0, tokens_input INTEGER NOT NULL DEFAULT 0,
        tokens_output INTEGER NOT NULL DEFAULT 0, tokens_cache_read INTEGER NOT NULL DEFAULT 0,
        tokens_cache_creation INTEGER NOT NULL DEFAULT 0, tokens_reasoning INTEGER NOT NULL DEFAULT 0,
        cost REAL NOT NULL DEFAULT 0, last_provider TEXT, last_model TEXT, last_connection_id TEXT
    ); CREATE INDEX IF NOT EXISTS idx_agent_sessions_key_last_seen ON agent_sessions(client_key, last_seen_at DESC);")
            .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO agent_sessions (id,client_key,client_session_id,first_seen_at,last_seen_at,request_count,tokens_input,tokens_output,cost,last_provider,last_model) VALUES (?1,?2,?3,?4,?5,2,300,90,0.05,'openai','gpt-probe')",
            rusqlite::params![busbar_db::repo::agent_session_row_id("sk-****seed", "sess-1"), "sk-****seed", "sess-1", now, now],
        ).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
        Ok(())
    }).unwrap();

    let app = dashboard_routes().with_state(state);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/agent-sessions")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["total"], 1);
    assert_eq!(body["data"].as_array().unwrap().len(), 1);
    assert_eq!(body["data"][0]["clientSessionId"], "sess-1");
    assert_eq!(body["data"][0]["requestCount"], 2);
    assert_eq!(body["data"][0]["tokens"]["input"], 300);
    assert_eq!(body["data"][0]["tokens"]["output"], 90);

    let response = app
        .oneshot(
            Request::builder()
                .uri("/api/agent-sessions?clientKey=sk-%2A%2A%2A%2Anone")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let filtered: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(filtered["total"], 0);
    assert_eq!(filtered["data"].as_array().unwrap().len(), 0);
}

async fn agent_sessions(
    State(state): State<ApiState>,
    Query(query): Query<SessionsQuery>,
) -> Response {
    let filter = busbar_db::repo::AgentSessionFilter {
        client_key: query.client_key.unwrap_or_default(),
        sort: query.sort.unwrap_or_default(),
        order: query.order.unwrap_or_default(),
        limit: query.limit.unwrap_or_default(),
        offset: query.offset.unwrap_or_default(),
    };
    match state.repo.list_agent_sessions(&filter) {
        Ok((rows, total)) => {
            let data = rows.into_iter().map(|row|json!({
                "id":row.id,"clientKey":row.client_key,"clientSessionId":row.client_session_id,
                "firstSeenAt":row.first_seen_at,"lastSeenAt":row.last_seen_at,
                "requestCount":row.request_count,"errorCount":row.error_count,
                "tokens":{"input":row.tokens_input,"output":row.tokens_output,"cacheRead":row.tokens_cache_read,"cacheCreation":row.tokens_cache_creation,"reasoning":row.tokens_reasoning},
                "cost":row.cost,"lastProvider":row.last_provider,"lastModel":row.last_model,"lastConnectionId":row.last_connection_id
            })).collect::<Vec<_>>();
            Json(json!({"data":data,"total":total})).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Clone, Deserialize, Default)]
struct AuditQuery {
    action: Option<String>,
    actor: Option<String>,
    outcome: Option<String>,
    resource_type: Option<String>,
    resource_id: Option<String>,
    q: Option<String>,
    since: Option<String>,
    until: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
}

async fn audit_list(State(state): State<ApiState>, Query(query): Query<AuditQuery>) -> Response {
    use chrono::DateTime;
    let parse_date = |name: &str, value: Option<&str>| -> Result<Option<DateTime<Utc>>, Response> {
        value
            .map(|text| {
                DateTime::parse_from_rfc3339(text)
                    .map(|date| date.with_timezone(&Utc))
                    .map_err(|_| {
                        error(
                            StatusCode::BAD_REQUEST,
                            format!("{name} must be an RFC 3339 timestamp"),
                        )
                    })
            })
            .transpose()
    };
    let since = match parse_date("since", query.since.as_deref()) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let until = match parse_date("until", query.until.as_deref()) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let (before_time, before_id) = if let Some(cursor) = query.cursor {
        match cursor.split_once('|').and_then(|(date, id)| {
            DateTime::parse_from_rfc3339(date)
                .ok()
                .map(|date| (date.with_timezone(&Utc), id.to_owned()))
        }) {
            Some((time, id)) => (Some(time), id),
            None => return error(StatusCode::BAD_REQUEST, "invalid cursor"),
        }
    } else {
        (None, String::new())
    };
    let limit = query.limit.unwrap_or(100);
    if query.limit.is_some() && limit == 0 {
        return error(StatusCode::BAD_REQUEST, "limit must be a positive integer");
    }
    let filter = busbar_db::repo::AuditFilter {
        action: query.action.unwrap_or_default(),
        actor: query.actor.unwrap_or_default(),
        outcome: query.outcome.unwrap_or_default(),
        resource_type: query.resource_type.unwrap_or_default(),
        target: query.resource_id.unwrap_or_default(),
        query: query.q.unwrap_or_default().trim().to_owned(),
        since,
        until,
        before_time,
        before_id,
        limit: limit.min(500),
    };
    match state.repo.audit().list(&filter) {
        Ok(rows) => {
            let next = rows
                .last()
                .filter(|_| rows.len() == filter.limit)
                .map(|row| format!("{}|{}", row.created_at, row.id));
            let entries = rows.iter().map(|row| {
                let details = row.event.detail.as_object().cloned().unwrap_or_default();
                json!({"id":row.id,"time":row.created_at,"action":row.event.action,"outcome":row.event.outcome,"severity":row.severity,"actorType":row.event.actor_type,"actorId":row.event.actor,"clientIp":row.event.client_ip,"userAgent":row.event.user_agent,"method":row.event.http_method,"route":row.event.http_route,"statusCode":row.event.status_code,"resourceType":row.event.resource_type,"resourceId":row.event.target,"requestId":row.event.request_id,"traceId":row.event.trace_id,"spanId":row.event.span_id,"details":details,"chainId":row.chain_id,"chainSeq":row.chain_seq,"hash":row.hash})
            }).collect::<Vec<_>>();
            let mut response = json!({"entries":entries});
            if let Some(next) = next {
                response["next_cursor"] = json!(next);
            }
            Json(response).into_response()
        }
        Err(_) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "failed to list audit log",
        ),
    }
}

async fn audit_export(State(state): State<ApiState>, Query(query): Query<AuditQuery>) -> Response {
    let mut filter = query;
    let mut before: (Option<DateTime<Utc>>, String) = (None, String::new());
    let entries = async_stream::stream! {
        let mut emitted = 0_usize;
        loop {
            let page_limit = 500.min(200_000-emitted);
            filter.cursor = before.0.as_ref().map(|time: &chrono::DateTime<Utc>|format!("{}|{}",time.to_rfc3339(),before.1));
            filter.limit = Some(page_limit);
            let response = audit_list(State(state.clone()),Query(filter.clone())).await;
            if !response.status().is_success() { break; }
            let bytes=match axum::body::to_bytes(response.into_body(),2*1024*1024).await {Ok(bytes)=>bytes,Err(_)=>break};
            let value=serde_json::from_slice::<Value>(&bytes).unwrap_or_else(|_|json!({"entries":[]}));
            let Some(rows)=value["entries"].as_array() else {break};
            for row in rows {
                yield Ok::<_,std::convert::Infallible>(format!("{}\n",row));
                emitted+=1;
            }
            let Some(cursor)=value["next_cursor"].as_str() else {break};
            let Some((timestamp,id))=cursor.split_once('|') else {break};
            before=(DateTime::parse_from_rfc3339(timestamp).ok().map(|time|time.with_timezone(&Utc)),id.to_owned());
            if rows.len()<page_limit || emitted>=200_000 {break;}
        }
    };
    let mut response = Response::new(axum::body::Body::from_stream(entries));
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    response.headers_mut().insert(
        axum::http::header::CONTENT_DISPOSITION,
        HeaderValue::from_static("attachment; filename=\"busbar-audit.jsonl\""),
    );
    response
}

async fn audit_status(State(state): State<ApiState>) -> Response {
    let retention_days = match state.repo.get_audit_retention_days() {
        Ok(days) => days,
        Err(database_error) => return error(StatusCode::INTERNAL_SERVER_ERROR, database_error),
    };
    let stats = crate::admin::audit_record::stats(&state);
    let otlp = state
        .repo
        .audit_writer()
        .and_then(|recorder| recorder.exporter_stats());
    Json(json!({"stats":stats,"retention_days":retention_days,"otlp":otlp})).into_response()
}

pub(super) async fn evals(State(state): State<ApiState>) -> Response {
    match state.repo.list_eval_runs(20) {
        Ok(runs) => {
            let mut suites = super::evals::builtin_eval_suites();
            let custom = match state.repo.list_custom_eval_suites() {
                Ok(suites) => suites,
                Err(database_error) => {
                    return error(StatusCode::INTERNAL_SERVER_ERROR, database_error);
                }
            };
            suites.extend(custom);
            let suites = suites.into_iter().map(|suite|json!({"id":suite.id,"name":suite.name,"description":suite.description,"source":suite.source,"cases":suite.cases,"caseCount":suite.cases.len(),"createdAt":suite.created_at,"updatedAt":suite.updated_at})).collect::<Vec<_>>();
            Json(json!({"suites":suites,"recentRuns":runs})).into_response()
        }
        Err(db_error) => error(StatusCode::INTERNAL_SERVER_ERROR, db_error),
    }
}

/// The last built snapshot per data directory (one gateway, one entry), with the read that built it.
static MONITORING_SNAPSHOT: LazyLock<Mutex<BTreeMap<String, (Instant, Value)>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// Go `monitoringCacheTTL`: answers inside it come from the last built snapshot.
const MONITORING_TTL: StdDuration = StdDuration::from_secs(5);

fn monitoring_snapshot(key: &str, now: Instant, build: impl FnOnce() -> Value) -> Value {
    if let Some((created, payload)) = MONITORING_SNAPSHOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(key)
        && now.saturating_duration_since(*created) < MONITORING_TTL
    {
        return payload.clone();
    }
    let payload = build();
    MONITORING_SNAPSHOT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key.to_owned(), (now, payload.clone()));
    payload
}

fn system_snapshot() -> Value {
    use std::{fs, sync::LazyLock, time::Instant};
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    let mut mem_total = 0_u64;
    let mut mem_available = 0_u64;
    if let Ok(contents) = fs::read_to_string("/proc/meminfo") {
        for line in contents.lines() {
            let mut fields = line.split_whitespace();
            let (Some(name), Some(value)) = (fields.next(), fields.next()) else {
                continue;
            };
            let Ok(kilobytes) = value.parse::<u64>() else {
                continue;
            };
            match name {
                "MemTotal:" => mem_total = kilobytes.saturating_mul(1024),
                "MemAvailable:" => mem_available = kilobytes.saturating_mul(1024),
                _ => {}
            }
        }
    }
    let load = fs::read_to_string("/proc/loadavg")
        .ok()
        .map(|raw| {
            let mut fields = raw
                .split_whitespace()
                .filter_map(|field| field.parse::<f64>().ok());
            [
                fields.next().unwrap_or_default(),
                fields.next().unwrap_or_default(),
                fields.next().unwrap_or_default(),
            ]
        })
        .unwrap_or_default();
    let uptime = fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|raw| raw.split_whitespace().next()?.parse::<f64>().ok())
        .unwrap_or_default() as i64;
    let cpu = fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|raw| {
            raw.lines().find_map(|line| {
                line.strip_prefix("model name").and_then(|value| {
                    value
                        .split_once(':')
                        .map(|(_, name)| name.split_whitespace().collect::<Vec<_>>().join(" "))
                })
            })
        })
        .unwrap_or_default();
    let hostname = fs::read_to_string("/etc/hostname")
        .map(|value| value.trim().to_owned())
        .unwrap_or_default();
    let disk=fs::metadata("/").ok().and_then(|_| {
        let output=std::process::Command::new("df").args(["-B1","--output=size,used,avail","/"]).output().ok()?;
        if !output.status.success(){return None;}
        let values=String::from_utf8(output.stdout).ok()?;
        let mut fields=values.lines().nth(1)?.split_whitespace().filter_map(|value|value.parse::<u64>().ok());
        Some(json!({"totalBytes":fields.next()? ,"usedBytes":fields.next()? ,"availBytes":fields.next()?}))
    });
    json!({"cpuModel":cpu,"cpuCores":std::thread::available_parallelism().map(usize::from).unwrap_or_default(),"load":load,"memTotalBytes":mem_total,"memFreeBytes":mem_available,"disk":disk,"uptimeSec":uptime,"appUptimeSec":START.elapsed().as_secs(),"os":std::env::consts::OS,"hostname":hostname})
}

#[derive(Deserialize, Default)]
struct TraceQuery {
    n: Option<usize>,
}

async fn debug_traces(State(state): State<ApiState>, Query(query): Query<TraceQuery>) -> Response {
    let limit = query.n.filter(|value| *value > 0).unwrap_or(2000).min(2000) as i64;
    let result=state.db.with(|conn| {
        let mut stmt=conn.prepare("SELECT provider,model,status,data,timestamp FROM requestDetails ORDER BY timestamp DESC,rowid DESC LIMIT ?").map_err(|err|busbar_core::Error::Db(err.to_string()))?;
        let rows=stmt.query_map([limit],|row| {
            let provider:String=row.get(0)?;let model:String=row.get(1)?;let status:String=row.get(2)?;let raw:String=row.get(3)?;let timestamp:String=row.get(4)?;
            let data=serde_json::from_str::<Value>(&raw).unwrap_or_default();
            let duration=data.pointer("/latency/total").and_then(Value::as_i64).unwrap_or_default();let ttft=data.pointer("/latency/ttft").and_then(Value::as_i64).unwrap_or_default();
            let at=chrono::DateTime::parse_from_rfc3339(&timestamp).map(|time|time.timestamp_millis()).unwrap_or_default();
            Ok(json!({"provider":provider,"model":model,"status":status,"durationMs":duration,"ttftMs":ttft,"at":at}))
        }).map_err(|err|busbar_core::Error::Db(err.to_string()))?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(|err|busbar_core::Error::Db(err.to_string()))
    });
    match result {
        Ok(spans) => {
            let mut groups = BTreeMap::<String, Vec<i64>>::new();
            for span in &spans {
                let key = format!(
                    "{}/{}",
                    span["provider"].as_str().unwrap_or_default(),
                    span["model"].as_str().unwrap_or_default()
                );
                groups
                    .entry(key)
                    .or_default()
                    .push(span["durationMs"].as_i64().unwrap_or_default());
            }
            let latency=groups.into_iter().map(|(key,mut times)|{times.sort_unstable();let at=|percent:f64|times[((times.len() as f64*percent).ceil() as usize).saturating_sub(1).min(times.len()-1)];json!({"key":key,"count":times.len(),"p50Ms":at(0.5),"p95Ms":at(0.95),"p99Ms":at(0.99),"errors":spans.iter().filter(|span|format!("{}/{}",span["provider"].as_str().unwrap_or_default(),span["model"].as_str().unwrap_or_default())==key&&span["status"]!="200").count(),"lastAt":spans.iter().filter(|span|format!("{}/{}",span["provider"].as_str().unwrap_or_default(),span["model"].as_str().unwrap_or_default())==key).map(|span|span["at"].as_i64().unwrap_or_default()).max().unwrap_or_default(),"uptimeSecs":0})}).collect::<Vec<_>>();
            Json(json!({"spans":spans,"latency":latency})).into_response()
        }
        Err(err) => error(StatusCode::INTERNAL_SERVER_ERROR, err),
    }
}

async fn monitoring(State(state): State<ApiState>) -> Response {
    super::blocking(move || monitoring_at(&state, Instant::now())).await
}

/// `monitoring` with the cache clock injected, so the TTL is provable without sleeping.
pub(super) fn monitoring_at(state: &ApiState, now: Instant) -> Response {
    let key = state.config.data_dir.to_string_lossy().into_owned();
    let payload = monitoring_snapshot(&key, now, || build_monitoring(state));
    let mut response = Json(payload).into_response();
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    response
}

fn build_monitoring(state: &ApiState) -> Value {
    let health = state
        .db
        .with(|conn| {
            conn.query_row("SELECT 1", [], |_| Ok(()))
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .is_ok();
    let since = (Utc::now() - Duration::days(7)).to_rfc3339_opts(SecondsFormat::Millis, true);
    let groups = state
        .repo
        .get_usage_group_by_model_since(&since)
        .unwrap_or_default();
    let provider_totals = busbar_db::repo::Repo::fold_usage_group_by_provider(&groups);
    let total_requests: i64 = provider_totals.iter().map(|row| row.requests).sum();
    let provider_names = state
        .repo
        .get_provider_nodes()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|node| {
            node.name
                .filter(|name| !name.is_empty())
                .map(|name| (node.id, name))
        })
        .collect::<BTreeMap<_, _>>();
    // Go `nameOf`: an operator-chosen node name, else the registry's display name.
    let name_of = |id: &str| -> Option<String> {
        provider_names
            .get(id)
            .cloned()
            .or_else(|| {
                busbar_providers::category::get_provider_meta(id)
                    .map(|meta| meta.name)
                    .filter(|name| !name.is_empty())
            })
    };
    let named = |id: &str| name_of(id).unwrap_or_default();
    let busiest = provider_totals
        .iter()
        .filter(|row| row.requests > 0 && name_of(&row.provider).is_some())
        .max_by(|a, b| {
            a.requests
                .cmp(&b.requests)
                .then_with(|| b.provider.cmp(&a.provider))
        });
    let keys = state
        .repo
        .get_usage_group_by_client_key_since(&since)
        .unwrap_or_default();
    let key_index = super::api_keys::ClientKeyIndex::new(state.repo.get_api_keys().unwrap_or_default());
    let busiest_key = keys
        .iter()
        .filter(|row| !row.client_key.is_empty() && row.requests > 0)
        .max_by(|a, b| {
            a.requests
                .cmp(&b.requests)
                .then_with(|| b.client_key.cmp(&a.client_key))
        });
    let mut fastest_candidates = state
        .repo
        .get_model_latency()
        .unwrap_or_default()
        .into_iter()
        .filter(|row| row.samples > 0 && row.total_ms > 0)
        .fold(BTreeMap::<String, (i64, i64)>::new(), |mut acc, row| {
            let entry = acc.entry(row.provider).or_default();
            entry.0 += row.total_ms * row.samples;
            entry.1 += row.samples;
            acc
        })
        .into_iter()
        .filter(|(provider, _)| name_of(provider).is_some())
        .map(|(provider, (sum, samples))| (provider, sum / samples, samples))
        .collect::<Vec<_>>();
    let reliable = fastest_candidates
        .iter()
        .filter(|(_, _, samples)| *samples >= 5)
        .map(|(provider, mean, samples)| (provider.clone(), *mean, *samples))
        .collect::<Vec<_>>();
    if !reliable.is_empty() {
        fastest_candidates = reliable;
    }
    fastest_candidates.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    let fastest: Option<(String, i64, i64)> = fastest_candidates.into_iter().next();
    let connections = state
        .repo
        .get_provider_connections("", false)
        .unwrap_or_default();
    let mut by_provider = BTreeMap::<String, (i64, i64)>::new();
    for row in &connections {
        let entry = by_provider.entry(row.provider.clone()).or_default();
        entry.0 += 1;
        entry.1 += i64::from(
            busbar_providers::connection_status::connection_status(row.is_active, &row.data).1,
        );
    }
    let mut total_proxies = 0_i64;
    let pools = state.repo.list_proxy_pool_rows().unwrap_or_default();
    let active_pools = pools
        .iter()
        .filter(|pool| pool.get("isActive").and_then(Value::as_bool) == Some(true))
        .count();
    for pool in &pools {
        if let Some(url) = pool.get("proxyUrl").and_then(Value::as_str) {
            total_proxies += url
                .split(|ch: char| ch.is_whitespace() || ch == ',' || ch == ';')
                .filter(|part| !part.is_empty())
                .count() as i64;
        }
    }
    let combos = state
        .repo
        .get_combos()
        .map(|rows| rows.len())
        .unwrap_or_default();
    let api_keys = state.repo.get_api_keys().unwrap_or_default();
    let most_keys = by_provider
        .iter()
        .filter(|(provider, (count, _))| *count > 0 && name_of(provider).is_some())
        .max_by(|a, b| a.1.0.cmp(&b.1.0).then_with(|| b.0.cmp(a.0)))
        .map(|(provider, (total, active))| (provider.clone(), *total, *active));
    // The per-model breaker has no "open": a pair that is cooling or disabled serves nothing.
    let breakers = busbar_resilience::modelbreaker::all_statuses()
        .iter()
        .filter(|status| status.state != busbar_resilience::modelbreaker::State::Closed)
        .count();
    let fastest=fastest.map(|(provider,mean,samples)|json!({"id":provider,"name":named(&provider),"meanMs":mean,"samples":samples}));
    let most_used=busiest.map(|row|json!({"id":row.provider,"name":named(&row.provider),"requests":row.requests,"tokens":row.prompt_tokens+row.completion_tokens,"sharePct":if total_requests>0 {Some((row.requests as f64/total_requests as f64*100.0).round() as i64)} else {None}}));
    let most_used_key=busiest_key.map(|row|json!({"name":key_index.name_of(&row.client_key).map_or_else(||row.client_key.clone(),str::to_owned),"requests":row.requests,"tokens":row.prompt_tokens+row.completion_tokens,"sharePct":if total_requests>0 {Some((row.requests as f64/total_requests as f64*100.0).round() as i64)} else {None}}));
    let most_keys=most_keys.map(|(provider,total,active)|json!({"id":provider,"name":named(&provider),"total":total,"active":active,"sharePct":if !connections.is_empty(){Some((total as f64/connections.len() as f64*100.0).round() as i64)}else{None}}));
    let provider_count = connections.len();
    let active_count = connections
        .iter()
        .filter(|row| {
            busbar_providers::connection_status::connection_status(row.is_active, &row.data).1
        })
        .count();
    json!({"system":system_snapshot(),"providers":{"total":provider_count,"active":active_count},"proxies":{"pools":pools.len(),"activePools":active_pools,"totalProxies":total_proxies},"combos":{"total":combos},"keys":{"total":api_keys.len()},"fastest":fastest,"mostUsed":most_used,"mostUsedKey":most_used_key,"mostKeys":most_keys,"providerNames":provider_names,"health":{"db":if health {"ok"}else{"error"},"breakersOpen":breakers}})
}

/// Closes every breaker and clears every gate (Go `HandleResetResilience`).
async fn resilience_reset(State(state): State<ApiState>) -> Response {
    state.chat.resilience.reset();
    Json(json!({"status":"ok"})).into_response()
}

async fn resilience(State(state): State<ApiState>) -> Response {
    let breakers = state.chat.resilience.registry.all_breaker_statuses();
    let gates = state.chat.resilience.registry.semaphore_stats();
    let breakers = breakers.into_iter().map(|item|json!({"name":item.name,"state":item.state,"failureCount":item.failure_count,"successCount":item.success_count,"retryAfterMs":item.retry_after_ms})).collect::<Vec<_>>();
    let semaphore = gates.into_iter().map(|item|json!({"key":item.key,"running":item.running,"queued":item.queued,"maxConcurrency":item.max_concurrency,"blockedUntil":item.blocked_until})).collect::<Vec<_>>();
    Json(json!({"breakers":breakers,"semaphore":semaphore})).into_response()
}

#[cfg(test)]
mod go_monitoring_tests {
    use super::*;
    use crate::usage::test_support::state;

    fn insert_fixture(state: &ApiState) {
        let timestamp = (Utc::now() - Duration::hours(1)).to_rfc3339();
        state.db.with(|conn| {
            conn.execute_batch("CREATE TABLE IF NOT EXISTS proxyPools (id TEXT PRIMARY KEY,isActive INTEGER DEFAULT 1,testStatus TEXT,data TEXT NOT NULL,createdAt TEXT NOT NULL,updatedAt TEXT NOT NULL); CREATE TABLE IF NOT EXISTS requestDetails (id TEXT PRIMARY KEY,timestamp TEXT NOT NULL,provider TEXT,model TEXT,connectionId TEXT,status TEXT,data TEXT NOT NULL);").map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            for (id, provider, name, active) in [("c09-openai-1", "openai", "OpenAI One", 1), ("c09-openai-2", "openai", "OpenAI Two", 0), ("c09-anthropic-1", "anthropic", "Anthropic One", 1)] {
                conn.execute("INSERT INTO providerConnections (id,provider,authType,name,isActive,data,createdAt,updatedAt) VALUES (?,?,'apikey',?,?, '{}',?,?)", rusqlite::params![id,provider,name,active,timestamp,timestamp]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            }
            conn.execute("INSERT INTO providerNodes (id,type,name,data,createdAt,updatedAt) VALUES ('openai-compatible-chat-c09','openai-compatible','My Node','{}',?,?)", rusqlite::params![timestamp,timestamp]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            conn.execute("INSERT INTO proxyPools (id,isActive,testStatus,data,createdAt,updatedAt) VALUES ('c09-pool-1',1,'','{\"proxyUrl\":\"http://a http://b\"}',?,?)", rusqlite::params![timestamp,timestamp]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            conn.execute("INSERT INTO proxyPools (id,isActive,testStatus,data,createdAt,updatedAt) VALUES ('c09-pool-2',0,'','{\"proxyUrl\":\"http://c\"}',?,?)", rusqlite::params![timestamp,timestamp]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            conn.execute("INSERT INTO combos (id,name,kind,models,createdAt,updatedAt) VALUES ('c09-combo-1','MyCombo','llm','[]',?,?)", rusqlite::params![timestamp,timestamp]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            conn.execute("INSERT INTO apiKeys (id,key,name,isActive,createdAt) VALUES ('c09-key-1','sk-c09-monitoring-7890','Reseller key',1,?)", [timestamp.as_str()]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            for i in 0..6 {
                let client = if i < 5 { "masked-7890" } else { "" };
                conn.execute("INSERT INTO usageHistory(timestamp,provider,model,clientKey,promptTokens,completionTokens,cost,status,tokens) VALUES (?,'openai','gpt-test',?,10,20,0.01,'ok','')", rusqlite::params![timestamp,client]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            }
            for _ in 0..2 {
                conn.execute("INSERT INTO usageHistory(timestamp,provider,model,clientKey,promptTokens,completionTokens,cost,status,tokens) VALUES (?,'anthropic','claude-test','',5,5,0.01,'ok','')", [timestamp.as_str()]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            }
            for (provider, count, millis) in [("openai",6,100),("anthropic",7,300),("mistral",2,50)] {
                for i in 0..count {
                    conn.execute("INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data) VALUES (?,?,?,'m','c','success',?)", rusqlite::params![format!("c09-{provider}-{i}"),timestamp,provider,format!("{{\"latency\":{{\"ttft\":10,\"total\":{millis}}}}}")]).map_err(|error| busbar_core::Error::Db(error.to_string()))?;
                }
            }
            Ok(())
        }).unwrap();
    }

    fn monitoring_data_dir(state: &mut ApiState, label: &str) {
        std::sync::Arc::make_mut(&mut state.config).data_dir =
            std::path::PathBuf::from(format!("{label}-{}", uuid::Uuid::new_v4()));
    }

    fn insert_combo(state: &ApiState, id: &str, timestamp: &str) {
        state.db.with(|conn| conn.execute("INSERT INTO combos(id,name,kind,models,createdAt,updatedAt) VALUES (?,?,'llm','[]',?,?)", rusqlite::params![id,id,timestamp,timestamp]).map(|_| ()).map_err(|error| busbar_core::Error::Db(error.to_string()))).unwrap();
    }

    async fn monitoring_body(state: &ApiState, now: Instant) -> Value {
        let response = monitoring_at(state, now);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[axum::http::header::CACHE_CONTROL], "no-store");
        serde_json::from_slice(&axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
    }

    // go: internal/handlers/dashboard/monitoring_ttl_test.go::TestMonitoringCacheExpires
    #[tokio::test]
    async fn monitoring_cache_serves_snapshot_until_five_second_ttl_expires() {
        let (_dir, mut state) = state();
        insert_fixture(&state);
        monitoring_data_dir(&mut state, "c09-monitoring");
        let start = Instant::now();
        let first = monitoring_body(&state, start).await;
        assert_eq!(first["combos"]["total"], 1);
        let timestamp = Utc::now().to_rfc3339();
        insert_combo(&state, "c09-combo-2", &timestamp);
        let cached = monitoring_body(&state, start + StdDuration::from_secs(4)).await;
        assert_eq!(cached["combos"]["total"], 1);
        let expired = monitoring_body(&state, start + StdDuration::from_secs(6)).await;
        assert_eq!(expired["combos"]["total"], 2);
    }

    // go: internal/handlers/dashboard/monitoring_test.go::TestMonitoringSummary
    #[tokio::test]
    async fn monitoring_summary_matches_dashboard_fixture() {
        let (_dir, mut state) = state();
        insert_fixture(&state);
        monitoring_data_dir(&mut state, "c09-monitoring-summary");
        let body = monitoring_body(&state, Instant::now()).await;
        assert_eq!(body["providers"]["total"], 3);
        assert_eq!(body["providers"]["active"], 2);
        assert_eq!(body["proxies"]["pools"], 2);
        assert_eq!(body["proxies"]["activePools"], 1);
        assert_eq!(body["proxies"]["totalProxies"], 3);
        assert_eq!(body["combos"]["total"], 1);
        assert_eq!(body["keys"]["total"], 1);
        assert_eq!(body["fastest"]["id"], "openai");
        assert_eq!(body["fastest"]["meanMs"], 100);
        assert_eq!(body["fastest"]["samples"], 6);
        assert_ne!(body["fastest"]["name"], "");
        assert_eq!(body["mostUsed"]["id"], "openai");
        assert_eq!(body["mostUsed"]["requests"], 6);
        assert_eq!(body["mostUsed"]["tokens"], 180);
        assert_eq!(body["mostUsed"]["sharePct"], 75);
        assert_eq!(body["mostUsedKey"]["name"], "Reseller key");
        assert_eq!(body["mostUsedKey"]["requests"], 5);
        assert_eq!(body["mostUsedKey"]["tokens"], 150);
        assert_eq!(body["mostUsedKey"]["sharePct"], 63);
        assert_eq!(body["mostKeys"]["id"], "openai");
        assert_eq!(body["mostKeys"]["total"], 2);
        assert_eq!(body["mostKeys"]["active"], 1);
        assert_eq!(body["mostKeys"]["sharePct"], 67);
        assert_eq!(body["providerNames"]["openai-compatible-chat-c09"], "My Node");
        assert_eq!(body["health"]["db"], "ok");
        // The breaker table is process-wide, so tests running beside this one may hold some open.
        assert!(body["health"]["breakersOpen"].is_u64());
        let system = &body["system"];
        if cfg!(target_os = "linux") {
            assert!(system["cpuCores"].as_u64().unwrap_or_default() >= 1);
            assert!(system["memTotalBytes"].as_u64().unwrap_or_default() > 0);
            assert!(system["memFreeBytes"].as_u64().unwrap_or_default() > 0);
            assert!(system["disk"].is_object());
            assert!(system["uptimeSec"].as_i64().unwrap_or_default() > 0);
            assert!(!system["hostname"].as_str().unwrap_or_default().is_empty());
            assert!(system["os"].as_str().unwrap_or_default().contains("linux"));
        }
        assert!(system["appUptimeSec"].as_u64().is_some());
        assert!(system["load"].as_array().is_some());
        let response_text = body.to_string();
        assert!(!response_text.contains("sk-c09-monitoring"));
    }

    // go: internal/handlers/dashboard/monitoring_test.go::TestMonitoringCountsOpenBreakers
    #[tokio::test]
    async fn monitoring_counts_disabled_breakers_as_open() {
        let (_dir, mut state) = state();
        insert_fixture(&state);
        monitoring_data_dir(&mut state, "c09-monitoring-breaker");
        let provider = format!("c09-monitoring-{}", uuid::Uuid::new_v4());
        let model = "held-back".to_owned();
        let breaker = busbar_resilience::modelbreaker::breaker_for(&provider, &model, busbar_resilience::modelbreaker::Options { failure_threshold: 1, cooldowns_before_disable: 1, ..Default::default() });
        breaker.record_failure();
        assert_eq!(breaker.state(), busbar_resilience::modelbreaker::State::Disabled);
        let body = monitoring_body(&state, Instant::now()).await;
        assert!(body["health"]["breakersOpen"].as_u64().unwrap() >= 1);
        breaker.reset();
    }
}
