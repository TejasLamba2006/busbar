use crate::attempt::{AttemptRequest, ModelAttempt};
use crate::combo::cascade::{ModelPrice, order_models_by_cascade};
use crate::combo::errors::response_scoped;
use crate::combo::strategy::ComboState;
use crate::quota::order_by_expiry_scores;
use crate::retry::{PassRetry, UpstreamFailure};
use chrono::Utc;
use futures::{StreamExt, stream};
use busbar_core::{Error, Result};
use busbar_db::{repo::Repo, settings::ComboStrategy};
use busbar_executor::{ExecBody, ExecResponse};
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

const STREAM_FIRST_RESPONSE_WINDOW: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct ComboRequest {
    pub name: String,
    pub members: Vec<String>,
    pub strategy: ComboStrategy,
    pub body: Value,
    pub stream: bool,
    pub client_format: busbar_core::ClientFormat,
    pub conversation: String,
    pub new_turn: bool,
    pub fallback_status_codes: Vec<u16>,
    pub model_prices: HashMap<String, ModelPrice>,
    /// Members that dispatch through a custom provider node: no capability table describes them,
    /// so the capability reorder keeps them ahead as capable (Go `capabilityTier`).
    pub custom_seats: Vec<String>,
    pub provider_preferences: crate::provider_prefs::ProviderPreferences,
    /// Where the smart strategy asks its router model and keeps its session pins; without it the
    /// strategy leaves the members in order.
    pub smart_router: Option<crate::ChatState>,
    /// The client account that sent the request; its disabled models and own connections apply.
    pub client: Option<busbar_db::repo::ClientScope>,
    pub session_id: String,
    /// Fallback combos the caller's key may not use; failover skips them.
    pub refused_fallbacks: std::collections::HashSet<String>,
    /// Fallback combos whose smart router model the caller's key may not use; they order their
    /// members as stored.
    pub refused_routers: std::collections::HashSet<String>,
    /// Takes the routing decision for the request detail row.
    pub recorder: Option<crate::attempt_recorder::FallbackAttemptRecorder>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AttemptFailure {
    pub model: String,
    pub status: Option<u16>,
    pub message: String,
    /// The upstream answer this failure came from (headers included), or a synthetic 502 for a
    /// failure with no HTTP answer.
    pub upstream: Option<UpstreamFailure>,
}

/// The failure an error stands for: its own upstream answer, or a 502 carrying a marshalled
/// body for a failure that never reached an upstream HTTP answer. `true` when it is a real
/// upstream answer (the only kind a pass's Retry-After bookkeeping reads).
fn failure_from_error(error: &Error) -> (UpstreamFailure, bool) {
    match error {
        Error::Upstream { status, body } => (
            UpstreamFailure::new(*status, body.clone().into_bytes()),
            true,
        ),
        other => (
            UpstreamFailure::new(502, {
                let message = crate::service::client_message_of(other);
                let message = if message.starts_with("upstream error:") {
                    message
                } else {
                    format!("upstream error: {message}")
                };
                crate::fallback::upstream_error_body(&message).into_bytes()
            }),
            false,
        ),
    }
}
/// Go `antiFlakyRetryCap`: flaky 200s retried on another account of the same model per pass.
const ANTI_FLAKY_RETRY_CAP: usize = 2;

pub struct ComboResponse {
    pub model: String,
    pub response: ExecResponse,
    pub failures: Vec<AttemptFailure>,
}

pub async fn fallback(
    attempt: &dyn ModelAttempt,
    state: &ComboState,
    repo: &Repo,
    request: ComboRequest,
) -> Result<ComboResponse> {
    fallback_with_hedge_delay(
        attempt,
        state,
        repo,
        request,
        crate::combo::hedge::HEDGE_DELAY,
    )
    .await
}

/// `fallback` with an explicit hedge delay (Go's `comboHedgeDelay` variable).
pub async fn fallback_with_hedge_delay(
    attempt: &dyn ModelAttempt,
    state: &ComboState,
    repo: &Repo,
    request: ComboRequest,
    hedge_delay: Duration,
) -> Result<ComboResponse> {
    let pins = request.smart_router.as_ref().map(|router| router.smart_sticky.clone());
    let mut smart = None;
    let result = dispatch(attempt, state, repo, request, hedge_delay, &mut smart).await;
    // A session does not stay pinned to a model that just failed it.
    if let (Some(pins), Some(route)) = (pins, smart) {
        let failed = match &result {
            Ok(served) => served.failures.iter().any(|failure| failure.model == route.active_model),
            Err(_) => true,
        };
        if failed {
            pins.clear_failed(Some(&route), &route.active_model);
        }
    }
    result
}

/// Recent usage under each member's own name. Rows hold the provider's id, a member may be written
/// with an alias or a custom provider's prefix.
pub(crate) fn member_usage(
    repo: &Repo,
    members: &[String],
    since: &str,
) -> HashMap<String, busbar_db::usage::UsageRank> {
    let mut usage = repo.usage_by_model_since(since).unwrap_or_default();
    for (prefix, model) in members.iter().filter_map(|member| member.split_once('/')) {
        let provider = match repo.get_provider_node_by_prefix(prefix) {
            Ok(Some((node, _))) => node.id,
            _ => busbar_providers::models::resolve_provider_alias(prefix).to_owned(),
        };
        if provider != prefix
            && let Some(rank) = usage.get(&format!("{provider}\0{model}")).copied()
        {
            usage.insert(format!("{prefix}\0{model}"), rank);
        }
    }
    usage
}

async fn dispatch(
    attempt: &dyn ModelAttempt,
    state: &ComboState,
    repo: &Repo,
    request: ComboRequest,
    hedge_delay: Duration,
    smart: &mut Option<crate::smart_router::SmartRouteState>,
) -> Result<ComboResponse> {
    let mut request = request;
    let (kept, _) =
        crate::combo::availability::ComboAvailability::load(repo, request.client.as_ref())
            .filter_models(&request.members);
    if kept.is_empty() {
        return Err(Error::Upstream {
            status: 503,
            body: crate::combo::availability::ALL_UNAVAILABLE_BODY.into(),
        });
    }
    request.members = kept;
    let window = Duration::from_millis(budget_window_ms(&request.strategy) as u64);
    let now = std::time::Instant::now();
    let withheld =
        state.budget_exhausted(&request.name, now, request.strategy.budget_calls, window);
    // A withheld combo still charges its window, then degrades to a plain
    // single-model request on the first stored member (Go `chat.go`).
    state.record_budget_call(&request.name, now, request.strategy.budget_calls, window);
    if withheld {
        return single_member(attempt, request).await;
    }
    let mut members = match request.strategy.strategy.as_str() {
        // These rank the members themselves, so `respectStoredOrder` does not apply to them.
        "smart" => match &request.smart_router {
            Some(router) => {
                let ordered;
                (*smart, ordered) = crate::smart_router::apply_smart_routing(
                    router,
                    &router.smart_sticky,
                    &request.strategy,
                    &request.session_id,
                    &serde_json::to_vec(&request.body)?,
                    &request.members,
                    &request.name,
                )
                .await;
                ordered
            }
            None => request.members.clone(),
        },
        "tokenmaxxing" => crate::tokenmaxxing::apply_tokenmaxxing_routing(repo, &request.members),
        "expiry-first" => {
            let scores = crate::quota::provider_expiry_scores(repo, &request.members, Utc::now());
            order_by_expiry_scores(&request.members, &scores)
        }
        "cascade" => order_models_by_cascade(&request.members, &request.model_prices),
        _ if request.strategy.respect_stored_order => request.members.clone(),
        "pace" => {
            let now = Utc::now();
            let windows = crate::quota::provider_window_order(repo, &request.members, now);
            crate::quota::order_by_window(&request.members, &windows, now, false)
        }
        strategy => {
            let weights = match strategy {
                "round-robin" | "roundrobin" | "sticky" => {
                    // The request's strategy is the settings row's entry for this combo.
                    if request.strategy.weights.is_empty() {
                        crate::combo::strategy::combo_row_weights(repo, &request.name)
                    } else {
                        request.strategy.weights.clone().into_iter().collect()
                    }
                }
                _ => HashMap::new(),
            };
            let usage = if strategy == "usage-based" {
                let since = (Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
                member_usage(repo, &request.members, &since)
            } else {
                HashMap::new()
            };
            state.order_with_usage(
                strategy,
                &request.members,
                &request.name,
                request.strategy.sticky_limit,
                request.new_turn,
                &request.conversation,
                &weights,
                &usage,
            )
        }
    };
    // Go step 2 after the strategy: a member that satisfies the request's required capabilities
    // (vision, pdf, ...) floats ahead of one that does not.
    members = crate::combo::capability::reorder_for_request(&members, &request.body, &|member| {
        request.custom_seats.iter().any(|seat| seat == member)
    });
    let timeout = if request.strategy.first_token_timeout_ms > 0 {
        Duration::from_millis(request.strategy.first_token_timeout_ms as u64)
    } else if request.stream {
        STREAM_FIRST_RESPONSE_WINDOW
    } else {
        Duration::ZERO
    };
    let grace = if request.strategy.first_token_timeout_ms > 0 {
        Duration::from_millis(request.strategy.first_token_grace().max(0) as u64)
    } else {
        Duration::ZERO
    };
    members = state.without_benched(&request.name, &members, grace);
    // The client's own steer outranks every ranking above.
    let sort_metrics = state
        .sort_snapshots
        .metrics_for(&request.provider_preferences.sort, Some(repo));
    request
        .provider_preferences
        .filter_combo(&mut members, &sort_metrics)
        .map_err(Error::bad_request)?;
    if members.is_empty() {
        return Err(Error::bad_request(
            "no provider left to route to: the request's provider preferences exclude every candidate",
        ));
    }
    crate::attempt_recorder::record_route_decision(
        request.recorder.as_ref(),
        &request.name,
        &request.strategy.strategy,
        &request.members,
        &members,
        smart.as_ref(),
        request.provider_preferences.is_active(),
    );
    let total = members.len();
    let mut failures = Vec::new();
    let mut request_scoped = None;
    let hedge_budget = if request.strategy.first_token_timeout_ms > 0 {
        Duration::from_millis(request.strategy.first_token_timeout_ms as u64)
    } else {
        timeout
    };
    let mut hedge_spent = false;
    let mut flaky_retries = 0usize;
    let mut pass = PassRetry::default();
    // If every member fails, the whole pass is repeated once after a bounded Retry-After wait so
    // a transient provider blip does not surface as a hard 429.
    for pass_no in 0..2 {
        if pass_no == 1 {
            let wait = pass.wait();
            if wait.is_zero() {
                break;
            }
            tokio::time::sleep(wait).await;
            failures.clear();
            request_scoped = None;
            pass.reset();
            hedge_spent = false;
            flaky_retries = 0;
            attempt.reset_pass();
        }
        for (index, model_ref) in members.iter().enumerate() {
            let model = model_ref.clone();
            if hedge_spent && index == 1 {
                continue;
            }
            // An unreachable member is skipped, but when nothing reachable is left it is still
            // attempted so the turn ends on its real answer (a lock's 429), not "no members".
            if !attempt.member_sendable(&model)
                && (!failures.is_empty()
                    || members
                        .iter()
                        .skip(index + 1)
                        .any(|next| attempt.member_sendable(next)))
            {
                continue;
            }
            if index == 0
                && members.len() > 1
                && crate::combo::hedge::hedge_arms(request.stream, true, hedge_budget, hedge_delay)
                && !is_custom_json_member(repo, &model)
            {
                hedge_spent = true;
                match crate::combo::hedge::race_first_bytes(
                    attempt,
                    &model,
                    &members[1],
                    request.body.clone(),
                    request.stream,
                    request.client_format,
                    hedge_delay,
                    hedge_budget,
                )
                .await
                {
                    Ok((winner, response)) => {
                        state.record_success(&request.name, &request.conversation, &winner);
                        return Ok(ComboResponse {
                            model: winner,
                            response,
                            failures,
                        });
                    }
                    Err(error) => {
                        if let Some(done) = commit_inband(&request, &model, &error, &mut failures) {
                            return Ok(done);
                        }
                        let message = error.to_string();
                        let status = error_status(&error);
                        let (upstream, real) = failure_from_error(&error);
                        if real {
                            pass.note(&upstream);
                        }
                        if request_scoped.is_none()
                            && response_scoped(&error, &request.fallback_status_codes)
                        {
                            request_scoped = Some(error);
                        }
                        failures.push(AttemptFailure {
                            model: model.clone(),
                            status,
                            message,
                            upstream: Some(upstream),
                        });
                        continue;
                    }
                }
            }
            let pending = async {
                // The outer timeout (below) covers the attempt itself, so a stall
                // before headers benches the member like a stall after them.
                // Anti-flaky guard: a finished non-stream 200 that is empty or degenerate is retried
                // on another account of the same model (the walk already excludes the one that
                // answered), at most twice; the last flaky answer is then served as it came.
                let mut response = loop {
                    let probe = index + 1 < total
                        && (request.stream || flaky_retries < ANTI_FLAKY_RETRY_CAP);
                    let response = busbar_executor::with_zero_content_probe(
                        probe,
                        attempt.attempt(AttemptRequest {
                            model: model.clone(),
                            body: request.body.clone(),
                            stream: request.stream,
                            client_format: request.client_format,
                        }),
                    )
                    .await?;
                    let flaky = probe
                        && !request.stream
                        && matches!(&response.body, ExecBody::Buffered(body) if busbar_executor::is_flaky_failure(response.status, body));
                    if !flaky {
                        break response;
                    }
                    flaky_retries += 1;
                };
                if flaky_retries > 0
                    && crate::attempt_recorder::route_headers_enabled(
                        std::env::var("NINEROUTER_ROUTE_HEADERS").ok().as_deref(),
                    )
                    && let Ok(value) = axum::http::HeaderValue::from_str(&flaky_retries.to_string())
                {
                    response.headers.insert(
                        axum::http::HeaderName::from_static(
                            crate::attempt_recorder::ANTI_FLAKY_RETRY_HEADER,
                        ),
                        value,
                    );
                }
                if request.stream && index + 1 < total {
                    let response = wait_for_first_content(response).await?;
                    Ok(response)
                } else {
                    Ok(response)
                }
            };
            let is_last_sendable = !members
                .iter()
                .enumerate()
                .skip(index + 1)
                .any(|(next_index, candidate)| {
                    (!hedge_spent || next_index != 1) && attempt.member_sendable(candidate)
                });
            let outcome: Result<ExecResponse> = if timeout.is_zero()
                || is_last_sendable
                || is_custom_json_member(repo, &model)
            {
                pending.await
            } else {
                match tokio::time::timeout(timeout, pending).await {
                    Ok(response) => response,
                    Err(_) => {
                        state.bench_timeout(&request.name, &model, grace);
                        failures.push(AttemptFailure {
                            model,
                            status: Some(504),
                            message: "model response timeout".into(),
                            upstream: Some(UpstreamFailure::new(
                                504,
                                crate::fallback::upstream_error_body(
                                    "upstream error: model response timeout",
                                )
                                .into_bytes(),
                            )),
                        });
                        continue;
                    }
                }
            };
            let response = match outcome {
                Ok(response) => response,
                Err(error) => {
                    if let Some(done) = commit_inband(&request, &model, &error, &mut failures) {
                        return Ok(done);
                    }
                    let message = error.to_string();
                    let status = error_status(&error);
                    let (upstream, real) = failure_from_error(&error);
                    if real {
                        pass.note(&upstream);
                    }
                    if let Some(terminal) = custom_json_final(repo, &model, &upstream) {
                        return Err(terminal);
                    }
                    if request_scoped.is_none()
                        && response_scoped(&error, &request.fallback_status_codes)
                    {
                        request_scoped = Some(error);
                    }
                    failures.push(AttemptFailure {
                        model,
                        status,
                        message,
                        upstream: Some(upstream),
                    });
                    continue;
                }
            };
            if (200..300).contains(&response.status) {
                state.record_success(&request.name, &request.conversation, &model);
                return Ok(ComboResponse {
                    model,
                    response,
                    failures,
                });
            }
            let status = response.status;
            let message = response_message(&response);
            // A guardrail block or hook verdict ends the turn: no other member sees the content.
            if crate::lanes::guardrails::is_terminal(&response.headers) {
                return Err(Error::Upstream {
                    status,
                    body: message,
                });
            }
            if let Some(done) = committed_inband(&request, &model, status, &message, &mut failures)
            {
                return Ok(done);
            }
            let upstream = UpstreamFailure {
                status,
                body: message.clone().into_bytes(),
                headers: response.headers.clone(),
                local: false,
            };
            pass.note(&upstream);
            let error = Error::Upstream {
                status,
                body: message.clone(),
            };
            if let Some(terminal) = custom_json_final(repo, &model, &upstream) {
                return Err(terminal);
            }
            if request_scoped.is_none() && response_scoped(&error, &request.fallback_status_codes) {
                request_scoped = Some(error);
            }
            failures.push(AttemptFailure {
                model,
                status: Some(status),
                message,
                upstream: Some(upstream),
            });
        }
    }
    if let Some(error) = request_scoped {
        return Err(error);
    }
    if let Some(failure) = failures.last() {
        let upstream = failure.upstream.clone().unwrap_or_else(|| {
            UpstreamFailure::new(
                failure.status.unwrap_or(502),
                failure.message.clone().into_bytes(),
            )
        });
        let (body, _) = pass.error_body(&upstream);
        return Err(Error::Upstream {
            status: upstream.status,
            body: String::from_utf8_lossy(&body).into_owned(),
        });
    }
    Err(Error::NotFound(
        "combo contains no usable model members".into(),
    ))
}

/// Go `DefaultBudgetWindowMs`: the window a call ceiling spans by default.
pub const DEFAULT_BUDGET_WINDOW_MS: i64 = 60 * 60 * 1000;

fn budget_window_ms(strategy: &ComboStrategy) -> i64 {
    if strategy.budget_window_ms > 0 {
        strategy.budget_window_ms
    } else {
        DEFAULT_BUDGET_WINDOW_MS
    }
}

/// Go `isCustomJSONConn`: a custom JSON endpoint is a business API that may already have run its
/// side effect, so a member on one is never hedged and its failure is final.
fn is_custom_json_member(repo: &Repo, model: &str) -> bool {
    let Some((prefix, _)) = model.split_once('/') else {
        return false;
    };
    // A registry provider is never a custom node; spare the lookups on the hot streaming path.
    if busbar_providers::registry::get(busbar_providers::registry::resolve_alias(prefix)).is_some() {
        return false;
    }
    let provider = repo
        .get_provider_node_by_prefix(prefix)
        .ok()
        .flatten()
        .map_or_else(
            || busbar_providers::models::resolve_provider_alias(prefix).to_owned(),
            |(node, _)| node.id,
        );
    repo.get_provider_connections(&provider, true)
        .is_ok_and(|connections| {
            connections
                .iter()
                .any(crate::connections::is_custom_json_connection)
        })
}

/// The error a combo reports when a custom JSON member fails: the turn ends there, except for a
/// provider-scope limit refusal, which only skips the member.
fn custom_json_final(repo: &Repo, model: &str, failure: &UpstreamFailure) -> Option<Error> {
    let refused = crate::provider_limits::provider_limit_refusal_body(&failure.body).is_some();
    (!refused && is_custom_json_member(repo, model)).then(|| Error::Upstream {
        status: failure.status,
        body: String::from_utf8_lossy(&failure.body).into_owned(),
    })
}

/// The provider's message when an upstream failure body is an in-band stream error.
fn inband_message(body: &str) -> Option<String> {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.to_owned());
    message
        .starts_with(busbar_executor::sse_inband::INBAND_STREAM_ERROR_MESSAGE)
        .then_some(message)
}

/// Go `ErrStreamingInbandError`: a provider-injected error event on a streamed turn is an
/// explicit verdict. It is committed to the client as a 200 error frame and the chain stops, so
/// the next member is never tried.
pub(crate) fn is_inband_error(error: &Error) -> bool {
    matches!(error, Error::Upstream { body, .. } if inband_message(body).is_some())
}

fn commit_inband(
    request: &ComboRequest,
    model: &str,
    error: &Error,
    failures: &mut Vec<AttemptFailure>,
) -> Option<ComboResponse> {
    let Error::Upstream { status, body } = error else {
        return None;
    };
    committed_inband(request, model, *status, body, failures)
}

fn committed_inband(
    request: &ComboRequest,
    model: &str,
    status: u16,
    body: &str,
    failures: &mut Vec<AttemptFailure>,
) -> Option<ComboResponse> {
    let message = inband_message(body).filter(|_| request.stream)?;
    failures.push(AttemptFailure {
        model: model.to_owned(),
        status: Some(status),
        message: message.clone(),
        upstream: None,
    });
    let format = match request.client_format {
        busbar_core::ClientFormat::Claude => busbar_executor::sse_error::StreamErrorFormat::Claude,
        _ => busbar_executor::sse_error::StreamErrorFormat::OpenAi,
    };
    let frame = busbar_executor::sse_error::build_stream_error(status, &message, format);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/event-stream"),
    );
    Some(ComboResponse {
        model: model.to_owned(),
        response: ExecResponse {
            status: 200,
            headers,
            body: ExecBody::Stream(Box::pin(stream::once(async move { Ok(frame) }))),
            metrics: Default::default(),
        },
        failures: std::mem::take(failures),
    })
}

fn error_status(error: &Error) -> Option<u16> {
    match error {
        Error::Upstream { status, .. } => Some(*status),
        _ => None,
    }
}

async fn single_member(attempt: &dyn ModelAttempt, request: ComboRequest) -> Result<ComboResponse> {
    let Some(model) = request.members.first().cloned() else {
        return Err(Error::NotFound(
            "combo contains no usable model members".into(),
        ));
    };
    let response = busbar_executor::with_zero_content_probe(
        false,
        attempt.attempt(AttemptRequest {
            model: model.clone(),
            body: request.body,
            stream: request.stream,
            client_format: request.client_format,
        }),
    )
    .await?;
    if (200..300).contains(&response.status) {
        return Ok(ComboResponse {
            model,
            response,
            failures: Vec::new(),
        });
    }
    Err(Error::Upstream {
        status: response.status,
        body: response_message(&response),
    })
}

pub(crate) async fn wait_for_first_content(mut response: ExecResponse) -> Result<ExecResponse> {
    let ExecBody::Stream(mut upstream) = response.body else {
        return Ok(response);
    };
    let mut held = Vec::new();
    let mut held_bytes = 0usize;
    // The unterminated last line of the chunks so far: the content check parses whole lines.
    let mut partial = Vec::new();
    loop {
        let Some(chunk) = upstream.next().await else {
            return Err(Error::Transport("stream ended before first content".into()));
        };
        let chunk = chunk.map_err(|error| Error::Transport(error.to_string()))?;
        let lines: std::borrow::Cow<'_, [u8]> = if partial.is_empty() {
            chunk.as_ref().into()
        } else {
            partial.extend_from_slice(&chunk);
            std::mem::take(&mut partial).into()
        };
        // Go `StreamContentPeeker.Write`: a provider-injected error frame commits as it is, so the
        // client gets the provider's error instead of the turn failing over to the next member.
        let content = busbar_executor::sse_terminal::has_sse_content(&lines)
            || String::from_utf8_lossy(&lines).split('\n').any(|line| {
                busbar_executor::sse_inband::detect_inband_error(line.as_bytes()).is_some()
            });
        if !content {
            let start = lines.iter().rposition(|byte| *byte == b'\n').map_or(0, |end| end + 1);
            partial = lines[start..].to_vec();
        }
        drop(lines);
        held_bytes = held_bytes.saturating_add(chunk.len());
        held.push(Ok(chunk));
        if held_bytes >= 64 * 1024 {
            response.body = ExecBody::Stream(Box::pin(
                stream::iter(std::mem::take(&mut held)).chain(upstream),
            ));
            return Ok(response);
        }
        if content {
            response.body = ExecBody::Stream(Box::pin(
                stream::iter(std::mem::take(&mut held)).chain(upstream),
            ));
            return Ok(response);
        }
    }
}

fn response_message(response: &ExecResponse) -> String {
    match &response.body {
        ExecBody::Buffered(body) => String::from_utf8_lossy(body).into_owned(),
        ExecBody::Stream(_) => "upstream stream failed".into(),
    }
}

pub fn connection_available_for_combo(
    connection: &busbar_db::repo::ProviderConnection,
    now: chrono::DateTime<Utc>,
) -> bool {
    let until = busbar_db::repo::connection_blocked_until(&connection.data);
    !until.is_some_and(|until| until > now)
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "timeout_tests.rs"]
mod timeout_go_tests;
