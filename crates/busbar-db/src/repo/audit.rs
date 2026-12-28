use super::Repo;
use crate::{Result, SqlExt};
use chrono::{DateTime, TimeZone, Utc};
use busbar_policy::audit::Entry;
use rusqlite::params;
use serde_json::Value;

pub const AUDIT_TENANT: &str = "default";
const COLUMNS: &str = "id,tenant_id,actor,actor_type,action,target,resource_type,outcome,severity,client_ip,user_agent,http_method,http_route,status_code,request_id,trace_id,span_id,detail,chain_id,chain_seq,prev_hash,hash,created_at";

#[derive(Clone, Debug, Default)]
pub struct AuditFilter {
    pub action: String,
    pub actor: String,
    pub outcome: String,
    pub resource_type: String,
    pub target: String,
    pub query: String,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub before_time: Option<DateTime<Utc>>,
    pub before_id: String,
    pub limit: usize,
}

#[derive(Clone)]
pub struct AuditRepo<'a> {
    repo: &'a Repo,
}

impl Repo {
    pub fn audit(&self) -> AuditRepo<'_> {
        AuditRepo { repo: self }
    }

    pub fn get_audit_retention_days(&self) -> Result<i64> {
        let settings = crate::settings::get_settings_raw(self.db())?;
        Ok(settings
            .get("audit_retention_days")
            .and_then(|value| {
                value.as_i64().or_else(|| {
                    value
                        .as_f64()
                        .filter(|number| number.is_finite() && *number >= 0.0)
                        .map(|number| number as i64)
                })
            })
            .filter(|days| *days >= 0)
            .unwrap_or(0))
    }

    pub fn audit_chain_key(&self) -> Result<Option<Vec<u8>>> {
        let raw = crate::settings::get_settings_raw(self.db())?;
        let Some(encoded) = raw.get("audit_chain_key").and_then(Value::as_str) else {
            return Ok(None);
        };
        use base64::Engine;
        let Ok(key) = base64::engine::general_purpose::STANDARD.decode(encoded) else {
            return Ok(None);
        };
        Ok((key.len() == 32).then_some(key))
    }

    pub fn set_audit_chain_key(&self, key: &[u8]) -> Result<()> {
        use base64::Engine;
        let mut updates = serde_json::Map::new();
        updates.insert(
            "audit_chain_key".into(),
            Value::String(base64::engine::general_purpose::STANDARD.encode(key)),
        );
        crate::settings::update_settings_raw(self.db(), &updates)
    }
}

impl AuditRepo<'_> {
    pub fn batch_insert(&self, entries: &[Entry]) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        self.repo.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            {
                let mut stmt = tx.prepare("INSERT INTO audit_log(id,tenant_id,actor,actor_type,action,target,resource_type,outcome,severity,client_ip,user_agent,http_method,http_route,status_code,request_id,trace_id,span_id,detail,chain_id,chain_seq,prev_hash,hash,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)").db()?;
                for e in entries {
                    let detail = busbar_policy::audit::detail_text(&e.event.detail);
                    let created = DateTime::parse_from_rfc3339(&e.created_at).map(|t| t.timestamp_micros()).unwrap_or_default();
                    stmt.execute(params![e.id,e.tenant_id,e.event.actor,e.event.actor_type,e.event.action,e.event.target,e.event.resource_type,e.event.outcome,e.severity,e.event.client_ip,e.event.user_agent,e.event.http_method,e.event.http_route,i64::from(e.event.status_code),e.event.request_id,e.event.trace_id,e.event.span_id,detail,e.chain_id,e.chain_seq,e.prev_hash,e.hash,created]).db()?;
                }
            }
            tx.commit().db()
        })
    }

    pub fn list(&self, filter: &AuditFilter) -> Result<Vec<Entry>> {
        self.repo.db().with(|conn| {
            let mut clauses = vec!["tenant_id=?".to_owned()];
            let mut values = vec![Value::String(AUDIT_TENANT.into())];
            if !filter.action.is_empty() {
                if let Some(prefix) = filter.action.strip_suffix(".*") {
                    clauses.push("action LIKE ? ESCAPE '\\'".into());
                    values.push(Value::String(format!("{}.%", escape_like(prefix))));
                } else { clauses.push("action=?".into()); values.push(Value::String(filter.action.clone())); }
            }
            for (column, value) in [("actor", &filter.actor), ("outcome", &filter.outcome), ("resource_type", &filter.resource_type), ("target", &filter.target)] {
                if !value.is_empty() { clauses.push(format!("{column}=?")); values.push(Value::String(value.clone())); }
            }
            if !filter.query.is_empty() {
                clauses.push("(action LIKE ? ESCAPE '\\' OR target LIKE ? ESCAPE '\\' OR actor LIKE ? ESCAPE '\\' OR http_route LIKE ? ESCAPE '\\' OR client_ip LIKE ? ESCAPE '\\')".into());
                let pattern = format!("%{}%", escape_like(&filter.query));
                values.extend((0..5).map(|_| Value::String(pattern.clone())));
            }
            for (column, date, op) in [("created_at", filter.since, ">="), ("created_at", filter.until, "<")] {
                if let Some(date) = date { clauses.push(format!("{column}{op}?")); values.push(Value::from(date.timestamp_micros())); }
            }
            if let Some(date) = filter.before_time {
                clauses.push("(created_at<? OR (created_at=? AND id<?))".into());
                values.extend([Value::from(date.timestamp_micros()), Value::from(date.timestamp_micros()), Value::String(filter.before_id.clone())]);
            }
            let limit = if filter.limit == 0 || filter.limit > 1000 { 200 } else { filter.limit };
            let query = format!("SELECT {COLUMNS} FROM audit_log WHERE {} ORDER BY created_at DESC,id DESC LIMIT {limit}", clauses.join(" AND "));
            let values = values.into_iter().map(|value| match value {
                Value::String(text) => rusqlite::types::Value::Text(text),
                Value::Number(number) => rusqlite::types::Value::Integer(number.as_i64().unwrap_or_default()),
                _ => rusqlite::types::Value::Null,
            }).collect::<Vec<_>>();
            let mut stmt = conn.prepare(&query).db()?;
            let rows = stmt.query_map(rusqlite::params_from_iter(values), read_entry).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn chain(&self, id: &str, after_seq: i64, limit: usize) -> Result<Vec<Entry>> {
        self.query(
            "chain_id=? AND chain_seq>?",
            params![id, after_seq],
            if limit == 0 { 1000 } else { limit },
        )
    }

    pub fn chain_ids(&self) -> Result<Vec<String>> {
        self.repo.db().with(|conn| {
            let mut stmt = conn
                .prepare("SELECT DISTINCT chain_id FROM audit_log WHERE chain_id<>''")
                .db()?;
            let rows = stmt.query_map([], |row| row.get(0)).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn delete_older_than(&self, cutoff: DateTime<Utc>) -> Result<i64> {
        self.repo.db().with(|conn| {
            let mut removed=0;
            loop {
                let count=conn.execute("DELETE FROM audit_log WHERE id IN (SELECT id FROM audit_log WHERE created_at<? LIMIT ?)", params![cutoff.timestamp_micros(), crate::usage::RETENTION_CHUNK_SIZE as i64]).db()?;
                removed+=count as i64;
                if count < crate::usage::RETENTION_CHUNK_SIZE { return Ok(removed) }
            }
        })
    }

    fn query(
        &self,
        predicate: &str,
        args: impl rusqlite::Params,
        limit: usize,
    ) -> Result<Vec<Entry>> {
        self.repo.db().with(|conn| {
            let query = format!(
                "SELECT {COLUMNS} FROM audit_log WHERE {predicate} ORDER BY chain_seq LIMIT {limit}"
            );
            let mut stmt = conn.prepare(&query).db()?;
            let rows = stmt.query_map(args, read_entry).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }
}

/// Adapter that lets the audit recorder, retention sweeper and chain verifier
/// run over the repo's `audit_log` table.
#[derive(Clone)]
pub struct AuditStore(pub std::sync::Arc<Repo>);

impl busbar_policy::audit::EntryStore for AuditStore {
    fn batch_insert(&self, entries: &[Entry]) -> std::result::Result<(), String> {
        self.0
            .audit()
            .batch_insert(entries)
            .map_err(|e| e.to_string())
    }
}

impl busbar_policy::audit::RetentionStore for AuditStore {
    fn delete_older_than(&self, cutoff: DateTime<Utc>) -> std::result::Result<i64, String> {
        self.0
            .audit()
            .delete_older_than(cutoff)
            .map_err(|e| e.to_string())
    }
}

impl busbar_policy::audit::ChainReader for AuditStore {
    fn chain_ids(&self) -> std::result::Result<Vec<String>, String> {
        self.0.audit().chain_ids().map_err(|e| e.to_string())
    }
    fn chain(
        &self,
        id: &str,
        after_seq: i64,
        limit: usize,
    ) -> std::result::Result<Vec<Entry>, String> {
        self.0
            .audit()
            .chain(id, after_seq, limit)
            .map_err(|e| e.to_string())
    }
}

fn read_entry(row: &rusqlite::Row<'_>) -> rusqlite::Result<Entry> {
    let detail: String = row.get(17)?;
    let value = serde_json::from_str::<Value>(&detail).unwrap_or(Value::Object(Default::default()));
    let micros: i64 = row.get(22)?;
    let created_at = Utc
        .timestamp_micros(micros)
        .single()
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
        .to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    Ok(Entry {
        id: row.get(0)?,
        tenant_id: row.get(1)?,
        event: busbar_policy::audit::Event {
            actor: row.get(2)?,
            actor_type: row.get(3)?,
            action: row.get(4)?,
            target: row.get(5)?,
            resource_type: row.get(6)?,
            outcome: row.get(7)?,
            client_ip: row.get(9)?,
            user_agent: row.get(10)?,
            http_method: row.get(11)?,
            http_route: row.get(12)?,
            status_code: row.get::<_, i64>(13)?.clamp(0, u16::MAX as i64) as u16,
            request_id: row.get(14)?,
            trace_id: row.get(15)?,
            span_id: row.get(16)?,
            detail: value,
        },
        severity: row.get(8)?,
        created_at,
        chain_id: row.get(18)?,
        chain_seq: row.get(19)?,
        prev_hash: row.get(20)?,
        hash: row.get(21)?,
    })
}

fn escape_like(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    fn entry(id: &str, action: &str, created_at: &str, seq: i64) -> Entry {
        Entry {
            id: id.into(),
            tenant_id: AUDIT_TENANT.into(),
            event: busbar_policy::audit::Event {
                action: action.into(),
                actor: "operator".into(),
                target: "resource_100%".into(),
                resource_type: "keys".into(),
                outcome: "success".into(),
                detail: serde_json::json!({"safe": true}),
                ..Default::default()
            },
            severity: "INFO".into(),
            created_at: created_at.into(),
            chain_id: "writer".into(),
            chain_seq: seq,
            prev_hash: String::new(),
            hash: format!("hash-{seq}"),
        }
    }

    #[test]
    fn audit_insert_filter_chain_and_retention_round_trip() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        crate::schema::ensure_policy_tables(repo.db()).expect("audit schema");
        let audit = repo.audit();
        let rows = [
            entry("a1", "keys.create", "2026-01-01T00:00:00.000000Z", 1),
            entry("a2", "keys.delete", "2026-01-02T00:00:00.000000Z", 2),
        ];
        audit.batch_insert(&rows).expect("batch insert");
        let inserted: i64 = repo
            .db()
            .with(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM audit_log WHERE tenant_id=?",
                    [AUDIT_TENANT],
                    |row| row.get(0),
                )
                .db()
            })
            .expect("count inserted");
        assert_eq!(inserted, 2);
        let all = audit.list(&AuditFilter::default()).expect("all audit rows");
        assert_eq!(all.len(), 2);
        let page = audit
            .list(&AuditFilter {
                action: "keys.*".into(),
                limit: 1,
                ..Default::default()
            })
            .expect("filtered page");
        assert_eq!(
            page.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
            ["a2"]
        );
        assert_eq!(
            audit
                .list(&AuditFilter {
                    query: "100%".into(),
                    ..Default::default()
                })
                .expect("literal search")
                .len(),
            2
        );
        assert_eq!(page[0].event.detail, serde_json::json!({"safe": true}));
        assert_eq!(
            audit
                .chain("writer", 1, 0)
                .expect("chain")
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["a2"]
        );
        assert_eq!(audit.chain_ids().expect("chain IDs"), ["writer"]);
        assert_eq!(
            audit
                .delete_older_than(
                    Utc.with_ymd_and_hms(2026, 1, 2, 0, 0, 0)
                        .single()
                        .expect("cutoff")
                )
                .expect("retention"),
            1
        );
        assert_eq!(
            audit
                .list(&AuditFilter::default())
                .expect("remaining")
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["a2"]
        );
    }

    #[test]
    fn audit_retention_settings_and_chain_key_round_trip() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        assert_eq!(
            repo.get_audit_retention_days().expect("default retention"),
            0
        );
        let mut updates = serde_json::Map::new();
        updates.insert("audit_retention_days".into(), Value::from(30));
        repo.update_settings_raw(&updates).expect("set retention");
        assert_eq!(repo.get_audit_retention_days().expect("read retention"), 30);
        repo.set_audit_chain_key(&[7; 32]).expect("set key");
        assert_eq!(repo.audit_chain_key().expect("read key"), Some(vec![7; 32]));
    }
}
