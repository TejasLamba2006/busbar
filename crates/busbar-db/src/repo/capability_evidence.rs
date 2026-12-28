//! Busbar's `modelCapabilityEvidence` table: one row per `(provider, model, connectionId,
//! capability)`, the latest probe outcome. Busbar reads the same rows.

use busbar_core::Result;
use rusqlite::params;
use serde::Serialize;
use serde_json::Value;

use crate::SqlExt;
use crate::repo::Repo;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityEvidence {
    pub provider: String,
    pub model: String,
    pub connection_id: String,
    pub capability: String,
    pub outcome: String,
    pub checked_at: String,
    pub latency_ms: Option<i64>,
    pub status: Option<i64>,
    pub evidence: Value,
    pub probe_version: i64,
}

impl Repo {
    pub fn upsert_capability_evidence(&self, rows: &[CapabilityEvidence]) -> Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            for row in rows {
                tx.execute(
                    "INSERT INTO modelCapabilityEvidence(provider, model, connectionId, capability, outcome, checkedAt, latencyMs, status, evidence, probeVersion) \
                     VALUES(?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                     ON CONFLICT(provider, model, connectionId, capability) DO UPDATE SET \
                     outcome = excluded.outcome, checkedAt = excluded.checkedAt, latencyMs = excluded.latencyMs, \
                     status = excluded.status, evidence = excluded.evidence, probeVersion = excluded.probeVersion",
                    params![
                        row.provider,
                        row.model,
                        row.connection_id,
                        row.capability,
                        row.outcome,
                        row.checked_at,
                        row.latency_ms,
                        row.status,
                        row.evidence.to_string(),
                        row.probe_version,
                    ],
                )
                .db()?;
            }
            tx.commit().db()
        })
    }

    pub fn capability_evidence(
        &self,
        provider: &str,
        connection_id: &str,
    ) -> Result<Vec<CapabilityEvidence>> {
        self.db().with(|c| {
            let mut stmt = c
                .prepare(
                    "SELECT provider, model, connectionId, capability, outcome, checkedAt, latencyMs, status, evidence, probeVersion \
                     FROM modelCapabilityEvidence WHERE provider = ? AND connectionId = ? ORDER BY model, capability",
                )
                .db()?;
            stmt.query_map(params![provider, connection_id], |r| {
                let evidence: String = r.get(8)?;
                Ok(CapabilityEvidence {
                    provider: r.get(0)?,
                    model: r.get(1)?,
                    connection_id: r.get(2)?,
                    capability: r.get(3)?,
                    outcome: r.get(4)?,
                    checked_at: r.get(5)?,
                    latency_ms: r.get(6)?,
                    status: r.get(7)?,
                    evidence: serde_json::from_str(&evidence).unwrap_or(Value::Null),
                    probe_version: r.get(9)?,
                })
            })
            .db()?
            .map(|row| row.db())
            .collect()
        })
    }
}
