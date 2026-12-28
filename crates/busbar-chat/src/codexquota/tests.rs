use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use async_trait::async_trait;
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use chrono::{DateTime, TimeZone, Utc};
use parking_lot::Mutex;
use serde_json::{Value, json};

use super::*;

fn utc(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(y, mo, d, h, mi, s).unwrap()
}

fn ref_now() -> DateTime<Utc> {
    utc(2026, 9, 28, 12, 0, 0)
}

fn parse(body: &str) -> Usage {
    parse_usage(body.as_bytes()).expect("parse")
}

fn json_of(raw: &str) -> Value {
    serde_json::from_str(raw).expect("json")
}

async fn serve(router: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{addr}")
}

fn endpoints(base: &str) -> Endpoints {
    Endpoints {
        usage: base.to_owned(),
        subscription: base.to_owned(),
        reset_credits: format!("{base}/credits"),
        consume_reset_credits: format!("{base}/credits/consume"),
    }
}

fn reset_error_of(error: Error) -> ResetCreditError {
    match error {
        Error::Reset(error) => error,
        other => panic!("error = {other:?}, want a ResetCreditError"),
    }
}

fn assert_reset_error(error: Error, status: u16, code: &str) {
    let typed = reset_error_of(error);
    assert_eq!((typed.status, typed.code), (status, code));
}

// go: internal/codexquota/quota_test.go::TestParseUsage_WindowEnvelopes
#[test]
fn parse_usage_window_envelopes() {
    struct Case {
        name: &'static str,
        body: &'static str,
        session: f64,
        weekly: Option<f64>,
        plan: &'static str,
        limit_reached: Option<bool>,
        reset_credits: i64,
    }
    let cases = [
        Case {
            name: "rate_limit envelope with both windows",
            body: r#"{"plan_type":"plus","rate_limit":{"limit_reached":false,
                "primary_window":{"used_percent":0,"reset_at":1712345678},
                "secondary_window":{"used_percent":65,"reset_at":1712432078}}}"#,
            session: 0.0,
            weekly: Some(65.0),
            plan: "plus",
            limit_reached: Some(false),
            reset_credits: 0,
        },
        Case {
            name: "rate_limits envelope",
            body: r#"{"rate_limits":{"primary_window":{"percent_used":42}}}"#,
            session: 42.0,
            weekly: None,
            plan: "unknown",
            limit_reached: None,
            reset_credits: 0,
        },
        Case {
            name: "rate_limits_by_limit_id codex envelope",
            body: r#"{"rate_limits_by_limit_id":{"codex":{"primary_window":{"used_percent":7}}}}"#,
            session: 7.0,
            weekly: None,
            plan: "unknown",
            limit_reached: None,
            reset_credits: 0,
        },
        Case {
            name: "nested rate_limit level is unwrapped",
            body: r#"{"rate_limit":{"rate_limit":{"primary_window":{"used_percent":88}}}}"#,
            session: 88.0,
            weekly: None,
            plan: "unknown",
            limit_reached: None,
            reset_credits: 0,
        },
        Case {
            name: "plan falls back to summary.plan",
            body: r#"{"summary":{"plan":"pro"},"rate_limit":{"primary_window":{"used_percent":0}}}"#,
            session: 0.0,
            weekly: None,
            plan: "pro",
            limit_reached: None,
            reset_credits: 0,
        },
        Case {
            name: "limit_reached and reset credits",
            body: r#"{"rate_limit":{"limit_reached":true,"primary_window":{"used_percent":100}},
                "rate_limit_reset_credits":{"available_count":2}}"#,
            session: 100.0,
            weekly: None,
            plan: "unknown",
            limit_reached: Some(true),
            reset_credits: 2,
        },
        Case {
            name: "missing secondary window stays nil",
            body: r#"{"rate_limit":{"primary_window":{"used_percent":0}}}"#,
            session: 0.0,
            weekly: None,
            plan: "unknown",
            limit_reached: None,
            reset_credits: 0,
        },
        Case {
            name: "used percent is clamped to 0..100",
            body: r#"{"rate_limit":{"primary_window":{"used_percent":140}}}"#,
            session: 100.0,
            weekly: None,
            plan: "unknown",
            limit_reached: None,
            reset_credits: 0,
        },
    ];
    for case in cases {
        let usage = parse(case.body);
        let session = usage.session.as_ref().expect(case.name);
        assert_eq!(session.used_percent, case.session, "{}", case.name);
        assert_eq!(usage.plan, case.plan, "{}", case.name);
        assert_eq!(usage.limit_reached, case.limit_reached, "{}", case.name);
        assert_eq!(usage.reset_credits, case.reset_credits, "{}", case.name);
        assert_eq!(
            usage.weekly.as_ref().map(|window| window.used_percent),
            case.weekly,
            "{}",
            case.name
        );
    }
}

// go: internal/codexquota/quota_test.go::TestParseUsage_Remaining
#[test]
fn parse_usage_remaining() {
    let usage = parse(
        r#"{"rate_limit":{"primary_window":{"used_percent":65},"secondary_window":{"used_percent":100}}}"#,
    );
    assert_eq!(usage.session.unwrap().remaining(), 35.0);
    assert_eq!(usage.weekly.unwrap().remaining(), 0.0);
}

// go: internal/codexquota/quota_test.go::TestParseUsage_ResetTime
#[test]
fn parse_usage_reset_time() {
    let cases = [
        (
            r#"{"rate_limit":{"primary_window":{"used_percent":0,"reset_at":1712345678}}}"#,
            DateTime::from_timestamp(1712345678, 0).unwrap(),
        ),
        (
            r#"{"rate_limit":{"primary_window":{"used_percent":0,"reset_at":1712345678000}}}"#,
            DateTime::from_timestamp_millis(1712345678000).unwrap(),
        ),
        (
            r#"{"rate_limit":{"primary_window":{"used_percent":0,"resets_at":1712345678}}}"#,
            DateTime::from_timestamp(1712345678, 0).unwrap(),
        ),
        (
            r#"{"rate_limit":{"primary_window":{"used_percent":0,"reset_at":"1712345678"}}}"#,
            DateTime::from_timestamp(1712345678, 0).unwrap(),
        ),
        (
            r#"{"rate_limit":{"primary_window":{"used_percent":0,"reset_at":"2024-04-05T04:54:38Z"}}}"#,
            utc(2024, 4, 5, 4, 54, 38),
        ),
    ];
    for (body, want) in cases {
        assert_eq!(parse(body).session.unwrap().reset_at, Some(want), "{body}");
    }
}

// go: internal/codexquota/quota_test.go::TestParseUsage_UnparseableResetStaysNil
#[test]
fn parse_usage_unparseable_reset_stays_nil() {
    let usage =
        parse(r#"{"rate_limit":{"primary_window":{"used_percent":0,"reset_at":"not-a-date"}}}"#);
    assert_eq!(usage.session.expect("session").reset_at, None);
}

// go: internal/codexquota/quota_test.go::TestParseUsage_ReviewAndSparkWindows
#[test]
fn parse_usage_review_and_spark_windows() {
    let usage = parse(
        r#"{
        "rate_limit":{"primary_window":{"used_percent":10},"secondary_window":{"used_percent":20}},
        "rate_limits_by_limit_id":{
            "code_review":{"primary_window":{"used_percent":30},"secondary_window":{"used_percent":40}},
            "gpt-5.3-codex-spark":{"primary_window":{"used_percent":50}}
        }}"#,
    );
    let used = |window: &Option<Window>| window.as_ref().map(|window| window.used_percent);
    assert_eq!(used(&usage.session), Some(10.0));
    assert_eq!(used(&usage.weekly), Some(20.0));
    assert_eq!(used(&usage.review_session), Some(30.0));
    assert_eq!(used(&usage.review_weekly), Some(40.0));
    assert_eq!(used(&usage.spark_session), Some(50.0));
    assert_eq!(usage.spark_weekly, None);
}

// go: internal/codexquota/quota_test.go::TestParseUsage_AdditionalRateLimitsScan
#[test]
fn parse_usage_additional_rate_limits_scan() {
    let usage = parse(
        r#"{
        "rate_limit":{"primary_window":{"used_percent":0}},
        "additional_rate_limits":[
            {"limit_name":"something_else","primary_window":{"used_percent":1}},
            {"limit_name":"code_review","primary_window":{"used_percent":15}}
        ]}"#,
    );
    assert_eq!(usage.review_session.expect("review").used_percent, 15.0);
}

// go: internal/codexquota/quota_test.go::TestParseUsage_RejectsGarbage
#[test]
fn parse_usage_rejects_garbage() {
    assert!(parse_usage(b"not json").is_err());
}

#[derive(Default, Clone)]
struct Seen {
    headers: Arc<Mutex<Vec<HeaderMap>>>,
}

// go: internal/codexquota/quota_test.go::TestFetch_SendsOnlyTheTwoUpstreamHeaders
#[tokio::test]
async fn fetch_sends_only_the_two_upstream_headers() {
    let seen = Seen::default();
    let router = Router::new()
        .route(
            "/",
            get(|State(seen): State<Seen>, headers: HeaderMap| async move {
                seen.headers.lock().push(headers);
                r#"{"rate_limit":{"primary_window":{"used_percent":0}}}"#
            }),
        )
        .with_state(seen.clone());
    let base = serve(router).await;
    let usage = fetch(&reqwest::Client::new(), &endpoints(&base), "tok-123")
        .await
        .expect("fetch");
    assert!(usage.session.is_some());
    let headers = seen.headers.lock();
    assert_eq!(headers[0]["authorization"], "Bearer tok-123");
    assert_eq!(headers[0]["accept"], "application/json");
    // Upstream parity: no Codex CLI identity on the wham endpoint.
    assert!(headers[0].get("originator").is_none());
}

// A quota read made for a relay-bound connection is addressed to the relay and names the real
// endpoint, instead of leaving from the host's own address.
#[tokio::test]
async fn fetch_through_an_edge_relay_dials_the_relay_and_names_the_endpoint() {
    let seen = Seen::default();
    let router = Router::new()
        .route(
            "/",
            get(|State(seen): State<Seen>, headers: HeaderMap| async move {
                seen.headers.lock().push(headers);
                r#"{"rate_limit":{"primary_window":{"used_percent":0}}}"#
            }),
        )
        .with_state(seen.clone());
    let relay = serve(router).await;
    let client = crate::egress_client::EgressClient::new(reqwest::Client::new(), Some(relay));
    let wham = Endpoints {
        usage: "https://wham.example/backend-api/wham/usage".into(),
        ..Endpoints::default()
    };
    let usage = fetch(&client, &wham, "tok-123").await.expect("fetch");
    assert!(usage.session.is_some());
    let headers = seen.headers.lock();
    assert_eq!(headers[0]["x-relay-target"], "https://wham.example");
    assert_eq!(headers[0]["x-relay-path"], "/backend-api/wham/usage");
    assert_eq!(headers[0]["authorization"], "Bearer tok-123");
}

// go: internal/codexquota/quota_test.go::TestFetch_ClassifiesProxyRefusal
#[test]
fn fetch_classifies_proxy_refusal() {
    assert!(proxy_refused("Get \"https://x\": Forbidden"));
    assert!(!proxy_refused("connection reset by peer"));
    let error = Error::ProxyRefused {
        url: "u".into(),
        source: "Forbidden".into(),
    };
    assert!(matches!(error, Error::ProxyRefused { .. }));
}

// go: internal/codexquota/quota_test.go::TestFetch_Non2xxIsStatusError
#[tokio::test]
async fn fetch_non_2xx_is_status_error() {
    let router = Router::new().route(
        "/",
        get(|| async { (StatusCode::FORBIDDEN, r#"{"detail":"nope"}"#) }),
    );
    let base = serve(router).await;
    let error = fetch(&reqwest::Client::new(), &endpoints(&base), "tok")
        .await
        .expect_err("status error");
    assert!(matches!(error, Error::Status(403)), "{error:?}");
}

// go: internal/codexquota/quota_test.go::TestFetch_RequiresToken
#[tokio::test]
async fn fetch_requires_token() {
    assert!(
        fetch(&reqwest::Client::new(), &Endpoints::default(), "  ")
            .await
            .is_err()
    );
}

// go: internal/codexquota/quota_test.go::TestWindow_Remaining
#[test]
fn window_remaining() {
    assert_eq!(remaining(None), 0.0);
    let window = |used_percent| Window {
        used_percent,
        reset_at: None,
    };
    assert_eq!(window(35.5).remaining(), 64.5);
    assert_eq!(window(110.0).remaining(), 0.0);
}

// go: internal/codexquota/quota_test.go::TestErrors_StringAndUnwrap
#[test]
fn errors_string_and_unwrap() {
    assert!(Error::Status(404).to_string().contains("404"));
    let refused = Error::ProxyRefused {
        url: "https://example.com".into(),
        source: "connection refused".into(),
    };
    assert!(refused.to_string().contains("https://example.com"));
    let reset = reset_error_text();
    assert!(reset.contains("no_credit") && reset.contains("no available credits"));
}

fn reset_error_text() -> String {
    Error::Reset(ResetCreditError {
        status: 409,
        code: "no_credit",
        message: "no available credits".into(),
    })
    .to_string()
}

// go: internal/codexquota/quota_test.go::TestFiniteNum_EdgeCases
#[test]
fn finite_num_edge_cases() {
    let cases = [
        (json!(10), 10.0),
        (json!("25.5"), 25.5),
        (json!("invalid"), 0.0),
        (json!("NaN"), 0.0),
        (json!("inf"), 0.0),
        (json!({"val": 55.0}), 55.0),
        (json!({"val": "77.5"}), 77.5),
        (json!({"other": 1.0}), 0.0),
        (Value::Null, 0.0),
    ];
    for (input, want) in cases {
        assert_eq!(finite_num(&input), want, "{input}");
    }
}

// go: internal/codexquota/quota_test.go::TestFetch_SuccessWithDefaultClient
#[tokio::test]
async fn fetch_success_with_default_client() {
    let router = Router::new().route(
        "/",
        get(|| async {
            r#"{"plan_type":"plus","rate_limit":{"primary_window":{"used_percent":10}}}"#
        }),
    );
    let base = serve(router).await;
    let usage = fetch(&reqwest::Client::new(), &endpoints(&base), "valid-token")
        .await
        .expect("fetch");
    assert_eq!(usage.plan, "plus");
}

// go: internal/codexquota/resetcredits_test.go::TestParseAvailableResetCredits_FiltersAndOrders
#[test]
fn parse_available_reset_credits_filters_and_orders() {
    let payload = json_of(
        r#"{"credits":[
        {"credit_id":"soon","expires_at":"2026-09-28T13:00:00Z"},
        {"credit_id":"gone-expired","expires_at":"2026-09-28T11:00:00Z"},
        {"credit_id":"consumed","status":"consumed"},
        {"credit_id":"already-redeemed","redeemed":true},
        {"credit_id":"not-available","available":false},
        {"credit_id":"later","expires_at":"2026-09-29T09:00:00Z"},
        {"credit_id":"no-expiry"}
    ]}"#,
    );
    let list = parse_available_reset_credits(&payload, ref_now());
    let ids: Vec<_> = list
        .credits
        .iter()
        .map(|credit| credit.id.as_str())
        .collect();
    assert_eq!(ids, ["soon", "later", "no-expiry"]);
}

// go: internal/codexquota/resetcredits_test.go::TestParseAvailableResetCredits_AcceptedPayloadShapes
#[test]
fn parse_available_reset_credits_accepted_payload_shapes() {
    for raw in [
        r#"[{"credit_id":"a"}]"#,
        r#"{"credits":[{"credit_id":"a"}]}"#,
        r#"{"reset_credits":[{"credit_id":"a"}]}"#,
        r#"{"resetCredits":[{"credit_id":"a"}]}"#,
        r#"{"rate_limit_reset_credits":[{"credit_id":"a"}]}"#,
        r#"{"rateLimitResetCredits":[{"credit_id":"a"}]}"#,
        r#"{"items":[{"credit_id":"a"}]}"#,
        r#"{"data":[{"credit_id":"a"}]}"#,
    ] {
        let list = parse_available_reset_credits(&json_of(raw), ref_now());
        assert_eq!(list.credits.len(), 1, "{raw}");
        assert_eq!(list.credits[0].id, "a", "{raw}");
    }
}

// go: internal/codexquota/resetcredits_test.go::TestParseAvailableResetCredits_AvailableCount
#[test]
fn parse_available_reset_credits_available_count() {
    for (raw, want) in [
        (r#"{"credits":[{"credit_id":"a"}],"available_count":7}"#, 7),
        (r#"{"credits":[{"credit_id":"a"}],"availableCount":"4"}"#, 4),
        (r#"{"credits":[{"credit_id":"a"},{"credit_id":"b"}]}"#, 2),
        (r#"{"credits":[{"credit_id":"a"}],"available_count":-3}"#, 0),
        (
            r#"{"credits":[{"credit_id":"a","status":"used"}],"available_count":5}"#,
            5,
        ),
    ] {
        let list = parse_available_reset_credits(&json_of(raw), ref_now());
        assert_eq!(list.available_count, want, "{raw}");
    }
}

// go: internal/codexquota/resetcredits_test.go::TestParseAvailableResetCredits_SkipsCreditWithoutID
#[test]
fn parse_available_reset_credits_skips_credit_without_id() {
    let list = parse_available_reset_credits(
        &json_of(r#"[{"title":"nameless"},{"credit_id":"real"}]"#),
        ref_now(),
    );
    assert_eq!(list.credits.len(), 1);
    assert_eq!(list.credits[0].id, "real");
}

// go: internal/codexquota/resetcredits_test.go::TestSelectResetCredit
#[test]
fn select_reset_credit_cases() {
    let credit = |id: &str| ResetCredit {
        id: id.into(),
        ..ResetCredit::default()
    };
    let list = ResetCreditList {
        credits: vec![credit("soon"), credit("later")],
        available_count: 2,
    };
    assert_eq!(select_reset_credit(&list, "").unwrap().id, "soon");
    assert_eq!(select_reset_credit(&list, "later").unwrap().id, "later");
    let vanished = select_reset_credit(&list, "vanished").unwrap_err();
    assert_eq!(
        (vanished.status, vanished.code),
        (409, "selected_credit_unavailable")
    );
    let empty = select_reset_credit(&ResetCreditList::default(), "").unwrap_err();
    assert_eq!((empty.status, empty.code), (409, "no_credit"));
}

// go: internal/codexquota/resetcredits_test.go::TestParseConsumeOutcome
#[test]
fn parse_consume_outcome_cases() {
    for (payload, want) in [
        (json!({"outcome":"reset"}), OUTCOME_RESET),
        (json!({"outcome":"RESET"}), OUTCOME_RESET),
        (json!("reset"), OUTCOME_RESET),
        (json!({"code":"reset"}), OUTCOME_RESET),
        (
            json!({"outcome":"already_redeemed"}),
            OUTCOME_ALREADY_REDEEMED,
        ),
        (
            json!({"outcome":"alreadyRedeemed"}),
            OUTCOME_ALREADY_REDEEMED,
        ),
    ] {
        assert_eq!(parse_consume_outcome(&payload).unwrap(), want, "{payload}");
    }
    for (payload, status, code) in [
        (json!({"outcome":"no_credit"}), 409, "no_credit"),
        (json!({"outcome":"no_credits"}), 409, "no_credit"),
        (
            json!({"outcome":"nothing_to_reset"}),
            409,
            "nothing_to_reset",
        ),
        (
            json!({"outcome":"weird"}),
            502,
            "unknown_reset_credit_response",
        ),
        (json!({}), 502, "unknown_reset_credit_response"),
    ] {
        let error = parse_consume_outcome(&payload).unwrap_err();
        assert_eq!((error.status, error.code), (status, code), "{payload}");
    }
}

// go: internal/codexquota/resetcredits_test.go::TestKnownConsumeError_IgnoresUnrelatedFailures
#[test]
fn known_consume_error_ignores_unrelated_failures() {
    use super::reset_credits::known_consume_error;
    assert!(known_consume_error(&json!({"message":"upstream exploded"})).is_none());
    assert_eq!(
        known_consume_error(&json!({"outcome":"no_credit"}))
            .unwrap()
            .code,
        "no_credit"
    );
    assert_eq!(
        known_consume_error(&json!({"outcome":"nothing_to_reset"}))
            .unwrap()
            .code,
        "nothing_to_reset"
    );
}

// go: internal/codexquota/resetcredits_test.go::TestResetCredits_MissingTokenIsRefusedLocally
#[tokio::test]
async fn reset_credits_missing_token_is_refused_locally() {
    let client = reqwest::Client::new();
    let endpoints = Endpoints::default();
    let error = list_reset_credits(&client, &endpoints, "", "acct", None, ref_now())
        .await
        .unwrap_err();
    assert_reset_error(error, 401, "codex_access_token_missing");
    let error = consume_reset_credit(
        &client,
        &endpoints,
        "",
        "acct",
        "idem-1",
        "",
        None,
        ref_now(),
    )
    .await
    .unwrap_err();
    assert_reset_error(error, 401, "codex_access_token_missing");
}

// go: internal/codexquota/resetcredits_test.go::TestConsumeResetCredit_RequiresIdempotencyKey
#[tokio::test]
async fn consume_reset_credit_requires_idempotency_key() {
    let error = consume_reset_credit(
        &reqwest::Client::new(),
        &Endpoints::default(),
        "token",
        "acct",
        "",
        "",
        None,
        ref_now(),
    )
    .await
    .unwrap_err();
    assert_reset_error(error, 400, "idempotency_key_required");
}

// go: internal/codexquota/resetcredits_test.go::TestListResetCredits_SendsAccountIdentity
#[tokio::test]
async fn list_reset_credits_sends_account_identity() {
    let seen = Seen::default();
    let router = Router::new()
        .route(
            "/credits",
            get(|State(seen): State<Seen>, headers: HeaderMap| async move {
                seen.headers.lock().push(headers);
                r#"{"credits":[{"credit_id":"c1","expires_at":"2026-09-30T00:00:00Z"}]}"#
            }),
        )
        .with_state(seen.clone());
    let base = serve(router).await;
    let list = list_reset_credits(
        &reqwest::Client::new(),
        &endpoints(&base),
        "tok-abc",
        "acct-xyz",
        None,
        ref_now(),
    )
    .await
    .expect("list");
    assert_eq!(list.credits.len(), 1);
    assert_eq!(list.credits[0].id, "c1");
    let headers = seen.headers.lock();
    assert_eq!(headers[0]["authorization"], "Bearer tok-abc");
    assert_eq!(headers[0]["chatgpt-account-id"], "acct-xyz");
}

struct FreshToken(AtomicBool);

#[async_trait]
impl TokenRefresher for FreshToken {
    async fn refresh(&self) -> Result<String, Error> {
        self.0.store(true, Ordering::SeqCst);
        Ok("fresh".into())
    }
}

// go: internal/codexquota/resetcredits_test.go::TestListResetCredits_RefreshesOnceOn401
#[tokio::test]
async fn list_reset_credits_refreshes_once_on_401() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route(
            "/credits",
            get(
                |State(calls): State<Arc<AtomicUsize>>, headers: HeaderMap| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    if headers["authorization"] == "Bearer stale" {
                        return (StatusCode::UNAUTHORIZED, String::new());
                    }
                    (StatusCode::OK, r#"{"credits":[{"credit_id":"c1"}]}"#.into())
                },
            ),
        )
        .with_state(calls.clone());
    let base = serve(router).await;
    let refresher = FreshToken(AtomicBool::new(false));
    let list = list_reset_credits(
        &reqwest::Client::new(),
        &endpoints(&base),
        "stale",
        "",
        Some(&refresher),
        ref_now(),
    )
    .await
    .expect("list");
    assert!(
        refresher.0.load(Ordering::SeqCst),
        "token should refresh after a 401"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(list.credits.len(), 1);
}

// go: internal/codexquota/resetcredits_test.go::TestListResetCredits_DoesNotRetryWithoutARefresher
#[tokio::test]
async fn list_reset_credits_does_not_retry_without_a_refresher() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route(
            "/credits",
            get(|State(calls): State<Arc<AtomicUsize>>| async move {
                calls.fetch_add(1, Ordering::SeqCst);
                StatusCode::FORBIDDEN
            }),
        )
        .with_state(calls.clone());
    let base = serve(router).await;
    let error = list_reset_credits(
        &reqwest::Client::new(),
        &endpoints(&base),
        "tok",
        "",
        None,
        ref_now(),
    )
    .await
    .unwrap_err();
    assert_reset_error(error, 403, "codex_reset_credit_upstream_error");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

async fn consume_server(
    list_body: &'static str,
    consume: (StatusCode, &'static str),
) -> (String, Arc<Mutex<Option<Value>>>) {
    let body = Arc::new(Mutex::new(None));
    let router = Router::new()
        .route("/credits", get(move || async move { list_body }))
        .route(
            "/credits/consume",
            post(
                move |State(slot): State<Arc<Mutex<Option<Value>>>>, raw: Bytes| async move {
                    *slot.lock() = serde_json::from_slice(&raw).ok();
                    consume
                },
            ),
        )
        .with_state(body.clone());
    (serve(router).await, body)
}

// go: internal/codexquota/resetcredits_test.go::TestConsumeResetCredit_SendsChosenCreditAndIdempotencyKey
#[tokio::test]
async fn consume_reset_credit_sends_chosen_credit_and_idempotency_key() {
    let (base, body) = consume_server(
        r#"{"credits":[{"credit_id":"soon"},{"credit_id":"later"}]}"#,
        (StatusCode::OK, r#"{"outcome":"reset"}"#),
    )
    .await;
    let (outcome, credit) = consume_reset_credit(
        &reqwest::Client::new(),
        &endpoints(&base),
        "tok",
        "acct",
        "idem-1",
        "later",
        None,
        ref_now(),
    )
    .await
    .expect("consume");
    assert_eq!(outcome, OUTCOME_RESET);
    assert_eq!(credit.id, "later");
    let sent = body.lock().clone().expect("consume body");
    assert_eq!(sent["credit_id"], "later");
    assert_eq!(sent["redeem_request_id"], "idem-1");
}

// go: internal/codexquota/resetcredits_test.go::TestConsumeResetCredit_AlreadyRedeemedIsSuccess
#[tokio::test]
async fn consume_reset_credit_already_redeemed_is_success() {
    let (base, _) = consume_server(
        r#"{"credits":[{"credit_id":"c1"}]}"#,
        (StatusCode::OK, r#"{"outcome":"already_redeemed"}"#),
    )
    .await;
    let (outcome, _) = consume_reset_credit(
        &reqwest::Client::new(),
        &endpoints(&base),
        "tok",
        "",
        "idem-1",
        "",
        None,
        ref_now(),
    )
    .await
    .expect("already_redeemed is a success");
    assert_eq!(outcome, OUTCOME_ALREADY_REDEEMED);
}

// go: internal/codexquota/resetcredits_test.go::TestConsumeResetCredit_NoCreditsIsTyped
#[tokio::test]
async fn consume_reset_credit_no_credits_is_typed() {
    let (base, _) = consume_server(r#"{"credits":[]}"#, (StatusCode::OK, "{}")).await;
    let error = consume_reset_credit(
        &reqwest::Client::new(),
        &endpoints(&base),
        "tok",
        "",
        "idem-1",
        "",
        None,
        ref_now(),
    )
    .await
    .unwrap_err();
    assert_reset_error(error, 409, "no_credit");
}

// go: internal/codexquota/resetcredits_test.go::TestConsumeResetCredit_SurfacesTypedUpstreamRefusal
#[tokio::test]
async fn consume_reset_credit_surfaces_typed_upstream_refusal() {
    let (base, _) = consume_server(
        r#"{"credits":[{"credit_id":"c1"}]}"#,
        (StatusCode::CONFLICT, r#"{"outcome":"nothing_to_reset"}"#),
    )
    .await;
    let error = consume_reset_credit(
        &reqwest::Client::new(),
        &endpoints(&base),
        "tok",
        "",
        "idem-1",
        "",
        None,
        ref_now(),
    )
    .await
    .unwrap_err();
    assert_reset_error(error, 409, "nothing_to_reset");
}

fn subscription(body: &str, account: &str, now: DateTime<Utc>) -> Result<Subscription, Error> {
    parse_subscription(body.as_bytes(), account, now)
}

// go: internal/codexquota/subscription_test.go::TestParseSubscription_PicksTheCallersWorkspace
#[test]
fn parse_subscription_picks_the_callers_workspace() {
    let sub = subscription(
        r#"{"accounts": {
            "org-a": {"account": {"account_id": "aaaa", "plan_type": "free", "is_default": false}},
            "org-b": {"account": {"account_id": "bbbb", "plan_type": "plus", "is_default": true},
                      "entitlement": {"subscription_plan": "plus", "expires_at": "2026-12-09T15:04:05Z"}}
        }}"#,
        "bbbb",
        Utc::now(),
    )
    .expect("parse");
    assert_eq!(sub.plan, "plus");
    assert_eq!(sub.expires_at, Some(utc(2026, 12, 9, 15, 4, 5)));
}

// go: internal/codexquota/subscription_test.go::TestParseSubscription_NoEntitlementMeansNoExpiry
#[test]
fn parse_subscription_no_entitlement_means_no_expiry() {
    let sub = subscription(
        r#"{"accounts":{"org-x":{"account":{"plan_type":"team","is_default":true}}}}"#,
        "",
        Utc::now(),
    )
    .expect("parse");
    assert_eq!(sub.plan, "team");
    assert!(!sub.has_expiry());
}

// go: internal/codexquota/subscription_test.go::TestParseSubscription_FallsBackPastFree
#[test]
fn parse_subscription_falls_back_past_free() {
    let sub = subscription(
        r#"{"accounts":{
        "a":{"account":{"account_id":"a","plan_type":"free"}},
        "b":{"account":{"account_id":"b","plan_type":"pro"},"entitlement":{"expires_at":"2026-12-01T00:00:00Z"}}
    }}"#,
        "does-not-exist",
        Utc::now(),
    )
    .expect("parse");
    assert_eq!(sub.plan, "pro");
    assert!(subscription(r#"{"accounts":{}}"#, "", Utc::now()).is_err());
}

// go: internal/codexquota/subscription_test.go::TestParseSubscription_AcceptsCamelCase
#[test]
fn parse_subscription_accepts_camel_case() {
    let sub = subscription(
        r#"{"accounts":{"o":{"account":{"planType":"plus"},"entitlement":{"expiresAt":"2026-12-01T00:00:00Z"}}}}"#,
        "",
        Utc::now(),
    )
    .expect("parse");
    assert!(sub.plan == "plus" && sub.has_expiry());
}

// go: internal/codexquota/subscription_test.go::TestParseSubscription_ExpiredEntitlementOnFreeAccount
#[test]
fn parse_subscription_expired_entitlement_on_free_account() {
    let sub = subscription(
        r#"{"accounts":{"org":{"account":{"account_id":"o","plan_type":"free"},
        "entitlement":{"subscription_plan":"chatgptplusplan","expires_at":"2026-11-20T19:11:44Z"}}}}"#,
        "o",
        utc(2026, 11, 26, 0, 0, 0),
    )
    .expect("parse");
    assert_eq!(sub.plan, "free");
    assert!(!sub.has_expiry());
}

// go: internal/codexquota/subscription_test.go::TestParseSubscription_LiveEntitlementOnFreeAccount
#[test]
fn parse_subscription_live_entitlement_on_free_account() {
    let sub = subscription(
        r#"{"accounts":{"org":{"account":{"account_id":"o","plan_type":"free"},
        "entitlement":{"subscription_plan":"plus","expires_at":"2026-12-20T19:11:44Z"}}}}"#,
        "o",
        utc(2026, 11, 26, 0, 0, 0),
    )
    .expect("parse");
    assert!(sub.plan == "plus" && sub.has_expiry());
}

// go: internal/codexquota/subscription_test.go::TestNormalizePlan
#[test]
fn normalize_plan_cases() {
    for (input, want) in [
        ("chatgptplusplan", "plus"),
        ("chatgptplus", "plus"),
        ("ChatGPTProPlan", "pro"),
        ("Chat GPT Team", "team"),
        ("plus", "plus"),
        ("", ""),
    ] {
        assert_eq!(normalize_plan(input), want, "{input}");
    }
}
