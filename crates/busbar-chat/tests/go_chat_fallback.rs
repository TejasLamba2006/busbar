mod common;

use std::time::{Duration, Instant};

use chrono::Duration as ChronoDuration;
use common::{Fixture, Reply, call, chat, cooldown_data, fixture, iso_in, spawn_mock};
use busbar_db::repo::connection_blocked_until;
use serde_json::{Value, json};

fn claude_request(model: &str) -> Value {
    json!({"model": model, "max_tokens": 100, "messages": [{"role": "user", "content": "hi"}]})
}

fn model_locked(f: &Fixture, id: &str, model: &str) -> bool {
    f.repo
        .is_connection_model_locked(id, model)
        .expect("lock check")
}

const OK_BODY: &str = r#"{"id":"chatcmpl-1","object":"chat.completion","created":0,"model":"deepseek-chat","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;

fn retry_info_body(delay: &str) -> String {
    format!(
        r#"{{"error":{{"code":429,"message":"Resource has been exhausted","status":"RESOURCE_EXHAUSTED","details":[{{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"{delay}"}}]}}}}"#
    )
}

const RATE_LIMITED: &str = r#"{"error":{"message":"rate limited"}}"#;

fn delta_body(seconds: u64) -> String {
    format!(r#"{{"error":{{"message":"rate limited","retryAfter":"{seconds}s"}}}}"#)
}

// go: internal/handlers/chat/fallback_test.go::TestHandleAccountFallback_RetryableLocksModel
#[tokio::test]
async fn account_fallback_retryable_locks_model() {
    let upstream = spawn_mock(|_, _| Reply::json(429, r#"{"error":"rate limited"}"#)).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-429", 1, &upstream.url);
    let (status, _, _) = call(
        &f.app(),
        "/chat/completions",
        &chat("deepseek/deepseek-chat"),
    )
    .await;
    assert_eq!(status, 429);
    assert!(
        model_locked(&f, "conn-429", "deepseek-chat"),
        "expected conn-429 per-connection lock after 429 on all connections"
    );
}

// go: internal/handlers/chat/fallback_test.go::TestHandleAccountFallback_NoConnections
#[tokio::test]
async fn account_fallback_no_connections() {
    let f = fixture();
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("nonexistent-provider/model"),
    )
    .await;
    assert!(
        status.is_client_error() || status.is_server_error(),
        "{status}: {body}"
    );
}

// go: internal/handlers/chat/fallback_test.go::TestHandleAccountFallback_AllInCooldownReportsEarliestReset
#[tokio::test]
async fn account_fallback_all_in_cooldown_reports_earliest_reset() {
    let f = fixture();
    let ten = iso_in(ChronoDuration::minutes(10));
    f.deepseek("conn-cooling", 1, &cooldown_data(Some(&ten)));
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat("deepseek/deepseek-chat"),
    )
    .await;
    assert!(status.is_server_error(), "{status}: {body}");
    assert!(body.contains("all in cooldown"), "{body}");
    assert!(
        body.contains(&ten),
        "expected the earliest reset {ten} in {body}"
    );
}

// go: internal/handlers/chat/fallback_test.go::TestHandleMessagesComboFallback_429LocksAndExcludesConnection
#[tokio::test]
async fn messages_combo_429_locks_and_excludes_connection() {
    let upstream = spawn_mock(|_, _| Reply::json(429, r#"{"error":"rate limited"}"#)).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-combo", 1, &upstream.url);
    f.combo(
        "combo-test",
        &["deepseek/deepseek-chat", "deepseek/deepseek-reasoner"],
        "fallback",
    );
    call(&f.app(), "/messages", &claude_request("combo-test")).await;
    assert_eq!(
        upstream.hits(),
        1,
        "the second combo model must not re-hit the excluded connection"
    );
    assert!(
        model_locked(&f, "conn-combo", "deepseek-chat"),
        "expected conn-combo locked for deepseek-chat after 429"
    );
}

// go: internal/handlers/chat/fallback_test.go::TestHandleMessagesComboFallback_RetriesOnceOnBoundedRetryAfter
#[tokio::test]
async fn messages_combo_retries_once_on_bounded_retry_after() {
    let upstream = spawn_mock(|n, _| {
        if n == 1 {
            Reply::json(429, &delta_body(1))
        } else {
            Reply::json(200, OK_BODY)
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-combo", 1, &upstream.url);
    f.combo("combo-retry", &["deepseek/deepseek-chat"], "fallback");
    call(&f.app(), "/messages", &claude_request("combo-retry")).await;
    assert_eq!(
        upstream.hits(),
        2,
        "expected 2 upstream hits (1 failure + 1 retry)"
    );
}

// go: internal/handlers/chat/rate_limit_failover_test.go::TestRateLimitCooldownParksAccountForTheNamedWindow
#[tokio::test]
async fn rate_limit_cooldown_parks_account_for_the_named_window() {
    let upstream = spawn_mock(|_, _| Reply::json(429, &retry_info_body("45s"))).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-ag", 1, &upstream.url);
    let (status, _, _) = call(
        &f.app(),
        "/chat/completions",
        &chat("deepseek/deepseek-chat"),
    )
    .await;
    assert_eq!(status, 429);
    let until = busbar_db::repo::connection_cooldown_until(&f.connection_data("conn-ag"))
        .expect("an account-scoped cooldown after a 429");
    let left = (until - chrono::Utc::now()).num_seconds();
    assert!(
        (40..=45).contains(&left),
        "account parked for {left}s, want the 45s window the upstream named"
    );
}

struct FailoverCase {
    name: &'static str,
    accounts: usize,
    status: u16,
    header: Option<(&'static str, &'static str)>,
    body: String,
    fail_first: usize,
    want_hits: usize,
    want_min_wait: Duration,
    want_status: u16,
    retry_after: Option<&'static str>,
}

// go: internal/handlers/chat/rate_limit_failover_test.go::TestComboRateLimitFailover
#[tokio::test]
async fn combo_rate_limit_failover() {
    let cases = vec![
        FailoverCase {
            name: "429 retryinfo window advances and never re-hits the account",
            accounts: 2,
            status: 429,
            header: None,
            body: retry_info_body("120s"),
            fail_first: 1,
            want_hits: 2,
            want_min_wait: Duration::ZERO,
            want_status: 200,
            retry_after: None,
        },
        FailoverCase {
            name: "429 retryinfo window is not retried once the pool is spent",
            accounts: 2,
            status: 429,
            header: None,
            body: retry_info_body("120s"),
            fail_first: 2,
            want_hits: 2,
            want_min_wait: Duration::ZERO,
            want_status: 429,
            retry_after: Some("120"),
        },
        FailoverCase {
            name: "429 retry-after header is not retried once the pool is spent",
            accounts: 2,
            status: 429,
            header: Some(("Retry-After", "45")),
            body: RATE_LIMITED.into(),
            fail_first: 2,
            want_hits: 2,
            want_min_wait: Duration::ZERO,
            want_status: 429,
            retry_after: Some("45"),
        },
        FailoverCase {
            name: "429 with a retry-after past the tolerance is not retried",
            accounts: 2,
            status: 429,
            header: None,
            body: delta_body(5),
            fail_first: 2,
            want_hits: 2,
            want_min_wait: Duration::ZERO,
            want_status: 429,
            retry_after: None,
        },
        FailoverCase {
            name: "429 without any retry-after is not retried",
            accounts: 2,
            status: 429,
            header: None,
            body: RATE_LIMITED.into(),
            fail_first: 2,
            want_hits: 2,
            want_min_wait: Duration::ZERO,
            want_status: 429,
            retry_after: Some(""),
        },
        FailoverCase {
            name: "429 with a brief retry-after still gets the bounded second pass",
            accounts: 1,
            status: 429,
            header: None,
            body: delta_body(1),
            fail_first: 1,
            want_hits: 2,
            want_min_wait: Duration::ZERO,
            want_status: 200,
            retry_after: None,
        },
        FailoverCase {
            name: "a transient 503 keeps the wider retry cap",
            accounts: 2,
            status: 503,
            header: None,
            body: delta_body(3),
            fail_first: 3,
            want_hits: 4,
            want_min_wait: Duration::from_secs(2),
            want_status: 200,
            retry_after: None,
        },
    ];
    for case in cases {
        let (status, header, body, fail_first) =
            (case.status, case.header, case.body.clone(), case.fail_first);
        let upstream = spawn_mock(move |n, _| {
            if n <= fail_first {
                let mut reply = Reply::json(status, &body);
                if let Some((name, value)) = header {
                    reply = reply.header(name, value);
                }
                reply
            } else {
                Reply::json(200, OK_BODY)
            }
        })
        .await;
        let f = fixture();
        for i in 1..=case.accounts {
            f.upstream_conn(
                "deepseek",
                &format!("conn-pool-{i}"),
                i as i64,
                &upstream.url,
            );
        }
        f.combo("combo-rl", &["deepseek/deepseek-chat"], "fallback");
        let start = Instant::now();
        let (got_status, headers, text) =
            call(&f.app(), "/messages", &claude_request("combo-rl")).await;
        assert_eq!(
            upstream.hits(),
            case.want_hits,
            "{}: status {got_status}, body {text}",
            case.name
        );
        assert_eq!(got_status, case.want_status, "{}: {text}", case.name);
        if let Some(want) = case.retry_after {
            let got = headers
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            assert_eq!(got, want, "{}", case.name);
        }
        assert!(
            start.elapsed() >= case.want_min_wait,
            "{}: returned after {:?}",
            case.name,
            start.elapsed()
        );
    }
}

const WANT_BALANCE_DEAD_PARK_SEC: i64 = 24 * 60 * 60;

// go: internal/handlers/chat/retry_after_deadkey_test.go::TestComboBalanceDeadParkLocksAndReleases
#[tokio::test]
async fn combo_balance_dead_park_locks_and_releases() {
    let upstream = spawn_mock(|n, _| {
        if n == 1 {
            Reply::json(403, r#"{"error":{"message":"insufficient balance"}}"#)
        } else {
            Reply::json(200, OK_BODY)
        }
    })
    .await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-pool-1", 1, &upstream.url);
    f.combo("combo-deadkey", &["deepseek/deepseek-chat"], "fallback");
    let request = claude_request("combo-deadkey");
    let (status, _, body) = call(&f.app(), "/messages", &request).await;
    assert_eq!(status, 403, "{body}");
    assert_eq!(upstream.hits(), 1);
    let until = connection_blocked_until(&f.connection_data("conn-pool-1"))
        .expect("a park after the balance-dead turn");
    let want = chrono::Utc::now() + ChronoDuration::seconds(WANT_BALANCE_DEAD_PARK_SEC);
    assert!(
        (until - want).num_seconds().abs() <= 60,
        "park lifts at {until}, want ~{want}"
    );
    // A second turn while the park holds must not spend the dead account again.
    call(&f.app(), "/messages", &request).await;
    assert_eq!(
        upstream.hits(),
        1,
        "upstream was dialled while the key was parked"
    );
    // Release path: once the locks are in the past the account serves again.
    f.repo
        .lock_connection_model("conn-pool-1", "deepseek-chat", -60, 0)
        .expect("expire model lock");
    f.repo
        .lock_connection_model("conn-pool-1", "deepseek/deepseek-chat", -60, 0)
        .expect("expire canonical lock");
    let past = iso_in(ChronoDuration::minutes(-1));
    f.repo
        .lock_connection_rate_limit("conn-pool-1", &past, 0, "", 0)
        .expect("expire account cooldown");
    assert!(
        connection_blocked_until(&f.connection_data("conn-pool-1"))
            .is_none_or(|until| until <= chrono::Utc::now())
    );
    let (status, _, body) = call(&f.app(), "/messages", &request).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(upstream.hits(), 2);
}

async fn bad_url_fixture(combo: &str) -> Fixture {
    let f = fixture();
    f.insert_conn(
        "deepseek",
        "conn-bad",
        0,
        &json!({"apiKey": "sk-mock-key", "baseUrl": "http://a\"\\b"}).to_string(),
    );
    f.combo(combo, &["deepseek/deepseek-chat"], "fallback");
    f
}

fn assert_parseable_upstream_error(body: &str) {
    let envelope: Value = serde_json::from_str(body)
        .unwrap_or_else(|e| panic!("client cannot parse the combo error body: {e}\nbody: {body}"));
    assert_eq!(envelope["error"]["type"], "upstream_error", "{body}");
    assert_eq!(envelope["error"]["code"], 502, "{body}");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("upstream error:"),
        "{body}"
    );
}

// go: internal/handlers/chat/combo_error_body_test.go::TestComboErrorBodyIsParseableWhenUpstreamErrorCarriesQuotesAndBackslashes
#[tokio::test]
async fn combo_error_body_is_parseable_when_upstream_error_carries_quotes_and_backslashes() {
    let f = bad_url_fixture("combo-badurl").await;
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("combo-badurl")).await;
    assert_eq!(status, 502, "{body}");
    assert_parseable_upstream_error(&body);
}

// go: internal/handlers/chat/combo_error_body_test.go::TestMessagesComboErrorBodyIsParseableWhenUpstreamErrorCarriesQuotesAndBackslashes
#[tokio::test]
async fn messages_combo_error_body_is_parseable_when_upstream_error_carries_quotes_and_backslashes()
{
    let f = bad_url_fixture("combo-badurl-msg").await;
    let (status, _, body) = call(&f.app(), "/messages", &claude_request("combo-badurl-msg")).await;
    assert_eq!(status, 502, "{body}");
    assert_parseable_upstream_error(&body);
}

// go: internal/handlers/chat/combo_error_body_test.go::TestUpstreamErrorBodyEscapesQuotesAndBackslashes
#[test]
fn upstream_error_body_escapes_quotes_and_backslashes() {
    let message = r#"upstream error: forward to http://a"\b: create request: parse "http://a"\b": invalid character "\" in host name"#;
    let body = busbar_chat::fallback::upstream_error_body(message);
    let envelope: Value = serde_json::from_str(&body).expect("valid JSON");
    assert_eq!(envelope["error"]["message"], message);
    assert_eq!(
        (
            envelope["error"]["type"].as_str(),
            envelope["error"]["code"].as_i64()
        ),
        (Some("upstream_error"), Some(502))
    );
}

// go: internal/handlers/chat/fallback_credential_test.go::TestCredentialRejected
#[test]
fn credential_rejected_cases() {
    let cases = [
        ("401 always refreshes", 401, r#"{"error":"nope"}"#, true),
        (
            "kiro dead bearer token is a 403",
            403,
            r#"{"message":"The bearer token included in the request is invalid.","reason":null}"#,
            true,
        ),
        (
            "aws sso expired access token",
            403,
            r#"{"message":"The provided access token has expired"}"#,
            true,
        ),
        (
            "unentitled account is not a credential refusal",
            403,
            r#"{"message":"Your account is not entitled to this model"}"#,
            false,
        ),
        (
            "quota refusal is not a credential refusal",
            403,
            r#"{"message":"Service quota exceeded"}"#,
            false,
        ),
        (
            "rate limit is not a credential refusal",
            429,
            r#"{"message":"slow down"}"#,
            false,
        ),
        ("empty body 403", 403, "", false),
    ];
    for (name, status, body, want) in cases {
        assert_eq!(
            busbar_chat::fallback::credential_rejected(status, body.as_bytes()),
            want,
            "{name}"
        );
    }
}
