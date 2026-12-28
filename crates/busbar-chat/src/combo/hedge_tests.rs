//! Ports of the Go `combo_hedge_test.go` scenarios. Go gates the raced members'
//! writes through a shared ResponseWriter; here a race resolves to exactly one
//! returned response and the losing arm's future is dropped, so the same
//! observable guarantees (one stream reaches the client, the loser's request is
//! cancelled, unstarted hedges are not spent) are asserted on that boundary.

use super::*;
use crate::combo::cascade::ModelPrice;
use crate::combo::dispatch::{ComboRequest, fallback_with_hedge_delay};
use crate::combo::strategy::ComboState;
use bytes::Bytes;
use futures::{StreamExt, stream};
use http::HeaderMap;
use busbar_db::settings::ComboStrategy;
use busbar_executor::ExecBody;
use busbar_executor::{ExecMetrics, ExecResponse};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;

pub(crate) const DELAY: Duration = Duration::from_millis(20);

pub(crate) fn sse(text: &str) -> Bytes {
    Bytes::from(format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}}}}]}}\n\ndata: [DONE]\n\n"
    ))
}

pub(crate) fn stream_response(
    stream: impl futures::Stream<Item = Result<Bytes>> + Send + 'static,
) -> ExecResponse {
    ExecResponse {
        status: 200,
        headers: HeaderMap::new(),
        body: ExecBody::Stream(Box::pin(stream)),
        metrics: Arc::new(ExecMetrics::default()),
    }
}

pub(crate) fn answer(text: &str) -> ExecResponse {
    stream_response(stream::iter([Ok(sse(text))]))
}

/// Sets `flag` when dropped: proof the upstream request was cancelled.
pub(crate) struct DropFlag(Arc<AtomicBool>);
impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A stream that sends the response headers and then never produces a byte.
pub(crate) fn stalled(flag: Arc<AtomicBool>) -> ExecResponse {
    let guard = DropFlag(flag);
    stream_response(stream::pending::<Result<Bytes>>().map(move |item| {
        let _keep = &guard;
        item
    }))
}

pub(crate) type Handler =
    Box<dyn Fn(usize) -> futures::future::BoxFuture<'static, Result<ExecResponse>> + Send + Sync>;

/// Per-model scripted upstream; the closure receives the 1-based hit number.
pub(crate) struct Upstreams {
    handlers: HashMap<String, Handler>,
    hits: HashMap<String, AtomicUsize>,
}

impl Upstreams {
    pub(crate) fn new(entries: Vec<(&str, Handler)>) -> Self {
        let mut handlers = HashMap::new();
        let mut hits = HashMap::new();
        for (model, handler) in entries {
            handlers.insert(model.to_owned(), handler);
            hits.insert(model.to_owned(), AtomicUsize::new(0));
        }
        Self { handlers, hits }
    }
    pub(crate) fn hits(&self, model: &str) -> usize {
        self.hits[model].load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl ModelAttempt for Upstreams {
    async fn attempt(&self, request: AttemptRequest) -> Result<ExecResponse> {
        let hit = self.hits[&request.model].fetch_add(1, Ordering::SeqCst) + 1;
        (self.handlers[&request.model])(hit).await
    }
}

pub(crate) fn handler<F, Fut>(f: F) -> Handler
where
    F: Fn(usize) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<ExecResponse>> + Send + 'static,
{
    Box::new(move |hit| Box::pin(f(hit)))
}

pub(crate) fn repo() -> busbar_db::repo::Repo {
    let db = busbar_db::Db::open(":memory:").unwrap();
    busbar_db::schema::ensure_core_schema(&db).unwrap();
    busbar_db::repo::Repo::new(db)
}

/// Schema creation is slow in debug builds; build it once so it never lands
/// inside a timing assertion.
pub(crate) fn shared_repo() -> &'static busbar_db::repo::Repo {
    static REPO: std::sync::OnceLock<busbar_db::repo::Repo> = std::sync::OnceLock::new();
    REPO.get_or_init(repo)
}

pub(crate) fn combo(members: &[&str], stream: bool, first_token_timeout_ms: i64) -> ComboRequest {
    ComboRequest {
        name: "hedge-combo".into(),
        members: members.iter().map(|m| (*m).into()).collect(),
        strategy: ComboStrategy {
            strategy: "fallback".into(),
            first_token_timeout_ms,
            ..ComboStrategy::default()
        },
        body: serde_json::json!({"messages":[{"role":"user","content":"hi"}],"stream":stream}),
        stream,
        client_format: busbar_core::ClientFormat::Chat,
        conversation: String::new(),
        new_turn: true,
        fallback_status_codes: vec![401, 402, 403, 429, 502, 503, 504],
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

pub(crate) async fn run(
    upstreams: &Upstreams,
    state: &ComboState,
    request: ComboRequest,
) -> Result<(String, String)> {
    run_with_delay(upstreams, state, request, DELAY).await
}

/// `run` with the production hedge delay, i.e. no hedge inside short budgets.
pub(crate) async fn run_unhedged(
    upstreams: &Upstreams,
    state: &ComboState,
    request: ComboRequest,
) -> Result<(String, String)> {
    run_with_delay(upstreams, state, request, HEDGE_DELAY).await
}

async fn run_with_delay(
    upstreams: &Upstreams,
    state: &ComboState,
    request: ComboRequest,
    delay: Duration,
) -> Result<(String, String)> {
    let response =
        fallback_with_hedge_delay(upstreams, state, shared_repo(), request, delay).await?;
    let body = match response.response.body {
        ExecBody::Buffered(bytes) => bytes,
        ExecBody::Stream(mut body) => {
            let mut all = Vec::new();
            while let Some(chunk) = body.next().await {
                all.extend_from_slice(&chunk?);
            }
            all.into()
        }
    };
    Ok((response.model, String::from_utf8_lossy(&body).into_owned()))
}

// go: internal/handlers/chat/combo_hedge_test.go::TestComboChat_HedgeWinsAfterDelayAndLoserCancelled
// go: internal/handlers/chat/combo_hedge_test.go::TestComboHedgeRace_FirstWriteWinsLoserCancelled
#[tokio::test]
async fn hedge_wins_after_delay_and_loser_cancelled() {
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = cancelled.clone();
    let upstreams = Upstreams::new(vec![
        (
            "provider1/m1",
            handler(move |hit| {
                let flag = flag.clone();
                async move {
                    if hit == 1 {
                        Ok(stalled(flag))
                    } else {
                        Ok(answer("second turn from member 1"))
                    }
                }
            }),
        ),
        (
            "provider2/m2",
            handler(|_| async {
                tokio::time::sleep(Duration::from_millis(30)).await;
                Ok(answer("fast answer"))
            }),
        ),
    ]);
    let state = ComboState::default();
    shared_repo();
    let started = Instant::now();
    let (model, out) = run(
        &upstreams,
        &state,
        combo(&["provider1/m1", "provider2/m2"], true, 400),
    )
    .await
    .expect("combo response");
    assert_eq!(model, "provider2/m2");
    assert!(out.contains("fast answer"), "{out}");
    assert!(
        !out.contains("slow answer"),
        "the stalled member's bytes reached the client"
    );
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "the answer waited out the first member's budget: {:?}",
        started.elapsed()
    );
    assert!(
        cancelled.load(Ordering::SeqCst),
        "the stalled member's upstream request was never cancelled"
    );
    assert_eq!(upstreams.hits("provider2/m2"), 1);

    // The loser never served a byte: it must not be benched by its own loss.
    let (model2, out2) = run(
        &upstreams,
        &state,
        combo(&["provider1/m1", "provider2/m2"], true, 400),
    )
    .await
    .expect("second turn");
    assert_eq!(model2, "provider1/m1");
    assert!(out2.contains("second turn from member 1"), "{out2}");
}

// go: internal/handlers/chat/combo_hedge_test.go::TestComboChat_FirstMemberStreamsImmediatelyNoHedge
#[tokio::test]
async fn first_member_streams_immediately_no_hedge() {
    let upstreams = Upstreams::new(vec![
        (
            "provider1/m1",
            handler(|_| async { Ok(answer("immediate answer")) }),
        ),
        (
            "provider2/m2",
            handler(|_| async { Ok(answer("second answer")) }),
        ),
    ]);
    let (_, out) = run(
        &upstreams,
        &ComboState::default(),
        combo(&["provider1/m1", "provider2/m2"], true, 400),
    )
    .await
    .expect("response");
    assert!(out.contains("immediate answer"), "{out}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        upstreams.hits("provider2/m2"),
        0,
        "a member that answered inside the delay started a hedge"
    );
}

// go: internal/handlers/chat/combo_hedge_test.go::TestComboChat_NonStreamingComboDoesNotHedge
// go: internal/handlers/chat/combo_hedge_test.go::TestComboHedgeGate_RelaysWhenNoRaceIsArmed
#[tokio::test]
async fn non_streaming_combo_does_not_hedge() {
    let upstreams = Upstreams::new(vec![
        (
            "provider1/m1",
            handler(|_| async {
                tokio::time::sleep(Duration::from_millis(60)).await;
                Ok(ExecResponse {
                    status: 200,
                    headers: HeaderMap::new(),
                    body: ExecBody::Buffered(Bytes::from_static(
                        br#"{"choices":[{"message":{"role":"assistant","content":"nonstream answer"}}]}"#,
                    )),
                    metrics: Arc::new(ExecMetrics::default()),
                })
            }),
        ),
        (
            "provider2/m2",
            handler(|_| async { Ok(answer("second answer")) }),
        ),
    ]);
    let (model, out) = run(
        &upstreams,
        &ComboState::default(),
        combo(&["provider1/m1", "provider2/m2"], false, 400),
    )
    .await
    .expect("response");
    assert_eq!(model, "provider1/m1");
    assert!(out.contains("nonstream answer"), "{out}");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        upstreams.hits("provider2/m2"),
        0,
        "a non-streaming combo started a hedge"
    );
}

// go: internal/handlers/chat/combo_hedge_test.go::TestComboChat_SingleMemberComboDoesNotHedge
#[tokio::test]
async fn single_member_combo_does_not_hedge() {
    let upstreams = Upstreams::new(vec![(
        "provider1/m1",
        handler(|_| async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            Ok(answer("solo answer"))
        }),
    )]);
    let (_, out) = run(
        &upstreams,
        &ComboState::default(),
        combo(&["provider1/m1"], true, 400),
    )
    .await
    .expect("response");
    assert_eq!(upstreams.hits("provider1/m1"), 1);
    assert!(out.contains("solo answer"), "{out}");
}

// go: internal/handlers/chat/combo_hedge_test.go::TestComboChat_AllMembersStallHedgeBoundedError
#[tokio::test]
async fn all_members_stall_hedge_bounded_error() {
    let flag = Arc::new(AtomicBool::new(false));
    let (a, b) = (flag.clone(), flag);
    let upstreams = Upstreams::new(vec![
        (
            "provider1/m1",
            handler(move |_| {
                let a = a.clone();
                async move { Ok(stalled(a)) }
            }),
        ),
        (
            "provider2/m2",
            handler(move |_| {
                let b = b.clone();
                async move { Ok(stalled(b)) }
            }),
        ),
    ]);
    shared_repo();
    let started = Instant::now();
    let error = run(
        &upstreams,
        &ComboState::default(),
        combo(&["provider1/m1", "provider2/m2"], true, 300),
    )
    .await
    .expect_err("all members stall");
    assert!(
        matches!(error, Error::Upstream { status: 504, .. }),
        "expected a bounded 504, got {error:?}"
    );
    assert!(
        started.elapsed() < Duration::from_millis(600),
        "the all-stall turn ran for {:?}: the hedge was not budget-capped",
        started.elapsed()
    );
}

// go: internal/handlers/chat/combo_hedge_test.go::TestComboHedgeRace_UnstartedHedgeIsNotSpent
#[tokio::test]
async fn unstarted_hedge_is_not_spent() {
    // The primary fails long before the (here: 10s) delay, so no hedge ever ran;
    // the next member must still be tried, exactly once.
    let upstreams = Upstreams::new(vec![
        (
            "provider1/m1",
            handler(|_| async {
                Ok(ExecResponse {
                    status: 503,
                    headers: HeaderMap::new(),
                    body: ExecBody::Buffered(Bytes::from_static(b"busy")),
                    metrics: Arc::new(ExecMetrics::default()),
                })
            }),
        ),
        (
            "provider2/m2",
            handler(|_| async { Ok(answer("fallback answer")) }),
        ),
    ]);
    let repo = repo();
    let response = fallback_with_hedge_delay(
        &upstreams,
        &ComboState::default(),
        &repo,
        combo(&["provider1/m1", "provider2/m2"], true, 20_000),
        Duration::from_secs(10),
    )
    .await
    .expect("fallback response");
    assert_eq!(response.model, "provider2/m2");
    assert_eq!(upstreams.hits("provider1/m1"), 1);
    assert_eq!(upstreams.hits("provider2/m2"), 1);
}

// go: internal/handlers/chat/combo_hedge_test.go::TestComboHedgeArms_Conditions
#[test]
fn hedge_arms_conditions() {
    let second = Duration::from_secs(1);
    let delay = Duration::from_millis(100);
    // (streaming, has next member, budget, delay, want)
    let cases = [
        (true, true, second, delay, true),
        (false, true, second, delay, false),
        (true, false, second, delay, false),
        (true, true, Duration::ZERO, Duration::ZERO, false),
        (true, true, Duration::from_millis(50), delay, false),
    ];
    for (streaming, next, budget, delay, want) in cases {
        assert_eq!(
            hedge_arms(streaming, next, budget, delay),
            want,
            "{streaming} {next} {budget:?}"
        );
    }
}
