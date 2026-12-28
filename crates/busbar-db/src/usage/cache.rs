use super::*;
use crate::SqlExt;
use crate::repo::Repo;
use busbar_core::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

const DEFAULT_INPUT_PRICE_PER_MILLION: f64 = 3.0;
const CACHE_SAVINGS_DISCOUNT: f64 = 0.9;
const MAX_BREAKDOWN_GROUPS: usize = 50;
const CACHED_TOKENS_SQL: &str = "CASE WHEN tokens IS NOT NULL AND json_valid(tokens) THEN CAST(COALESCE(CAST(json_extract(tokens,'$.cached_tokens') AS INTEGER), CAST(json_extract(tokens,'$.cache_read_input_tokens') AS INTEGER), 0) AS INTEGER) ELSE 0 END";
const CACHE_CREATION_SQL: &str = "CASE WHEN tokens IS NOT NULL AND json_valid(tokens) AND CAST(COALESCE(CAST(json_extract(tokens,'$.cache_creation_input_tokens') AS INTEGER), CAST(json_extract(tokens,'$.cache_creation_tokens') AS INTEGER), 0) AS INTEGER)>0 THEN CAST(COALESCE(CAST(json_extract(tokens,'$.cache_creation_input_tokens') AS INTEGER), CAST(json_extract(tokens,'$.cache_creation_tokens') AS INTEGER), 0) AS INTEGER) WHEN tokens IS NOT NULL AND json_valid(tokens) AND promptTokens > CAST(COALESCE(CAST(json_extract(tokens,'$.cached_tokens') AS INTEGER), CAST(json_extract(tokens,'$.cache_read_input_tokens') AS INTEGER), 0) AS INTEGER) AND CAST(COALESCE(CAST(json_extract(tokens,'$.cached_tokens') AS INTEGER), CAST(json_extract(tokens,'$.cache_read_input_tokens') AS INTEGER), 0) AS INTEGER)>0 THEN promptTokens - CAST(COALESCE(CAST(json_extract(tokens,'$.cached_tokens') AS INTEGER), CAST(json_extract(tokens,'$.cache_read_input_tokens') AS INTEGER), 0) AS INTEGER) ELSE 0 END";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCacheMetrics {
    pub total_requests: i64,
    pub requests_with_cache_control: i64,
    pub total_input_tokens: i64,
    pub total_cached_tokens: i64,
    pub total_cache_creation_tokens: i64,
    pub tokens_saved: i64,
    pub estimated_cost_saved: f64,
    pub by_provider: BTreeMap<String, PromptCacheStats>,
    pub by_model: BTreeMap<String, PromptCacheStats>,
    pub last_updated: String,
    pub period: String,
    pub truncated_providers: usize,
    pub truncated_models: usize,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCacheStats {
    pub requests: i64,
    pub total_requests: i64,
    pub cached_requests: i64,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub cache_creation_tokens: i64,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheTrendPoint {
    pub timestamp: String,
    pub requests: i64,
    pub cached_requests: i64,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub cache_creation_tokens: i64,
}

#[derive(Default)]
struct CacheBucket {
    requests: i64,
    cached_requests: i64,
    input: i64,
    cached: i64,
    creation: i64,
}

impl CacheBucket {
    fn add(&mut self, input: i64, cached: i64, creation: i64) {
        self.requests += 1;
        self.input += input;
        self.cached += cached;
        self.creation += creation;
        self.cached_requests += i64::from(cached > 0 || creation > 0);
    }

    fn stats(&self) -> PromptCacheStats {
        PromptCacheStats {
            requests: self.requests,
            total_requests: self.requests,
            cached_requests: self.cached_requests,
            input_tokens: self.input,
            cached_tokens: self.cached,
            cache_creation_tokens: self.creation,
        }
    }
}

impl Repo {
    /// Aggregate cache analytics with the usageHistory SQL token parsing contract.
    pub fn get_prompt_cache_metrics(&self, window: &UsageWindow) -> Result<PromptCacheMetrics> {
        self.get_prompt_cache_metrics_with_pricing(window, |_, _| None)
    }

    pub fn get_prompt_cache_metrics_with_pricing(
        &self,
        window: &UsageWindow,
        price: impl Fn(&str, &str) -> Option<(f64, f64)>,
    ) -> Result<PromptCacheMetrics> {
        self.db().with(|c| {
            let predicate = if window.cutoff.is_some() { " WHERE timestamp >= ?" } else { "" };
            let args: Vec<&dyn rusqlite::ToSql> = window.cutoff.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
            let sql = format!("SELECT COALESCE(provider,'unknown'),COALESCE(model,'unknown'),COALESCE(promptTokens,0),{CACHED_TOKENS_SQL},{CACHE_CREATION_SQL} FROM usageHistory{predicate}");
            let mut stmt = c.prepare(&sql).db()?;
            let mut rows = stmt.query(args.as_slice()).db()?;
            let mut out = PromptCacheMetrics {
                last_updated: now_rfc3339(), period: window.period.clone(), ..Default::default()
            };
            let mut providers = BTreeMap::<String, CacheBucket>::new();
            let mut models = BTreeMap::<String, CacheBucket>::new();
            let mut pairs = HashMap::<(String, String), i64>::new();
            while let Some(row) = rows.next().db()? {
                let provider: String = row.get(0).db()?;
                let model: String = row.get(1).db()?;
                let input: i64 = row.get(2).db()?;
                let cached: i64 = row.get(3).db()?;
                let creation: i64 = row.get(4).db()?;
                out.total_requests += 1;
                out.total_input_tokens += input;
                out.total_cached_tokens += cached;
                out.total_cache_creation_tokens += creation;
                out.requests_with_cache_control += i64::from(cached > 0 || creation > 0);
                providers.entry(provider.clone()).or_default().add(input, cached, creation);
                models.entry(model.clone()).or_default().add(input, cached, creation);
                *pairs.entry((provider, model)).or_default() += cached;
            }
            out.tokens_saved = out.total_cached_tokens;
            let mut ranked = providers.into_iter().collect::<Vec<_>>();
            ranked.sort_by(|(ak, a), (bk, b)| b.cached.cmp(&a.cached).then_with(|| ak.cmp(bk)));
            out.truncated_providers = ranked.len().saturating_sub(MAX_BREAKDOWN_GROUPS);
            out.by_provider = ranked.into_iter().take(MAX_BREAKDOWN_GROUPS).map(|(k, v)| (k, v.stats())).collect();
            let mut ranked = models.into_iter().collect::<Vec<_>>();
            ranked.sort_by(|(ak, a), (bk, b)| b.cached.cmp(&a.cached).then_with(|| ak.cmp(bk)));
            out.truncated_models = ranked.len().saturating_sub(MAX_BREAKDOWN_GROUPS);
            out.by_model = ranked.into_iter().take(MAX_BREAKDOWN_GROUPS).map(|(k, v)| (k, v.stats())).collect();
            let mut dollars = 0.0;
            for ((provider, model), cached) in pairs {
                if cached <= 0 { continue; }
                let (input_price, cached_price) = price(&provider, &model).unwrap_or((0.0, 0.0));
                let mut diff = input_price - cached_price;
                if diff <= 0.0 { diff = input_price * CACHE_SAVINGS_DISCOUNT; }
                if diff <= 0.0 { diff = DEFAULT_INPUT_PRICE_PER_MILLION * CACHE_SAVINGS_DISCOUNT; }
                dollars += (cached as f64 / 1_000_000.0) * diff;
            }
            if dollars <= 0.0 {
                dollars = (out.total_cached_tokens as f64 / 1_000_000.0) * DEFAULT_INPUT_PRICE_PER_MILLION * CACHE_SAVINGS_DISCOUNT;
            }
            out.estimated_cost_saved = (dollars * 100.0).round() / 100.0;
            Ok(out)
        })
    }

    /// Read hourly cache trend; unbounded windows intentionally have no trend.
    pub fn get_prompt_cache_trend(&self, window: &UsageWindow) -> Result<Vec<CacheTrendPoint>> {
        let Some(cutoff) = window.cutoff.as_deref() else {
            return Ok(Vec::new());
        };
        self.db().with(|c| {
            let sql = format!("SELECT substr(timestamp,1,13)||':00:00Z',COUNT(*),SUM(CASE WHEN ({CACHED_TOKENS_SQL})>0 OR ({CACHE_CREATION_SQL})>0 THEN 1 ELSE 0 END),COALESCE(SUM(promptTokens),0),COALESCE(SUM({CACHED_TOKENS_SQL}),0),COALESCE(SUM({CACHE_CREATION_SQL}),0) FROM usageHistory WHERE timestamp >= ? GROUP BY 1 ORDER BY 1");
            let mut stmt = c.prepare(&sql).db()?;
            let rows = stmt.query_map([cutoff], |r| Ok(CacheTrendPoint {
                timestamp: r.get(0)?, requests: r.get(1)?, cached_requests: r.get(2)?,
                input_tokens: r.get(3)?, cached_tokens: r.get(4)?, cache_creation_tokens: r.get(5)?,
            })).db()?;
            rows.collect::<rusqlite::Result<Vec<_>>>().db()
        })
    }

    /// Sum cache-read and effective input tokens for rows that represent cache hits.
    pub fn get_usage_cache_hit_totals_since(&self, since: &str) -> Result<(i64, i64)> {
        self.db().with(|c| c.query_row("WITH raw AS (SELECT COALESCE(promptTokens,0) pc, CASE WHEN json_valid(tokens) THEN COALESCE(CAST(json_extract(tokens,'$.cached_tokens') AS INTEGER),0) ELSE 0 END cp, CASE WHEN json_valid(tokens) THEN COALESCE(CAST(json_extract(tokens,'$.cache_read_input_tokens') AS INTEGER),0) ELSE 0 END cr, CASE WHEN json_valid(tokens) THEN COALESCE(CAST(json_extract(tokens,'$.cache_creation_input_tokens') AS INTEGER),0) ELSE 0 END cw, CASE WHEN json_valid(tokens) THEN COALESCE(CAST(json_extract(tokens,'$.prompt_tokens') AS INTEGER),0) ELSE 0 END pj FROM usageHistory WHERE timestamp >= ?), resolved AS (SELECT CASE WHEN cp != 0 THEN cp ELSE cr END cached, CASE WHEN pc != 0 THEN pc ELSE pj END prompt, cw creation FROM raw), counted AS (SELECT cached,prompt,creation FROM resolved WHERE cached>0 AND prompt>0 AND NOT(cached=prompt AND creation<=0)) SELECT COALESCE(SUM(cached),0),COALESCE(SUM(MAX(prompt,cached+creation)),0) FROM counted", [since], |r| Ok((r.get(0)?, r.get(1)?))).db())
    }
}
