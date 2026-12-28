//! Exact usage rows per request outcome (Go `fallback_forward.go` tail + `usage.go`): one code
//! path writes them for single models and combos, streamed or not.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use common::{Fixture, Reply, call, fixture, spawn_mock};
use busbar_db::SqlExt;
use serde_json::{Value, json};
use tower::ServiceExt;

impl Fixture {
    fn flush(&self) {
        assert!(
            self.state.usage_writer.flush(Duration::from_secs(5)),
            "usage writer did not drain"
        );
    }

    fn count(&self, sql: &'static str) -> i64 {
        self.flush();
        self.db
            .with(|c| c.query_row(sql, [], |r| r.get(0)).db())
            .expect(sql)
    }

    /// The only row of `usageHistory`, its text columns keyed by name.
    fn history(&self) -> Value {
        assert_eq!(self.count("SELECT COUNT(*) FROM usageHistory"), 1);
        self.db
            .with(|c| {
                c.query_row(
                    "SELECT provider,model,connectionId,endpoint,promptTokens,completionTokens,status,tokens,meta,clientKey FROM usageHistory",
                    [],
                    |r| {
                        Ok(json!({
                            "provider": r.get::<_, String>(0)?,
                            "model": r.get::<_, String>(1)?,
                            "connectionId": r.get::<_, String>(2)?,
                            "endpoint": r.get::<_, String>(3)?,
                            "promptTokens": r.get::<_, i64>(4)?,
                            "completionTokens": r.get::<_, i64>(5)?,
                            "status": r.get::<_, String>(6)?,
                            "tokens": r.get::<_, String>(7)?,
                            "meta": r.get::<_, String>(8)?,
                            "clientKey": r.get::<_, Option<String>>(9)?.unwrap_or_default(),
                        }))
                    },
                )
                .db()
            })
            .expect("history row")
    }

    /// `requestDetails.data` of every row, oldest first.
    fn details(&self) -> Vec<Value> {
        self.flush();
        self.db
            .with(|c| {
                let mut statement = c
                    .prepare("SELECT CAST(data AS TEXT) FROM requestDetails ORDER BY rowid")
                    .db()?;
                let rows = statement
                    .query_map([], |r| r.get::<_, String>(0))
                    .db()?
                    .collect::<Result<Vec<_>, _>>()
                    .db()?;
                Ok(rows)
            })
            .expect("details")
            .iter()
            .map(|raw| serde_json::from_str(raw).expect("detail JSON"))
            .collect()
    }

    fn daily(&self) -> Value {
        self.flush();
        let raw = self
            .repo
            .get_usage_daily(&chrono::Utc::now().format("%Y-%m-%d").to_string())
            .expect("read")
            .expect("a daily row");
        serde_json::from_str(&raw).expect("daily JSON")
    }
}

fn sse(frames: &[&str]) -> Reply {
    let body = frames
        .iter()
        .map(|frame| format!("data: {frame}\n\n"))
        .collect::<String>();
    Reply::json(200, &body).header("content-type", "text/event-stream")
}

const STREAM_FRAMES: [&str; 3] = [
    r#"{"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"hello there"}}]}"#,
    r#"{"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":34}}"#,
    "[DONE]",
];

fn answer(prompt: u64, completion: u64) -> Reply {
    Reply::json(
        200,
        &json!({"id":"c1","object":"chat.completion","model":"m","choices":[{"index":0,"message":{"role":"assistant","content":"fine"},"finish_reason":"stop"}],"usage":{"prompt_tokens":prompt,"completion_tokens":completion}}).to_string(),
    )
}

#[tokio::test]
async fn non_stream_writes_history_detail_and_daily() {
    let mock = spawn_mock(|_, _| answer(10, 5)).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &mock.url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");

    let row = f.history();
    assert_eq!(row["provider"], "openai");
    assert_eq!(row["model"], "gpt-4o");
    assert_eq!(row["connectionId"], "conn-a");
    assert_eq!(row["endpoint"], "/v1/chat/completions");
    assert_eq!(row["status"], "success");
    assert_eq!((row["promptTokens"].as_i64(), row["completionTokens"].as_i64()), (Some(10), Some(5)));
    let tokens: Value = serde_json::from_str(row["tokens"].as_str().unwrap()).expect("tokens JSON");
    assert_eq!(tokens["total_tokens"], 15);
    assert_eq!(tokens["usage_evidence"]["input"]["source"], "reported");
    assert_eq!(tokens["estimated"], false);
    // Go's three members, then Busbar's timing.
    assert!(
        row["meta"].as_str().unwrap().starts_with(r#"{"provider":"openai","model":"gpt-4o","connectionId":"conn-a""#),
        "{}",
        row["meta"]
    );

    let details = f.details();
    assert_eq!(details.len(), 1);
    assert_eq!(details[0]["status"], "success");
    assert_eq!(details[0]["connectionId"], "conn-a");
    assert_eq!(details[0]["tokens"]["prompt_tokens"], 10);

    let daily = f.daily();
    assert_eq!(daily["requests"], 1);
    assert_eq!(daily["promptTokens"], 10);
    assert_eq!(daily["byEndpoint"]["/v1/chat/completions|gpt-4o|openai"]["requests"], 1);
    assert_eq!(daily["byAccount"]["conn-a"]["completionTokens"], 5);
}

#[tokio::test]
async fn completed_stream_logs_once_with_the_streamed_usage() {
    let mock = spawn_mock(|_, _| sse(&STREAM_FRAMES)).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &mock.url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert!(body.contains("hello there"), "{body}");

    let row = f.history();
    assert_eq!(row["endpoint"], "/v1/chat/completions");
    assert_eq!(row["status"], "success");
    assert_eq!((row["promptTokens"].as_i64(), row["completionTokens"].as_i64()), (Some(12), Some(34)));
    let details = f.details();
    assert_eq!(details.len(), 1);
    assert_eq!(details[0]["status"], "success");
    assert!(
        details[0]["response"]["content"].as_str().unwrap().contains("hello there"),
        "{details:?}"
    );
    assert_eq!(f.daily()["requests"], 1);
}

#[tokio::test]
async fn client_dropped_stream_logs_one_canceled_row_and_no_usage() {
    let mock = spawn_mock(|_, _| sse(&STREAM_FRAMES)).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &mock.url);
    let response = f
        .app()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model":"openai/gpt-4o","stream":true,"messages":[{"role":"user","content":"hi"}]})
                        .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("route");
    assert_eq!(response.status().as_u16(), 200);
    drop(response);

    assert_eq!(f.count("SELECT COUNT(*) FROM usageHistory"), 0);
    let details = f.details();
    assert_eq!(details.len(), 1, "{details:?}");
    assert_eq!(details[0]["status"], "canceled");
    assert_eq!(details[0]["response"]["status"], 499);
    // A canceled request counts nothing in the daily aggregate.
    assert_eq!(f.count("SELECT COUNT(*) FROM usageDaily"), 0);
}

#[tokio::test]
async fn upstream_error_logs_a_failure_row_and_no_usage() {
    let mock = spawn_mock(|_, _| {
        Reply::json(400, r#"{"error":{"message":"bad model param","type":"invalid_request_error"}}"#)
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &mock.url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"openai/gpt-4o","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 400, "{body}");

    assert_eq!(f.count("SELECT COUNT(*) FROM usageHistory"), 0);
    let details = f.details();
    assert_eq!(details.len(), 1, "{details:?}");
    assert_eq!(details[0]["status"], "error");
    assert_eq!(details[0]["response"]["status"], 400);
    assert!(details[0]["response"]["error"].as_str().unwrap().contains("bad model param"));
    assert_eq!(details[0]["connectionId"], "conn-a");
    let daily = f.daily();
    assert_eq!((daily["requests"].as_i64(), daily["errors"].as_i64()), (Some(1), Some(1)));
    assert_eq!(daily["byProvider"]["openai"]["errors"], 1);
}

#[tokio::test]
async fn combo_fallback_logs_the_failed_hop_and_the_served_hop() {
    let sick = spawn_mock(|_, _| {
        Reply::json(400, r#"{"error":{"message":"member refused"}}"#)
    })
    .await;
    let healthy = spawn_mock(|_, _| answer(7, 3)).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-sick", 0, &sick.url);
    f.upstream_conn("deepseek", "conn-healthy", 1, &healthy.url);
    f.combo("pair", &["openai/gpt-4o", "deepseek/deepseek-chat"], "fallback");
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"pair","messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!((sick.hits(), healthy.hits()), (1, 1));

    let row = f.history();
    assert_eq!(row["provider"], "deepseek");
    assert_eq!(row["connectionId"], "conn-healthy");
    assert_eq!(row["endpoint"], "/v1/chat/completions");
    assert_eq!((row["promptTokens"].as_i64(), row["completionTokens"].as_i64()), (Some(7), Some(3)));

    let details = f.details();
    assert_eq!(details.len(), 2, "{details:?}");
    let failed = details.iter().find(|d| d["status"] == "error").expect("failed hop");
    let served = details.iter().find(|d| d["status"] == "success").expect("served hop");
    assert_eq!(failed["connectionId"], "conn-sick");
    assert_eq!(failed["combo"], "pair");
    assert_eq!(served["connectionId"], "conn-healthy");
    assert_eq!(served["combo"], "pair");
    assert_eq!(served["requestedModel"], "pair");
    let daily = f.daily();
    assert_eq!((daily["requests"].as_i64(), daily["errors"].as_i64()), (Some(2), Some(1)));
}

#[tokio::test]
async fn messages_and_responses_store_their_client_endpoints() {
    let mock = spawn_mock(|_, _| answer(2, 2)).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &mock.url);
    let (status, _, body) = call(
        &f.app(),
        "/responses",
        &json!({"model":"openai/gpt-4o","input":"hi"}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    assert_eq!(f.history()["endpoint"], "/v1/responses");
}

#[tokio::test]
async fn a_reported_zero_output_is_stored_as_zero() {
    let mock = spawn_mock(|_, _| answer(425, 0)).await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &mock.url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"openai/gpt-4o","max_tokens":1,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let row = f.history();
    assert_eq!((row["promptTokens"].as_i64(), row["completionTokens"].as_i64()), (Some(425), Some(0)));
}

#[tokio::test]
async fn a_stream_that_reports_zero_output_is_stored_as_zero() {
    let mock = spawn_mock(|_, _| {
        sse(&[
            r#"{"id":"c1","object":"chat.completion.chunk","model":"m","choices":[{"index":0,"delta":{"role":"assistant","content":"ok"},"finish_reason":"length"}],"usage":{"prompt_tokens":466,"completion_tokens":0}}"#,
            "[DONE]",
        ])
    })
    .await;
    let f = fixture();
    f.upstream_conn("openai", "conn-a", 0, &mock.url);
    let (status, _, body) = call(
        &f.app(),
        "/chat/completions",
        &json!({"model":"openai/gpt-4o","stream":true,"max_tokens":1,"messages":[{"role":"user","content":"hi"}]}),
    )
    .await;
    assert_eq!(status.as_u16(), 200, "{body}");
    let row = f.history();
    assert_eq!((row["promptTokens"].as_i64(), row["completionTokens"].as_i64()), (Some(466), Some(0)));
}
