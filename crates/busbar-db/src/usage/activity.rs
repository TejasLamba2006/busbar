//! Busbar's activity log (table `activityLog`), the recent request errors its dashboard polls,
//! and the reads behind its log pages.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::Utc;
use busbar_core::Result;
use rusqlite::{params, params_from_iter, types::Value as SqlValue};
use serde::Serialize;
use serde_json::{Value, json};

use crate::SqlExt;
use crate::repo::Repo;

const ACTIVITY_KEEP: i64 = 5000;
const PRUNE_EVERY: u64 = 100;
const DEDUPE_WINDOW: Duration = Duration::from_secs(60);
const ERROR_BUFFER: usize = 50;
const ERROR_MAX_CHARS: usize = 2000;

#[derive(Clone, Debug, Serialize)]
pub struct ActivityEvent {
    pub id: i64,
    pub ts: i64,
    #[serde(rename = "type")]
    pub kind: String,
    pub actor: String,
    pub target: Option<String>,
    pub summary: String,
    pub meta: Value,
}

/// An event to record; `actor` is Busbar's `master`, `system` or `unknown`.
#[derive(Clone, Debug)]
pub struct NewActivity {
    pub kind: &'static str,
    /// Who did it: `master`, `system` or a client's email.
    pub actor: std::borrow::Cow<'static, str>,
    pub target: Option<String>,
    pub summary: String,
    pub meta: Option<Value>,
}

/// One failed upstream request, as the dashboard's error toasts read it.
#[derive(Clone, Debug, Serialize)]
pub struct RequestError {
    pub id: String,
    pub ts: i64,
    pub provider: String,
    pub model: String,
    pub status: Option<u16>,
    pub message: String,
}

static REQUEST_ERRORS: LazyLock<Mutex<VecDeque<RequestError>>> = LazyLock::new(Mutex::default);
static RECENT_SYSTEM: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Mutex::default);
static INSERTS: AtomicU64 = AtomicU64::new(0);
static ERROR_SEQ: AtomicU64 = AtomicU64::new(0);

/// Remembers a failed request for `/api/usage/errors` (memory only, newest 50).
pub fn push_request_error(provider: &str, model: &str, status: Option<u16>, message: &str) {
    let ts = Utc::now().timestamp_millis();
    let error = RequestError {
        id: format!("{ts}-{}", ERROR_SEQ.fetch_add(1, Ordering::Relaxed) + 1),
        ts,
        provider: provider.to_owned(),
        model: model.to_owned(),
        status,
        message: message.chars().take(ERROR_MAX_CHARS).collect(),
    };
    let mut errors = REQUEST_ERRORS.lock().unwrap_or_else(PoisonError::into_inner);
    errors.push_back(error);
    if errors.len() > ERROR_BUFFER {
        errors.pop_front();
    }
}

/// Errors newer than `since` (ms epoch), oldest first.
pub fn request_errors_since(since: i64) -> Vec<RequestError> {
    let errors = REQUEST_ERRORS.lock().unwrap_or_else(PoisonError::into_inner);
    errors.iter().filter(|e| e.ts > since).cloned().collect()
}

/// Whether a gateway event under `key` is new within the last minute: a retry storm is one row.
pub fn first_in_window(key: &str) -> bool {
    let mut recent = RECENT_SYSTEM.lock().unwrap_or_else(PoisonError::into_inner);
    let now = Instant::now();
    if recent.get(key).is_some_and(|at| now.duration_since(*at) < DEDUPE_WINDOW) {
        return false;
    }
    if recent.len() >= 500 {
        recent.retain(|_, at| now.duration_since(*at) < DEDUPE_WINDOW);
    }
    recent.insert(key.to_owned(), now);
    true
}

/// A usage row as the timeline draws it.
#[derive(Clone, Debug)]
pub struct TimelineRow {
    pub id: i64,
    pub timestamp: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
    pub status: Option<String>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub ms: f64,
    pub ttft: f64,
    pub api_key_id: String,
    /// The caller key as the ledger stores it, masked.
    pub client_key: String,
}

/// A failed stored request: `(id, timestamp, provider, model, ms)`.
pub type FailedRequest = (String, String, String, String, i64);

/// A usage row as the text log prints it.
#[derive(Clone, Debug)]
pub struct RecentUsageRow {
    pub timestamp: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
    pub prompt_tokens: Option<i64>,
    pub completion_tokens: Option<i64>,
    pub status: Option<String>,
}

/// Request-log list filters; empty strings mean "any".
#[derive(Clone, Debug, Default)]
pub struct RequestLogFilter {
    pub provider: String,
    pub model: String,
    pub status: String,
    /// A caller key id, or `none` for requests made without a key.
    pub api_key: String,
    pub min_ms: i64,
    pub slowest: bool,
}

/// A stored request as a text search reads it.
pub struct LogCandidate<'a> {
    pub id: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub data: &'a Value,
}

/// Decides whether a candidate is a hit; `Some` carries the text snippet to show (may be empty).
pub type LogSearch<'a> = dyn FnMut(&LogCandidate<'_>) -> Option<String> + 'a;

/// One request-log row: the columns plus the few `data` members the list shows.
#[derive(Clone, Debug)]
pub struct RequestLogRow {
    pub id: String,
    pub timestamp: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub connection_id: Option<String>,
    pub status: Option<String>,
    /// `latency`, `tokens`, `cost`, `mediaCost`, `apiKeyId`, `request` of the stored row.
    pub detail: Value,
    /// Text around a search hit; empty without one.
    pub snippet: String,
}

/// The list's columns; `detail` holds only the members it shows.
const LOG_COLUMNS: &str = "id,timestamp,provider,model,connectionId,status,CASE WHEN json_valid(data) THEN json_object('latency',json_extract(data,'$.latency'),'tokens',json_extract(data,'$.tokens'),'cost',json_extract(data,'$.cost'),'mediaCost',COALESCE(json_extract(data,'$.response.usage.search_cost_usd'),json_extract(data,'$.response.usage.fetch_cost_usd')),'apiKeyId',json_extract(data,'$.apiKeyId'),'request',json_extract(data,'$.request')) ELSE '{}' END";
const LOG_MS: &str = "COALESCE(CASE WHEN json_valid(data) THEN json_extract(data,'$.latency.total') END,0)";

fn log_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RequestLogRow> {
    Ok(RequestLogRow {
        id: r.get(0)?,
        timestamp: r.get(1)?,
        provider: r.get(2)?,
        model: r.get(3)?,
        connection_id: r.get(4)?,
        status: r.get(5)?,
        detail: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_else(|_| json!({})),
        snippet: String::new(),
    })
}

impl Repo {
    pub fn insert_activity(&self, event: &NewActivity) -> Result<()> {
        let meta = event.meta.as_ref().map(Value::to_string);
        self.db().with(|c| {
            c.execute(
                "INSERT INTO activityLog(ts,type,actor,target,summary,meta) VALUES(?,?,?,?,?,?)",
                params![Utc::now().timestamp_millis(), event.kind, event.actor, event.target, event.summary, meta],
            )
            .db()?;
            if INSERTS.fetch_add(1, Ordering::Relaxed) % PRUNE_EVERY == PRUNE_EVERY - 1 {
                c.execute(
                    "DELETE FROM activityLog WHERE id NOT IN (SELECT id FROM activityLog ORDER BY id DESC LIMIT ?)",
                    [ACTIVITY_KEEP],
                )
                .db()?;
            }
            Ok(())
        })
    }

    /// Newest first; `kind` matches exactly or as a prefix (`key` matches `key.created`).
    /// The flag says whether more rows exist.
    pub fn list_activity(
        &self,
        limit: i64,
        before_id: Option<i64>,
        kind: &str,
    ) -> Result<(Vec<ActivityEvent>, bool)> {
        let mut conditions = Vec::new();
        let mut args: Vec<SqlValue> = Vec::new();
        if let Some(before) = before_id {
            conditions.push("id < ?");
            args.push(before.into());
        }
        if !kind.is_empty() {
            conditions.push("(type = ? OR type LIKE ? ESCAPE '\\')");
            args.push(kind.to_owned().into());
            args.push(format!("{}.%", escape_like(kind)).into());
        }
        let filter = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        args.push((limit + 1).into());
        let sql = format!("SELECT id,ts,type,actor,target,summary,meta FROM activityLog{filter} ORDER BY id DESC LIMIT ?");
        let mut events = self.db().with(|c| {
            let mut statement = c.prepare(&sql).db()?;
            let rows = statement
                .query_map(params_from_iter(args), |r| {
                    Ok(ActivityEvent {
                        id: r.get(0)?,
                        ts: r.get(1)?,
                        kind: r.get(2)?,
                        actor: r.get(3)?,
                        target: r.get(4)?,
                        summary: r.get(5)?,
                        meta: r
                            .get::<_, Option<String>>(6)?
                            .and_then(|meta| serde_json::from_str(&meta).ok())
                            .unwrap_or(Value::Null),
                    })
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })?;
        let limit = usize::try_from(limit).unwrap_or(0);
        let more = events.len() > limit;
        events.truncate(limit);
        Ok((events, more))
    }

    pub fn clear_activity(&self) -> Result<()> {
        self.db().with(|c| c.execute("DELETE FROM activityLog", []).db().map(|_| ()))
    }

    /// Newest rows since `since`; `api_key` as in [`RequestLogFilter::api_key`].
    pub fn timeline_rows(&self, since: &str, limit: i64, api_key: &str, min_ms: i64) -> Result<Vec<TimelineRow>> {
        const MS: &str = "CASE WHEN json_valid(meta) THEN COALESCE(json_extract(meta,'$.ms'),0) ELSE 0 END";
        let mut condition = String::from("timestamp >= ?");
        let mut args: Vec<SqlValue> = vec![since.to_owned().into()];
        match api_key {
            "" => {}
            "none" => condition.push_str(" AND COALESCE(apiKeyId,'') = '' AND COALESCE(clientKey,'') = ''"),
            id => {
                condition.push_str(" AND apiKeyId = ?");
                args.push(id.to_owned().into());
            }
        }
        if min_ms > 0 {
            condition.push_str(&format!(" AND {MS} >= ?"));
            args.push(min_ms.into());
        }
        args.push(limit.into());
        let sql = format!("SELECT id,timestamp,provider,model,connectionId,status,COALESCE(promptTokens,0),COALESCE(completionTokens,0),{MS},CASE WHEN json_valid(meta) THEN COALESCE(json_extract(meta,'$.ttft'),0) ELSE 0 END,COALESCE(apiKeyId,''),COALESCE(clientKey,'') FROM usageHistory WHERE {condition} ORDER BY timestamp DESC LIMIT ?");
        self.db().with(|c| {
            let mut statement = c.prepare(&sql).db()?;
            let rows = statement
                .query_map(params_from_iter(args), |r| {
                    Ok(TimelineRow {
                        id: r.get(0)?,
                        timestamp: r.get(1)?,
                        provider: r.get(2)?,
                        model: r.get(3)?,
                        connection_id: r.get(4)?,
                        status: r.get(5)?,
                        prompt_tokens: r.get(6)?,
                        completion_tokens: r.get(7)?,
                        ms: r.get(8)?,
                        ttft: r.get(9)?,
                        api_key_id: r.get(10)?,
                        client_key: r.get(11)?,
                    })
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    /// Failed requests with a stored detail since `since`, matching the timeline's filters:
    /// The activity log has no caller or duration.
    pub fn timeline_failed(&self, since: &str, api_key: &str, min_ms: i64) -> Result<Vec<FailedRequest>> {
        let mut condition = format!("timestamp >= ? AND status <> 'success' AND {LOG_MS} >= ?");
        let mut args: Vec<SqlValue> = vec![since.to_owned().into(), min_ms.into()];
        if !api_key.is_empty() {
            condition.push_str(" AND CASE WHEN json_valid(data) THEN json_extract(data,'$.apiKeyId') END = ?");
            args.push(if api_key == "none" { String::new() } else { api_key.to_owned() }.into());
        }
        let sql = format!("SELECT id,timestamp,COALESCE(provider,''),COALESCE(model,''),{LOG_MS} FROM requestDetails WHERE {condition} ORDER BY timestamp DESC LIMIT 300");
        self.db().with(|c| {
            let mut statement = c.prepare(&sql).db()?;
            let rows = statement
                .query_map(params_from_iter(args), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    /// Failed requests of the activity log since `since` (ms), newest first: `(id, ts, meta)`.
    pub fn timeline_errors(&self, since: i64) -> Result<Vec<(i64, i64, Value)>> {
        self.db().with(|c| {
            let mut statement = c
                .prepare("SELECT id,ts,meta FROM activityLog WHERE type = 'request.error' AND ts >= ? ORDER BY ts DESC LIMIT 300")
                .db()?;
            let rows = statement
                .query_map([since], |r| {
                    let meta = r
                        .get::<_, Option<String>>(2)?
                        .and_then(|meta| serde_json::from_str(&meta).ok())
                        .unwrap_or(Value::Null);
                    Ok((r.get(0)?, r.get(1)?, meta))
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    /// Newest request details since `since`: `(id, timestamp, provider, model)`.
    pub fn timeline_details(&self, since: &str) -> Result<Vec<(String, String, String, String)>> {
        self.db().with(|c| {
            let mut statement = c
                .prepare("SELECT id,timestamp,COALESCE(provider,''),COALESCE(model,'') FROM requestDetails WHERE timestamp >= ? ORDER BY timestamp DESC LIMIT 1000")
                .db()?;
            let rows = statement
                .query_map([since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn recent_usage_rows(&self, limit: i64) -> Result<Vec<RecentUsageRow>> {
        self.db().with(|c| {
            let mut statement = c
                .prepare("SELECT timestamp,provider,model,connectionId,promptTokens,completionTokens,status FROM usageHistory ORDER BY id DESC LIMIT ?")
                .db()?;
            let rows = statement
                .query_map([limit], |r| {
                    Ok(RecentUsageRow {
                        timestamp: r.get(0)?,
                        provider: r.get(1)?,
                        model: r.get(2)?,
                        connection_id: r.get(3)?,
                        prompt_tokens: r.get(4)?,
                        completion_tokens: r.get(5)?,
                        status: r.get(6)?,
                    })
                })
                .db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    /// Every provider that has a stored request.
    pub fn request_log_providers(&self) -> Result<Vec<String>> {
        self.db().with(|c| {
            let mut statement = c
                .prepare("SELECT DISTINCT provider FROM requestDetails WHERE provider <> '' ORDER BY provider")
                .db()?;
            let rows = statement.query_map([], |r| r.get(0)).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    /// A page of request details, newest or slowest first, with the total matching the filter.
    /// `search` runs here, row by row, so only the page's rows are kept in memory.
    pub fn request_log_rows(
        &self,
        filter: &RequestLogFilter,
        mut search: Option<&mut LogSearch<'_>>,
        page: i64,
        page_size: i64,
    ) -> Result<(Vec<RequestLogRow>, i64)> {
        let mut conditions = Vec::new();
        let mut args: Vec<SqlValue> = Vec::new();
        for (column, value) in [
            ("provider", &filter.provider),
            ("model", &filter.model),
            ("status", &filter.status),
        ] {
            if !value.is_empty() {
                conditions.push(format!("{column} = ?"));
                args.push(value.clone().into());
            }
        }
        match filter.api_key.as_str() {
            "" => {}
            key => {
                // A row written before the caller was stored has no member at all: it matches
                // neither a key nor `none`.
                conditions.push("CASE WHEN json_valid(data) THEN json_extract(data,'$.apiKeyId') END = ?".to_owned());
                args.push(if key == "none" { String::new() } else { key.to_owned() }.into());
            }
        }
        if filter.min_ms > 0 {
            conditions.push(format!("{LOG_MS} >= ?"));
            args.push(filter.min_ms.into());
        }
        let condition = if conditions.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", conditions.join(" AND "))
        };
        let order = if filter.slowest {
            format!("{LOG_MS} DESC, timestamp DESC, id DESC")
        } else {
            "timestamp DESC, id DESC".to_owned()
        };
        let offset = (page - 1).saturating_mul(page_size);
        self.db().with(|c| {
            let Some(search) = search.as_mut() else {
                let total = c
                    .query_row(
                        &format!("SELECT COUNT(*) FROM requestDetails{condition}"),
                        params_from_iter(args.iter()),
                        |r| r.get(0),
                    )
                    .db()?;
                args.push(page_size.into());
                args.push(offset.into());
                let sql = format!("SELECT {LOG_COLUMNS} FROM requestDetails{condition} ORDER BY {order} LIMIT ? OFFSET ?");
                let mut statement = c.prepare(&sql).db()?;
                let rows = statement.query_map(params_from_iter(args.iter()), log_row).db()?;
                return Ok((rows.collect::<rusqlite::Result<Vec<_>>>().db()?, total));
            };
            let sql = format!("SELECT {LOG_COLUMNS},data FROM requestDetails{condition} ORDER BY {order}");
            let mut statement = c.prepare(&sql).db()?;
            let mut stored = statement.query(params_from_iter(args.iter())).db()?;
            let (mut rows, mut total) = (Vec::new(), 0_i64);
            while let Some(r) = stored.next().db()? {
                let data = r.get_ref(7).db()?.as_str().ok().and_then(|text| serde_json::from_str(text).ok());
                let id: String = r.get(0).db()?;
                let provider: Option<String> = r.get(2).db()?;
                let model: Option<String> = r.get(3).db()?;
                let Some(snippet) = search(&LogCandidate {
                    id: &id,
                    provider: provider.as_deref().unwrap_or_default(),
                    model: model.as_deref().unwrap_or_default(),
                    data: &data.unwrap_or(Value::Null),
                }) else {
                    continue;
                };
                if total >= offset && (rows.len() as i64) < page_size {
                    let mut row = log_row(r).db()?;
                    row.snippet = snippet;
                    rows.push(row);
                }
                total += 1;
            }
            Ok((rows, total))
        })
    }

    pub fn count_request_details(&self) -> Result<i64> {
        self.db().with(|c| c.query_row("SELECT COUNT(*) FROM requestDetails", [], |r| r.get(0)).db())
    }

    /// Deletes every request detail and returns how many there were.
    pub fn clear_request_details(&self) -> Result<usize> {
        self.db().with(|c| c.execute("DELETE FROM requestDetails", []).db())
    }
}

fn escape_like(text: &str) -> String {
    text.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}
