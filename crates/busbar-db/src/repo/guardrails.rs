use super::{Obj, Repo, now_utc};
use crate::{Result, SqlExt};
use chrono::{Duration, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Policy row that applies to a guardrail scope.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct GuardrailPolicy {
    pub id: String,
    pub tenant_id: String,
    pub scope: String,
    pub scope_id: String,
    pub name: String,
    pub enabled: i64,
    pub config: Value,
    pub created_at: String,
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Obj,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardrailLog {
    pub id: String,
    pub tenant_id: String,
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub api_key_id: String,
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub chain_id: String,
    pub detector: String,
    pub direction: String,
    pub action: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub findings: String,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardrailStats {
    pub days: i64,
    pub totals: std::collections::BTreeMap<String, i64>,
}

/// The dashboard sends the rules as text that already is JSON; encoding it again hides them from the resolver.
fn config_text(config: &Value) -> Result<String> {
    match config {
        Value::String(raw) => Ok(raw.clone()),
        config => Ok(serde_json::to_string(config)?),
    }
}

impl Repo {
    /// List enabled policies for exact scope tuple in ID order.
    pub fn list_guardrail_policies(
        &self,
        scope: &str,
        scope_id: &str,
    ) -> Result<Vec<GuardrailPolicy>> {
        self.db().with(|c|{let mut s=c.prepare("SELECT id,tenant_id,scope,scope_id,name,enabled,config,created_at,updated_at FROM guardrail_policies WHERE tenant_id='default' AND scope=? AND scope_id=? AND enabled=1 ORDER BY id").db()?;let rows=s.query_map(params![scope,scope_id],read_policy).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})
    }
    /// Get policy row by ID.
    pub fn get_guardrail_policy(&self, id: &str) -> Result<Option<GuardrailPolicy>> {
        self.db().with(|c|c.query_row("SELECT id,tenant_id,scope,scope_id,name,enabled,config,created_at,updated_at FROM guardrail_policies WHERE id=?",[id],read_policy).optional().db())
    }
    /// Insert guardrail policy and timestamps.
    pub fn create_guardrail_policy(&self, p: &GuardrailPolicy) -> Result<()> {
        let now = now_utc();
        let config = config_text(&p.config)?;
        let written = self.db().with(|c|{c.execute("INSERT INTO guardrail_policies(id,tenant_id,scope,scope_id,name,enabled,config,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?)",params![p.id,if p.tenant_id.is_empty(){"default"}else{&p.tenant_id},p.scope,p.scope_id,p.name,p.enabled,config,now,now]).db()?;Ok(())});
        self.bump_guardrail_epoch();
        written
    }
    /// Update policy mutable columns.
    pub fn update_guardrail_policy(&self, p: &GuardrailPolicy) -> Result<()> {
        let config = config_text(&p.config)?;
        let written = self.db().with(|c|{c.execute("UPDATE guardrail_policies SET scope=?,scope_id=?,name=?,enabled=?,config=?,updated_at=? WHERE id=?",params![p.scope,p.scope_id,p.name,p.enabled,config,now_utc(),p.id]).db()?;Ok(())});
        self.bump_guardrail_epoch();
        written
    }
    /// Delete policy by ID.
    pub fn delete_guardrail_policy(&self, id: &str) -> Result<()> {
        let deleted = self.db().with(|c| {
            c.execute("DELETE FROM guardrail_policies WHERE id=?", [id])
                .db()?;
            Ok(())
        });
        self.bump_guardrail_epoch();
        deleted
    }

    /// List enabled policies under a scope, including subject-specific rows.
    pub fn list_guardrail_policies_for_scope(&self, scope: &str) -> Result<Vec<GuardrailPolicy>> {
        self.db().with(|conn|{let mut stmt=conn.prepare("SELECT id,tenant_id,scope,scope_id,name,enabled,config,created_at,updated_at FROM guardrail_policies WHERE tenant_id='default' AND scope=? AND enabled=1 ORDER BY scope_id,id").db()?;let rows=stmt.query_map([scope],read_policy).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})
    }

    /// Insert a guardrail decision record.
    pub fn insert_guardrail_log(&self, log: &GuardrailLog) -> Result<()> {
        let id = if log.id.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            log.id.clone()
        };
        let findings = if log.findings.is_empty() {
            "[]"
        } else {
            &log.findings
        };
        let now = now_utc();
        self.db().with(|conn|{conn.execute("INSERT INTO guardrail_logs(id,tenant_id,request_id,api_key_id,provider,model,chain_id,detector,direction,action,severity,reason,findings,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![id,"default",log.request_id,log.api_key_id,log.provider,log.model,log.chain_id,log.detector,log.direction,log.action,log.severity,log.reason,findings,now]).db()?;Ok(())})
    }

    /// List newest decisions, using Go's default limit for invalid bounds.
    pub fn list_guardrail_logs(&self, limit: i64) -> Result<Vec<GuardrailLog>> {
        let limit = if !(1..=500).contains(&limit) {
            100
        } else {
            limit
        };
        self.db().with(|conn|{let mut stmt=conn.prepare("SELECT id,tenant_id,request_id,api_key_id,provider,model,chain_id,detector,direction,action,severity,reason,findings,created_at FROM guardrail_logs WHERE tenant_id='default' ORDER BY created_at DESC,id DESC LIMIT ?").db()?;let rows=stmt.query_map([limit],|r|Ok(GuardrailLog{id:r.get(0)?,tenant_id:r.get(1)?,request_id:r.get(2)?,api_key_id:r.get(3)?,provider:r.get(4)?,model:r.get(5)?,chain_id:r.get(6)?,detector:r.get(7)?,direction:r.get(8)?,action:r.get(9)?,severity:r.get(10)?,reason:r.get(11)?,findings:r.get(12)?,created_at:r.get(13)?})).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})
    }

    /// Aggregate decision counts by detector over UTC calendar days.
    pub fn get_guardrail_stats(&self, days: i64) -> Result<GuardrailStats> {
        let days = days.clamp(1, 90);
        let now = Utc::now();
        let cutoff = now
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| crate::Error::Internal("invalid UTC midnight".into()))?
            .and_utc()
            - Duration::days(days - 1);
        self.db().with(|conn|{let mut stmt=conn.prepare("SELECT detector,COUNT(*) FROM guardrail_logs WHERE tenant_id='default' AND created_at>=? GROUP BY detector ORDER BY detector").db()?;let rows=stmt.query_map([cutoff.to_rfc3339()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).db()?;let mut totals=std::collections::BTreeMap::new();for row in rows{let (detector,total)=row.db()?;totals.insert(detector,total);}Ok(GuardrailStats{days,totals})})
    }
}
fn read_policy(r: &rusqlite::Row<'_>) -> rusqlite::Result<GuardrailPolicy> {
    let raw: String = r.get(6)?;
    Ok(GuardrailPolicy {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        scope: r.get(2)?,
        scope_id: r.get(3)?,
        name: r.get(4)?,
        enabled: r.get(5)?,
        config: serde_json::from_str(&raw).unwrap_or(Value::String(raw)),
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
        extra: Obj::new(),
    })
}
