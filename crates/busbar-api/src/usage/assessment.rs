//! Connection assessment engine (Go `internal/assessment`): probes provider/model pairs through a
//! caller-supplied transport, categorizes what each model is good at, and self-heals breaker state
//! from measured verdicts. Engine only: transport and persistence are traits the handler wires.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use busbar_db::repo::AssessmentRow;
use busbar_policy::assessment::{Categorizer, ModelAssessment};
use serde::Serialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Working,
    Broken,
    RateLimited,
    Timeout,
    AuthError,
    Unknown,
}

impl Status {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Broken => "broken",
            Self::RateLimited => "rate_limited",
            Self::Timeout => "timeout",
            Self::AuthError => "auth_error",
            Self::Unknown => "unknown",
        }
    }
}

/// How many probes one assessment sends and how large they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Level {
    Quick,
    Standard,
    Deep,
}

impl Level {
    pub(super) fn parse(text: &str) -> Option<Self> {
        match text {
            "quick" => Some(Self::Quick),
            "standard" => Some(Self::Standard),
            "deep" => Some(Self::Deep),
            _ => None,
        }
    }

    /// The probe sequence this level stands for, in send order.
    fn sequence(self) -> &'static [Level] {
        match self {
            Self::Deep => &[Self::Quick, Self::Standard, Self::Deep],
            Self::Standard => &[Self::Quick, Self::Standard],
            Self::Quick => &[Self::Quick],
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Quick => "ok",
            Self::Standard => {
                "Write a function that adds two numbers. Reply with just the function."
            }
            Self::Deep => "What is 17 * 23? Reply with just the number.",
        }
    }

    /// A working model that spends its budget thinking still answers 200 and reads as working.
    fn max_tokens(self) -> u32 {
        match self {
            Self::Quick => 3,
            Self::Standard => 100,
            Self::Deep => 50,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Config {
    pub probe_timeout: Duration,
    pub probe_interval: Duration,
    pub self_heal: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            probe_timeout: Duration::from_secs(30),
            probe_interval: Duration::from_millis(250),
            self_heal: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ProbeResult {
    pub status: Status,
    pub latency_ms: i64,
    pub error: String,
    pub content: String,
    pub supports_streaming: bool,
}

/// Why a dispatch produced no HTTP answer.
#[derive(Debug)]
pub(super) enum DispatchError {
    Deadline,
    Failed(String),
}

#[async_trait]
pub(super) trait ProbeDispatch: Send + Sync {
    /// Sends one chat-completions body and reports the wire verdict.
    async fn dispatch(&self, body: Vec<u8>) -> Result<(u16, Vec<u8>), DispatchError>;
}

/// Persists assessment rows; `get` is `None` when the pair was never assessed.
pub(super) trait Store: Send + Sync {
    fn get(&self, provider: &str, model: &str) -> busbar_db::Result<Option<AssessmentRow>>;
    fn upsert(&self, row: &AssessmentRow) -> busbar_db::Result<()>;
}

impl Store for busbar_db::repo::Repo {
    fn get(&self, provider: &str, model: &str) -> busbar_db::Result<Option<AssessmentRow>> {
        self.get_assessment(provider, model)
    }

    fn upsert(&self, row: &AssessmentRow) -> busbar_db::Result<()> {
        self.upsert_assessment(row)
    }
}

pub(super) fn pair_id(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// Deterministic so a repeated probe reuses the same bytes end to end.
pub(super) fn probe_body(model: &str, level: Level) -> String {
    json!({
        "max_tokens": level.max_tokens(),
        "messages": [{"content": level.message(), "role": "user"}],
        "model": model,
        "stream": false,
    })
    .to_string()
}

fn truncate_error(text: &str) -> String {
    let text = text.trim();
    let mut end = text.len().min(200);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Turns one dispatch outcome into a verdict: 401/403 auth_error, 429 rate_limited, 499/504
/// timeout, 400 and every other non-200 broken, and a 200 working.
pub(super) fn classify_probe_response(
    outcome: Result<(u16, &[u8]), &DispatchError>,
    latency: Duration,
) -> ProbeResult {
    let verdict = |status, error: String| ProbeResult {
        status,
        latency_ms: latency.as_millis() as i64,
        error,
        content: String::new(),
        supports_streaming: false,
    };
    let (status, body) = match outcome {
        Err(DispatchError::Deadline) => return verdict(Status::Timeout, "Probe timed out".into()),
        Err(DispatchError::Failed(message)) => {
            return verdict(Status::Broken, truncate_error(message));
        }
        Ok(answer) => answer,
    };
    match status {
        401 | 403 => verdict(Status::AuthError, format!("Auth failed: {status}")),
        429 => verdict(Status::RateLimited, "Rate limited".into()),
        499 | 504 => verdict(Status::Timeout, "Probe timed out".into()),
        400 => verdict(
            Status::Broken,
            format!(
                "Bad request: {}",
                truncate_error(&String::from_utf8_lossy(body))
            ),
        ),
        200 => {
            let mut result = verdict(Status::Working, String::new());
            if let Ok(parsed) = serde_json::from_slice::<Value>(body) {
                result.content = parsed
                    .pointer("/choices/0/message/content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                result.supports_streaming = parsed
                    .pointer("/usage/completion_tokens")
                    .and_then(Value::as_i64)
                    .is_some_and(|tokens| tokens > 0);
            }
            result
        }
        other => verdict(Status::Broken, format!("HTTP {other}")),
    }
}

/// p-th percentile, ceil-indexed the way the reference reads it; 0 for no values.
pub(super) fn percentile(values: &[i64], p: usize) -> i64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let index = (p * sorted.len()).div_ceil(100).saturating_sub(1);
    sorted[index]
}

/// Folds measured verdicts back into routing state. A probe travels the same dispatch real
/// traffic uses, so the chat lane already charged any model-scoped failure; charging again would
/// double the breaker's escalation. What the lane cannot do is the restore side: a disabled pair
/// receives no traffic, so only a deliberate probe can prove it alive again.
pub(super) fn self_heal(config: Config, provider: &str, model: &str, result: &ProbeResult) {
    if !config.self_heal
        || result.status != Status::Working
        || provider.is_empty()
        || model.is_empty()
    {
        return;
    }
    let breaker = busbar_resilience::modelbreaker::breaker_for(provider, model, Default::default());
    if breaker.state() == busbar_resilience::modelbreaker::State::Disabled {
        breaker.reset();
        tracing::info!(
            provider,
            model,
            latency_ms = result.latency_ms,
            "assessment self-heal revived disabled model pair"
        );
    } else {
        breaker.record_success();
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Run {
    pub id: String,
    pub started_at: String,
    pub completed_at: Option<String>,
    pub models_tested: i64,
    pub models_passed: i64,
    pub models_failed: i64,
    pub models_rate_limited: i64,
    pub duration_ms: i64,
    pub trigger: String,
}

pub(super) struct Assessor {
    pub dispatch: Option<Arc<dyn ProbeDispatch>>,
    pub store: Option<Arc<dyn Store>>,
    pub config: Config,
}

fn now_secs() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

impl Assessor {
    async fn probe(&self, provider: &str, model: &str, level: Level) -> ProbeResult {
        let Some(dispatch) = &self.dispatch else {
            return ProbeResult {
                status: Status::Unknown,
                latency_ms: 0,
                error: "no probe transport".into(),
                content: String::new(),
                supports_streaming: false,
            };
        };
        let body = probe_body(&pair_id(provider, model), level).into_bytes();
        let started = std::time::Instant::now();
        let outcome =
            match tokio::time::timeout(self.config.probe_timeout, dispatch.dispatch(body)).await {
                Ok(answer) => answer,
                Err(_) => Err(DispatchError::Deadline),
            };
        classify_probe_response(
            outcome
                .as_ref()
                .map(|(status, body)| (*status, body.as_slice())),
            started.elapsed(),
        )
    }

    /// Probes one pair, folds the results with the prior row, categorizes, self-heals and
    /// persists. The sequence stops early once a probe answers auth_error or broken.
    pub(super) async fn assess_model(
        &self,
        provider: &str,
        model: &str,
        level: Level,
    ) -> busbar_db::Result<AssessmentRow> {
        let id = pair_id(provider, model);
        let now = now_secs();
        let prior = match &self.store {
            Some(store) => store.get(provider, model)?.unwrap_or_default(),
            None => AssessmentRow::default(),
        };

        let mut results = Vec::new();
        for (index, step) in level.sequence().iter().enumerate() {
            if index > 0 && !self.config.probe_interval.is_zero() {
                tokio::time::sleep(self.config.probe_interval).await;
            }
            let result = self.probe(provider, model, *step).await;
            let stop = matches!(result.status, Status::AuthError | Status::Broken);
            results.push(result);
            if stop {
                break;
            }
        }

        // The best answer is the first working probe, else the first verdict.
        let best = results
            .iter()
            .find(|r| r.status == Status::Working)
            .unwrap_or(&results[0])
            .clone();
        let latencies = results
            .iter()
            .filter(|r| r.status == Status::Working)
            .map(|r| r.latency_ms)
            .collect::<Vec<_>>();
        let mut row = AssessmentRow {
            id,
            provider_id: provider.to_owned(),
            model_id: model.to_owned(),
            status: best.status.as_str().to_owned(),
            success_rate: latencies.len() as f64 / results.len() as f64,
            supports_streaming: best.supports_streaming,
            last_error: Some(best.error.clone()),
            last_tested: Some(now.clone()),
            created_at: now.clone(),
            updated_at: now,
            ..Default::default()
        };
        if !latencies.is_empty() {
            row.latency_p50 = Some(percentile(&latencies, 50));
            row.latency_p95 = Some(percentile(&latencies, 95));
        }
        row.consecutive_fails = if best.status == Status::Working {
            0
        } else {
            prior.consecutive_fails + 1
        };
        row.probe_count = prior.probe_count + results.len() as i64;
        if !prior.created_at.is_empty() {
            row.created_at = prior.created_at;
        }

        // Before persisting: a pair the probe proved alive must route again even when an earlier
        // outage escalated it to disabled, which the chat lane alone never undoes.
        self_heal(self.config, provider, model, &best);

        categorize(&mut row);
        if let Some(store) = &self.store {
            store.upsert(&row)?;
        }
        Ok(row)
    }

    /// Probes every target in sequence and counts the verdicts.
    pub(super) async fn run_assessment(
        &self,
        targets: &[(String, String)],
        level: Level,
        trigger: &str,
    ) -> busbar_db::Result<Run> {
        let started = std::time::Instant::now();
        let mut run = Run {
            id: format!("assess-{}", chrono::Utc::now().format("%Y%m%dT%H%M%S%.9f")),
            started_at: now_secs(),
            completed_at: None,
            models_tested: 0,
            models_passed: 0,
            models_failed: 0,
            models_rate_limited: 0,
            duration_ms: 0,
            trigger: trigger.to_owned(),
        };
        for (provider, model) in targets {
            if provider.is_empty() || model.is_empty() {
                continue;
            }
            let row = self.assess_model(provider, model, level).await?;
            run.models_tested += 1;
            match row.status.as_str() {
                "working" => run.models_passed += 1,
                "rate_limited" => run.models_rate_limited += 1,
                _ => run.models_failed += 1,
            }
        }
        run.completed_at = Some(now_secs());
        run.duration_ms = started.elapsed().as_millis() as i64;
        Ok(run)
    }
}

fn wire_name<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(text)) => text,
        _ => String::new(),
    }
}

/// Fills categories, tier and fitness scores in place.
fn categorize(row: &mut AssessmentRow) {
    let mut measured = ModelAssessment {
        model_id: row.model_id.clone(),
        latency_p50: row.latency_p50,
        success_rate: row.success_rate,
        supports_vision: row.supports_vision,
        supports_tool_call: row.supports_tool_call,
        supports_structured_output: row.supports_structured_output,
        ..Default::default()
    };
    measured.categories = Categorizer::categorize(&measured);
    measured.tier = Categorizer::assign_tier(&row.model_id);
    row.categories = measured.categories.iter().map(wire_name).collect();
    row.tier = wire_name(&measured.tier);
    row.fitness_scores = Categorizer::all_fitness(&measured)
        .into_iter()
        .map(|(category, score)| (wire_name(&category), score))
        .collect();
}
