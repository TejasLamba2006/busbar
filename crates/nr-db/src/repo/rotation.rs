use super::Repo;
use crate::{Result, SqlExt};
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::params;

pub fn next_rotation_stamp(previous: &str, now: DateTime<Utc>) -> String {
    let stamp = now.to_rfc3339_opts(SecondsFormat::Nanos, true);
    if previous.is_empty() || stamp.as_str() > previous {
        return stamp;
    }
    let Ok(parsed) = DateTime::parse_from_rfc3339(previous) else {
        return stamp;
    };
    let parsed = parsed.with_timezone(&Utc);
    let successor =
        (parsed + chrono::Duration::nanoseconds(1)).to_rfc3339_opts(SecondsFormat::Nanos, true);
    if successor.as_str() > previous {
        successor
    } else {
        parsed
            .date_naive()
            .and_hms_opt(parsed.hour(), parsed.minute(), parsed.second())
            .expect("parsed time is valid")
            .and_utc()
            .checked_add_signed(chrono::Duration::seconds(1))
            .unwrap_or(parsed)
            .to_rfc3339_opts(SecondsFormat::Nanos, true)
    }
}

impl Repo {
    pub fn touch_connection_rotation(
        &self,
        connection_id: &str,
        consecutive: i64,
    ) -> Result<String> {
        self.stamp_connection(connection_id, Some(consecutive))
    }

    pub fn update_connection_last_used(&self, connection_id: &str) -> Result<()> {
        self.stamp_connection(connection_id, None).map(|_| ())
    }

    fn stamp_connection(&self, connection_id: &str, consecutive: Option<i64>) -> Result<String> {
        self.db().with(|conn| {
            conn.execute_batch("BEGIN IMMEDIATE").db()?;
            let result = (|| {
                let previous: Option<String> = conn.query_row("SELECT MAX(lastUsedAt) FROM providerConnections", [], |row| row.get(0)).db()?;
                let stamp = next_rotation_stamp(previous.as_deref().unwrap_or_default(), Utc::now());
                if let Some(consecutive) = consecutive {
                    conn.execute("UPDATE providerConnections SET lastUsedAt=?,consecutiveUseCount=? WHERE id=?", params![stamp, consecutive, connection_id]).db()?;
                } else {
                    conn.execute("UPDATE providerConnections SET lastUsedAt=?,consecutiveUseCount=COALESCE(consecutiveUseCount,0)+1 WHERE id=?", params![stamp, connection_id]).db()?;
                }
                Ok(stamp)
            })();
            match result {
                Ok(stamp) => { conn.execute_batch("COMMIT").db()?; Ok(stamp) }
                Err(error) => { let _ = conn.execute_batch("ROLLBACK"); Err(error) }
            }
        })
    }
}

use chrono::Timelike;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;

    #[test]
    fn rotation_stamp_advances_frozen_clock_and_legacy_value() {
        let now = Utc::now();
        let first = next_rotation_stamp("", now);
        let second = next_rotation_stamp(&first, now);
        assert!(second > first);
        let legacy = "2026-10-03T09:00:00Z";
        let behind = DateTime::parse_from_rfc3339("2026-10-03T02:00:00Z")
            .expect("date")
            .with_timezone(&Utc);
        assert!(next_rotation_stamp(legacy, behind).as_str() > legacy);
    }

    #[test]
    fn rotation_stamp_persists_exact_value_and_counter() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        repo.db().with(|conn| { conn.execute("INSERT INTO providerConnections(id,provider,authType,name,data,createdAt,updatedAt) VALUES('rot','p','apikey','n','{}','now','now')", []).db()?; Ok(()) }).expect("seed");
        let stamp = repo.touch_connection_rotation("rot", 4).expect("touch");
        repo.db().with(|conn| {
            let stored:(String,i64)=conn.query_row("SELECT lastUsedAt,consecutiveUseCount FROM providerConnections WHERE id='rot'", [], |row|Ok((row.get(0)?,row.get(1)?))).db()?;
            assert_eq!(stored, (stamp,4)); Ok(())
        }).expect("read back");
    }
}
