use super::{Repo, now_utc};
use crate::{Result, SqlExt};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssessmentRow {
    pub id: String,
    pub model_id: String,
    pub provider_id: String,
    pub status: String,
    pub latency_p50: Option<i64>,
    pub latency_p95: Option<i64>,
    pub success_rate: f64,
    pub supports_vision: bool,
    pub supports_tool_call: bool,
    pub supports_streaming: bool,
    pub supports_structured_output: bool,
    pub max_context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub categories: Vec<String>,
    pub fitness_scores: BTreeMap<String, f64>,
    pub tier: String,
    pub last_tested: Option<String>,
    pub last_error: Option<String>,
    pub consecutive_fails: i64,
    pub probe_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

impl Repo {
    pub fn upsert_assessment(&self, assessment: &AssessmentRow) -> Result<()> {
        let now = now_utc();
        let mut row = assessment.clone();
        if row.created_at.is_empty() {
            row.created_at = now.clone();
        }
        if row.updated_at.is_empty() {
            row.updated_at = now;
        }
        self.db().with(|conn| {
            conn.execute("INSERT INTO model_assessments(id,model_id,provider_id,status,latency_p50,latency_p95,success_rate,supports_vision,supports_tool_call,supports_streaming,supports_structured_output,max_context_window,max_output_tokens,categories,fitness_scores,tier,last_tested,last_error,consecutive_fails,probe_count,created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET model_id=excluded.model_id,provider_id=excluded.provider_id,status=excluded.status,latency_p50=excluded.latency_p50,latency_p95=excluded.latency_p95,success_rate=excluded.success_rate,supports_vision=excluded.supports_vision,supports_tool_call=excluded.supports_tool_call,supports_streaming=excluded.supports_streaming,supports_structured_output=excluded.supports_structured_output,max_context_window=excluded.max_context_window,max_output_tokens=excluded.max_output_tokens,categories=excluded.categories,fitness_scores=excluded.fitness_scores,tier=excluded.tier,last_tested=excluded.last_tested,last_error=excluded.last_error,consecutive_fails=excluded.consecutive_fails,probe_count=excluded.probe_count,created_at=excluded.created_at,updated_at=excluded.updated_at",rusqlite::params![row.id,row.model_id,row.provider_id,row.status,row.latency_p50,row.latency_p95,row.success_rate,i64::from(row.supports_vision),i64::from(row.supports_tool_call),i64::from(row.supports_streaming),i64::from(row.supports_structured_output),row.max_context_window,row.max_output_tokens,serde_json::to_string(&row.categories)?,serde_json::to_string(&row.fitness_scores)?,row.tier,row.last_tested,row.last_error,row.consecutive_fails,row.probe_count,row.created_at,row.updated_at]).db()?;
            Ok(())
        })
    }

    pub fn get_assessment(&self, provider: &str, model: &str) -> Result<Option<AssessmentRow>> {
        self.db().with(|conn| conn.query_row("SELECT id,model_id,provider_id,status,latency_p50,latency_p95,success_rate,supports_vision,supports_tool_call,supports_streaming,supports_structured_output,max_context_window,max_output_tokens,categories,fitness_scores,tier,last_tested,last_error,consecutive_fails,probe_count,created_at,updated_at FROM model_assessments WHERE id=?",[format!("{provider}/{model}")],scan_assessment).optional().db())
    }

    pub fn list_assessments(&self) -> Result<Vec<AssessmentRow>> {
        self.db().with(|conn| { let mut stmt=conn.prepare("SELECT id,model_id,provider_id,status,latency_p50,latency_p95,success_rate,supports_vision,supports_tool_call,supports_streaming,supports_structured_output,max_context_window,max_output_tokens,categories,fitness_scores,tier,last_tested,last_error,consecutive_fails,probe_count,created_at,updated_at FROM model_assessments ORDER BY id").db()?; stmt.query_map([],scan_assessment).db()?.collect::<rusqlite::Result<Vec<_>>>().db() })
    }
}

fn scan_assessment(row: &rusqlite::Row<'_>) -> rusqlite::Result<AssessmentRow> {
    Ok(AssessmentRow {
        id: row.get(0)?,
        model_id: row.get(1)?,
        provider_id: row.get(2)?,
        status: row.get(3)?,
        latency_p50: row.get(4)?,
        latency_p95: row.get(5)?,
        success_rate: row.get(6)?,
        supports_vision: row.get::<_, i64>(7)? != 0,
        supports_tool_call: row.get::<_, i64>(8)? != 0,
        supports_streaming: row.get::<_, i64>(9)? != 0,
        supports_structured_output: row.get::<_, i64>(10)? != 0,
        max_context_window: row.get(11)?,
        max_output_tokens: row.get(12)?,
        categories: serde_json::from_str(&row.get::<_, String>(13)?).unwrap_or_default(),
        fitness_scores: serde_json::from_str(&row.get::<_, String>(14)?).unwrap_or_default(),
        tier: row.get(15)?,
        last_tested: row.get(16)?,
        last_error: row.get(17)?,
        consecutive_fails: row.get(18)?,
        probe_count: row.get(19)?,
        created_at: row.get(20)?,
        updated_at: row.get(21)?,
    })
}

fn category_from_string(value: &str) -> Option<busbar_policy::assessment::Category> {
    Some(match value {
        "coding" => busbar_policy::assessment::Category::Coding,
        "reasoning" => busbar_policy::assessment::Category::Reasoning,
        "reasoning_deep" => busbar_policy::assessment::Category::ReasoningDeep,
        "chat" => busbar_policy::assessment::Category::Chat,
        "fast" => busbar_policy::assessment::Category::Fast,
        "vision" => busbar_policy::assessment::Category::Vision,
        "tool_call" => busbar_policy::assessment::Category::ToolCall,
        "structured_output" => busbar_policy::assessment::Category::StructuredOutput,
        _ => return None,
    })
}

impl From<AssessmentRow> for busbar_policy::assessment::ModelAssessment {
    fn from(row: AssessmentRow) -> Self {
        use busbar_policy::assessment::{ModelAssessment, Tier};
        let categories = row
            .categories
            .iter()
            .filter_map(|value| category_from_string(value))
            .collect();
        let tier = match row.tier.as_str() {
            "premium" => Tier::Premium,
            "fast" => Tier::Fast,
            "free" => Tier::Free,
            _ => Tier::Balanced,
        };
        ModelAssessment {
            model_id: row.model_id,
            latency_p50: row.latency_p50,
            success_rate: row.success_rate,
            supports_vision: row.supports_vision,
            supports_tool_call: row.supports_tool_call,
            supports_structured_output: row.supports_structured_output,
            categories,
            tier,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{repo::fixtures, schema};

    #[test]
    fn assessment_row_round_trips_nullable_values_and_order() {
        let (_file, repo) = fixtures::repo().expect("repo");
        schema::ensure_assessment_tables(repo.db()).expect("schema");
        let row = AssessmentRow {
            id: "provider/model".into(),
            model_id: "model".into(),
            provider_id: "provider".into(),
            status: "working".into(),
            latency_p50: Some(812),
            success_rate: 0.75,
            categories: vec!["coding".into()],
            fitness_scores: BTreeMap::from([("coding".into(), 0.82)]),
            tier: "balanced".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
            ..Default::default()
        };
        repo.upsert_assessment(&row).expect("upsert");
        assert_eq!(
            repo.get_assessment("provider", "model")
                .expect("get")
                .expect("row"),
            row
        );
        assert_eq!(repo.list_assessments().expect("list").len(), 1);
        assert!(
            repo.get_assessment("provider", "missing")
                .expect("missing")
                .is_none()
        );
    }
}
