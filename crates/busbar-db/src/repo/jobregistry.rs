use super::{Repo, now_utc};
use crate::{Result, SqlExt};
use rusqlite::OptionalExtension;

#[derive(Clone, Debug, Default)]
pub struct JobRow {
    pub id: String,
    pub job_type: String,
    pub cron: Option<String>,
    pub interval_ms: Option<i64>,
    pub enabled: bool,
    pub env_flag: Option<String>,
    pub config: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Default)]
pub struct JobRunRow {
    pub id: i64,
    pub job_id: String,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: String,
    pub error_message: Option<String>,
    pub records_affected: i64,
    pub duration_ms: Option<i64>,
}

impl Repo {
    pub fn upsert_job(&self, job: &JobRow) -> Result<()> {
        let now = now_utc();
        let config = if job.config.is_empty() {
            "{}"
        } else {
            &job.config
        };
        let created = if job.created_at.is_empty() {
            &now
        } else {
            &job.created_at
        };
        let updated = if job.updated_at.is_empty() {
            created
        } else {
            &job.updated_at
        };
        self.db().with(|conn| {
            conn.execute("INSERT INTO jobs(id,type,cron,interval_ms,enabled,env_flag,config,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET type=excluded.type,cron=excluded.cron,interval_ms=excluded.interval_ms,env_flag=excluded.env_flag,config=excluded.config,updated_at=excluded.updated_at",rusqlite::params![job.id,job.job_type,job.cron,job.interval_ms,job.enabled,job.env_flag,config,created,updated]).db()?;
            Ok(())
        })
    }

    pub fn update_job_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        self.db().with(|conn| {
            conn.execute(
                "UPDATE jobs SET enabled=?,updated_at=? WHERE id=?",
                rusqlite::params![enabled, now_utc(), id],
            )
            .db()?;
            Ok(())
        })
    }

    pub fn get_job(&self, id: &str) -> Result<Option<JobRow>> {
        self.db().with(|conn| conn.query_row("SELECT id,type,cron,interval_ms,enabled,env_flag,config,created_at,updated_at FROM jobs WHERE id=?",[id],scan_job).optional().db())
    }

    pub fn list_jobs(&self) -> Result<Vec<JobRow>> {
        self.db().with(|conn| { let mut stmt=conn.prepare("SELECT id,type,cron,interval_ms,enabled,env_flag,config,created_at,updated_at FROM jobs ORDER BY id").db()?; stmt.query_map([],scan_job).db()?.collect::<rusqlite::Result<Vec<_>>>().db() })
    }

    pub fn record_job_run(&self, run: &JobRunRow) -> Result<()> {
        self.db().with(|conn| { conn.execute("INSERT INTO job_runs(job_id,started_at,finished_at,status,error_message,records_affected,duration_ms,created_at) VALUES(?,?,?,?,?,?,?,?)",rusqlite::params![run.job_id,run.started_at,run.finished_at,run.status,run.error_message,run.records_affected,run.duration_ms,run.started_at]).db()?; Ok(()) })
    }

    pub fn latest_job_run(&self, job_id: &str) -> Result<Option<JobRunRow>> {
        self.db().with(|conn| conn.query_row("SELECT id,job_id,started_at,finished_at,status,error_message,records_affected,duration_ms FROM job_runs WHERE job_id=? ORDER BY started_at DESC,id DESC LIMIT 1",[job_id],scan_run).optional().db())
    }

    pub fn prune_job_runs(&self, job_id: &str, max_runs: usize, older_than: &str) -> Result<()> {
        self.db().with(|conn| { conn.execute("DELETE FROM job_runs WHERE job_id=? AND id NOT IN (SELECT id FROM job_runs WHERE job_id=? ORDER BY started_at DESC LIMIT ?) AND started_at<?",rusqlite::params![job_id,job_id,i64::try_from(max_runs).unwrap_or(i64::MAX),older_than]).db()?; Ok(()) })
    }
}

fn scan_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRow> {
    Ok(JobRow {
        id: row.get(0)?,
        job_type: row.get(1)?,
        cron: row.get(2)?,
        interval_ms: row.get(3)?,
        enabled: row.get(4)?,
        env_flag: row.get(5)?,
        config: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

fn scan_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRunRow> {
    Ok(JobRunRow {
        id: row.get(0)?,
        job_id: row.get(1)?,
        started_at: row.get(2)?,
        finished_at: row.get(3)?,
        status: row.get(4)?,
        error_message: row.get(5)?,
        records_affected: row.get(6)?,
        duration_ms: row.get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{repo::fixtures, schema};

    #[test]
    fn upsert_keeps_operator_enabled_state() {
        let (_file, repo) = fixtures::repo().expect("repo");
        schema::ensure_job_registry_tables(repo.db()).expect("tables");
        let row = JobRow {
            id: "job".into(),
            job_type: "cron".into(),
            enabled: true,
            config: "{}".into(),
            created_at: "2025-01-01T00:00:00Z".into(),
            updated_at: "2025-01-01T00:00:00Z".into(),
            ..Default::default()
        };
        repo.upsert_job(&row).expect("upsert");
        repo.update_job_enabled("job", false).expect("disable");
        repo.upsert_job(&JobRow {
            job_type: "interval".into(),
            ..row
        })
        .expect("refresh");
        assert!(!repo.get_job("job").expect("get").expect("row").enabled);
    }
}
