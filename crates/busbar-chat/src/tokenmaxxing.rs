//! Tokenmaxxing combo ordering (Go `tokenmaxxing.go`): spend the provider whose quota is
//! plentiful against how soon it resets first.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use parking_lot::Mutex;

use crate::quota::{QuotaWindow, cached_connection_quota_windows};

const CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_CACHE_ENTRIES: usize = 500;
type ScoreCache = Mutex<HashMap<String, (Option<f64>, Instant)>>;
static CACHE: std::sync::LazyLock<ScoreCache> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Resets the in-memory score cache.
pub fn clear_tokenmaxxing_cache() {
    CACHE.lock().clear();
}

/// Scores one connection's quota windows: remaining percentage of the anchor window (the latest
/// monthly reset, else the latest reset) per day until that reset. An exhausted window scores 0;
/// no usable window scores `None`.
pub fn score_quotas(quotas: &[QuotaWindow], now: DateTime<Utc>) -> Option<f64> {
    let mut valid: Vec<(&QuotaWindow, f64)> = Vec::new();
    for quota in quotas {
        let remaining = quota
            .remaining_percentage
            .or_else(|| match (quota.used, quota.total) {
                (Some(used), Some(total)) if total > 0.0 => {
                    Some(((total - used) / total * 100.0).max(0.0))
                }
                _ => None,
            });
        if quota.unlimited {
            continue;
        }
        let Some(remaining) = remaining.filter(|value| value.is_finite()) else {
            continue;
        };
        if remaining <= 0.0 {
            return Some(0.0);
        }
        valid.push((quota, remaining));
    }
    if valid.is_empty() {
        return None;
    }
    let with_reset: Vec<&(&QuotaWindow, f64)> = valid
        .iter()
        .filter(|(quota, _)| quota.reset_at.is_some())
        .collect();
    let later = |best: Option<&&(&QuotaWindow, f64)>, candidate: &&(&QuotaWindow, f64)| {
        best.is_none_or(|best| candidate.0.reset_at > best.0.reset_at)
    };
    let mut anchor: Option<&(&QuotaWindow, f64)> = None;
    for entry in &with_reset {
        if entry.0.name.to_ascii_lowercase().contains("month") && later(anchor.as_ref(), entry) {
            anchor = Some(entry);
        }
    }
    if anchor.is_none() {
        for entry in &with_reset {
            if later(anchor.as_ref(), entry) {
                anchor = Some(entry);
            }
        }
    }
    let min_finite = valid
        .iter()
        .map(|(_, remaining)| *remaining)
        .fold(f64::INFINITY, f64::min);
    let Some((quota, anchor_remaining)) = anchor else {
        return Some(min_finite / 30.0);
    };
    let reset = quota.reset_at?;
    let days = ((reset - now).num_milliseconds() as f64 / 3_600_000.0 / 24.0).max(1.0 / 24.0);
    Some(anchor_remaining.min(min_finite) / days)
}

/// Ranks models by score: positive scores first (highest wins), unknown next, exhausted last;
/// stable within a rank.
pub fn order_by_tokenmaxxing_scores(
    models: &[String],
    scores: &HashMap<String, Option<f64>>,
) -> Vec<String> {
    let mut order = models.to_vec();
    if order.len() <= 1 {
        return order;
    }
    let rank = |model: &str| match scores.get(model).copied().flatten() {
        None => 0.5,
        Some(score) if score <= 0.0 => 0.0,
        Some(score) => 1.0 + score,
    };
    order.sort_by(|a, b| rank(b).total_cmp(&rank(a)));
    order
}

/// Orders a combo's models by their providers' best connection score, one connection read per
/// provider and a 60s cache per model.
pub fn apply_tokenmaxxing_routing(repo: &busbar_db::repo::Repo, models: &[String]) -> Vec<String> {
    if models.len() <= 1 {
        return models.to_vec();
    }
    let now = Utc::now();
    let mut scores: HashMap<String, Option<f64>> = HashMap::new();
    let mut by_provider: HashMap<String, Vec<&String>> = HashMap::new();
    for model in models {
        match model.split_once('/') {
            Some((prefix, _)) => by_provider
                .entry(busbar_providers::models::resolve_provider_alias(prefix).to_owned())
                .or_default()
                .push(model),
            None => {
                scores.insert(model.clone(), None);
            }
        }
    }
    for (provider, group) in by_provider {
        {
            let cache = CACHE.lock();
            let fresh: Option<Vec<Option<f64>>> = group
                .iter()
                .map(|model| {
                    cache
                        .get(*model)
                        .filter(|(_, fetched)| fetched.elapsed() < CACHE_TTL)
                        .map(|(score, _)| *score)
                })
                .collect();
            if let Some(fresh) = fresh {
                scores.extend(group.iter().map(|model| (*model).clone()).zip(fresh));
                continue;
            }
        }
        let mut best: Option<f64> = None;
        for connection in repo
            .get_provider_connections_in_scope(&provider, true, None)
            .unwrap_or_default()
        {
            if let Some(score) =
                score_quotas(&cached_connection_quota_windows(&connection, now), now)
            {
                best = Some(best.map_or(score, |prior| prior.max(score)));
            }
        }
        let mut cache = CACHE.lock();
        for model in group {
            if cache.len() >= MAX_CACHE_ENTRIES {
                cache.clear();
            }
            cache.insert(model.clone(), (best, Instant::now()));
            scores.insert(model.clone(), best);
        }
    }
    order_by_tokenmaxxing_scores(models, &scores)
}
