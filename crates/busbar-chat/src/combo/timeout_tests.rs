//! Ports of the Go `combo_timeout_test.go` scenarios against the combo
//! dispatcher and its first-content gate.

use super::*;
use crate::combo::hedge::go_tests::{
    Upstreams, answer, combo, handler, run_unhedged as run, shared_repo, stream_response,
};
use crate::combo::strategy::ComboState;
use bytes::Bytes;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn buffered(body: &'static str) -> ExecResponse {
    ExecResponse {
        status: 200,
        headers: http::HeaderMap::new(),
        body: ExecBody::Buffered(Bytes::from_static(body.as_bytes())),
        metrics: Arc::new(busbar_executor::ExecMetrics::default()),
    }
}

const ROLE_ONLY: &str = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n";

/// Role frame, then silence: headers and a role-only frame are not content.
fn stalled_after_role(flag: Arc<AtomicBool>) -> ExecResponse {
    use futures::StreamExt;
    struct Guard(Arc<AtomicBool>);
    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let guard = Guard(flag);
    stream_response(
        futures::stream::iter([Ok(Bytes::from_static(ROLE_ONLY.as_bytes()))])
            .chain(futures::stream::pending())
            .map(move |item| {
                let _keep = &guard;
                item
            }),
    )
}

async fn drain(response: ExecResponse) -> String {
    use futures::StreamExt;
    match response.body {
        ExecBody::Buffered(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        ExecBody::Stream(mut body) => {
            let mut all = Vec::new();
            while let Some(chunk) = body.next().await {
                all.extend_from_slice(&chunk.expect("chunk"));
            }
            String::from_utf8_lossy(&all).into_owned()
        }
    }
}

// go: internal/handlers/chat/combo_timeout_test.go::TestComboModelResponseTimeoutEndpoints
#[tokio::test]
async fn combo_model_response_timeout_endpoints() {
    for stream in [false, true] {
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let upstreams = Upstreams::new(vec![
            (
                "mock-a/deepseek-chat",
                handler(move |_| {
                    let flag = flag.clone();
                    async move {
                        if stream {
                            Ok(stalled_after_role(flag))
                        } else {
                            std::future::pending().await
                        }
                    }
                }),
            ),
            (
                "mock-b/deepseek-chat",
                handler(move |_| async move {
                    Ok(if stream {
                        answer("healthy response")
                    } else {
                        buffered(
                            r#"{"choices":[{"message":{"role":"assistant","content":"healthy response"}}]}"#,
                        )
                    })
                }),
            ),
        ]);
        let (model, out) = run(
            &upstreams,
            &ComboState::default(),
            combo(
                &["mock-a/deepseek-chat", "mock-b/deepseek-chat"],
                stream,
                100,
            ),
        )
        .await
        .unwrap_or_else(|e| panic!("stream={stream}: missing failover: {e:?}"));
        assert_eq!(model, "mock-b/deepseek-chat", "stream={stream}");
        assert!(out.contains("healthy response"), "{out}");
        assert_eq!(
            upstreams.hits("mock-a/deepseek-chat"),
            1,
            "timed-out model was retried"
        );
    }
}

// go: internal/handlers/chat/combo_timeout_test.go::TestComboTimeoutSparesLastCandidate
#[tokio::test]
async fn combo_timeout_spares_last_candidate() {
    for stream in [false, true] {
        let slow = |text: &'static str| {
            handler(move |_| async move {
                tokio::time::sleep(Duration::from_millis(300)).await;
                Ok(if stream {
                    answer(text)
                } else {
                    buffered(Box::leak(
                        format!(r#"{{"choices":[{{"message":{{"role":"assistant","content":"{text}"}}}}]}}"#)
                            .into_boxed_str(),
                    ))
                })
            })
        };
        let upstreams = Upstreams::new(vec![
            ("mock-a/m", slow("first member")),
            ("mock-b/m", slow("last member")),
        ]);
        let started = Instant::now();
        let (model, out) = run(
            &upstreams,
            &ComboState::default(),
            combo(&["mock-a/m", "mock-b/m"], stream, 100),
        )
        .await
        .unwrap_or_else(|e| panic!("stream={stream}: last candidate was cut short: {e:?}"));
        assert_eq!(model, "mock-b/m");
        assert!(out.contains("last member"), "{out}");
        assert!(
            !out.contains("first member"),
            "timed-out candidate leaked output: {out}"
        );
        assert!(started.elapsed() >= Duration::from_millis(300));
    }
}

// go: internal/handlers/chat/combo_timeout_test.go::TestComboTimeoutGracePeriod
#[tokio::test]
async fn combo_timeout_grace_period() {
    // (first_token_grace_ms, stalled hits after two requests)
    for (grace, want) in [(None, 1), (Some(60_000), 1), (Some(0), 2)] {
        let upstreams = Upstreams::new(vec![
            (
                "mock-a/m",
                handler(|_| async { std::future::pending().await }),
            ),
            (
                "mock-b/m",
                handler(|_| async {
                    Ok(buffered(
                        r#"{"choices":[{"message":{"role":"assistant","content":"healthy response"}}]}"#,
                    ))
                }),
            ),
        ]);
        let state = ComboState::default();
        for turn in 0..2 {
            let mut request = combo(&["mock-a/m", "mock-b/m"], false, 100);
            request.strategy.first_token_grace_ms = grace;
            let (_, out) = run(&upstreams, &state, request).await.expect("served");
            assert!(
                out.contains("healthy response"),
                "grace {grace:?} turn {turn}: {out}"
            );
        }
        assert_eq!(upstreams.hits("mock-a/m"), want, "grace {grace:?}");
    }
}

// go: internal/handlers/chat/combo_timeout_test.go::TestBenchedModelsReturnAfterGrace
#[test]
fn benched_models_return_after_grace() {
    let state = ComboState::default();
    let models = vec!["a/x".to_owned(), "b/y".to_owned()];
    let hour = Duration::from_secs(3600);
    state.bench_timeout("c", "a/x", hour);
    assert_eq!(state.without_benched("c", &models, hour), ["b/y"]);
    assert_eq!(state.without_benched("other", &models, hour).len(), 2);
    state.bench_timeout("c", "b/y", hour);
    assert_eq!(
        state.without_benched("c", &models, hour).len(),
        2,
        "fully benched chain stays intact"
    );
    state.expire_bench_for_test("c", "a/x");
    state.expire_bench_for_test("c", "b/y");
    assert_eq!(
        state.without_benched("c", &models, hour).len(),
        2,
        "expired grace re-includes"
    );
}

// go: internal/handlers/chat/combo_timeout_test.go::TestComboResponseTimeoutPrecommit
#[tokio::test]
async fn response_timeout_precommit_never_releases_role_only_stream() {
    // Only a role frame arrived: the gate stays closed, so an expiring timeout
    // cancels the candidate without any byte having been released.
    let response = stalled_after_role(Arc::new(AtomicBool::new(false)));
    let gated =
        tokio::time::timeout(Duration::from_millis(50), wait_for_first_content(response)).await;
    assert!(
        gated.is_err(),
        "a role-only stream must not pass the first-content gate"
    );
}

// go: internal/handlers/chat/combo_timeout_test.go::TestComboResponseTimeoutKeepsCommittedStreamAlive
#[tokio::test]
async fn response_timeout_keeps_committed_stream_alive() {
    use futures::StreamExt;
    let frames = futures::stream::iter([Ok(Bytes::from_static(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n",
    ))])
    .chain(futures::stream::once(async {
        tokio::time::sleep(Duration::from_millis(80)).await;
        Ok(Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"second\"}}]}\n\n",
        ))
    }));
    let response = wait_for_first_content(stream_response(frames))
        .await
        .expect("gate");
    // The gate is satisfied; later output arrives after any timeout would have fired.
    let out = drain(response).await;
    assert!(out.contains("first") && out.contains("second"), "{out}");
}

// go: internal/handlers/chat/combo_timeout_test.go::TestComboResponseTimeoutParentCancellation
#[tokio::test]
async fn parent_cancellation_is_not_a_model_timeout() {
    let upstreams = Upstreams::new(vec![
        (
            "mock-a/m",
            handler(|_| async { std::future::pending().await }),
        ),
        (
            "mock-b/m",
            handler(|_| async { Ok(answer("healthy response")) }),
        ),
    ]);
    let state = ComboState::default();
    let repo = shared_repo();
    let request = combo(&["mock-a/m", "mock-b/m"], false, 10_000);
    let cancelled = tokio::time::timeout(
        Duration::from_millis(50),
        fallback(&upstreams, &state, repo, request),
    )
    .await;
    assert!(
        cancelled.is_err(),
        "the parent cancels while the member is in flight"
    );
    // Parent cancellation must not bench the member as if it had timed out.
    let kept = state.without_benched(
        "hedge-combo",
        &["mock-a/m".to_owned(), "mock-b/m".to_owned()],
        Duration::from_secs(300),
    );
    assert_eq!(kept.len(), 2);
}

async fn claude_gate(chunk: &'static str) -> bool {
    {
        let response = stream_response(
            futures::stream::iter([Ok(Bytes::from_static(chunk.as_bytes()))])
                .chain(futures::stream::pending()),
        );
        tokio::time::timeout(Duration::from_millis(50), wait_for_first_content(response))
            .await
            .is_ok()
    }
}

// go: internal/handlers/chat/combo_timeout_test.go::TestComboResponseTimeout_ClaudeThinkingSatisfiesGate
#[tokio::test]
async fn claude_thinking_satisfies_gate() {
    let cases: [(&str, &str, bool); 4] = [
        (
            "redacted_thinking content block start",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"redacted_data\"}}\n\n",
            true,
        ),
        (
            "signature_delta",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig_xyz\"}}\n\n",
            true,
        ),
        (
            "thinking content block start",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n",
            true,
        ),
        (
            "silent stream with only message_start",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"role\":\"assistant\"}}\n\n",
            false,
        ),
    ];
    for (name, chunk, satisfies) in cases {
        assert_eq!(claude_gate(chunk).await, satisfies, "{name}");
    }
}
