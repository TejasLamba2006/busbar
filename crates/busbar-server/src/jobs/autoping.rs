use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use axum::extract::FromRef;
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use busbar_policy::schedule::{self, Pinger, ReactiveDeps, ReactiveState, Scheduler};
use serde_json::Value;

use crate::AppState;

pub(crate) fn start(state: &AppState) {
    let repo = state.repo.clone();
    let source = Arc::new(move |provider: &str| {
        schedule::config_from_settings(
            &|| repo.get_settings_raw().map_err(|error| error.to_string()),
            provider,
        )
    });
    let mut scheduler =
        Scheduler::new(Some(source), Some(Arc::new(ChatPinger(state.chat.clone()))));
    scheduler.reactive = Some(Arc::new(ServerReactiveDeps::new(busbar_api::ApiState::from_ref(
        state,
    ))));
    let scheduler = Arc::new(scheduler);
    let mut shutdown = state.shutdown.subscribe();
    tokio::spawn(async move {
        let (stop, receiver) = tokio::sync::watch::channel(false);
        let on_shutdown = stop.clone();
        tokio::spawn(async move {
            let _ = shutdown.recv().await;
            let _ = on_shutdown.send(true);
        });
        scheduler.run(receiver).await;
    });
}

#[derive(Clone)]
struct ReactiveObservation {
    remaining: f64,
    reset_at: String,
    blocking_dead: bool,
}

static REACTIVE_OBSERVATIONS: LazyLock<Mutex<HashMap<String, ReactiveObservation>>> =
    LazyLock::new(Mutex::default);

struct ServerReactiveDeps {
    api_state: busbar_api::ApiState,
    /// Claude's usage endpoint; a field so a test can aim it at loopback.
    claude_usage_url: String,
    /// The tick time source; a field so a test can run on a fixed clock.
    clock: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl ServerReactiveDeps {
    fn new(api_state: busbar_api::ApiState) -> Self {
        Self {
            api_state,
            claude_usage_url: busbar_api::usage::live::ClaudeUrls::default().usage,
            clock: Arc::new(Utc::now),
        }
    }
}

impl ReactiveDeps for ServerReactiveDeps {
    fn reactive_tick<'a>(
        &'a self,
        provider: &'a str,
        conn_id: &'a str,
        cfg: &'a schedule::Config,
        last: ReactiveState,
        ping: &'a dyn Pinger,
    ) -> schedule::BoxFuture<'a, (ReactiveState, bool, Option<String>)> {
        Box::pin(async move {
            if cfg.connections.get(conn_id) != Some(&true) {
                return (last, false, None);
            }
            let now = (self.clock)();
            if DateTime::parse_from_rfc3339(&last.failed_at)
                .is_ok_and(|failed| now < failed.with_timezone(&Utc))
            {
                return (last, false, None);
            }
            let repo = self.api_state.repo.clone();
            let id = conn_id.to_owned();
            match tokio::task::spawn_blocking(move || repo.get_provider_connection_by_id(&id)).await
            {
                Ok(Ok(Some(connection)))
                    if connection.provider == provider
                        && connection.is_active == 1
                        && connection.in_scope(None)
                        && connection.auth_type == "oauth" => {}
                Ok(Ok(_)) => return (last, false, None),
                Ok(Err(error)) => {
                    return failed_reactive(last, now, error.to_string(), Duration::ZERO);
                }
                Err(error) => {
                    return failed_reactive(last, now, error.to_string(), Duration::ZERO);
                }
            }
            let connection = match busbar_chat::service::refresh_oauth_connection(
                &self.api_state.chat,
                conn_id,
                busbar_chat::service::RefreshMode::Expired { lead_seconds: 60 },
            )
            .await
            {
                Ok(Some(connection)) => connection,
                Ok(None) => return (last, false, None),
                Err(error) => return failed_reactive(last, now, error.to_string(), Duration::ZERO),
            };
            let data: Value = serde_json::from_str(&connection.data).unwrap_or(Value::Null);
            let token = data
                .get("accessToken")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if token.is_empty() {
                return (last, false, None);
            }
            let mut connection_data =
                busbar_chat::conn_data::parse_connection_data(&connection.data).unwrap_or_default();
            connection_data.hoist_provider_specific();
            let egress = match busbar_chat::service::resolve_connection_egress(
                &self.api_state.chat,
                &connection,
                provider,
                None,
                &busbar_db::repo::RequestMemo::new(),
            ) {
                Ok(egress) => egress,
                Err(error) => return failed_reactive(last, now, error.to_string(), Duration::ZERO),
            };
            let allow_private = connection_data.allow_private_networking;
            let claude_usage_url = self.claude_usage_url.as_str();
            let target_url = if provider == "codex" {
                self.api_state.chat.codex_quota_endpoints.usage.as_str()
            } else {
                claude_usage_url
            };
            let client = match self
                .api_state
                .chat
                .egress_client(&egress.route, target_url, allow_private)
                .await
            {
                Ok(client) => client,
                Err(error) => return failed_reactive(last, now, error.to_string(), Duration::ZERO),
            };
            let key = format!("{provider}:{conn_id}");
            let cached = REACTIVE_OBSERVATIONS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&key)
                .cloned();
            let observation = match provider {
                // The shared quota cache the router's exhausted-account filter reads: one
                // wham call per 30s per connection, coalesced.
                "codex" => match busbar_chat::codex_quota_block::refresh_codex_quota(
                    &client,
                    self.api_state.chat.codex_quota_endpoints.as_ref(),
                    conn_id,
                    token,
                )
                .await
                {
                    Ok(quota) => ReactiveObservation {
                        remaining: quota.session.remaining_percentage,
                        reset_at: quota
                            .session
                            .reset_at
                            .map(|time| time.to_rfc3339_opts(SecondsFormat::Secs, true))
                            .unwrap_or_default(),
                        blocking_dead: quota.has_weekly
                            && schedule::reactive_exhausted(quota.weekly.remaining_percentage),
                    },
                    Err(error) => return failed_reactive(last, now, error, Duration::ZERO),
                },
                "claude" => {
                    if !schedule::reactive_refresh_ahead(
                        cached.as_ref().map_or("", |value| value.reset_at.as_str()),
                        now,
                    ) {
                        cached.clone().unwrap_or(ReactiveObservation {
                            remaining: 0.0,
                            reset_at: String::new(),
                            blocking_dead: false,
                        })
                    } else {
                        match busbar_api::usage::live::fetch_reactive_claude_usage(
                            &client,
                            claude_usage_url,
                            token,
                        )
                        .await
                        {
                            Ok((remaining, reset_at)) => ReactiveObservation {
                                remaining,
                                reset_at,
                                blocking_dead: false,
                            },
                            Err(busbar_api::usage::live::ReactiveUsageError::Status(
                                status,
                                retry_after,
                            )) => {
                                let wait = if status == 429 {
                                    retry_after
                                        .as_deref()
                                        .map(|value| parse_retry_after(value, now))
                                        .unwrap_or_default()
                                } else {
                                    Duration::ZERO
                                };
                                return failed_reactive(
                                    last,
                                    now,
                                    format!("Claude usage HTTP {status}"),
                                    wait,
                                );
                            }
                            Err(error) => {
                                return failed_reactive(
                                    last,
                                    now,
                                    format!("Claude usage read failed: {error:?}"),
                                    Duration::ZERO,
                                );
                            }
                        }
                    }
                }
                _ => return (last, false, None),
            };
            if schedule::reactive_exhausted(observation.remaining) || observation.blocking_dead {
                REACTIVE_OBSERVATIONS
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(key, observation);
                return (last, false, None);
            }
            let (due, reset_at) = schedule::should_reactive_ping(
                provider,
                &last,
                cached.as_ref().map_or("", |value| value.reset_at.as_str()),
                &observation.reset_at,
                now,
            );
            if !due {
                REACTIVE_OBSERVATIONS
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .insert(key, observation);
                return (last, false, None);
            }
            if let Err(error) = ping.ping(provider, conn_id).await {
                tracing::warn!(provider, connection = conn_id, %error, "auto-ping failed");
                return failed_reactive(last, now, error, Duration::ZERO);
            }
            REACTIVE_OBSERVATIONS
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(key, observation);
            let mut state = last;
            state.last_ping_at = now.to_rfc3339_opts(SecondsFormat::AutoSi, true);
            state.last_reset_at = reset_at;
            state.failed_at.clear();
            (state, true, None)
        })
    }

    fn prune_reactive_observations(&self, keep: &HashSet<String>) {
        REACTIVE_OBSERVATIONS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|key, _| keep.contains(key));
    }
}

fn failed_reactive(
    mut state: ReactiveState,
    now: DateTime<Utc>,
    error: String,
    retry_after: Duration,
) -> (ReactiveState, bool, Option<String>) {
    state.failed_at = schedule::reactive_cooldown_end(now, retry_after)
        .to_rfc3339_opts(SecondsFormat::AutoSi, true);
    (state, false, Some(error))
}

/// A Retry-After header (delta-seconds or HTTP-date). Missing, negative or unparseable gives
/// zero so the house cooldown still applies; an overflowing delta is capped at 24h.
fn parse_retry_after(value: &str, now: DateTime<Utc>) -> Duration {
    const CAP: Duration = Duration::from_secs(24 * 60 * 60);
    let value = value.trim();
    if let Ok(seconds) = value.parse::<i64>() {
        return Duration::from_secs(seconds.max(0) as u64).min(CAP);
    }
    // The three HTTP-date forms: IMF-fixdate, RFC 850 and ANSI C asctime.
    let date = DateTime::parse_from_rfc2822(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
        .or_else(|| {
            NaiveDateTime::parse_from_str(value, "%A, %d-%b-%y %H:%M:%S GMT")
                .ok()
                .map(|time| time.and_utc())
        })
        .or_else(|| {
            NaiveDateTime::parse_from_str(value, "%a %b %e %H:%M:%S %Y")
                .ok()
                .map(|time| time.and_utc())
        });
    date.and_then(|date| (date - now).to_std().ok())
        .unwrap_or_default()
        .min(CAP)
}

struct ChatPinger(busbar_chat::ChatState);

impl Pinger for ChatPinger {
    fn ping<'a>(
        &'a self,
        provider: &'a str,
        connection_id: &'a str,
    ) -> schedule::BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let model = schedule::ping_model(provider);
            let body = schedule::build_ping_body(provider, model);
            tokio::time::timeout(schedule::PING_TIMEOUT, async {
                let response = busbar_chat::service::handle_ping(
                    self.0.clone(),
                    provider.to_owned(),
                    model.to_owned(),
                    connection_id.to_owned(),
                    body,
                )
                .await;
                let status = response.status();
                let mut body = response.into_body();
                use http_body_util::BodyExt;
                while let Some(frame) = body.frame().await {
                    frame.map_err(|error| error.to_string())?.into_data().ok();
                }
                if status.is_success() {
                    Ok(())
                } else {
                    Err(format!(
                        "auto-ping {provider}/{connection_id} returned {status}"
                    ))
                }
            })
            .await
            .map_err(|_| "auto-ping timed out".to_owned())?
        })
    }
}

#[cfg(test)]
mod tests;
