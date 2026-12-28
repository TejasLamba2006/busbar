use super::{ComboRequest, fallback};
use crate::attempt::{AttemptRequest, ModelAttempt};
use crate::combo::cascade::ModelPrice;
use crate::combo::strategy::ComboState;
use http::HeaderMap;
use busbar_core::{Error, Result};
use busbar_db::settings::ComboStrategy;
use busbar_executor::{ExecBody, ExecMetrics, ExecResponse};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Mutex;

struct AttemptRecorder {
    responses: Mutex<Vec<Result<ExecResponse>>>,
    models: Mutex<Vec<String>>,
    /// How long every attempt takes before it answers.
    delay: std::time::Duration,
}
impl AttemptRecorder {
    fn new(responses: Vec<Result<ExecResponse>>) -> Self {
        Self {
            responses: Mutex::new(responses),
            models: Mutex::new(Vec::new()),
            delay: std::time::Duration::ZERO,
        }
    }
    fn slow(mut self, delay: std::time::Duration) -> Self {
        self.delay = delay;
        self
    }
}
#[async_trait::async_trait]
impl ModelAttempt for AttemptRecorder {
    async fn attempt(&self, request: AttemptRequest) -> Result<ExecResponse> {
        self.models.lock().expect("models lock").push(request.model);
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        self.responses.lock().expect("responses lock").remove(0)
    }
}

fn response(status: u16, body: &'static [u8]) -> ExecResponse {
    ExecResponse {
        status,
        headers: HeaderMap::new(),
        body: ExecBody::Buffered(body.into()),
        metrics: std::sync::Arc::new(ExecMetrics::default()),
    }
}

fn request(members: &[&str], strategy: &str, triggers: &[u16]) -> ComboRequest {
    ComboRequest {
        name: "combo".into(),
        members: members.iter().map(|item| (*item).into()).collect(),
        strategy: ComboStrategy {
            strategy: strategy.into(),
            ..ComboStrategy::default()
        },
        body: json!({"messages":[]}),
        stream: false,
        client_format: busbar_core::ClientFormat::Chat,
        conversation: String::new(),
        new_turn: true,
        fallback_status_codes: triggers.to_vec(),
        model_prices: HashMap::<String, ModelPrice>::new(),
        custom_seats: Vec::new(),
        provider_preferences: crate::provider_prefs::ProviderPreferences::default(),
        smart_router: None,
        client: None,
        session_id: String::new(),
        refused_fallbacks: Default::default(),
        refused_routers: Default::default(),
        recorder: None,
    }
}

#[test]
fn combo_connection_availability_respects_account_cooldown_expiry() {
    let connection = busbar_db::repo::ProviderConnection {
        id: "conn".into(),
        provider: "provider".into(),
        auth_type: "api-key".into(),
        name: None,
        email: None,
        priority: None,
        is_active: 1,
        data: serde_json::json!({"rateLimitedUntil":"2026-01-01T01:00:00Z"}).to_string(),
        last_used_at: None,
        consecutive_use_count: None,
        expires_at: None,
        expiry_type: None,
        alert_days: None,
        last_checked: None,
        note: None,
        created_at: String::new(),
        updated_at: String::new(),
        extra: Default::default(),
    };
    let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    assert!(!super::connection_available_for_combo(&connection, now));
    assert!(super::connection_available_for_combo(
        &connection,
        now + chrono::Duration::hours(2)
    ));
}

#[tokio::test]
async fn stream_timeout_gate_ignores_role_only_frame_until_content() {
    let stream = futures::stream::iter([
        Ok::<_, busbar_core::Error>(bytes::Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
        )),
        Ok(bytes::Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"ready\"}}]}\n\n",
        )),
        Ok(bytes::Bytes::from_static(b"data: [DONE]\n\n")),
    ]);
    let response = ExecResponse {
        status: 200,
        headers: HeaderMap::new(),
        body: ExecBody::Stream(Box::pin(stream)),
        metrics: std::sync::Arc::new(ExecMetrics::default()),
    };
    let response = super::wait_for_first_content(response).await.unwrap();
    let ExecBody::Stream(mut stream) = response.body else {
        panic!("stream response expected")
    };
    use futures::StreamExt;
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    let output = String::from_utf8_lossy(&bytes);
    assert!(output.contains("role"));
    assert!(output.contains("ready"));
    assert!(output.contains("[DONE]"));
}

#[tokio::test]
async fn spaced_json_split_across_chunks_counts_as_content() {
    let stream = futures::stream::iter([
        Ok::<_, busbar_core::Error>(bytes::Bytes::from_static(
            b"data: {\"choices\": [{\"delta\": {\"cont",
        )),
        Ok(bytes::Bytes::from_static(b"ent\": \"ready\"}}]}\n\n")),
    ]);
    let response = ExecResponse {
        status: 200,
        headers: HeaderMap::new(),
        body: ExecBody::Stream(Box::pin(stream)),
        metrics: std::sync::Arc::new(ExecMetrics::default()),
    };
    assert!(super::wait_for_first_content(response).await.is_ok());
}

#[tokio::test]
async fn retryable_member_failure_advances_and_success_records_actual_model() {
    let attempt = AttemptRecorder::new(vec![Ok(response(503, b"busy")), Ok(response(200, b"ok"))]);
    let state = ComboState::default();
    let db = busbar_db::Db::open(":memory:").unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    let repo = busbar_db::repo::Repo::new(db);
    let result = fallback(
        &attempt,
        &state,
        &repo,
        request(
            &["a/x", "b/y"],
            "fallback",
            &[401, 402, 403, 429, 502, 503, 504],
        ),
    )
    .await
    .unwrap();
    assert_eq!(result.model, "b/y");
    assert_eq!(*attempt.models.lock().unwrap(), ["a/x", "b/y"]);
    assert_eq!(
        state.order(
            "lkgp",
            &["a/x".into(), "b/y".into()],
            "combo",
            1,
            true,
            "",
            &HashMap::new()
        )[0],
        "b/y"
    );
}

#[tokio::test]
async fn nonretryable_request_error_is_final_not_later_gateway_failure() {
    let attempt = AttemptRecorder::new(vec![
        Ok(response(400, b"invalid")),
        Ok(response(503, b"busy")),
    ]);
    let db = busbar_db::Db::open(":memory:").unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    let repo = busbar_db::repo::Repo::new(db);
    let state = ComboState::default();
    let result = fallback(
        &attempt,
        &state,
        &repo,
        request(&["a/x", "b/y"], "fallback", &[401, 429, 502, 503, 504]),
    )
    .await;
    assert!(matches!(result, Err(Error::Upstream { status: 400, .. })));
}

/// A repo holding one active custom JSON connection under provider `cj`.
fn repo_with_custom_json_member() -> busbar_db::repo::Repo {
    let db = busbar_db::Db::open(":memory:").unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    let repo = busbar_db::repo::Repo::new(db);
    let data = json!({"providerSpecificData":{"apiType":"custom-json"}});
    repo.create_provider_connection(
        "conn-cj",
        "cj",
        "apikey",
        "Business API",
        Some(1),
        data.as_object().unwrap(),
    )
    .unwrap();
    repo
}

// go: isCustomJSONConn: a custom JSON endpoint may already have run its side effect, so its
// failure ends the turn instead of falling through to the next member.
#[tokio::test]
async fn custom_json_member_failure_ends_the_turn() {
    let attempt = AttemptRecorder::new(vec![
        Ok(response(503, b"business backend down")),
        Ok(response(200, b"ok")),
    ]);
    let repo = repo_with_custom_json_member();
    let result = fallback(
        &attempt,
        &ComboState::default(),
        &repo,
        request(&["cj/orders", "b/y"], "fallback", &[502, 503, 504]),
    )
    .await;
    match result {
        Err(Error::Upstream { status: 503, body }) => assert_eq!(body, "business backend down"),
        Err(error) => panic!("unexpected error: {error}"),
        Ok(done) => panic!("turn continued on {}", done.model),
    }
    assert_eq!(
        *attempt.models.lock().unwrap(),
        ["cj/orders"],
        "the next member must never be attempted"
    );
}

#[tokio::test]
async fn custom_json_transport_error_ends_the_turn() {
    let attempt = AttemptRecorder::new(vec![
        Err(Error::Transport("connection reset".into())),
        Ok(response(200, b"ok")),
    ]);
    let repo = repo_with_custom_json_member();
    let result = fallback(
        &attempt,
        &ComboState::default(),
        &repo,
        request(&["cj/orders", "b/y"], "fallback", &[502, 503, 504]),
    )
    .await;
    assert!(result.is_err(), "transport failure on a custom JSON member is final");
    assert_eq!(*attempt.models.lock().unwrap(), ["cj/orders"]);
}

// go: internal/handlers/chat/custom_json_test.go::TestCustomJSON_ComboResponseTimeoutDoesNotReplay
#[tokio::test]
async fn custom_json_combo_response_timeout_does_not_replay_business_call() {
    for stream in [false, true] {
        // The business backend takes six times the combo's first-token timeout.
        let attempt = AttemptRecorder::new(vec![
            Ok(response(200, b"business done")),
            Ok(response(200, b"must not replay")),
        ])
        .slow(std::time::Duration::from_millis(60));
        let repo = repo_with_custom_json_member();
        let mut combo = request(&["cj/orders", "b/y"], "fallback", &[502, 503, 504]);
        combo.stream = stream;
        combo.strategy.first_token_timeout_ms = 10;
        let result = fallback(&attempt, &ComboState::default(), &repo, combo)
            .await
            .expect("business member answer is served once");
        assert!(
            matches!(&result.response.body, ExecBody::Buffered(body) if body.as_ref() == b"business done"),
            "stream={stream}"
        );
        assert_eq!(result.model, "cj/orders", "stream={stream}");
        assert_eq!(
            *attempt.models.lock().unwrap(),
            ["cj/orders"],
            "stream={stream}: the next member must never be called"
        );
    }
}

#[tokio::test]
async fn custom_json_provider_scope_refusal_only_skips_the_member() {
    let refusal: &'static str = crate::provider_limits::provider_limited_body(&[crate::provider_limits::ProviderLimitAttempt {
        provider: "cj".into(),
        axis: "rpm".into(),
        limit: 10,
        retry_after: 1,
        ..Default::default()
    }])
    .leak();
    let attempt = AttemptRecorder::new(vec![
        Ok(response(429, refusal.as_bytes())),
        Ok(response(200, b"ok")),
    ]);
    let repo = repo_with_custom_json_member();
    let result = fallback(
        &attempt,
        &ComboState::default(),
        &repo,
        request(&["cj/orders", "b/y"], "fallback", &[429]),
    )
    .await
    .unwrap();
    assert_eq!(result.model, "b/y");
}
