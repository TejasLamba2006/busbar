use super::*;
use crate::SqlExt;
use crate::repo::Repo;
use busbar_core::Result;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionAnalyticsRecord {
    pub timestamp: String,
    pub provider: String,
    pub model: String,
    pub mode: String,
    pub original_tokens: i64,
    pub compressed_tokens: i64,
    pub tokens_saved: i64,
    pub duration_ms: i64,
    pub request_id: String,
    pub actual_prompt_tokens: i64,
    pub actual_completion_tokens: i64,
    pub actual_total_tokens: i64,
    pub actual_cache_read_tokens: i64,
    pub actual_cache_write_tokens: i64,
    pub estimated_usd_saved: f64,
    pub skip_reason: String,
    pub rtk_category_counts: String,
}
pub type PriceFn = dyn Fn(&str, &str) -> Option<f64>;

/// Go `pricing.GetPricingForModel(..).InputPer1M`: the table rate a request's saved tokens are valued at.
pub(crate) fn table_input_price(provider: &str, model: &str) -> Option<f64> {
    busbar_policy::pricing::get_pricing_for_model(provider, model).map(|p| p.input_per_1m)
}

/// Go `InsertCompressionAnalytics`: stamps time and mode, and values the saved tokens when the
/// caller gave no dollar figure.
pub(crate) fn insert_compression_row(
    c: &rusqlite::Connection,
    rec: &CompressionAnalyticsRecord,
    price: &PriceFn,
) -> Result<()> {
    let timestamp = if rec.timestamp.is_empty() {
        now_rfc3339()
    } else {
        rec.timestamp.clone()
    };
    let mode = if rec.mode.is_empty() {
        "rtk"
    } else {
        rec.mode.as_str()
    };
    let estimated = if rec.estimated_usd_saved <= 0.0 && rec.tokens_saved > 0 {
        (rec.tokens_saved as f64 / 1_000_000.0
            * price(&rec.provider, &rec.model)
                .filter(|n| *n > 0.0)
                .unwrap_or(DEFAULT_INPUT_PRICE_PER_MILLION)
            * 100.0)
            .round()
            / 100.0
    } else {
        rec.estimated_usd_saved
    };
    c.execute("INSERT INTO compressionAnalytics(timestamp,provider,model,mode,originalTokens,compressedTokens,tokensSaved,durationMs,requestId,actualPromptTokens,actualCompletionTokens,actualTotalTokens,actualCacheReadTokens,actualCacheWriteTokens,estimatedUsdSaved,skipReason,rtkCategoryCounts) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",params![timestamp,rec.provider,rec.model,mode,rec.original_tokens,rec.compressed_tokens,rec.tokens_saved,rec.duration_ms,rec.request_id,rec.actual_prompt_tokens,rec.actual_completion_tokens,rec.actual_total_tokens,rec.actual_cache_read_tokens,rec.actual_cache_write_tokens,estimated,rec.skip_reason,rec.rtk_category_counts]).db().map(|_| ())
}
const MAX_BREAKDOWN_GROUPS: i64 = 50;
const DEFAULT_INPUT_PRICE_PER_MILLION: f64 = 3.0;
fn is_zero_i64(n: &i64) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionModeStats {
    pub count: i64,
    pub tokens_saved: i64,
    pub avg_savings_pct: f64,
    #[serde(skip_serializing_if = "is_zero_i64")]
    pub skipped: i64,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionProviderStats {
    pub count: i64,
    pub tokens_saved: i64,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionModelStats {
    pub count: i64,
    pub tokens_saved: i64,
    pub avg_savings_pct: f64,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionHourBucket {
    pub hour: String,
    pub count: i64,
    pub tokens_saved: i64,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionTopSaver {
    pub request_id: String,
    pub timestamp: String,
    pub provider: String,
    pub model: String,
    pub mode: String,
    pub original_tokens: i64,
    pub compressed_tokens: i64,
    pub tokens_saved: i64,
    pub savings_pct: f64,
    pub duration_ms: i64,
    pub estimated_usd: f64,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionRealUsage {
    pub requests_with_receipts: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub estimated_usd_saved: f64,
    pub by_source: BTreeMap<String, i64>,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionAnalyticsSummary {
    pub total_requests: i64,
    pub total_tokens_saved: i64,
    pub avg_savings_pct: f64,
    pub avg_duration_ms: i64,
    pub by_mode: BTreeMap<String, CompressionModeStats>,
    pub by_provider: BTreeMap<String, CompressionProviderStats>,
    pub by_model: BTreeMap<String, CompressionModelStats>,
    pub trend: Vec<CompressionHourBucket>,
    pub total_skipped: i64,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub by_skip_reason: BTreeMap<String, i64>,
    pub period: String,
    pub truncated_providers: usize,
    pub truncated_models: usize,
    pub validation_fallbacks: i64,
    pub real_usage: CompressionRealUsage,
    pub roi_tokens_per_ms: f64,
    pub top_savers: Vec<CompressionTopSaver>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub by_rtk_category: BTreeMap<String, CompressionRTKCategoryStats>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompressionRTKCategoryStats {
    pub count: i64,
    pub tokens_saved: i64,
    pub compressed_outputs: i64,
}

impl Repo {
    /// Insert compression telemetry with caller-owned model pricing.
    pub fn insert_compression_analytics(
        &self,
        rec: &CompressionAnalyticsRecord,
        price: &PriceFn,
    ) -> Result<()> {
        self.db()
            .with(|c| insert_compression_row(c, rec, price))
    }

    /// Aggregate stored telemetry, falling back to usageHistory if window has none.
    pub fn get_compression_analytics_summary(
        &self,
        window: &UsageWindow,
        price: &PriceFn,
    ) -> Result<CompressionAnalyticsSummary> {
        self.db().with(|c|{
            let predicate=if window.cutoff.is_some(){" WHERE timestamp >= ?"}else{""};
            let args:Vec<&dyn rusqlite::ToSql>=window.cutoff.iter().map(|s|s as &dyn rusqlite::ToSql).collect();
            let count:i64=c.query_row(&format!("SELECT COUNT(*) FROM compressionAnalytics{predicate}"),args.as_slice(),|r|r.get(0)).db()?;
            if count==0{return compression_history_backfill(c,window,price);}
            let mut out=CompressionAnalyticsSummary{period:window.period.clone(),..Default::default()};
            let sql=format!("SELECT COUNT(*),COALESCE(SUM(tokensSaved),0),COALESCE(AVG(CASE WHEN originalTokens>0 THEN tokensSaved*100.0/originalTokens ELSE 0 END),0),COALESCE(AVG(durationMs),0),COALESCE(SUM(CASE WHEN skipReason IS NOT NULL AND skipReason!='' THEN 1 ELSE 0 END),0) FROM compressionAnalytics{predicate}");
            (out.total_requests,out.total_tokens_saved,out.avg_savings_pct,out.avg_duration_ms,out.total_skipped)=c.query_row(&sql,args.as_slice(),|r|Ok((r.get(0)?,r.get(1)?,r.get::<_,f64>(2)?.round(),r.get::<_,f64>(3)?.round() as i64,r.get(4)?))).db()?;
            let mut stmt=c.prepare(&format!("SELECT mode,COUNT(*),COALESCE(SUM(tokensSaved),0),COALESCE(AVG(CASE WHEN originalTokens>0 THEN tokensSaved*100.0/originalTokens ELSE 0 END),0),COALESCE(SUM(CASE WHEN skipReason IS NOT NULL AND skipReason!='' THEN 1 ELSE 0 END),0) FROM compressionAnalytics{predicate} GROUP BY mode")).db()?;
            for row in stmt.query_map(args.as_slice(),|r|Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,i64>(2)?,r.get::<_,f64>(3)?.round(),r.get::<_,i64>(4)?))).db()?{let(m,n,s,p,k)=row.db()?;out.by_mode.insert(m,CompressionModeStats{count:n,tokens_saved:s,avg_savings_pct:p,skipped:k});}
            out.by_provider=ranked_provider_groups(c,"provider",predicate,args.as_slice(),&mut out.truncated_providers)?;
            out.by_model=ranked_model_groups(c,predicate,args.as_slice(),&mut out.truncated_models)?;
            if window.cutoff.is_some(){let mut stmt=c.prepare(&format!("SELECT substr(timestamp,1,13)||':00:00Z',COUNT(*),SUM(tokensSaved) FROM compressionAnalytics{predicate} GROUP BY 1 ORDER BY 1")).db()?;for row in stmt.query_map(args.as_slice(),|r|Ok(CompressionHourBucket{hour:r.get(0)?,count:r.get(1)?,tokens_saved:r.get(2)?})).db()?{out.trend.push(row.db()?);}}
            let mut stmt=c.prepare(&format!("SELECT COALESCE(requestId,''),timestamp,COALESCE(provider,'unknown'),COALESCE(model,'unknown'),COALESCE(mode,'rtk'),originalTokens,compressedTokens,tokensSaved,CASE WHEN originalTokens>0 THEN tokensSaved*100.0/originalTokens ELSE 0 END,durationMs,COALESCE(estimatedUsdSaved,0) FROM compressionAnalytics{predicate} ORDER BY tokensSaved DESC LIMIT 10")).db()?;
            for row in stmt.query_map(args.as_slice(),|r|Ok(CompressionTopSaver{request_id:r.get(0)?,timestamp:r.get(1)?,provider:r.get(2)?,model:r.get(3)?,mode:r.get(4)?,original_tokens:r.get(5)?,compressed_tokens:r.get(6)?,tokens_saved:r.get(7)?,savings_pct:r.get::<_,f64>(8)?.round(),duration_ms:r.get(9)?,estimated_usd:r.get(10)?})).db()?{out.top_savers.push(row.db()?);}
            enrich_compression_summary(c,window,&mut out,price)?;Ok(out)
        })
    }
}

fn ranked_provider_groups(
    c: &Connection,
    column: &str,
    predicate: &str,
    args: &[&dyn rusqlite::ToSql],
    truncated: &mut usize,
) -> Result<BTreeMap<String, CompressionProviderStats>> {
    let and_predicate = predicate.replace(" WHERE ", " AND ");
    let sql = format!(
        "SELECT COALESCE({column},'unknown'),COUNT(*),COALESCE(SUM(tokensSaved),0) FROM compressionAnalytics WHERE {column} IS NOT NULL AND {column}!=''{and_predicate} GROUP BY {column} ORDER BY 3 DESC LIMIT {MAX_BREAKDOWN_GROUPS}"
    );
    let mut stmt = c.prepare(&sql).db()?;
    let rows = stmt
        .query_map(args, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .db()?;
    let mut groups = BTreeMap::new();
    for row in rows {
        let (k, n, s) = row.db()?;
        groups.insert(
            k,
            CompressionProviderStats {
                count: n,
                tokens_saved: s,
            },
        );
    }
    if groups.len() as i64 == MAX_BREAKDOWN_GROUPS {
        let total:i64=c.query_row(&format!("SELECT COUNT(*) FROM (SELECT {column} FROM compressionAnalytics WHERE {column} IS NOT NULL AND {column}!=''{and_predicate} GROUP BY {column})"),args,|r|r.get(0)).db()?;
        *truncated = total.saturating_sub(groups.len() as i64) as usize;
    }
    Ok(groups)
}
fn ranked_model_groups(
    c: &Connection,
    predicate: &str,
    args: &[&dyn rusqlite::ToSql],
    truncated: &mut usize,
) -> Result<BTreeMap<String, CompressionModelStats>> {
    let and_predicate = predicate.replace(" WHERE ", " AND ");
    let sql = format!(
        "SELECT COALESCE(model,'unknown'),COUNT(*),COALESCE(SUM(tokensSaved),0),COALESCE(AVG(CASE WHEN originalTokens>0 THEN tokensSaved*100.0/originalTokens ELSE 0 END),0) FROM compressionAnalytics WHERE model IS NOT NULL AND model!=''{and_predicate} GROUP BY model ORDER BY 3 DESC LIMIT {MAX_BREAKDOWN_GROUPS}"
    );
    let mut stmt = c.prepare(&sql).db()?;
    let rows = stmt
        .query_map(args, |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, f64>(3)?,
            ))
        })
        .db()?;
    let mut groups = BTreeMap::new();
    for row in rows {
        let (k, n, s, p) = row.db()?;
        groups.insert(
            k,
            CompressionModelStats {
                count: n,
                tokens_saved: s,
                avg_savings_pct: p.round(),
            },
        );
    }
    if groups.len() as i64 == MAX_BREAKDOWN_GROUPS {
        let total:i64=c.query_row(&format!("SELECT COUNT(*) FROM (SELECT model FROM compressionAnalytics WHERE model IS NOT NULL AND model!=''{and_predicate} GROUP BY model)"),args,|r|r.get(0)).db()?;
        *truncated = total.saturating_sub(groups.len() as i64) as usize;
    }
    Ok(groups)
}

fn compression_history_backfill(
    c: &Connection,
    window: &UsageWindow,
    price: &PriceFn,
) -> Result<CompressionAnalyticsSummary> {
    let predicate = if window.cutoff.is_some() {
        " AND timestamp >= ?"
    } else {
        ""
    };
    let args: Vec<&dyn rusqlite::ToSql> = window
        .cutoff
        .iter()
        .map(|s| s as &dyn rusqlite::ToSql)
        .collect();
    let filter = "tokens IS NOT NULL AND json_valid(tokens) AND CAST(COALESCE(json_extract(tokens,'$.saved_tokens'),0) AS INTEGER)>0";
    let sql = format!(
        "SELECT COUNT(*),COALESCE(SUM(CAST(json_extract(tokens,'$.saved_tokens') AS INTEGER)),0),COALESCE(AVG(CAST(COALESCE(json_extract(tokens,'$.saved_percent'),0) AS REAL)),0) FROM usageHistory WHERE {filter}{predicate}"
    );
    let (count, saved, pct): (i64, i64, f64) = c
        .query_row(&sql, args.as_slice(), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .db()?;
    let mut out = CompressionAnalyticsSummary {
        total_requests: count,
        total_tokens_saved: saved,
        avg_savings_pct: pct.round(),
        avg_duration_ms: 25,
        period: window.period.clone(),
        ..Default::default()
    };
    if count > 0 {
        out.by_mode.insert(
            "rtk".into(),
            CompressionModeStats {
                count,
                tokens_saved: saved,
                avg_savings_pct: out.avg_savings_pct,
                ..Default::default()
            },
        );
    }
    let providers = format!(
        "SELECT COALESCE(provider,'unknown'),COUNT(*),SUM(CAST(json_extract(tokens,'$.saved_tokens') AS INTEGER)) FROM usageHistory WHERE {filter}{predicate} GROUP BY provider ORDER BY 3 DESC LIMIT {MAX_BREAKDOWN_GROUPS}"
    );
    let mut stmt = c.prepare(&providers).db()?;
    for row in stmt
        .query_map(args.as_slice(), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .db()?
    {
        let (k, n, s) = row.db()?;
        out.by_provider.insert(
            k,
            CompressionProviderStats {
                count: n,
                tokens_saved: s,
            },
        );
    }
    let models = format!(
        "SELECT COALESCE(model,'unknown'),COUNT(*),SUM(CAST(json_extract(tokens,'$.saved_tokens') AS INTEGER)),COALESCE(AVG(CASE WHEN CAST(COALESCE(json_extract(tokens,'$.original_input_tokens'),promptTokens) AS INTEGER)>0 THEN CAST(json_extract(tokens,'$.saved_tokens') AS REAL)*100/CAST(COALESCE(json_extract(tokens,'$.original_input_tokens'),promptTokens) AS INTEGER) ELSE 0 END),0) FROM usageHistory WHERE {filter}{predicate} GROUP BY model ORDER BY 3 DESC LIMIT {MAX_BREAKDOWN_GROUPS}"
    );
    let mut stmt = c.prepare(&models).db()?;
    for row in stmt
        .query_map(args.as_slice(), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, f64>(3)?,
            ))
        })
        .db()?
    {
        let (k, n, s, p) = row.db()?;
        out.by_model.insert(
            k,
            CompressionModelStats {
                count: n,
                tokens_saved: s,
                avg_savings_pct: p.round(),
            },
        );
    }
    out.real_usage.requests_with_receipts = count;
    let mut dollars = 0.0;
    let mut stmt=c.prepare(&format!("SELECT COALESCE(provider,'unknown'),COALESCE(model,'unknown'),SUM(CAST(json_extract(tokens,'$.saved_tokens') AS INTEGER)) FROM usageHistory WHERE {filter}{predicate} GROUP BY provider,model HAVING SUM(CAST(json_extract(tokens,'$.saved_tokens') AS INTEGER))>0")).db()?;
    for row in stmt
        .query_map(args.as_slice(), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })
        .db()?
    {
        let (p, m, n) = row.db()?;
        dollars += n as f64 / 1_000_000.0
            * price(&p, &m)
                .filter(|v| *v > 0.0)
                .unwrap_or(DEFAULT_INPUT_PRICE_PER_MILLION);
    }
    out.real_usage.estimated_usd_saved = (dollars * 100.0).round() / 100.0;
    if count > 0 {
        out.roi_tokens_per_ms = (saved as f64 / (count as f64 * 25.0) * 10.0).round() / 10.0;
    }
    let top = format!(
        "SELECT CAST(id AS TEXT),timestamp,COALESCE(provider,'unknown'),COALESCE(model,'unknown'),'rtk',CAST(COALESCE(json_extract(tokens,'$.original_input_tokens'),promptTokens) AS INTEGER),CAST(COALESCE(json_extract(tokens,'$.compressed_input_tokens'),promptTokens) AS INTEGER),CAST(json_extract(tokens,'$.saved_tokens') AS INTEGER),CAST(COALESCE(json_extract(tokens,'$.saved_percent'),0) AS REAL),25 FROM usageHistory WHERE {filter}{predicate} ORDER BY CAST(json_extract(tokens,'$.saved_tokens') AS INTEGER) DESC LIMIT 10"
    );
    let mut stmt = c.prepare(&top).db()?;
    for row in stmt
        .query_map(args.as_slice(), |r| {
            Ok(CompressionTopSaver {
                request_id: r.get(0)?,
                timestamp: r.get(1)?,
                provider: r.get(2)?,
                model: r.get(3)?,
                mode: r.get(4)?,
                original_tokens: r.get(5)?,
                compressed_tokens: r.get(6)?,
                tokens_saved: r.get(7)?,
                savings_pct: r.get::<_, f64>(8)?.round(),
                duration_ms: r.get(9)?,
                estimated_usd: 0.0,
            })
        })
        .db()?
    {
        let mut saver = row.db()?;
        saver.estimated_usd = (saver.tokens_saved as f64 / 1_000_000.0
            * price(&saver.provider, &saver.model)
                .filter(|v| *v > 0.0)
                .unwrap_or(DEFAULT_INPUT_PRICE_PER_MILLION)
            * 100.0)
            .round()
            / 100.0;
        out.top_savers.push(saver);
    }
    if window.cutoff.is_some() {
        let trend = format!(
            "SELECT substr(timestamp,1,13)||':00:00Z',COUNT(*),SUM(CAST(json_extract(tokens,'$.saved_tokens') AS INTEGER)) FROM usageHistory WHERE {filter}{predicate} GROUP BY 1 ORDER BY 1"
        );
        let mut stmt = c.prepare(&trend).db()?;
        for row in stmt
            .query_map(args.as_slice(), |r| {
                Ok(CompressionHourBucket {
                    hour: r.get(0)?,
                    count: r.get(1)?,
                    tokens_saved: r.get(2)?,
                })
            })
            .db()?
        {
            out.trend.push(row.db()?);
        }
    }
    Ok(out)
}
fn enrich_compression_summary(
    c: &Connection,
    window: &UsageWindow,
    out: &mut CompressionAnalyticsSummary,
    _price: &PriceFn,
) -> Result<()> {
    let predicate = if window.cutoff.is_some() {
        " WHERE timestamp >= ?"
    } else {
        ""
    };
    let args: Vec<&dyn rusqlite::ToSql> = window
        .cutoff
        .iter()
        .map(|s| s as &dyn rusqlite::ToSql)
        .collect();
    let mut stmt=c.prepare(&format!("SELECT skipReason,rtkCategoryCounts,actualPromptTokens,actualCompletionTokens,actualTotalTokens,actualCacheReadTokens,actualCacheWriteTokens,estimatedUsdSaved,provider,model,tokensSaved FROM compressionAnalytics{predicate}")).db()?;
    let mut sources = BTreeMap::new();
    for row in stmt
        .query_map(args.as_slice(), |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, f64>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, i64>(10)?,
            ))
        })
        .db()?
    {
        let (skip, raw, p, co, total, read, write, usd, provider, model, saved) = row.db()?;
        if let Some(reason) = skip.filter(|s| !s.is_empty()) {
            *out.by_skip_reason.entry(reason).or_default() += 1;
        }
        if p > 0 || total > 0 {
            out.real_usage.requests_with_receipts += 1;
            out.real_usage.prompt_tokens += p;
            out.real_usage.completion_tokens += co;
            out.real_usage.total_tokens += total;
            out.real_usage.cache_read_tokens += read;
            out.real_usage.cache_write_tokens += write;
            out.real_usage.estimated_usd_saved += usd;
            *sources
                .entry(format!(
                    "{}|{}",
                    provider.as_deref().unwrap_or("unknown"),
                    model.as_deref().unwrap_or("unknown")
                ))
                .or_default() += saved;
        }
        if let Some(raw) = raw.filter(|s| !s.is_empty())
            && let Ok(stats) =
                serde_json::from_str::<BTreeMap<String, CompressionRTKCategoryStats>>(&raw)
        {
            for (k, v) in stats {
                let a = out.by_rtk_category.entry(k).or_default();
                a.count += v.count;
                a.tokens_saved += v.tokens_saved;
                a.compressed_outputs += v.compressed_outputs;
            }
        }
    }
    out.real_usage.by_source = sources;
    Ok(())
}
pub fn classify_historical_mode(data: &str, saved: i64) -> &'static str {
    let c = data.contains("terse caveman") || data.contains("Caveman");
    let a = data.contains("ADHD") || data.contains("action-first");
    let p = data.contains("ponytail") || data.contains("Ponytail");
    if (c || a || p) && saved > 0 {
        "stacked"
    } else if c {
        "caveman"
    } else if a {
        "adhd"
    } else if p {
        "ponytail"
    } else if saved > 0 {
        "rtk"
    } else {
        "none"
    }
}

pub fn backfill_compression_analytics(repo: &Repo, price: &PriceFn) -> Result<()> {
    repo.db().with(|c|{let done:Option<String>=c.query_row("SELECT value FROM _meta WHERE key='migration_compression_backfill_done'",[],|r|r.get(0)).optional().db()?;if done.as_deref()==Some("true"){return Ok(());}let tx=c.unchecked_transaction().db()?;
    let mut stmt=tx.prepare("SELECT id,timestamp,COALESCE(provider,'unknown'),COALESCE(model,''),data,CAST(COALESCE(json_extract(data,'$.tokens.original_input_tokens'),0) AS INTEGER),CAST(COALESCE(json_extract(data,'$.tokens.compressed_input_tokens'),0) AS INTEGER),CAST(COALESCE(json_extract(data,'$.tokens.saved_tokens'),0) AS INTEGER),CAST(COALESCE(json_extract(data,'$.latency.total'),0) AS INTEGER),CAST(COALESCE(json_extract(data,'$.tokens.prompt_tokens'),0) AS INTEGER),CAST(COALESCE(json_extract(data,'$.tokens.completion_tokens'),0) AS INTEGER),CAST(COALESCE(json_extract(data,'$.tokens.cached_tokens'),0) AS INTEGER),CAST(COALESCE(json_extract(data,'$.tokens.cache_creation_input_tokens'),0) AS INTEGER) FROM requestDetails WHERE data IS NOT NULL AND json_valid(data) AND CAST(COALESCE(json_extract(data,'$.tokens.saved_tokens'),0) AS INTEGER)>0").db()?;let rows=stmt.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,i64>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?,r.get::<_,i64>(8)?,r.get::<_,i64>(9)?,r.get::<_,i64>(10)?,r.get::<_,i64>(11)?,r.get::<_,i64>(12)?))).db()?;let rows=rows.collect::<rusqlite::Result<Vec<_>>>().db()?;drop(stmt);
    for(id,ts,provider,model,data,orig,compressed,saved,duration,prompt,completion,read,write)in rows{if tx.query_row("SELECT EXISTS(SELECT 1 FROM compressionAnalytics WHERE requestId=?)",[&id],|r|r.get::<_,i64>(0)).db()?>0{continue;}let mode=classify_historical_mode(&data,saved);let usd=(saved as f64/1_000_000.0*price(&provider,&model).filter(|v|*v>0.0).unwrap_or(DEFAULT_INPUT_PRICE_PER_MILLION)*100.0).round()/100.0;tx.execute("INSERT INTO compressionAnalytics(timestamp,provider,model,mode,originalTokens,compressedTokens,tokensSaved,durationMs,requestId,actualPromptTokens,actualCompletionTokens,actualTotalTokens,actualCacheReadTokens,actualCacheWriteTokens,estimatedUsdSaved,skipReason) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?, '')",params![ts,provider,model,mode,orig,compressed,saved,duration,id,prompt,completion,prompt+completion,read,write,usd]).db()?;}
    let mut stmt=tx.prepare("SELECT timestamp,COALESCE(provider,'unknown'),COALESCE(model,'unknown'),CAST(COALESCE(json_extract(tokens,'$.original_input_tokens'),promptTokens) AS INTEGER),CAST(COALESCE(json_extract(tokens,'$.compressed_input_tokens'),promptTokens) AS INTEGER),CAST(COALESCE(json_extract(tokens,'$.saved_tokens'),0) AS INTEGER),COALESCE(promptTokens,0),COALESCE(completionTokens,0),CAST(COALESCE(json_extract(tokens,'$.cached_tokens'),0) AS INTEGER),CAST(COALESCE(json_extract(tokens,'$.cache_creation_input_tokens'),0) AS INTEGER) FROM usageHistory WHERE tokens IS NOT NULL AND json_valid(tokens) AND CAST(COALESCE(json_extract(tokens,'$.saved_tokens'),0) AS INTEGER)>0").db()?;let rows=stmt.query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,i64>(4)?,r.get::<_,i64>(5)?,r.get::<_,i64>(6)?,r.get::<_,i64>(7)?,r.get::<_,i64>(8)?,r.get::<_,i64>(9)?))).db()?;let rows=rows.collect::<rusqlite::Result<Vec<_>>>().db()?;drop(stmt);
    for(ts,provider,model,orig,compressed,saved,prompt,completion,read,write)in rows{if tx.query_row("SELECT EXISTS(SELECT 1 FROM compressionAnalytics WHERE timestamp=? AND provider=? AND tokensSaved=?)",params![ts,provider,saved],|r|r.get::<_,i64>(0)).db()?>0{continue;}let usd=(saved as f64/1_000_000.0*price(&provider,&model).filter(|v|*v>0.0).unwrap_or(DEFAULT_INPUT_PRICE_PER_MILLION)*100.0).round()/100.0;tx.execute("INSERT INTO compressionAnalytics(timestamp,provider,model,mode,originalTokens,compressedTokens,tokensSaved,durationMs,requestId,actualPromptTokens,actualCompletionTokens,actualTotalTokens,actualCacheReadTokens,actualCacheWriteTokens,estimatedUsdSaved,skipReason) VALUES(?,?,?,'stacked',?,?,?,25,'',?,?,?,?,?,?, '')",params![ts,provider,model,orig,compressed,saved,prompt,completion,prompt+completion,read,write,usd]).db()?;}
    tx.execute("INSERT INTO _meta(key,value) VALUES('migration_compression_backfill_done','true') ON CONFLICT(key) DO UPDATE SET value=excluded.value",[]).db()?;tx.commit().db()})
}
