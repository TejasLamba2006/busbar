//! Go `internal/proxy/stream_peeker_test.go` content and in-band error contracts.

use bytes::Bytes;

use crate::{Executor, stream_peeker::StreamContentPeeker};

#[tokio::test]
async fn complete_first_frame_reaches_client_before_upstream_sends_next() {
    use super::exec::exec;
    use super::support::{raw_server, read_http_request};
    use futures::StreamExt;
    use busbar_core::ClientFormat;
    use busbar_providers::registry::ProviderFormat;
    use std::time::Duration;
    use tokio::io::AsyncWriteExt;

    let first = "data: {\"choices\":[{\"delta\":{\"content\":\"first-token\"}}]}\n\n";
    let second = "data: {\"choices\":[{\"delta\":{\"content\":\"later\"}}]}\n\n";
    let upstream = raw_server(move |_, mut socket| async move {
        read_http_request(&mut socket).await;
        let head = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n";
        let chunk = format!("{:x}\r\n{first}\r\n", first.len());
        let _ = socket.write_all(head).await;
        let _ = socket.write_all(chunk.as_bytes()).await;
        let _ = socket.flush().await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let chunk = format!("{:x}\r\n{second}\r\n0\r\n\r\n", second.len());
        let _ = socket.write_all(chunk.as_bytes()).await;
        let _ = socket.shutdown().await;
    })
    .await;
    let request = exec(
        "openai",
        "gpt-4o",
        &upstream.url,
        ProviderFormat::OpenAi,
        ClientFormat::Chat,
        serde_json::json!({"model":"gpt-4o","messages":[{"role":"user","content":"hi"}]}),
        true,
    );
    let response = crate::OpenAiExecutor.execute(request).await.expect("stream response");
    let crate::ExecBody::Stream(mut stream) = response.body else { panic!("expected stream") };
    let first = tokio::time::timeout(Duration::from_millis(200), stream.next())
        .await
        .expect("first frame waited for a later frame")
        .expect("first frame missing")
        .expect("upstream stream failed");
    assert!(String::from_utf8_lossy(&first).contains("first-token"));
}

// go: internal/proxy/stream_peeker_test.go::TestStreamContentPeeker_EmitsContentAndCommits
#[test]
fn emits_content_and_commits() {
    let mut peeker = StreamContentPeeker::new();
    assert!(
        peeker
            .push(Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n"
            ))
            .is_none()
    );
    let output = peeker
        .push(Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
        ))
        .unwrap();
    assert!(String::from_utf8_lossy(&output).contains("hello"));
    assert!(peeker.finish().unwrap().is_none());
}

// go: internal/proxy/stream_peeker_test.go::TestStreamContentPeeker_ZeroContentReturnsError
#[test]
fn zero_content_stream_returns_error() {
    let mut peeker = StreamContentPeeker::new();
    peeker.push(Bytes::from_static(
        b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n",
    ));
    peeker.push(Bytes::from_static(
        b"data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
    ));
    peeker.push(Bytes::from_static(b"data: [DONE]\n\n"));
    assert_eq!(
        peeker.finish(),
        Err("streaming upstream finished without content")
    );
}

// go: internal/proxy/stream_peeker_test.go::TestStreamContentPeeker_InbandErrorCommitsAndFinishReturnsInbandError
#[test]
fn inband_errors_commit_and_finish_errors() {
    for frame in [
        b"data: {\"id\":\"gen-1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m\",\"choices\":[],\"error\":{\"code\":502,\"message\":\"sick downstream unavailable\"}}\n\n".as_slice(),
        b"event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
        b"data: {\"error\":{\"message\":\"invalid api key\"}}\n\n",
    ] {
        let mut peeker = StreamContentPeeker::new();
        assert!(peeker.push(Bytes::copy_from_slice(frame)).is_some());
        assert_eq!(peeker.finish(), Err("upstream event stream carried an in-band error"));
    }
}

// go: internal/proxy/stream_peeker_test.go::TestStreamContentPeeker_ErrorNullDoesNotTriggerInbandError
#[test]
fn null_error_does_not_trigger_inband_error() {
    let mut peeker = StreamContentPeeker::new();
    assert!(
        peeker
            .push(Bytes::from_static(
                b"data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}],\"error\":null}\n\n"
            ))
            .is_some()
    );
    assert!(peeker.finish().unwrap().is_none());
}

// go: internal/proxy/stream_peeker_test.go::TestStreamContentPeeker_ReasoningContentCommits
#[test]
fn reasoning_content_cases() {
    let cases = [
        (b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking...\"}}]}\n\n".as_slice(), true),
        (b"data: {\"choices\":[{\"delta\":{\"reasoning\":\"thinking...\"}}]}\n\n", true),
        (b"data: {\"choices\":[{\"delta\":{\"reasoning\":\"\"}}]}\n\ndata: [DONE]\n\n", false),
        (b"data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"\"}}]}\n\ndata: [DONE]\n\n", false),
        (b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"let me think\"}}\n\n", true),
        (b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"\"}}\n\ndata: [DONE]\n\n", false),
        (b"data: {\"type\":\"response.reasoning_text.delta\",\"delta\":\"thinking\"}\n\n", true),
        (b"data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"redacted_thinking\",\"data\":\"redacted_bytes\"}}\n\n", true),
        (b"data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"thinking\",\"thinking\":\"\"}}\n\n", true),
        (b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"signature_delta\",\"signature\":\"sig123\"}}\n\n", true),
        (b"data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\"}}\n\ndata: [DONE]\n\n", false),
    ];
    for (frame, expect_commit) in cases {
        let mut peeker = StreamContentPeeker::new();
        let committed = peeker.push(Bytes::copy_from_slice(frame)).is_some();
        let finished = peeker.finish();
        assert_eq!(finished.is_ok(), expect_commit, "{frame:?}");
        assert_eq!(
            committed || finished.is_ok_and(|output| output.is_some()),
            expect_commit,
            "{frame:?}"
        );
    }
}
