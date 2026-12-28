use super::*;
use crate::SqlExt;
use crate::repo::Repo;
use chrono::{SecondsFormat, Utc};
use busbar_core::{Error, Result};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

fn is_zero_i64(n: &i64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalMessage {
    pub role: String,
    pub content: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalCaseInput {
    pub messages: Vec<EvalMessage>,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub max_tokens: i64,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvalCaseExpected {
    pub strategy: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalCase {
    #[serde(default)]
    pub id: String,
    #[serde(skip)]
    pub suite_id: String,
    #[serde(skip)]
    pub sort_order: i64,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    pub input: EvalCaseInput,
    pub expected: EvalCaseExpected,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalSuite {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    pub cases: Vec<EvalCase>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EvalCaseResult {
    pub case_id: String,
    pub case_name: String,
    pub passed: bool,
    pub duration_ms: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub actual_snippet: String,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvalRun {
    pub id: String,
    pub suite_id: String,
    pub suite_name: String,
    pub target_type: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub target_id: String,
    pub target_label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub api_key_id: String,
    pub pass_rate: i64,
    pub total: i64,
    pub passed: i64,
    pub failed: i64,
    pub avg_latency_ms: i64,
    pub results: Vec<EvalCaseResult>,
    pub created_at: String,
}
pub const EVAL_CASE_STRATEGIES: &[&str] = &["exact", "contains", "regex"];
pub fn valid_eval_case_strategy(value: &str) -> bool {
    EVAL_CASE_STRATEGIES.contains(&value)
}

impl Repo {
    pub fn get_custom_eval_suite(&self, id: &str) -> Result<Option<EvalSuite>> {
        self.db().with(|c| {
            let found = c
                .query_row(
                    "SELECT id,name,description,created_at,updated_at FROM eval_suites WHERE id=?",
                    [id],
                    |r| {
                        Ok(EvalSuite {
                            id: r.get(0)?,
                            name: r.get(1)?,
                            description: r.get(2)?,
                            source: "custom".into(),
                            created_at: r.get(3)?,
                            updated_at: r.get(4)?,
                            cases: Vec::new(),
                        })
                    },
                )
                .optional()
                .db()?;
            let Some(mut suite) = found else {
                return Ok(None);
            };
            suite.cases = read_eval_cases(c, id)?;
            Ok(Some(suite))
        })
    }
    pub fn list_custom_eval_suites(&self) -> Result<Vec<EvalSuite>> {
        self.db().with(|c|{let mut stmt=c.prepare("SELECT id,name,description,created_at,updated_at FROM eval_suites ORDER BY updated_at DESC,created_at DESC").db()?;let rows=stmt.query_map([],|r|Ok(EvalSuite{id:r.get(0)?,name:r.get(1)?,description:r.get(2)?,source:"custom".into(),created_at:r.get(3)?,updated_at:r.get(4)?,cases:Vec::new()})).db()?;let mut out=rows.collect::<rusqlite::Result<Vec<_>>>().db()?;for suite in &mut out{suite.cases=read_eval_cases(c,&suite.id)?;}Ok(out)})
    }
    pub fn delete_custom_eval_suite(&self, id: &str) -> Result<bool> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            tx.execute("DELETE FROM eval_cases WHERE suite_id=?", [id])
                .db()?;
            let n = tx
                .execute("DELETE FROM eval_suites WHERE id=?", [id])
                .db()?;
            tx.commit().db()?;
            Ok(n > 0)
        })
    }
    pub fn save_custom_eval_suite(&self, mut suite: EvalSuite) -> Result<EvalSuite> {
        validate_suite(&suite)?;
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        if suite.id.trim().is_empty() {
            suite.id = uuid::Uuid::new_v4().to_string();
        }
        suite.name = suite.name.trim().to_owned();
        self.db().with(|c|{let tx=c.unchecked_transaction().db()?;tx.execute("INSERT INTO eval_suites(id,name,description,created_at,updated_at) VALUES(?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET name=excluded.name,description=excluded.description,updated_at=excluded.updated_at",params![suite.id,suite.name,suite.description,now,now]).db()?;tx.execute("DELETE FROM eval_cases WHERE suite_id=?",[&suite.id]).db()?;for(i,case)in suite.cases.iter_mut().enumerate(){if case.id.trim().is_empty(){case.id=uuid::Uuid::new_v4().to_string();}case.suite_id=suite.id.clone();case.sort_order=i as i64;case.created_at=now.clone();case.updated_at=now.clone();tx.execute("INSERT INTO eval_cases(id,suite_id,sort_order,name,model,input_json,expected_strategy,expected_value,tags_json,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)",params![case.id,case.suite_id,case.sort_order,case.name,case.model,serde_json::to_string(&case.input)?,case.expected.strategy,case.expected.value,serde_json::to_string(&case.tags)?,now,now]).db()?;}tx.commit().db()?;Ok(())})?;
        suite.source = "custom".into();
        suite.created_at = now.clone();
        suite.updated_at = now;
        Ok(suite)
    }
    pub fn save_eval_run(&self, run: &mut EvalRun) -> Result<()> {
        if run.id.is_empty() {
            run.id = uuid::Uuid::new_v4().to_string();
        }
        if run.created_at.is_empty() {
            run.created_at = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        }
        if run.target_type.is_empty() {
            run.target_type = "suite-default".into();
        }
        let raw = serde_json::to_string(&run.results)?;
        self.db().with(|c|c.execute("INSERT INTO eval_runs(id,suite_id,suite_name,target_type,target_id,target_label,api_key_id,pass_rate,total,passed,failed,avg_latency_ms,results_json,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![run.id,run.suite_id,run.suite_name,run.target_type,run.target_id,run.target_label,run.api_key_id,run.pass_rate,run.total,run.passed,run.failed,run.avg_latency_ms,raw,run.created_at]).db().map(|_|()))
    }
    pub fn list_eval_runs(&self, limit: i64) -> Result<Vec<EvalRun>> {
        let limit = if limit <= 0 || limit > 200 { 20 } else { limit };
        self.db().with(|c|{let mut stmt=c.prepare("SELECT id,suite_id,suite_name,target_type,target_id,target_label,api_key_id,pass_rate,total,passed,failed,avg_latency_ms,results_json,created_at FROM eval_runs ORDER BY created_at DESC,id DESC LIMIT ?").db()?;let rows=stmt.query_map([limit],|r|{let raw:String=r.get(12)?;Ok(EvalRun{id:r.get(0)?,suite_id:r.get(1)?,suite_name:r.get(2)?,target_type:r.get(3)?,target_id:r.get(4)?,target_label:r.get(5)?,api_key_id:r.get(6)?,pass_rate:r.get(7)?,total:r.get(8)?,passed:r.get(9)?,failed:r.get(10)?,avg_latency_ms:r.get(11)?,results:serde_json::from_str(&raw).unwrap_or_default(),created_at:r.get(13)?})}).db()?;rows.collect::<rusqlite::Result<Vec<_>>>().db()})
    }
}
fn read_eval_cases(c: &Connection, id: &str) -> Result<Vec<EvalCase>> {
    let mut stmt=c.prepare("SELECT id,suite_id,sort_order,name,model,input_json,expected_strategy,expected_value,tags_json,created_at,updated_at FROM eval_cases WHERE suite_id=? ORDER BY sort_order,created_at,id").db()?;
    let rows = stmt
        .query_map([id], |r| {
            let input: String = r.get(5)?;
            let tags: String = r.get(8)?;
            Ok(EvalCase {
                id: r.get(0)?,
                suite_id: r.get(1)?,
                sort_order: r.get(2)?,
                name: r.get(3)?,
                model: r.get(4)?,
                input: serde_json::from_str(&input).unwrap_or_default(),
                expected: EvalCaseExpected {
                    strategy: r.get(6)?,
                    value: r.get(7)?,
                },
                tags: serde_json::from_str(&tags).unwrap_or_default(),
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
            })
        })
        .db()?;
    rows.collect::<rusqlite::Result<Vec<_>>>().db()
}
fn validate_suite(suite: &EvalSuite) -> Result<()> {
    if suite.name.trim().is_empty()
        || suite.name.len() > 200
        || suite.description.len() > 2000
        || suite.cases.is_empty()
        || suite.cases.len() > 200
    {
        return Err(Error::BadRequest("invalid eval suite".into()));
    }
    for (i, case) in suite.cases.iter().enumerate() {
        if case.name.trim().is_empty()
            || case.name.len() > 200
            || case.model.len() > 300
            || case.input.messages.is_empty()
            || case.input.messages.len() > 32
            || !valid_eval_case_strategy(&case.expected.strategy)
            || case.expected.value.trim().is_empty()
            || case.expected.value.len() > 20000
            || case.tags.len() > 20
        {
            return Err(Error::BadRequest(format!("invalid eval case {}", i + 1)));
        }
        for m in &case.input.messages {
            if m.role.trim().is_empty()
                || m.content.trim().is_empty()
                || m.role.len() > 50
                || m.content.len() > 20000
            {
                return Err(Error::BadRequest(format!(
                    "invalid eval case {} message",
                    i + 1
                )));
            }
        }
        if case.input.max_tokens != 0 && !(1..=8192).contains(&case.input.max_tokens) {
            return Err(Error::BadRequest(format!(
                "invalid eval case {} max_tokens",
                i + 1
            )));
        }
        if case
            .tags
            .iter()
            .any(|t| t.trim().is_empty() || t.len() > 64)
        {
            return Err(Error::BadRequest(format!(
                "invalid eval case {} tag",
                i + 1
            )));
        }
    }
    Ok(())
}
