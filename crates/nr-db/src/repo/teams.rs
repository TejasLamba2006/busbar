use chrono::{DateTime, Duration, SecondsFormat, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Obj, Repo};
use crate::{Error, Result, SqlExt};

const TEAM_COLUMNS: &str = "id,name,description,status,max_budget_usd,budget_duration,budget_reset_at,created_at,updated_at,archived_at";
const BILLING_COLUMNS: &str = "id,api_key_id,team_id,valid_from,valid_to,created_at";
const ACTIVE: &str = "active";
const ARCHIVED: &str = "archived";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Team {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "active_status")]
    pub status: String,
    #[serde(default)]
    pub max_budget_usd: Option<f64>,
    #[serde(default)]
    pub budget_duration: Option<String>,
    #[serde(default)]
    pub budget_reset_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub archived_at: Option<String>,
    #[serde(flatten)]
    pub extra: Obj,
}

fn active_status() -> String {
    ACTIVE.into()
}

#[derive(Clone, Debug, Default)]
pub struct TeamUpdate {
    pub name: Option<String>,
    pub description: Option<String>,
    pub max_budget_usd_present: bool,
    pub max_budget_usd: Option<f64>,
    pub budget_duration_present: bool,
    pub budget_duration: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiKeyBillingTeamHistory {
    pub id: String,
    pub api_key_id: String,
    pub team_id: String,
    pub valid_from: String,
    pub valid_to: Option<String>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamMember {
    pub api_key_id: String,
    pub api_key_name: String,
    pub assigned_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamKeyOption {
    pub id: String,
    pub name: Option<String>,
    pub team_id: Option<String>,
    pub team_name: Option<String>,
}

fn team_now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn validate_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 200 {
        return Err(Error::BadRequest("invalid team name".into()));
    }
    Ok(name.into())
}

fn normalize_budget(
    amount: Option<f64>,
    duration: Option<&str>,
    now: DateTime<Utc>,
) -> Result<(Option<f64>, Option<String>, Option<String>)> {
    match (amount, duration.filter(|duration| !duration.is_empty())) {
        (None, None) => Ok((None, None, None)),
        (Some(amount), Some(duration)) if amount.is_finite() && amount > 0.0 => {
            let days = match duration {
                "1d" => 1,
                "7d" => 7,
                "30d" => 30,
                _ => return Err(Error::BadRequest("invalid team budget duration".into())),
            };
            Ok((
                Some(amount),
                Some(duration.into()),
                Some((now + Duration::days(days)).to_rfc3339_opts(SecondsFormat::Millis, true)),
            ))
        }
        _ => Err(Error::BadRequest("invalid team budget".into())),
    }
}

impl Repo {
    /// Create validated team with optional anchored budget window.
    pub fn create_team(&self, team: &mut Team) -> Result<()> {
        let name = validate_name(&team.name)?;
        let now = Utc::now();
        let (amount, duration, reset) =
            normalize_budget(team.max_budget_usd, team.budget_duration.as_deref(), now)?;
        let stamp = now.to_rfc3339_opts(SecondsFormat::Millis, true);
        let id = if team.id.is_empty() {
            uuid::Uuid::new_v4().to_string()
        } else {
            team.id.clone()
        };
        let description = team.description.trim();
        self.db().with(|conn| {
            let exists:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM teams WHERE lower(name)=lower(?))",[&name],|row|row.get(0)).db()?;
            if exists{return Err(Error::Conflict("team name already exists".into()));}
            conn.execute("INSERT INTO teams(id,name,description,status,max_budget_usd,budget_duration,budget_reset_at,created_at,updated_at,archived_at) VALUES(?,?,?,'active',?,?,?,?,?,NULL)",params![id,name,description,amount,duration,reset,stamp,stamp]).db()?;
            Ok(())
        })?;
        team.id = id;
        team.name = name;
        team.description = description.into();
        team.status = ACTIVE.into();
        team.max_budget_usd = amount;
        team.budget_duration = duration;
        team.budget_reset_at = reset;
        team.created_at = stamp.clone();
        team.updated_at = stamp;
        team.archived_at = None;
        Ok(())
    }

    /// List by creation, excluding archived status unless explicitly requested.
    pub fn list_teams(&self, include_archived: bool) -> Result<Vec<Team>> {
        self.db().with(|conn| {
            let sql = if include_archived {
                format!("SELECT {TEAM_COLUMNS} FROM teams ORDER BY created_at,id")
            } else {
                format!(
                    "SELECT {TEAM_COLUMNS} FROM teams WHERE status='active' ORDER BY created_at,id"
                )
            };
            let mut stmt = conn.prepare(&sql).db()?;
            let rows = stmt.query_map([], read_team).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    /// Fetch a team by ID.
    pub fn get_team(&self, id: &str) -> Result<Option<Team>> {
        self.db().with(|conn| {
            conn.query_row(
                &format!("SELECT {TEAM_COLUMNS} FROM teams WHERE id=?"),
                [id],
                read_team,
            )
            .optional()
            .db()
        })
    }

    /// PATCH active team fields and preserve cadence for a live budget.
    pub fn update_team(&self, id: &str, update: &TeamUpdate) -> Result<Team> {
        let mut team = self
            .get_team(id)?
            .ok_or_else(|| Error::NotFound("team not found".into()))?;
        if team.status != ACTIVE {
            return Err(Error::Conflict("team is archived".into()));
        }
        let name = validate_name(update.name.as_deref().unwrap_or(&team.name))?;
        let description = update
            .description
            .as_deref()
            .unwrap_or(&team.description)
            .trim();
        let amount = if update.max_budget_usd_present {
            update.max_budget_usd
        } else {
            team.max_budget_usd
        };
        let duration = if update.budget_duration_present {
            update.budget_duration.as_deref()
        } else {
            team.budget_duration.as_deref()
        };
        let (amount, duration, mut reset) = normalize_budget(amount, duration, Utc::now())?;
        if amount.is_some() && team.budget_reset_at.is_some() {
            reset = team.budget_reset_at.clone();
        }
        let updated = team_now();
        self.db().with(|conn| {
            let collision:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM teams WHERE lower(name)=lower(?) AND id<>?)",params![name,id],|row|row.get(0)).db()?;
            if collision{return Err(Error::Conflict("team name already exists".into()));}
            conn.execute("UPDATE teams SET name=?,description=?,max_budget_usd=?,budget_duration=?,budget_reset_at=?,updated_at=? WHERE id=?",params![name,description,amount,duration,reset,updated,id]).db()?;
            Ok(())
        })?;
        team.name = name;
        team.description = description.into();
        team.max_budget_usd = amount;
        team.budget_duration = duration;
        team.budget_reset_at = reset;
        team.updated_at = updated;
        Ok(team)
    }

    /// Archive team and close valid open bindings in one transaction.
    pub fn archive_team(&self, id: &str) -> Result<()> {
        let now = team_now();
        self.db().with(|conn| {
            let tx=conn.unchecked_transaction().db()?;
            tx.execute("UPDATE teams SET status=?,archived_at=?,updated_at=? WHERE id=? AND status<>'archived'",params![ARCHIVED,now,now,id]).db()?;
            tx.execute("UPDATE api_key_billing_team_history SET valid_to=? WHERE team_id=? AND valid_to IS NULL AND valid_from<?",params![now,id,now]).db()?;
            tx.commit().db()
        })
    }

    /// Assign key; same-team retries do not add history rows.
    pub fn assign_api_key_billing_team(&self, key_id: &str, team_id: &str) -> Result<()> {
        self.assign_api_key_billing_team_expected(key_id, team_id, None)
            .map(|_| ())
    }

    /// Assign key only if its current team matches expected; return binding created or retained.
    pub fn assign_api_key_billing_team_expected(
        &self,
        key_id: &str,
        team_id: &str,
        expected: Option<&str>,
    ) -> Result<ApiKeyBillingTeamHistory> {
        self.db().with(|conn| {
            let tx = conn.unchecked_transaction().db()?;
            let status: Option<String> = tx.query_row("SELECT status FROM teams WHERE id=?", [team_id], |row| row.get(0)).optional().db()?;
            match status.as_deref() { None => return Err(Error::NotFound("team not found".into())), Some(ACTIVE) => (), _ => return Err(Error::Conflict("team is archived".into())) }
            let key_exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM apiKeys WHERE id=?)", [key_id], |row| row.get(0)).db()?;
            if !key_exists { return Err(Error::NotFound("api key not found".into())); }
            let current = tx.query_row(&format!("SELECT {BILLING_COLUMNS} FROM api_key_billing_team_history WHERE api_key_id=? AND valid_to IS NULL"), [key_id], read_history).optional().db()?;
            if expected.is_some_and(|expected| current.as_ref().map(|binding| binding.team_id.as_str()) != Some(expected)) {
                return Err(Error::Conflict("billing team assignment changed concurrently".into()));
            }
            if let Some(binding) = current.as_ref().filter(|binding| binding.team_id == team_id) {
                let binding = binding.clone(); tx.commit().db()?; return Ok(binding);
            }
            let mut when = team_now();
            if let Some(current) = &current {
                let latest: Option<String> = tx.query_row("SELECT MAX(valid_to) FROM api_key_billing_team_history WHERE api_key_id=? AND valid_to IS NOT NULL", [key_id], |row| row.get(0)).db()?;
                if let Some(latest) = latest.filter(|latest| latest > &when) { when = latest; }
                if when <= current.valid_from { return Err(Error::Conflict("assignment time must be after active assignment start".into())); }
                let changed = tx.execute("UPDATE api_key_billing_team_history SET valid_to=? WHERE id=? AND valid_to IS NULL", params![when, current.id]).db()?;
                if changed != 1 { return Err(Error::Conflict("billing team assignment changed concurrently".into())); }
            }
            let binding = ApiKeyBillingTeamHistory { id: uuid::Uuid::new_v4().to_string(), api_key_id: key_id.into(), team_id: team_id.into(), valid_from: when.clone(), valid_to: None, created_at: when };
            tx.execute("INSERT INTO api_key_billing_team_history(id,api_key_id,team_id,valid_from,valid_to,created_at) VALUES(?,?,?,?,NULL,?)", params![binding.id,binding.api_key_id,binding.team_id,binding.valid_from,binding.created_at]).db()?;
            tx.commit().db()?;
            Ok(binding)
        })
    }

    /// Attribute usage only to periods where key was assigned to this team.
    pub fn spend_for_team_since(
        &self,
        team_id: &str,
        since: &str,
        until: &str,
    ) -> Result<nr_policy::budget::Spend> {
        use chrono::DateTime;
        use nr_policy::budget::Spend;
        if team_id.is_empty() {
            return Ok(Spend::default());
        }
        let since_time = DateTime::parse_from_rfc3339(since)
            .map_err(|e| Error::BadRequest(format!("invalid team spend start: {e}")))?
            .with_timezone(&Utc);
        let until_time = DateTime::parse_from_rfc3339(until)
            .map_err(|e| Error::BadRequest(format!("invalid team spend end: {e}")))?
            .with_timezone(&Utc);
        if since_time >= until_time {
            return Err(Error::BadRequest(
                "team spend window must be increasing".into(),
            ));
        }
        let floor = since_time.to_rfc3339_opts(SecondsFormat::Secs, true);
        let ceiling = until_time.to_rfc3339_opts(SecondsFormat::Secs, true);
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT b.valid_from,COALESCE(b.valid_to,''),COALESCE(k.key,'') FROM api_key_billing_team_history b JOIN apiKeys k ON k.id=b.api_key_id WHERE b.team_id=? AND b.valid_from<? AND (b.valid_to IS NULL OR b.valid_to>?)").db()?;
            let rows = stmt.query_map(params![team_id,ceiling,floor], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?,row.get::<_,String>(2)?))).db()?;
            let bindings=rows.collect::<rusqlite::Result<Vec<_>>>().db()?;
            let mut total=Spend::default();
            for (start,end,key) in bindings {
                if key.is_empty() { continue; }
                let start=DateTime::parse_from_rfc3339(&start).map_err(|e| Error::BadRequest(format!("invalid binding start: {e}")))?.with_timezone(&Utc).max(since_time);
                let end=if end.is_empty(){until_time}else{DateTime::parse_from_rfc3339(&end).map_err(|e| Error::BadRequest(format!("invalid binding end: {e}")))?.with_timezone(&Utc).min(until_time)};
                if start >= end { continue; }
                let masked=if key.trim().chars().count()<=8{"***".to_owned()}else{let n=key.trim().chars().count();format!("{}***{}",key.trim().chars().take(8).collect::<String>(),key.trim().chars().skip(n-4).collect::<String>())};
                let spend=conn.query_row("SELECT COALESCE(SUM(CAST(ROUND(COALESCE(cost,0.0)*1000000) AS INTEGER)),0),COALESCE(SUM(COALESCE(promptTokens,0)+COALESCE(completionTokens,0)),0) FROM usageHistory WHERE timestamp>=? AND timestamp<? AND (clientKey=? OR apiKey=? OR apiKey=?)",params![start.to_rfc3339_opts(SecondsFormat::Secs,true),end.to_rfc3339_opts(SecondsFormat::Secs,true),masked,key,masked],|row|Ok(Spend{micros:row.get(0)?,tokens:row.get(1)?})).db()?;
                total.micros += spend.micros; total.tokens += spend.tokens;
            }
            Ok(total)
        })
    }

    /// Close the active key/team assignment, reporting whether a row changed.
    pub fn unassign_api_key_billing_team(&self, key_id: &str, team_id: &str) -> Result<bool> {
        let now = team_now();
        self.db().with(|conn|Ok(conn.execute("UPDATE api_key_billing_team_history SET valid_to=? WHERE api_key_id=? AND team_id=? AND valid_to IS NULL AND valid_from<=?",params![now,key_id,team_id,now]).db()?>0))
    }

    /// List current key members of a team.
    pub fn list_team_members(&self, team_id: &str) -> Result<Vec<TeamMember>> {
        self.db().with(|conn|{let mut stmt=conn.prepare("SELECT h.api_key_id,COALESCE(k.name,''),h.valid_from FROM api_key_billing_team_history h JOIN apiKeys k ON k.id=h.api_key_id WHERE h.team_id=? AND h.valid_to IS NULL ORDER BY lower(COALESCE(k.name,'')),h.api_key_id").db()?;let rows=stmt.query_map([team_id],|row|Ok(TeamMember{api_key_id:row.get(0)?,api_key_name:row.get(1)?,assigned_at:row.get(2)?})).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})
    }

    /// List keys' active team projections without reading credential columns.
    pub fn list_team_key_options(&self) -> Result<Vec<TeamKeyOption>> {
        self.db().with(|conn|{let mut stmt=conn.prepare("SELECT k.id,k.name,t.id,t.name FROM apiKeys k LEFT JOIN api_key_billing_team_history h ON h.api_key_id=k.id AND h.valid_to IS NULL LEFT JOIN teams t ON t.id=h.team_id AND t.status='active' ORDER BY lower(COALESCE(k.name,'')),k.id").db()?;let rows=stmt.query_map([],|row|Ok(TeamKeyOption{id:row.get(0)?,name:row.get(1)?,team_id:row.get(2)?,team_name:row.get(3)?})).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})
    }

    /// List full billing history for one key.
    pub fn list_api_key_billing_history(
        &self,
        key_id: &str,
    ) -> Result<Vec<ApiKeyBillingTeamHistory>> {
        self.db().with(|conn|{let mut stmt=conn.prepare(&format!("SELECT {BILLING_COLUMNS} FROM api_key_billing_team_history WHERE api_key_id=? ORDER BY valid_from,id")).db()?;let rows=stmt.query_map([key_id],read_history).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})
    }

    /// Resolve assigned team unless archived.
    pub fn get_active_billing_team_for_key(&self, key_id: &str) -> Result<Option<Team>> {
        self.db().with(|conn|conn.query_row("SELECT t.id,t.name,t.description,t.status,t.max_budget_usd,t.budget_duration,t.budget_reset_at,t.created_at,t.updated_at,t.archived_at FROM api_key_billing_team_history h JOIN teams t ON t.id=h.team_id WHERE h.api_key_id=? AND h.valid_to IS NULL AND t.status='active'",[key_id],read_team).optional().db())
    }

    /// Advance elapsed anchored budget windows with compare-and-swap.
    pub fn advance_team_budget_window(&self, team: &Team, now: DateTime<Utc>) -> Result<Team> {
        let (Some(amount), Some(duration), Some(reset)) = (
            team.max_budget_usd,
            team.budget_duration.as_deref(),
            team.budget_reset_at.as_deref(),
        ) else {
            return Ok(team.clone());
        };
        let days = match duration {
            "1d" => 1,
            "7d" => 7,
            "30d" => 30,
            _ => return Err(Error::BadRequest("invalid team budget duration".into())),
        };
        let reset_at = DateTime::parse_from_rfc3339(reset)
            .map_err(|e| Error::BadRequest(format!("invalid budget reset: {e}")))?
            .with_timezone(&Utc);
        let window = Duration::days(days);
        if reset_at > now {
            return Ok(team.clone());
        }
        let elapsed = now.signed_duration_since(reset_at).num_milliseconds();
        let width = window.num_milliseconds();
        let shifts = elapsed.div_euclid(width) + 1;
        let next = (reset_at + Duration::milliseconds(shifts * width))
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        let updated = now.to_rfc3339_opts(SecondsFormat::Millis, true);
        let changed = self.db().with(|conn| {
            conn.execute(
                "UPDATE teams SET budget_reset_at=?,updated_at=? WHERE id=? AND budget_reset_at=?",
                params![next, updated, team.id, reset],
            )
            .db()
        })?;
        if changed == 0 {
            return self
                .get_team(&team.id)?
                .ok_or_else(|| Error::NotFound("team not found".into()));
        }
        Ok(Team {
            max_budget_usd: Some(amount),
            budget_reset_at: Some(next),
            updated_at: updated,
            ..team.clone()
        })
    }
}

fn read_team(row: &rusqlite::Row<'_>) -> rusqlite::Result<Team> {
    Ok(Team {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        status: row.get(3)?,
        max_budget_usd: row.get(4)?,
        budget_duration: row.get(5)?,
        budget_reset_at: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        archived_at: row.get(9)?,
        extra: Obj::new(),
    })
}
fn read_history(row: &rusqlite::Row<'_>) -> rusqlite::Result<ApiKeyBillingTeamHistory> {
    Ok(ApiKeyBillingTeamHistory {
        id: row.get(0)?,
        api_key_id: row.get(1)?,
        team_id: row.get(2)?,
        valid_from: row.get(3)?,
        valid_to: row.get(4)?,
        created_at: row.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::{fixtures, now_utc};

    fn team(name: &str) -> Team {
        Team {
            id: String::new(),
            name: name.into(),
            description: String::new(),
            status: ACTIVE.into(),
            max_budget_usd: None,
            budget_duration: None,
            budget_reset_at: None,
            created_at: String::new(),
            updated_at: String::new(),
            archived_at: None,
            extra: Obj::new(),
        }
    }

    #[test]
    fn team_budget_validation_and_team_key_history_round_trip() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let mut first = team(" Team One ");
        repo.create_team(&mut first).expect("create team");
        assert_eq!(first.name, "Team One");
        let mut duplicate = team("team one");
        assert!(matches!(
            repo.create_team(&mut duplicate),
            Err(Error::Conflict(_))
        ));
        repo.db().with(|conn|{conn.execute("INSERT INTO apiKeys(id,key,name,isActive,createdAt) VALUES('key','secret','Client',1,?)",[now_utc()]).db()?;Ok(())}).expect("seed key");
        let first_binding = repo
            .assign_api_key_billing_team_expected("key", &first.id, None)
            .expect("assign");
        assert_eq!(
            repo.assign_api_key_billing_team_expected("key", &first.id, Some(&first.id))
                .expect("same team retry")
                .id,
            first_binding.id
        );
        assert!(
            repo.assign_api_key_billing_team_expected("key", &first.id, Some("stale"))
                .is_err()
        );
        assert_eq!(repo.list_team_members(&first.id).expect("members").len(), 1);
        assert_eq!(
            repo.get_active_billing_team_for_key("key")
                .expect("active team")
                .map(|t| t.id),
            Some(first.id.clone())
        );
        assert!(
            repo.unassign_api_key_billing_team("key", &first.id)
                .expect("unassign")
        );
        assert_eq!(
            repo.list_api_key_billing_history("key")
                .expect("history")
                .len(),
            1
        );
        repo.archive_team(&first.id).expect("archive");

        let second = team("Team Two");
        let mut second = second;
        repo.create_team(&mut second).expect("second team");
        repo.assign_api_key_billing_team("key", &first.id)
            .expect_err("archived team rejected");
        assert!(
            repo.get_active_billing_team_for_key("key")
                .expect("archived excluded")
                .is_none()
        );
    }

    #[test]
    fn team_spend_obeys_key_assignment_time_bounds() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let mut first = team("Spend Team");
        repo.create_team(&mut first).expect("create team");
        let raw = "sk-live-key-0001";
        repo.db().with(|conn| {
            conn.execute("INSERT INTO apiKeys(id,key,name,isActive,createdAt) VALUES('spend-key',?, 'key',1,?)", params![raw, now_utc()]).db()?;
            conn.execute("INSERT INTO api_key_billing_team_history(id,api_key_id,team_id,valid_from,valid_to,created_at) VALUES('binding','spend-key',?,'2026-06-01T00:00:00Z','2026-06-15T12:00:00Z','2026-06-01T00:00:00Z')", [&first.id]).db()?;
            conn.execute("INSERT INTO usageHistory(timestamp,apiKey,cost,promptTokens,completionTokens) VALUES('2026-06-15T11:59:59Z',?,2.0,10,20)", [raw]).db()?;
            conn.execute("INSERT INTO usageHistory(timestamp,apiKey,cost,promptTokens,completionTokens) VALUES('2026-06-15T12:00:01Z',?,4.0,0,0)", [raw]).db()?;
            Ok(())
        }).expect("seed binding and ledger");
        let spend = repo
            .spend_for_team_since(&first.id, "2026-06-15T00:00:00Z", "2026-06-16T00:00:00Z")
            .expect("team spend");
        assert_eq!(
            spend,
            nr_policy::budget::Spend {
                micros: 2_000_000,
                tokens: 30
            }
        );
    }
}
