use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{extract::Request, response::IntoResponse};
use futures::StreamExt;
use busbar_db::{Db, repo::Repo};

use super::*;
use crate::media::test_support::{seed_connection, serve, state};

/// Mock upstream: `good` answers, `gone` is a missing model, `limited` is rate limited, `boom`
/// fails, `hang` never answers. `calls` counts requests and `dropped` the aborted `hang` ones.
#[derive(Clone, Default)]
struct Mock {
    calls: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
}

struct OnDrop(Arc<AtomicUsize>);
impl Drop for OnDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

async fn mock_upstream(mock: Mock) -> std::net::SocketAddr {
    serve(Router::new().fallback(move |request: Request| {
        let mock = mock.clone();
        async move {
            mock.calls.fetch_add(1, Ordering::SeqCst);
            let body = to_bytes(request.into_body(), 1 << 20).await.unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap_or_default();
            let model = body["model"].as_str().unwrap_or_default().to_owned();
            let fail = |status: StatusCode, message: &str| {
                (status, Json(json!({"error":{"message":message}}))).into_response()
            };
            if model.starts_with("gone") {
                return fail(StatusCode::NOT_FOUND, "model not found");
            }
            if model.starts_with("limited") {
                return fail(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded");
            }
            if model.starts_with("boom") {
                return fail(StatusCode::INTERNAL_SERVER_ERROR, "upstream exploded");
            }
            if model.starts_with("hang") {
                let _guard = OnDrop(mock.dropped.clone());
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            let prompt = body["messages"][0]["content"].to_string();
            let content = if prompt.contains("RED") {
                "RED"
            } else if prompt.contains("JSON") {
                r#"{"answer":"CAP_OK"}"#
            } else {
                "CAP_OK"
            };
            Json(json!({"choices":[{"message":{"role":"assistant","content":content},"finish_reason":"stop"}]}))
                .into_response()
        }
    }))
    .await
}

struct Gateway {
    url: String,
    state: ApiState,
    dir: tempfile::TempDir,
    mock: Mock,
}

async fn gateway(connection: &str) -> Gateway {
    let mock = Mock::default();
    let upstream = mock_upstream(mock.clone()).await;
    let (dir, state) = state();
    seed_connection(
        &state,
        connection,
        "openai",
        "apikey",
        1,
        json!({"apiKey":"sk-test-secret","baseUrl":format!("http://{upstream}")}),
    );
    let address = serve(routes().with_state(state.clone())).await;
    Gateway {
        url: format!("http://{address}"),
        state,
        dir,
        mock,
    }
}

impl Gateway {
    async fn start(&self, body: Value) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("{}/api/models/test-batch", self.url))
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn run(&self, connection: &str, models: &[&str], extra: Value) -> Vec<Value> {
        let mut body = json!({"providerId":"openai","connectionId":connection,"modelIds":models,"cooldownMs":0});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let response = self.start(body).await;
        assert_eq!(response.status(), 200);
        response
            .text()
            .await
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

fn results(events: &[Value]) -> Vec<&Value> {
    events.iter().filter(|e| e["type"] == "result").collect()
}

#[tokio::test]
async fn batch_reports_progress_in_order_and_hides_only_named_classes() {
    let gateway = gateway("batch-order").await;
    let events = gateway
        .run(
            "batch-order",
            &["good-model", "gone-model", "boom-model"],
            json!({"autoHideClassifications":["hard_model_failure"]}),
        )
        .await;
    let types: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
    assert_eq!(types, ["start", "result", "wait", "result", "wait", "result", "done"], "{events:?}");
    let results = results(&events);
    let seen: Vec<(&str, &str, bool)> = results
        .iter()
        .map(|e| {
            (
                e["result"]["modelId"].as_str().unwrap(),
                e["result"]["classification"].as_str().unwrap(),
                e["hidden"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("good-model", "healthy", false),
            ("gone-model", "hard_model_failure", true),
            ("boom-model", "transient_provider", false),
        ],
        "{events:?}"
    );
    assert_eq!(disabled_list(&gateway.state, "openai"), ["gone-model"]);
    // A hidden model is left out of the next run.
    let again = gateway.run("batch-order", &["good-model", "gone-model"], json!({})).await;
    assert_eq!(again[0], json!({"type":"start","total":1,"skippedHidden":1}));
}

#[tokio::test]
async fn batch_stops_after_three_rate_limits_in_a_row() {
    let gateway = gateway("batch-limit").await;
    let events = gateway
        .run("batch-limit", &["limited-a", "limited-b", "limited-c", "good-d"], json!({}))
        .await;
    assert_eq!(results(&events).len(), 3, "{events:?}");
    assert_eq!(events.last().unwrap()["stopReason"], "rate_limited", "{events:?}");
}

#[tokio::test]
async fn cancel_drops_the_upstream_call_and_a_second_run_waits_for_it() {
    let gateway = gateway("batch-cancel").await;
    let body = json!({"providerId":"openai","connectionId":"batch-cancel","modelIds":["good-a","hang-b","good-c"],"cooldownMs":0});
    let response = gateway.start(body.clone()).await;
    let mut stream = response.bytes_stream();
    let mut seen = String::new();
    while !seen.contains("\"wait\"") {
        seen.push_str(std::str::from_utf8(&stream.next().await.unwrap().unwrap()).unwrap());
    }
    for _ in 0..200 {
        if gateway.mock.calls.load(Ordering::SeqCst) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let second = gateway.start(body.clone()).await;
    assert_eq!(second.status(), 409);

    drop(stream);
    for _ in 0..300 {
        if gateway.mock.dropped.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(gateway.mock.dropped.load(Ordering::SeqCst), 1, "the in-flight probe was not aborted");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(gateway.mock.calls.load(Ordering::SeqCst), 2, "the next model was still probed");
    // The connection is free again.
    let after = gateway.run("batch-cancel", &["good-a"], json!({})).await;
    assert_eq!(after.last().unwrap()["type"], "done");
}

#[tokio::test]
async fn verified_capabilities_survive_a_restart() {
    let gateway = gateway("batch-evidence").await;
    let events = gateway
        .run("batch-evidence", &["good-model"], json!({"verifyCapabilities":true}))
        .await;
    assert_eq!(results(&events)[0]["result"]["capabilities"].as_array().unwrap().len(), 5);

    let reopened = Repo::new(Db::open(gateway.dir.path().join("media.sqlite")).unwrap());
    let rows = reopened.capability_evidence("openai", "batch-evidence").unwrap();
    let outcome = |name: &str| {
        rows.iter()
            .find(|r| r.capability == name)
            .map(|r| r.outcome.as_str())
    };
    assert_eq!(outcome("text"), Some("verified"), "{rows:?}");
    assert_eq!(outcome("vision"), Some("verified"), "{rows:?}");
    assert_eq!(outcome("structuredOutput"), Some("verified"), "{rows:?}");
    assert_eq!(outcome("tools"), Some("inconclusive"), "{rows:?}");

    let shown: Value = reqwest::get(format!(
        "{}/api/models/capabilities?provider=openai&connectionId=batch-evidence",
        gateway.url
    ))
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(shown["models"]["good-model"]["vision"]["verified"]["outcome"], "verified", "{shown}");
    assert_eq!(shown["models"]["good-model"]["vision"]["verified"]["stale"], false);
}

#[tokio::test]
async fn availability_lists_only_live_locks() {
    let (_dir, state) = state();
    seed_connection(
        &state,
        "avail",
        "openai",
        "apikey",
        1,
        json!({"modelLock_a":"2999-01-01T00:00:00Z","modelLock_b":"2000-01-01T00:00:00Z"}),
    );
    let address = serve(routes().with_state(state.clone())).await;
    let body: Value = reqwest::get(format!("http://{address}/api/models/availability"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["unavailableCount"], 1, "{body}");
    assert_eq!(body["models"][0]["model"], "a");
}

#[tokio::test]
async fn connection_batch_tests_the_named_group_only() {
    let mock = mock_upstream(Mock::default()).await;
    let (_dir, state) = state();
    let node = json!({"baseUrl":format!("http://{mock}"),"prefix":"mine"});
    state
        .repo
        .create_provider_node(
            "openai-compatible-batch",
            Some("openai-compatible"),
            Some("mine"),
            node.as_object().unwrap(),
        )
        .unwrap();
    let data = json!({"apiKey":"sk","providerSpecificData":{"baseUrl":format!("http://{mock}"),"allowPrivateNetworking":true}});
    seed_connection(&state, "compat", "openai-compatible-batch", "apikey", 1, data);
    let address = serve(routes().with_state(state.clone())).await;
    let post = |body: Value| {
        let url = format!("http://{address}/api/providers/test-batch");
        async move { reqwest::Client::new().post(url).json(&body).send().await.unwrap() }
    };
    assert_eq!(post(json!({"mode":"nope"})).await.status(), 400);
    let compatible: Value = post(json!({"mode":"compatible"})).await.json().await.unwrap();
    assert_eq!(compatible["summary"], json!({"total":1,"passed":1,"failed":0}), "{compatible}");
    let apikey: Value = post(json!({"mode":"apikey"})).await.json().await.unwrap();
    assert_eq!(apikey["summary"]["total"], 0, "{apikey}");
}
