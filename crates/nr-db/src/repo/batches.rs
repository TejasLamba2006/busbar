use super::Repo;
use crate::{Error, Result, SqlExt};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static BATCH_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Batch {
    pub id: String,
    pub input_file_id: String,
    pub endpoint: String,
    pub completion_window: String,
    pub status: String,
    pub output_file_id: Option<String>,
    pub error_file_id: Option<String>,
    pub created_at: i64,
    pub completed_at: Option<i64>,
    pub cancelled_at: Option<i64>,
    pub metadata: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct BatchFilter {
    pub limit: usize,
    pub after: String,
    pub status: String,
}

fn batch_id() -> Result<String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| Error::Internal(error.to_string()))?
        .as_nanos();
    Ok(format!(
        "batch_{nanos}_{}",
        BATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed) + 1
    ))
}

impl Repo {
    pub fn create_batch(
        &self,
        input_file_id: &str,
        endpoint: &str,
        completion_window: &str,
        metadata: Option<&Value>,
    ) -> Result<Batch> {
        let batch = Batch {
            id: batch_id()?,
            input_file_id: input_file_id.into(),
            endpoint: endpoint.into(),
            completion_window: completion_window.into(),
            status: "validating".into(),
            created_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|error| Error::Internal(error.to_string()))?
                .as_secs() as i64,
            metadata: metadata.map(Value::to_string),
            ..Batch::default()
        };
        self.db().with(|conn| {
            conn.execute("INSERT INTO batches(id,input_file_id,endpoint,completion_window,status,created_at,metadata) VALUES(?,?,?,?,?,?,?)",rusqlite::params![batch.id,batch.input_file_id,batch.endpoint,batch.completion_window,batch.status,batch.created_at,batch.metadata]).db()?;
            Ok(())
        })?;
        Ok(batch)
    }

    pub fn get_batch(&self, id: &str) -> Result<Option<Batch>> {
        self.db().with(|conn| conn.query_row("SELECT id,input_file_id,endpoint,completion_window,status,output_file_id,error_file_id,created_at,completed_at,cancelled_at,metadata FROM batches WHERE id=?",[id],scan_batch).optional().db())
    }

    pub fn list_batches(&self, filter: &BatchFilter) -> Result<Vec<Batch>> {
        self.db().with(|conn| {
            let mut sql=String::from("SELECT id,input_file_id,endpoint,completion_window,status,output_file_id,error_file_id,created_at,completed_at,cancelled_at,metadata FROM batches");
            let mut conditions=Vec::new();
            if !filter.status.is_empty() { conditions.push("status=?"); }
            if !filter.after.is_empty() { conditions.push("id>? "); }
            if !conditions.is_empty() { sql.push_str(" WHERE "); sql.push_str(&conditions.join(" AND ")); }
            sql.push_str(" ORDER BY created_at DESC");
            if filter.limit > 0 { sql.push_str(" LIMIT ?"); }
            let mut args: Vec<Box<dyn rusqlite::ToSql>>=Vec::new();
            if !filter.status.is_empty() { args.push(Box::new(filter.status.clone())); }
            if !filter.after.is_empty() { args.push(Box::new(filter.after.clone())); }
            if filter.limit > 0 { args.push(Box::new(i64::try_from(filter.limit).unwrap_or(i64::MAX))); }
            let mut stmt=conn.prepare(&sql).db()?;
            let rows=stmt.query_map(rusqlite::params_from_iter(args.iter().map(|arg|arg.as_ref())),scan_batch).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    pub fn cancel_batch(&self, id: &str) -> Result<()> {
        self.db().with(|conn| {
            let now=SystemTime::now().duration_since(UNIX_EPOCH).map_err(|error|Error::Internal(error.to_string()))?.as_secs() as i64;
            let changed=conn.execute("UPDATE batches SET status='cancelling',cancelled_at=? WHERE id=? AND status IN ('validating','in_progress','finalizing')",rusqlite::params![now,id]).db()?;
            if changed==0 { return Err(Error::NotFound("batch not found or not cancellable".into())); }
            Ok(())
        })
    }
}

fn scan_batch(row: &rusqlite::Row<'_>) -> rusqlite::Result<Batch> {
    Ok(Batch {
        id: row.get(0)?,
        input_file_id: row.get(1)?,
        endpoint: row.get(2)?,
        completion_window: row.get(3)?,
        status: row.get(4)?,
        output_file_id: row.get(5)?,
        error_file_id: row.get(6)?,
        created_at: row.get(7)?,
        completed_at: row.get(8)?,
        cancelled_at: row.get(9)?,
        metadata: row.get(10)?,
    })
}
