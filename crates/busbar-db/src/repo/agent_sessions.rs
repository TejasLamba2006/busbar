use super::Repo;
use crate::{CachedSql, Result, SqlExt};
use rusqlite::OptionalExtension;
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const AGENT_SESSION_IDLE_WINDOW: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug, Default)]
pub struct AgentSessionTokens {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub reasoning: i64,
}

#[derive(Clone, Debug, Default)]
pub struct AgentSessionUpsert {
    pub client_key: String,
    pub client_session_id: String,
    pub provider: String,
    pub model: String,
    pub connection_id: String,
    pub cost: f64,
    pub success: bool,
    pub tokens: AgentSessionTokens,
}

#[derive(Clone, Debug, Default)]
pub struct AgentSessionRow {
    pub id: String,
    pub client_key: String,
    pub client_session_id: Option<String>,
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub request_count: i64,
    pub error_count: i64,
    pub tokens_input: i64,
    pub tokens_output: i64,
    pub tokens_cache_read: i64,
    pub tokens_cache_creation: i64,
    pub tokens_reasoning: i64,
    pub cost: f64,
    pub last_provider: Option<String>,
    pub last_model: Option<String>,
    pub last_connection_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct AgentSessionFilter {
    pub client_key: String,
    pub sort: String,
    pub order: String,
    pub limit: usize,
    pub offset: usize,
}

pub fn agent_session_row_id(client_key: &str, client_session_id: &str) -> String {
    let digest = Sha256::digest(format!("{client_key}\x1f{client_session_id}").as_bytes());
    format!("as_{}", hex::encode(digest)[..32].to_owned())
}

fn timestamp_now() -> Result<String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| crate::Error::Internal(error.to_string()))?;
    let seconds = elapsed.as_secs();
    let days = seconds / 86_400;
    let (year, month, day) = civil_from_days(i64::try_from(days).unwrap_or(i64::MAX));
    let rem = seconds % 86_400;
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    ))
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (year, month, day)
}

impl Repo {
    /// Persist session counters with usage details in the caller's transaction.
    pub fn upsert_agent_session(&self, session: &AgentSessionUpsert) -> Result<()> {
        self.db()
            .with(|conn| upsert_agent_session_on(conn, session))
    }

    /// List agent sessions, page and sort semantics match upstream dashboard.
    pub fn list_agent_sessions(
        &self,
        filter: &AgentSessionFilter,
    ) -> Result<(Vec<AgentSessionRow>, i64)> {
        let sort = match filter.sort.as_str() {
            "firstSeen" => "first_seen_at",
            "requests" => "request_count",
            "tokens" => "(tokens_input + tokens_output)",
            "cost" => "cost",
            _ => "last_seen_at",
        };
        let order = if filter.order == "asc" { "ASC" } else { "DESC" };
        let limit = if filter.limit == 0 || filter.limit > 100 {
            20
        } else {
            filter.limit
        };
        self.db().with(|conn| {
            let (where_sql, args): (&str, Vec<&dyn rusqlite::ToSql>) = if filter.client_key.is_empty() {
                ("", Vec::new())
            } else {
                (" WHERE client_key=?", vec![&filter.client_key])
            };
            let total: i64 = conn.query_row(&format!("SELECT COUNT(*) FROM agent_sessions{where_sql}"), rusqlite::params_from_iter(args.iter().copied()), |row| row.get(0)).db()?;
            let sql = format!("SELECT id,client_key,client_session_id,first_seen_at,last_seen_at,request_count,error_count,tokens_input,tokens_output,tokens_cache_read,tokens_cache_creation,tokens_reasoning,cost,last_provider,last_model,last_connection_id FROM agent_sessions{where_sql} ORDER BY {sort} {order},id DESC LIMIT {limit} OFFSET {}", filter.offset);
            let mut stmt = conn.prepare(&sql).db()?;
            let rows = stmt.query_map(rusqlite::params_from_iter(args.iter().copied()), |row| Ok(AgentSessionRow { id: row.get(0)?, client_key: row.get(1)?, client_session_id: row.get(2)?, first_seen_at: row.get(3)?, last_seen_at: row.get(4)?, request_count: row.get(5)?, error_count: row.get(6)?, tokens_input: row.get(7)?, tokens_output: row.get(8)?, tokens_cache_read: row.get(9)?, tokens_cache_creation: row.get(10)?, tokens_reasoning: row.get(11)?, cost: row.get(12)?, last_provider: row.get(13)?, last_model: row.get(14)?, last_connection_id: row.get(15)? })).db()?;
            Ok((rows.collect::<rusqlite::Result<Vec<_>>>().db()?, total))
        })
    }
}

pub(crate) fn upsert_agent_session_on(
    conn: &rusqlite::Connection,
    session: &AgentSessionUpsert,
) -> Result<()> {
    let now = timestamp_now()?;
    let id = if session.client_session_id.is_empty() {
        let cutoff = timestamp_now_from(Duration::from_secs(30 * 60))?;
        conn.query_row_cached(
            "SELECT id FROM agent_sessions WHERE client_key=? AND client_session_id IS NULL AND last_seen_at>=? ORDER BY last_seen_at DESC LIMIT 1",
            rusqlite::params![session.client_key, cutoff],
            |row| row.get::<_, String>(0),
        ).optional().db()?.unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
    } else {
        agent_session_row_id(&session.client_key, &session.client_session_id)
    };
    conn.execute_cached(
        "INSERT INTO agent_sessions(id,client_key,client_session_id,first_seen_at,last_seen_at,request_count,error_count,tokens_input,tokens_output,tokens_cache_read,tokens_cache_creation,tokens_reasoning,cost,last_provider,last_model,last_connection_id) VALUES(?,?,?,?,?,1,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET first_seen_at=MIN(excluded.first_seen_at,agent_sessions.first_seen_at),last_seen_at=MAX(excluded.last_seen_at,agent_sessions.last_seen_at),request_count=agent_sessions.request_count+1,error_count=agent_sessions.error_count+excluded.error_count,tokens_input=agent_sessions.tokens_input+excluded.tokens_input,tokens_output=agent_sessions.tokens_output+excluded.tokens_output,tokens_cache_read=agent_sessions.tokens_cache_read+excluded.tokens_cache_read,tokens_cache_creation=agent_sessions.tokens_cache_creation+excluded.tokens_cache_creation,tokens_reasoning=agent_sessions.tokens_reasoning+excluded.tokens_reasoning,cost=agent_sessions.cost+excluded.cost,last_provider=COALESCE(excluded.last_provider,agent_sessions.last_provider),last_model=COALESCE(excluded.last_model,agent_sessions.last_model),last_connection_id=COALESCE(excluded.last_connection_id,agent_sessions.last_connection_id)",
        rusqlite::params![id, session.client_key, (!session.client_session_id.is_empty()).then_some(session.client_session_id.as_str()), now, now, i64::from(!session.success), session.tokens.input, session.tokens.output, session.tokens.cache_read, session.tokens.cache_creation, session.tokens.reasoning, session.cost, (!session.provider.is_empty()).then_some(session.provider.as_str()), (!session.model.is_empty()).then_some(session.model.as_str()), (!session.connection_id.is_empty()).then_some(session.connection_id.as_str())],
    ).db()?;
    Ok(())
}

fn timestamp_now_from(ago: Duration) -> Result<String> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| crate::Error::Internal(error.to_string()))?;
    let now = elapsed.as_secs().saturating_sub(ago.as_secs());
    let days = now / 86_400;
    let (year, month, day) = civil_from_days(i64::try_from(days).unwrap_or(i64::MAX));
    let rem = now % 86_400;
    Ok(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn explicit_session_id_hashes_and_scopes_rows() {
        let (_file, repo) = fixtures::repo().expect("repo");
        let session = AgentSessionUpsert {
            client_key: "key-a".into(),
            client_session_id: "session".into(),
            provider: "openai".into(),
            model: "gpt-4o".into(),
            success: true,
            tokens: AgentSessionTokens {
                input: 10,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(agent_session_row_id("key-a", "session").len(), 35);
        repo.upsert_agent_session(&session).expect("upsert");
        let (rows, total) = repo
            .list_agent_sessions(&AgentSessionFilter::default())
            .expect("list");
        assert_eq!(total, 1);
        assert_eq!(rows[0].tokens_input, 10);
        assert_eq!(rows[0].client_session_id.as_deref(), Some("session"));
    }
}
