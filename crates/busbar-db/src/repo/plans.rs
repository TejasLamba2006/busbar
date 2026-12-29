use super::{Obj, Repo, now_utc};
use crate::{Result, SqlExt};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Reusable API-key policy plan.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub id: String,
    #[serde(default = "default_tenant")]
    pub tenant_id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub limit_micros: i64,
    #[serde(default)]
    pub limit_tokens: i64,
    #[serde(default)]
    pub rpm_limit: i64,
    #[serde(default)]
    pub tpm_limit: i64,
    #[serde(default)]
    pub rph_limit: i64,
    #[serde(default)]
    pub rpd_limit: i64,
    #[serde(default)]
    pub concurrency_limit: i64,
    #[serde(default = "default_period")]
    pub period: String,
    #[serde(default = "default_alert")]
    pub alert_pct: i64,
    #[serde(default = "default_cutoff")]
    pub hard_cutoff: i64,
    #[serde(default)]
    pub allowed_models: Vec<String>,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: Obj,
}
fn default_tenant() -> String {
    "default".into()
}
fn default_period() -> String {
    "monthly".into()
}
fn default_alert() -> i64 {
    80
}
fn default_cutoff() -> i64 {
    1
}

/// Return whether a plan period is one of the supported budget windows.
pub fn is_valid_plan_period(period: &str) -> bool {
    matches!(period, "daily" | "weekly" | "monthly" | "total")
}

impl Plan {
    fn default_for_key() -> Self {
        Self {
            id: String::new(),
            tenant_id: default_tenant(),
            name: String::new(),
            description: String::new(),
            limit_micros: 0,
            limit_tokens: 0,
            rpm_limit: 0,
            tpm_limit: 0,
            rph_limit: 0,
            rpd_limit: 0,
            concurrency_limit: 0,
            period: default_period(),
            alert_pct: default_alert(),
            hard_cutoff: 0,
            allowed_models: Vec::new(),
            created_at: String::new(),
            updated_at: String::new(),
            extra: Obj::new(),
        }
    }
}

impl Repo {
    /// Create plan row.
    pub fn create_plan(&self, p: &Plan) -> Result<()> {
        let now = now_utc();
        let models = p.allowed_models.join(",");
        self.db().with(|c|{c.execute("INSERT INTO plans(id,tenant_id,name,description,limit_micros,limit_tokens,rpm_limit,tpm_limit,rph_limit,rpd_limit,concurrency_limit,period,alert_pct,hard_cutoff,allowed_models,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![p.id,p.tenant_id,p.name,p.description,p.limit_micros,p.limit_tokens,p.rpm_limit,p.tpm_limit,p.rph_limit,p.rpd_limit,p.concurrency_limit,p.period,p.alert_pct,p.hard_cutoff,models,now,now]).db()?;Ok(())})
    }
    /// Read plan by ID.
    pub fn get_plan(&self, id: &str) -> Result<Option<Plan>> {
        self.db().with(|c|c.query_row("SELECT id,tenant_id,name,description,limit_micros,limit_tokens,rpm_limit,tpm_limit,rph_limit,rpd_limit,concurrency_limit,period,alert_pct,hard_cutoff,allowed_models,created_at,updated_at FROM plans WHERE id=?",[id],read_plan).optional().db())
    }
    /// List tenant plans newest first.
    pub fn list_plans(&self, tenant: &str) -> Result<Vec<Plan>> {
        self.db().with(|c|{let mut s=c.prepare("SELECT id,tenant_id,name,description,limit_micros,limit_tokens,rpm_limit,tpm_limit,rph_limit,rpd_limit,concurrency_limit,period,alert_pct,hard_cutoff,allowed_models,created_at,updated_at FROM plans WHERE tenant_id=? ORDER BY created_at DESC").db()?;let rows=s.query_map([tenant],read_plan).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})
    }
    /// Assign plan to key, empty ID clears.
    pub fn set_api_key_plan(&self, key_id: &str, plan_id: &str) -> Result<()> {
        self.db().with(|c| {
            c.execute(
                "UPDATE apiKeys SET planId=? WHERE id=?",
                params![plan_id, key_id],
            )
            .db()?;
            Ok(())
        })
    }
    /// Delete plan by ID.
    pub fn delete_plan(&self, id: &str) -> Result<()> {
        self.db().with(|c| {
            c.execute("DELETE FROM plans WHERE id=?", [id]).db()?;
            Ok(())
        })
    }
    /// Count API keys assigned to plan.
    pub fn count_plan_keys(&self, id: &str) -> Result<i64> {
        self.db().with(|c| {
            c.query_row("SELECT COUNT(*) FROM apiKeys WHERE planId=?", [id], |r| {
                r.get(0)
            })
            .db()
        })
    }

    /// Update a plan; missing IDs are not successful no-ops.
    pub fn update_plan(&self, p: &Plan) -> Result<()> {
        let changed=self.db().with(|c|c.execute("UPDATE plans SET tenant_id=?,name=?,description=?,limit_micros=?,limit_tokens=?,rpm_limit=?,tpm_limit=?,rph_limit=?,rpd_limit=?,concurrency_limit=?,period=?,alert_pct=?,hard_cutoff=?,allowed_models=?,updated_at=? WHERE id=?",params![p.tenant_id,p.name,p.description,p.limit_micros,p.limit_tokens,p.rpm_limit,p.tpm_limit,p.rph_limit,p.rpd_limit,p.concurrency_limit,p.period,p.alert_pct,p.hard_cutoff,p.allowed_models.join(","),now_utc(),p.id]).db())?;
        if changed == 0 {
            return Err(crate::Error::NotFound("plan not found".into()));
        }
        Ok(())
    }

    /// Return an entry for each key ID in one query.
    pub fn get_plans_for_keys(
        &self,
        ids: &[String],
    ) -> Result<std::collections::HashMap<String, Plan>> {
        let mut out = ids
            .iter()
            .map(|id| (id.clone(), Plan::default_for_key()))
            .collect::<std::collections::HashMap<_, _>>();
        if ids.is_empty() {
            return Ok(out);
        }
        let placeholders = std::iter::repeat_n("?", ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT k.id,p.id,p.tenant_id,p.name,p.description,p.limit_micros,p.limit_tokens,p.rpm_limit,p.tpm_limit,p.rph_limit,p.rpd_limit,p.concurrency_limit,p.period,p.alert_pct,p.hard_cutoff,p.allowed_models,p.created_at,p.updated_at FROM apiKeys k LEFT JOIN plans p ON p.id=k.planId WHERE k.id IN ({placeholders})"
        );
        self.db().with(|c| {
            let mut stmt = c.prepare_cached(&sql).db()?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(ids.iter()), |r| {
                    let key_id: String = r.get(0)?;
                    let plan = if let Some(id) = r.get::<_, Option<String>>(1)? {
                        Plan {
                            id,
                            tenant_id: r.get(2)?,
                            name: r.get(3)?,
                            description: r.get(4)?,
                            limit_micros: r.get(5)?,
                            limit_tokens: r.get(6)?,
                            rpm_limit: r.get(7)?,
                            tpm_limit: r.get(8)?,
                            rph_limit: r.get(9)?,
                            rpd_limit: r.get(10)?,
                            concurrency_limit: r.get(11)?,
                            period: r.get(12)?,
                            alert_pct: r.get(13)?,
                            hard_cutoff: r.get(14)?,
                            allowed_models: r
                                .get::<_, String>(15)?
                                .split(',')
                                .map(str::trim)
                                .filter(|model| !model.is_empty())
                                .map(str::to_owned)
                                .collect(),
                            created_at: r.get(16)?,
                            updated_at: r.get(17)?,
                            extra: Obj::new(),
                        }
                    } else {
                        Plan::default_for_key()
                    };
                    Ok((key_id, plan))
                })
                .db()?;
            for row in rows {
                let (id, plan) = row.db()?;
                out.insert(id, plan);
            }
            Ok(())
        })?;
        Ok(out)
    }

    /// Check whether plans table exists on SQLite.
    pub fn has_plans_table(&self) -> Result<bool> {
        self.db().with(|c| {
            c.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='plans')",
                [],
                |r| r.get(0),
            )
            .db()
        })
    }
}
fn read_plan(r: &rusqlite::Row<'_>) -> rusqlite::Result<Plan> {
    let raw: String = r.get(14)?;
    Ok(Plan {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        description: r.get(3)?,
        limit_micros: r.get(4)?,
        limit_tokens: r.get(5)?,
        rpm_limit: r.get(6)?,
        tpm_limit: r.get(7)?,
        rph_limit: r.get(8)?,
        rpd_limit: r.get(9)?,
        concurrency_limit: r.get(10)?,
        period: r.get(11)?,
        alert_pct: r.get(12)?,
        hard_cutoff: r.get(13)?,
        allowed_models: raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        created_at: r.get(15)?,
        updated_at: r.get(16)?,
        extra: Obj::new(),
    })
}
