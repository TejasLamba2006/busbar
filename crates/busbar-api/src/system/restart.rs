//! `POST /api/system/restart` (Go `HandleRestartGateway`).

use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    body::Body,
    extract::State,
    http::{Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use super::updater::{self, RestartHook};
use crate::{ApiState, media::error_json::json_error};

/// The body value the endpoint requires: a cross-site form post carries the dashboard cookie but
/// cannot set a JSON body, so it must not be able to stop the gateway.
const RESTART_CONFIRM: &str = "restart";

/// Lets the 200 reach the client before the listener closes.
const RESTART_DELAY: Duration = Duration::from_millis(200);

#[derive(Deserialize)]
struct RestartRequest {
    confirm: String,
}

/// Who brings the gateway back.
enum Plan {
    /// A running supervisor that restarts on exit owns the restart: a stop is enough, and a
    /// replacement spawned here would race the one the supervisor starts.
    Supervisor,
    /// Nobody supervises the process, so it replaces itself once the listener is closed.
    SelfReplace,
}

pub(super) async fn restart(
    State(state): State<ApiState>,
    request: Request<Body>,
) -> Response {
    restart_gateway(
        &state,
        request,
        updater::registered_restart_hook(),
        RESTART_DELAY,
        updater::request_restart_after_drain,
    )
    .await
}

async fn restart_gateway(
    state: &ApiState,
    request: Request<Body>,
    hook: Option<Arc<dyn RestartHook>>,
    delay: Duration,
    request_self_restart: impl FnOnce() + Send + 'static,
) -> Response {
    // A cross-site form post cannot set a JSON media type, so requiring it makes the confirm word
    // a real promise.
    let is_json = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim().to_ascii_lowercase().starts_with("application/json"));
    if !is_json {
        return json_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "application/json body required",
        );
    }
    let confirm_error = || {
        json_error(
            StatusCode::BAD_REQUEST,
            format!(r#"send {{"confirm":"{RESTART_CONFIRM}"}} to restart the gateway"#),
        )
    };
    let Ok(body) = axum::body::to_bytes(request.into_body(), 1 << 10).await else {
        return confirm_error();
    };
    let mut documents = serde_json::Deserializer::from_slice(&body).into_iter::<RestartRequest>();
    match documents.next() {
        Some(Ok(request)) if request.confirm == RESTART_CONFIRM => {}
        _ => return confirm_error(),
    }
    // A second document must not ride along behind the confirm object.
    if documents.next().is_some() {
        return json_error(StatusCode::BAD_REQUEST, "unexpected trailing data");
    }
    let plan = match plan_restart(hook).await {
        Ok(plan) => plan,
        Err(error) => {
            return json_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("cannot restart this process: {error}"),
            );
        }
    };
    stop_for_restart(state, plan, delay, request_self_restart);
    (
        StatusCode::OK,
        Json(json!({"success": true, "restarting": true})),
    )
        .into_response()
}

/// Restarts into the binary now on disk, after an update.
pub(super) async fn restart_now(state: &ApiState) -> Result<(), String> {
    let plan = plan_restart(updater::registered_restart_hook()).await?;
    stop_for_restart(state, plan, RESTART_DELAY, updater::request_restart_after_drain);
    Ok(())
}

fn stop_for_restart(
    state: &ApiState,
    plan: Plan,
    delay: Duration,
    request_self_restart: impl FnOnce() + Send + 'static,
) {
    let draining = state.draining.clone();
    let shutdown = state.shutdown.clone();
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        if matches!(plan, Plan::SelfReplace) {
            request_self_restart();
        }
        draining.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = shutdown.send(());
    });
}

/// Decides who restarts the gateway before anything answers 200. The supervisor branch needs a
/// supervisor that is actually running: a unit file on disk proves nothing, and with the unit
/// installed but inactive a stop would leave the gateway down, so an inactive or unknown state
/// falls through to the self-restart.
async fn plan_restart(hook: Option<Arc<dyn RestartHook>>) -> Result<Plan, String> {
    let Some(hook) = hook else {
        return Ok(Plan::SelfReplace);
    };
    tokio::task::spawn_blocking(move || {
        if hook.supervisor().is_some_and(|supervisor| {
            supervisor.active && !supervisor.active_unknown && supervisor.restarts_on_exit
        }) {
            return Ok(Plan::Supervisor);
        }
        hook.self_restart_supported().map(|()| Plan::SelfReplace)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use axum::http::Method;
    use tokio::sync::{broadcast::error::TryRecvError, mpsc};

    use super::*;
    use crate::system::updater::Supervisor;

    struct StubHook {
        supervisor: Option<Supervisor>,
        supported: Result<(), String>,
    }

    #[async_trait::async_trait]
    impl RestartHook for StubHook {
        async fn restart_after_drain(&self) -> Result<(), String> {
            Ok(())
        }

        fn supervisor(&self) -> Option<Supervisor> {
            self.supervisor
        }

        fn self_restart_supported(&self) -> Result<(), String> {
            self.supported.clone()
        }
    }

    fn systemd(active: bool, active_unknown: bool) -> Option<Supervisor> {
        Some(Supervisor {
            restarts_on_exit: true,
            active,
            active_unknown,
        })
    }

    fn hook(supervisor: Option<Supervisor>) -> Arc<dyn RestartHook> {
        Arc::new(StubHook {
            supervisor,
            supported: Ok(()),
        })
    }

    /// What one POST did: the response plus which restart mechanism ran.
    struct Outcome {
        status: StatusCode,
        body: String,
        self_restart: Option<bool>,
        stopped: Option<bool>,
    }

    async fn post_with(
        content_type: &str,
        body: &str,
        hook: Arc<dyn RestartHook>,
        wait_for_effect: bool,
    ) -> Outcome {
        let (_file, state) = crate::admin::test_support::test_state();
        let mut stop = state.shutdown.subscribe();
        let (self_sender, mut self_receiver) = mpsc::unbounded_channel();
        let request = Request::builder()
            .method(Method::POST)
            .uri("/api/system/restart")
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body.to_owned()))
            .unwrap();
        let response = restart_gateway(&state, request, Some(hook), Duration::ZERO, move || {
            let _ = self_sender.send(());
        })
        .await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
        // A refused request must leave both mechanisms idle; give a wrongly scheduled one the
        // delay (zero) plus a moment to show itself.
        let deadline = tokio::time::Instant::now() + Duration::from_millis(if wait_for_effect { 2000 } else { 50 });
        let mut stopped = false;
        while tokio::time::Instant::now() < deadline && !stopped {
            stopped = stop.try_recv() != Err(TryRecvError::Empty);
            if !stopped {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        Outcome {
            status,
            body: String::from_utf8_lossy(&bytes).into_owned(),
            self_restart: Some(self_receiver.try_recv().is_ok()),
            stopped: Some(stopped && state.draining.load(Ordering::SeqCst)),
        }
    }

    async fn post(body: &str, hook: Arc<dyn RestartHook>, wait_for_effect: bool) -> Outcome {
        post_with("application/json", body, hook, wait_for_effect).await
    }

    // go: internal/handlers/dashboard/system_restart_test.go::TestHandleRestartGateway
    #[tokio::test]
    async fn handle_restart_gateway() {
        // refuses a body without the confirmation word
        for body in ["", "{}", r#"{"confirm":"yes"}"#, "confirm=restart"] {
            let outcome = post(body, hook(None), false).await;
            assert_eq!(outcome.status, StatusCode::BAD_REQUEST, "body {body:?}");
            assert_eq!(outcome.self_restart, Some(false), "body {body:?}");
            assert_eq!(outcome.stopped, Some(false), "body {body:?}");
        }

        // a supervisor that restarts on exit owns the restart
        let outcome = post(r#"{"confirm":"restart"}"#, hook(systemd(true, false)), true).await;
        assert_eq!(outcome.status, StatusCode::OK);
        assert_eq!(outcome.stopped, Some(true), "a stop request");
        assert_eq!(
            outcome.self_restart,
            Some(false),
            "the process spawned a replacement under a supervisor: two processes would race for the port"
        );

        // an unsupervised process replaces itself
        let outcome = post(r#"{"confirm":"restart"}"#, hook(None), true).await;
        assert_eq!(outcome.status, StatusCode::OK);
        assert_eq!(outcome.self_restart, Some(true), "a self restart");
        assert_eq!(
            outcome.stopped,
            Some(true),
            "the listener closes so the replacement finds the port free"
        );

        // refuses a non-JSON body
        for (content_type, body) in [
            ("text/plain", r#"{"confirm":"restart"}"#),
            ("application/x-www-form-urlencoded", "confirm=restart"),
        ] {
            let outcome = post_with(content_type, body, hook(None), false).await;
            assert_eq!(outcome.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{content_type}");
            assert_eq!(outcome.self_restart, Some(false), "{content_type}");
            assert_eq!(outcome.stopped, Some(false), "{content_type}");
        }

        // refuses trailing data
        let outcome = post(
            r#"{"confirm":"restart"} {"confirm":"restart"}"#,
            hook(None),
            false,
        )
        .await;
        assert_eq!(outcome.status, StatusCode::BAD_REQUEST);
        assert_eq!(outcome.self_restart, Some(false));
        assert_eq!(outcome.stopped, Some(false));

        // an installed-but-inactive supervisor does not own the restart: with the service not
        // active, a stop request would leave the gateway down
        let outcome = post(r#"{"confirm":"restart"}"#, hook(systemd(false, false)), true).await;
        assert_eq!(outcome.status, StatusCode::OK);
        assert_eq!(outcome.self_restart, Some(true), "a self restart");

        // an unknown active state does not own the restart
        let outcome = post(r#"{"confirm":"restart"}"#, hook(systemd(true, true)), true).await;
        assert_eq!(outcome.status, StatusCode::OK);
        assert_eq!(outcome.self_restart, Some(true), "a self restart");

        // a backend that never brings the gateway back (cron, Windows logon) does not own it
        let cron = Some(Supervisor {
            restarts_on_exit: false,
            active: true,
            active_unknown: false,
        });
        let outcome = post(r#"{"confirm":"restart"}"#, hook(cron), true).await;
        assert_eq!(outcome.status, StatusCode::OK);
        assert_eq!(outcome.self_restart, Some(true), "a self restart");

        // refuses when the binary cannot be re-exec'd
        let broken: Arc<dyn RestartHook> = Arc::new(StubHook {
            supervisor: None,
            supported: Err("binary gone".into()),
        });
        let outcome = post(r#"{"confirm":"restart"}"#, broken, false).await;
        assert_eq!(outcome.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(outcome.body.contains("binary gone"), "{}", outcome.body);
        assert_eq!(outcome.self_restart, Some(false));
        assert_eq!(outcome.stopped, Some(false));

        // answers before restarting
        let outcome = post(r#"{"confirm":"restart"}"#, hook(systemd(true, false)), true).await;
        assert_eq!(outcome.status, StatusCode::OK);
        assert!(outcome.body.contains(r#""restarting":true"#), "body = {}", outcome.body);
    }
}
