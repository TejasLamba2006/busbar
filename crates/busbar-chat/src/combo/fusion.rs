use crate::attempt::{AttemptRequest, ModelAttempt};
use crate::request::ChatRequest;
use bytes::Bytes;
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use http::HeaderMap;
use busbar_core::{Error, Result};
use busbar_executor::{ExecBody, ExecMetrics, ExecResponse};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const MIN_PANEL: usize = 2;
const STRAGGLER_GRACE: Duration = Duration::from_secs(8);
const PANEL_HARD_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FusionTuning {
    pub min_panel: usize,
    pub straggler_grace: Duration,
    pub panel_hard_timeout: Duration,
}

impl Default for FusionTuning {
    fn default() -> Self {
        Self {
            min_panel: MIN_PANEL,
            straggler_grace: STRAGGLER_GRACE,
            panel_hard_timeout: PANEL_HARD_TIMEOUT,
        }
    }
}

pub async fn fusion(
    attempt: &dyn ModelAttempt,
    request: &ChatRequest,
    panel: &[String],
    judge_model: &str,
) -> Result<ExecResponse> {
    fusion_with_tuning(
        attempt,
        request,
        panel,
        judge_model,
        FusionTuning::default(),
    )
    .await
}

pub async fn fusion_with_tuning(
    attempt: &dyn ModelAttempt,
    request: &ChatRequest,
    panel: &[String],
    judge_model: &str,
    tuning: FusionTuning,
) -> Result<ExecResponse> {
    if panel.is_empty() {
        return Err(Error::NotFound("fusion combo has no panel models".into()));
    }
    let calls: Vec<_> = panel
        .iter()
        .map(|model| {
            let body = panel_body(&request.body, model);
            async move {
                let response = tokio::time::timeout(
                    tuning.panel_hard_timeout,
                    attempt.attempt(AttemptRequest {
                        model: model.clone(),
                        body,
                        stream: false,
                        client_format: request.client_format,
                    }),
                )
                .await
                .ok()?
                .ok()?;
                let status = response.status;
                let body = collect_body(response.body).await.ok()?;
                (200..300).contains(&status).then(|| (model.clone(), body))
            }
        })
        .collect();
    // Panel order, like Go: the judge reads the answers in the order the panel lists them.
    let answers: Vec<(String, Vec<u8>)> = collect_panel(calls, tuning)
        .await
        .into_iter()
        .flatten()
        .collect();
    if answers.is_empty() {
        return Err(Error::Upstream {
            status: 503,
            body: "all fusion panel models failed".into(),
        });
    }
    if answers.len() == 1 {
        return Ok(make_response(best_effort_json(&answers)));
    }
    let judge_model = if judge_model.trim().is_empty() {
        &panel[0]
    } else {
        judge_model
    };
    let prompt = judge_prompt(&answers);
    let judge_body = judge_body(&request.body, judge_model, &prompt, request.stream)?;
    let response = tokio::time::timeout(
        tuning.panel_hard_timeout,
        attempt.attempt(AttemptRequest {
            model: judge_model.into(),
            body: judge_body,
            stream: request.stream,
            client_format: request.client_format,
        }),
    )
    .await
    .map_err(|_| Error::Transport("fusion judge timeout".into()))??;
    if !(200..300).contains(&response.status) {
        return Ok(make_response(best_effort_json(&answers)));
    }
    if !request.stream {
        return Ok(response);
    }
    Ok(response)
}

/// Runs the panel calls together and returns their answers by call index. Once `min_panel`
/// answers are in, the stragglers get `straggler_grace` before they are dropped (which cancels
/// them); `panel_hard_timeout` bounds the whole wait.
pub async fn collect_panel<T, F>(calls: Vec<F>, tuning: FusionTuning) -> Vec<Option<T>>
where
    F: Future<Output = Option<T>>,
{
    let total = calls.len();
    if total == 0 {
        return Vec::new();
    }
    let pending = FuturesUnordered::new();
    for (index, call) in calls.into_iter().enumerate() {
        pending.push(async move { (index, call.await) });
    }
    tokio::pin!(pending);
    let mut results = std::iter::repeat_with(|| None)
        .take(total)
        .collect::<Vec<Option<T>>>();
    let quorum = tuning.min_panel.max(1).min(total);
    let hard = tokio::time::Instant::now() + tuning.panel_hard_timeout;
    let mut successes = 0;
    let mut grace = None;
    while !pending.is_empty() {
        let next = if let Some(grace) = grace {
            tokio::select! { result = pending.next() => result, _ = tokio::time::sleep_until(grace) => break, _ = tokio::time::sleep_until(hard) => break }
        } else {
            tokio::select! { result = pending.next() => result, _ = tokio::time::sleep_until(hard) => break }
        };
        let Some((index, result)) = next else {
            break;
        };
        if result.is_some() {
            successes += 1;
            results[index] = result;
        }
        if successes >= quorum && grace.is_none() {
            grace = Some(tokio::time::Instant::now() + tuning.straggler_grace);
        }
    }
    #[allow(clippy::drop_non_drop)]
    drop(pending);
    results
}

async fn collect_body(body: ExecBody) -> Result<Vec<u8>> {
    match body {
        ExecBody::Buffered(body) => Ok(body.to_vec()),
        ExecBody::Stream(mut stream) => {
            let mut output = Vec::new();
            while let Some(chunk) = stream.next().await {
                output.extend_from_slice(&chunk?);
            }
            Ok(output)
        }
    }
}

fn panel_body(body: &Value, model: &str) -> Value {
    let mut body = body.clone();
    if let Some(object) = body.as_object_mut() {
        object.insert("model".into(), Value::String(model.into()));
        object.insert("stream".into(), Value::Bool(false));
        object.remove("tools");
        object.remove("tool_choice");
        object.remove("functions");
        if let Some(messages) = object.get_mut("messages").and_then(Value::as_array_mut) {
            *messages = busbar_executor::flatten_tool_history(std::mem::take(messages));
        }
    }
    body
}

fn judge_prompt(answers: &[(String, Vec<u8>)]) -> String {
    let sources = answers
        .iter()
        .enumerate()
        .map(|(index, (_, body))| {
            format!(
                "[Source {}]\n{}\n",
                index + 1,
                extract_text(body).unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "You are the JUDGE in a model-fusion panel. {} expert models independently answered the user's most recent request. Their responses are below, anonymized by source.\n\nDo NOT mention that multiple models were used, and do NOT refer to the sources. Produce ONE authoritative final answer addressed directly to the user.\n\nFirst, internally analyze consensus, contradictions, partial coverage, unique insights, and blind spots. Then write the best possible final answer grounded in that analysis — more complete and correct than any single response, with no filler.\n\n=== PANEL RESPONSES ===\n{}\n=== END PANEL RESPONSES ===",
        answers.len(),
        sources
    )
}

fn judge_body(body: &Value, model: &str, prompt: &str, stream: bool) -> Result<Value> {
    let mut body = body.clone();
    let object = body
        .as_object_mut()
        .ok_or_else(|| Error::BadRequest("fusion judge requires object request".into()))?;
    object.insert("model".into(), Value::String(model.into()));
    object.insert("stream".into(), Value::Bool(stream));
    let messages = object
        .entry("messages")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| Error::BadRequest("fusion judge messages must be array".into()))?;
    messages.push(json!({"role":"user","content":prompt}));
    Ok(body)
}

fn make_response(body: Vec<u8>) -> ExecResponse {
    ExecResponse {
        status: 200,
        headers: HeaderMap::new(),
        body: ExecBody::Buffered(Bytes::from(body)),
        metrics: Arc::new(ExecMetrics::default()),
    }
}
fn best_effort_json(answers: &[(String, Vec<u8>)]) -> Vec<u8> {
    answers
        .first()
        .map(|(_, body)| body.clone())
        .unwrap_or_else(|| b"{}".to_vec())
}
#[cfg(test)]
#[path = "fusion_tests.rs"]
mod tests;

fn extract_text(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    value
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .pointer("/output/0/content/0/text")
                .and_then(Value::as_str)
        })
        .map(str::to_owned)
}
