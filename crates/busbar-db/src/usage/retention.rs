use super::*;
use crate::SqlExt;
use crate::repo::{KeyRows, Repo, has_owner_column};
use chrono::{SecondsFormat, Utc};
use busbar_core::{Error, Result};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PruneResult {
    pub by_age: usize,
    pub by_size: usize,
}
impl PruneResult {
    pub fn total(self) -> usize {
        self.by_age + self.by_size
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedgerPruneResult {
    pub rows: usize,
    pub carried_tokens: i64,
    pub cutoff: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseStats {
    pub database_size_bytes: i64,
    pub reclaimable_bytes: i64,
    pub request_details_count: i64,
    pub usage_history_count: i64,
    pub usage_history_oldest_timestamp: String,
    pub usage_history_newest_timestamp: String,
}

impl Repo {
    pub fn rollup_usage_history_before(&self, cutoff: &str) -> Result<usize> {
        self.db().with(|c| {
            let mut stmt=c.prepare("SELECT timestamp,COALESCE(provider,''),COALESCE(model,''),COALESCE(connectionId,''),COALESCE(apiKey,''),COALESCE(endpoint,''),COALESCE(promptTokens,0),COALESCE(completionTokens,0),COALESCE(cost,0),COALESCE(tokens,'{}') FROM usageHistory WHERE timestamp < ? ORDER BY timestamp ASC").db()?;
            let rows=stmt.query_map([cutoff], |r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?,r.get::<_,f64>(8)?,r.get::<_,String>(9)?))).db()?;
            let mut by_day:BTreeMap<String,Value>=BTreeMap::new();
            for row in rows { let (ts,p,m,conn,key,ep,pt,ct,cost,tokens)=row.db()?; let Some(day)=ts.get(..10) else {continue}; if c.query_row("SELECT 1 FROM usageDaily WHERE dateKey=?", [day], |_|Ok(())).optional().db()?.is_some(){continue;} let data=by_day.entry(day.to_owned()).or_insert_with(||json!({})); merge_daily(data,&p,&m,&ep,&conn,&key,pt,ct,extract_cached_tokens(&tokens),cost); }
            for (day,data) in &by_day { c.execute("INSERT INTO usageDaily(dateKey,data) VALUES(?,?) ON CONFLICT(dateKey) DO NOTHING", params![day,data.to_string()]).db()?; }
            Ok(by_day.len())
        })
    }

    /// Prune old request details and enforce newest-row ceiling.
    pub fn prune_request_details(
        &self,
        retention: Duration,
        max_rows: usize,
    ) -> Result<PruneResult> {
        self.prune_request_details_with_context(&std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)), retention, max_rows)
    }

    pub fn prune_request_details_with_context(
        &self,
        cancelled: &std::sync::Arc<std::sync::atomic::AtomicBool>,
        retention: Duration,
        max_rows: usize,
    ) -> Result<PruneResult> {
        if retention.is_zero() {
            return Err(Error::BadRequest("retention must be positive".into()));
        }
        let cutoff = (Utc::now()
            - chrono::Duration::from_std(retention)
                .map_err(|e| Error::BadRequest(e.to_string()))?)
        .to_rfc3339_opts(SecondsFormat::Millis, true);
        if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(Error::BadRequest("request details prune cancelled".into()));
        }
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            let age = tx.execute("DELETE FROM requestDetails WHERE timestamp < ?", [&cutoff]).db()?;
            if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(Error::BadRequest("request details prune cancelled".into()));
            }
            let extra: i64 = tx.query_row("SELECT MAX((SELECT COUNT(*) FROM requestDetails) - ?, 0)", [max_rows as i64], |r| r.get(0)).db()?;
            let size = if extra > 0 { tx.execute("DELETE FROM requestDetails WHERE id IN (SELECT id FROM requestDetails ORDER BY timestamp ASC LIMIT ?)", [extra]).db()? } else { 0 };
            tx.commit().db()?;
            Ok(PruneResult { by_age: age, by_size: size })
        })
    }

    /// Count history rows older than retention and return exact RFC3339 cutoff.
    pub fn count_expired_usage_history(&self, retention: Duration) -> Result<(i64, String)> {
        if retention.is_zero() {
            return Err(Error::BadRequest("retention must be positive".into()));
        }
        let cutoff = ledger_cutoff(retention);
        self.db().with(|c| {
            c.query_row(
                "SELECT COUNT(*) FROM usageHistory WHERE timestamp < ?",
                [&cutoff],
                |r| r.get(0),
            )
            .db()
            .map(|n| (n, cutoff))
        })
    }

    /// Prune history in chunks while carrying quota spend forward.
    pub fn prune_usage_history(&self, retention: Duration) -> Result<LedgerPruneResult> {
        if retention.is_zero() {
            return Err(Error::BadRequest("retention must be positive".into()));
        }
        let cutoff = ledger_cutoff(retention);
        self.rollup_usage_history_before(&cutoff)?;
        self.db().with(|c| {
            let mut keys=Vec::<(String,String,i64)>::new();
            {let mut s=c.prepare("SELECT id,COALESCE(key,''),COALESCE(quotaResetId,0) FROM apiKeys").db()?; let rows=s.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?))).db()?; for row in rows {let(id,key,mark)=row.db()?;if !id.is_empty()&&!key.is_empty(){keys.push((id,key,mark));}}}
            let mut watched=Vec::with_capacity(keys.len());
            for (id,key,mark) in keys { let rows=KeyRows::for_id(c,Some(id.clone()),&key)?; watched.push((id,rows,mark)); }
            let owner=if has_owner_column(c)? {"COALESCE(apiKeyId,'')"} else {"''"};
            let mut nodes=HashMap::<String,i64>::new(); if table_exists(c,"providerNodes")? {let mut s=c.prepare("SELECT id,COALESCE(quotaResetId,0) FROM providerNodes").db()?;for row in s.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?))).db()?{let(id,mark)=row.db()?;nodes.insert(id,mark);}}
            c.execute("DELETE FROM usageLedgerCarryover WHERE keyId NOT IN (SELECT id FROM apiKeys)",[]).db()?;
            let mut out=LedgerPruneResult{cutoff:cutoff.clone(),..Default::default()}; let mut cursor=0_i64;
            loop {
                let mut s=c.prepare(&format!("SELECT id,COALESCE(clientKey,''),COALESCE(apiKey,''),COALESCE(provider,''),CAST(COALESCE(promptTokens,0) AS INTEGER)+CAST(COALESCE(completionTokens,0) AS INTEGER),{owner} FROM usageHistory WHERE id>? AND timestamp<? ORDER BY id LIMIT ?")).db()?;
                let chunk=s.query_map(params![cursor,cutoff,RETENTION_CHUNK_SIZE as i64],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,i64>(4)?,r.get::<_,String>(5)?))).db()?.collect::<rusqlite::Result<Vec<_>>>().db()?;
                if chunk.is_empty(){break;} cursor=chunk.last().map(|r|r.0).unwrap_or(cursor);
                let tx=c.unchecked_transaction().db()?;
                let mut carries=HashMap::<String,i64>::new(); let mut pcarries=HashMap::<String,i64>::new();
                for (id,_,mark) in &mut watched { *mark=tx.query_row("SELECT COALESCE(quotaResetId,0) FROM apiKeys WHERE id=?", [&**id], |r|r.get(0)).optional().db()?.unwrap_or(*mark); }
                for (id,mark) in &mut nodes { *mark=tx.query_row("SELECT COALESCE(quotaResetId,0) FROM providerNodes WHERE id=?", [&**id], |r|r.get(0)).optional().db()?.unwrap_or(*mark); }
                let mut ids=Vec::with_capacity(chunk.len());
                for (id,client,api,provider,tokens,owner) in &chunk { ids.push(*id); for (key_id,rows,mark) in &watched { if id>mark && rows.owns(owner,client,api) { *carries.entry(key_id.clone()).or_default()+=tokens; } } if let Some(mark)=nodes.get(provider) && id>mark {*pcarries.entry(provider.clone()).or_default()+=tokens;} }
                let now=now_rfc3339();
                for (id,tokens) in &carries {tx.execute("INSERT INTO usageLedgerCarryover(keyId,tokens,updatedAt) VALUES(?,?,?) ON CONFLICT(keyId) DO UPDATE SET tokens=usageLedgerCarryover.tokens+excluded.tokens,updatedAt=excluded.updatedAt",params![id,tokens,now]).db()?;out.carried_tokens+=tokens;}
                for (id,tokens) in &pcarries {tx.execute("INSERT INTO providerLedgerCarryover(providerId,tokens,updatedAt) VALUES(?,?,?) ON CONFLICT(providerId) DO UPDATE SET tokens=providerLedgerCarryover.tokens+excluded.tokens,updatedAt=excluded.updatedAt",params![id,tokens,now]).db()?;out.carried_tokens+=tokens;}
                let id_json=serde_json::to_string(&ids)?; let deleted=tx.execute("DELETE FROM usageHistory WHERE id IN (SELECT CAST(value AS INTEGER) FROM json_each(?))",[id_json]).db()?; out.rows+=deleted; tx.commit().db()?;
            }
            c.execute("DELETE FROM agent_sessions WHERE last_seen_at<?",[&cutoff]).db()?;
            c.execute("DELETE FROM compressionAnalytics WHERE timestamp<?",[&cutoff]).db()?;
            Ok(out)
        })
    }

    /// Read SQLite page and table statistics.
    pub fn get_database_stats(&self) -> Result<DatabaseStats> {
        self.db().with(|c| {
            let pages:i64=c.query_row("PRAGMA page_count",[],|r|r.get(0)).db()?; let page_size:i64=c.query_row("PRAGMA page_size",[],|r|r.get(0)).db()?; let free:i64=c.query_row("PRAGMA freelist_count",[],|r|r.get(0)).db()?;
            let detail=c.query_row("SELECT COUNT(*) FROM requestDetails",[],|r|r.get(0)).db()?; let usage=c.query_row("SELECT COUNT(*) FROM usageHistory",[],|r|r.get(0)).db()?;
            let (old,new):(String,String)=c.query_row("SELECT COALESCE(MIN(timestamp),''),COALESCE(MAX(timestamp),'') FROM usageHistory",[],|r|Ok((r.get(0)?,r.get(1)?))).db()?;
            Ok(DatabaseStats{database_size_bytes:pages*page_size,reclaimable_bytes:free*page_size,request_details_count:detail,usage_history_count:usage,usage_history_oldest_timestamp:old,usage_history_newest_timestamp:new})
        })
    }

    /// Drops the expired thought signatures Busbar 1.x kept in `kv`, up to 10,000 rows of many
    /// kilobytes. Only 1.x wrote and removed them; this version has a table of its own.
    pub fn prune_node_thought_signatures(&self) -> Result<usize> {
        const BATCH: usize = 500;
        let now = Utc::now().timestamp_millis();
        let mut pruned = 0;
        loop {
            let gone = self.db().with(|conn| {
                conn.execute(
                    "DELETE FROM kv WHERE rowid IN (SELECT rowid FROM kv WHERE scope='gemini_thought_signatures' \
                     AND CASE WHEN json_valid(value) THEN json_extract(value,'$.expiresAt') END<=? LIMIT ?)",
                    params![now, BATCH as i64],
                )
                .db()
            })?;
            pruned += gone;
            if gone < BATCH {
                return Ok(pruned);
            }
        }
    }

    /// Rewrites the database without its free pages and gives them back to the disk. Every other
    /// write waits until it is done: call it where a wait costs nothing.
    pub fn vacuum_database(&self) -> Result<()> {
        let folder = self.database_folder();
        self.vacuum_with(folder, busbar_core::platform::free_disk_space(folder))
    }

    /// [`Repo::vacuum_database`] for a file of `min_bytes` or more that is over half free pages, and
    /// only where the free disk space is known. `Some` holds the bytes given back.
    pub fn vacuum_if_mostly_free(&self, min_bytes: i64) -> Result<Option<i64>> {
        let (pages, free, page_size) = self.db().with(|c| {
            let pragma = |name: &str| c.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, i64>(0)).db();
            Ok((pragma("page_count")?, pragma("freelist_count")?, pragma("page_size")?))
        })?;
        if pages * page_size < min_bytes
            || free * 2 <= pages
            || busbar_core::platform::free_disk_space(self.database_folder()).is_none()
        {
            return Ok(None);
        }
        self.vacuum_database()?;
        Ok(Some(free * page_size))
    }

    fn database_folder(&self) -> &std::path::Path {
        let folder = self.db().path().parent().filter(|parent| !parent.as_os_str().is_empty());
        folder.unwrap_or(std::path::Path::new("."))
    }

    fn vacuum_with(&self, folder: &std::path::Path, free: Option<u64>) -> Result<()> {
        let stats = self.get_database_stats()?;
        // The rows are written twice before the old pages go: to a temporary file and to the log.
        let needed = u64::try_from(stats.database_size_bytes - stats.reclaimable_bytes).unwrap_or(0) / 10 * 21;
        if let Some(free) = free.filter(|free| *free < needed) {
            const MB: u64 = 1024 * 1024;
            return Err(Error::Db(format!(
                "compacting needs {} MB of free disk space next to the database, and {} MB are free",
                needed.div_ceil(MB),
                free / MB
            )));
        }
        // Its own connection: the pooled ones keep temporary data in memory, here a whole database.
        let conn = rusqlite::Connection::open(self.db().path()).db()?;
        conn.busy_timeout(Duration::from_secs(5)).db()?;
        conn.pragma_update(None, "temp_store_directory", folder.to_string_lossy()).db()?;
        conn.pragma_update(None, "temp_store", "FILE").db()?;
        conn.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE)").db()
    }
}

#[cfg(test)]
mod tests {
    use crate::SqlExt;
    use crate::repo::fixtures;

    #[test]
    fn expired_signatures_of_busbar_1_leave_the_database() {
        let (_file, repo) = fixtures::repo().expect("fixture");
        let now = chrono::Utc::now().timestamp_millis();
        repo.db()
            .with(|conn| {
                conn.execute_batch(&format!(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1200) \
                     INSERT INTO kv SELECT 'gemini_thought_signatures','old'||i,json_object('signature','s','expiresAt',{now}-i) FROM n; \
                     INSERT INTO kv VALUES('gemini_thought_signatures','live',json_object('signature','s','expiresAt',{now}+600000)), \
                     ('gemini_thought_signatures','broken','not json'),('other','old1',json_object('expiresAt',1));"
                ))
                .db()
            })
            .expect("rows");
        assert_eq!(repo.prune_node_thought_signatures().expect("prune"), 1200);
        let left: i64 = repo.db().with(|conn| conn.query_row("SELECT COUNT(*) FROM kv", [], |row| row.get(0)).db()).expect("count");
        assert_eq!(left, 3);
    }

    #[test]
    fn pruning_the_ledger_drops_the_compression_rows_of_the_same_age() {
        let (_file, repo) = fixtures::repo().expect("fixture");
        let count = || -> i64 {
            repo.db()
                .with(|conn| conn.query_row("SELECT COUNT(*) FROM compressionAnalytics", [], |row| row.get(0)).db())
                .expect("count")
        };
        repo.db()
            .with(|conn| {
                conn.execute(
                    "INSERT INTO compressionAnalytics(timestamp,mode,originalTokens,compressedTokens,tokensSaved) \
                     VALUES('2020-01-01T00:00:00.000Z','rtk',2,1,1),(?,'rtk',2,1,1)",
                    [chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)],
                )
                .db()
            })
            .expect("rows");
        repo.prune_usage_history(std::time::Duration::from_secs(30 * 86_400)).expect("prune");
        assert_eq!(count(), 1);
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_mostly_free_database_gives_its_space_back() {
        let (file, repo) = fixtures::repo().expect("fixture");
        repo.db()
            .with(|conn| {
                conn.execute_batch(
                    "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<400) \
                     INSERT INTO kv SELECT 'filler',i,hex(zeroblob(8000)) FROM n; \
                     DELETE FROM kv WHERE scope='filler'; PRAGMA wal_checkpoint(TRUNCATE);",
                )
                .db()
            })
            .expect("free pages");
        let size = || std::fs::metadata(file.path()).expect("database").len();
        let before = size();
        assert_eq!(repo.vacuum_if_mostly_free(i64::MAX).expect("small file"), None);
        assert!(repo.vacuum_if_mostly_free(0).expect("compact").is_some());
        assert!(size() < before / 2, "{} of {before} bytes left", size());
    }

    #[test]
    fn a_vacuum_that_would_fill_the_disk_is_refused_before_it_starts() {
        let (file, repo) = fixtures::repo().expect("fixture");
        let folder = file.path().parent().expect("folder");
        let error = repo.vacuum_with(folder, Some(1000)).expect_err("too little space").to_string();
        assert!(error.contains("free disk space"), "{error}");
        for enough in [Some(u64::MAX), None] {
            repo.vacuum_with(folder, enough).expect("vacuum");
        }
    }
}
