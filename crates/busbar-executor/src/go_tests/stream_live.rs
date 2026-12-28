//! Kiro, Trae, Windsurf, Perplexity Web and the ACP lanes deliver as the upstream sends: the
//! first delta reaches the client while the upstream is parked before its second frame, usage
//! arrives, a hang-up stops the upstream call or the agent process, and a failure after output
//! started travels in-band.
//!
//! The loopback upstream sends frame 1, then waits on a signal the test gives only after the
//! client has read frame 1; nothing here sleeps to order events.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use busbar_core::{ClientFormat, Usage};
use busbar_providers::registry::ProviderFormat;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;

use super::exec::exec;
use super::support::{RawServer, raw_server, read_http_request};
use crate::providers::{
    agy_acp::AgyAcpExecutor, kiro::KiroExecutor, opencode_acp::OpenCodeAcpExecutor,
    perplexity_web::PerplexityWebExecutor, trae::TraeExecutor, windsurf::WindsurfExecutor,
};
use crate::{ByteStream, ExecBody, ExecRequest, Executor};

/// A guard against a hung test, never an ordering device.
const WAIT: Duration = Duration::from_secs(20);

fn chunked(data: &[u8]) -> Vec<u8> {
    let mut out = format!("{:x}\r\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\r\n");
    out
}

struct Upstream {
    server: RawServer,
    release: Option<oneshot::Sender<()>>,
    /// Fires when the client hangs up on the held response.
    gone: oneshot::Receiver<()>,
}

impl Upstream {
    fn release(&mut self) {
        self.release
            .take()
            .expect("released once")
            .send(())
            .expect("upstream waiting");
    }
}

/// Serves `first`, parks, then serves `second` once released. `POST /chat_sessions` answers the
/// Trae session call.
async fn held(content_type: &'static str, first: Vec<u8>, second: Vec<u8>) -> Upstream {
    let (release, release_rx) = oneshot::channel::<()>();
    let (gone_tx, gone) = oneshot::channel::<()>();
    let slot = Arc::new(Mutex::new(Some((release_rx, gone_tx))));
    let server = raw_server(move |_, mut stream| {
        let (slot, first, second) = (slot.clone(), first.clone(), second.clone());
        async move {
            let request = read_http_request(&mut stream).await;
            let head = String::from_utf8_lossy(&request);
            if head.starts_with("POST /chat_sessions ") {
                let body = r#"{"code":0,"data":{"chat_session_id":"s","message_id":"m"}}"#;
                let reply = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                let _ = stream.write_all(reply.as_bytes()).await;
                return;
            }
            let Some((release, gone)) = slot.lock().unwrap().take() else {
                return;
            };
            let head = format!("HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n");
            let (mut read, mut write) = stream.into_split();
            let _ = write.write_all(head.as_bytes()).await;
            let _ = write.write_all(&chunked(&first)).await;
            let mut sink = [0u8; 64];
            tokio::select! {
                released = release => {
                    if released.is_ok() {
                        let _ = write.write_all(&chunked(&second)).await;
                        let _ = write.write_all(b"0\r\n\r\n").await;
                        let _ = write.shutdown().await;
                    }
                }
                _ = async { while matches!(read.read(&mut sink).await, Ok(n) if n > 0) {} } => {
                    let _ = gone.send(());
                }
            }
        }
    })
    .await;
    Upstream {
        server,
        release: Some(release),
        gone,
    }
}

async fn read_until(stream: &mut ByteStream, needle: &str) -> String {
    let mut seen = String::new();
    while !seen.contains(needle) {
        let chunk = tokio::time::timeout(WAIT, stream.next())
            .await
            .expect("stream stalled")
            .unwrap_or_else(|| panic!("stream ended before {needle:?}: {seen}"))
            .expect("stream error");
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
    seen
}

/// The rest of the stream and the error it ended on, if any.
async fn read_rest(stream: &mut ByteStream) -> (String, Option<String>) {
    let mut seen = String::new();
    while let Some(item) = tokio::time::timeout(WAIT, stream.next())
        .await
        .expect("stream stalled")
    {
        match item {
            Ok(chunk) => seen.push_str(&String::from_utf8_lossy(&chunk)),
            Err(error) => return (seen, Some(error.to_string())),
        }
    }
    (seen, None)
}

fn stream_of(body: ExecBody) -> ByteStream {
    match body {
        ExecBody::Stream(stream) => stream,
        ExecBody::Buffered(_) => panic!("a streaming ask answered with a buffered body"),
    }
}

struct Case {
    name: &'static str,
    executor: Arc<dyn Executor>,
    content_type: &'static str,
    first: Vec<u8>,
    second: Vec<u8>,
    /// What the second frame carries when the upstream fails instead.
    failing: Vec<u8>,
    request: fn(&str, bool, ClientFormat) -> ExecRequest,
    usage: (u64, u64),
}

fn kiro_request(url: &str, stream: bool, client: ClientFormat) -> ExecRequest {
    let body = json!({"model":"claude-sonnet-4.5","messages":[{"role":"user","content":"hi"}]});
    let mut req = exec("kiro", "claude-sonnet-4.5", url, ProviderFormat::OpenAi, client, body, stream);
    req.credential = "token".into();
    req.conn_data.insert("baseUrl".into(), json!(url));
    req.conn_data.insert("region".into(), json!("us-east-1"));
    req
}

fn trae_request(url: &str, stream: bool, client: ClientFormat) -> ExecRequest {
    let body = json!({"model":"auto","messages":[{"role":"user","content":"hi"}]});
    let mut req = exec("trae", "auto", url, ProviderFormat::OpenAi, client, body, stream);
    req.credential = "jwt".into();
    req.conn_data.insert("baseUrl".into(), json!(url));
    req
}

fn windsurf_request(url: &str, stream: bool, client: ClientFormat) -> ExecRequest {
    let body = json!({"model":"gpt-5.4-medium","messages":[{"role":"user","content":"hi"}]});
    let mut req = exec("windsurf", "gpt-5.4-medium", &format!("{url}/chat"), ProviderFormat::OpenAi, client, body, stream);
    req.credential = "key".into();
    req.conn_data.insert("baseUrl".into(), json!(format!("{url}/chat")));
    req
}

fn perplexity_request(url: &str, stream: bool, client: ClientFormat) -> ExecRequest {
    let body = json!({"model":"pplx-auto","messages":[{"role":"user","content":"hi"}]});
    let mut req = exec("perplexity-web", "pplx-auto", url, ProviderFormat::OpenAi, client, body, stream);
    req.credential = "cookie".into();
    req.conn_data.insert("baseUrl".into(), json!(url));
    req
}

fn kiro_case() -> Case {
    use crate::providers::kiro::test_event;
    let window = busbar_providers::caps::get_capabilities_for_model("kiro", "claude-sonnet-4.5").context_window as f64;
    let mut second = test_event("assistantResponseEvent", r#"{"content":"lo"}"#);
    second.extend(test_event("contextUsageEvent", r#"{"contextUsagePercentage":50.0}"#));
    Case {
        name: "kiro",
        executor: Arc::new(KiroExecutor),
        content_type: "application/vnd.amazon.eventstream",
        first: test_event("assistantResponseEvent", r#"{"content":"Hel"}"#),
        second,
        // A frame whose prelude checksum is wrong: the stream is corrupt from here on.
        failing: vec![0, 0, 0, 20, 0, 0, 0, 0, 1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0],
        request: kiro_request,
        usage: ((50.0 / 100.0 * window) as u64, 1),
    }
}

fn trae_case() -> Case {
    Case {
        name: "trae",
        executor: Arc::new(TraeExecutor),
        content_type: "text/event-stream",
        first: b"event: plan_item\ndata: {\"id\":\"p\",\"thought\":\"Hel\"}\n\n".to_vec(),
        second: b"event: plan_item\ndata: {\"id\":\"p\",\"thought\":\"Hello\"}\n\nevent: token_usage\ndata: {\"prompt_tokens\":5,\"completion_tokens\":2}\n\nevent: done\ndata: {}\n\n".to_vec(),
        failing: b"event: error\ndata: {\"code\":\"E42\",\"message\":\"boom\"}\n\n".to_vec(),
        request: trae_request,
        usage: (5, 2),
    }
}

fn windsurf_case() -> Case {
    use crate::providers::windsurf::codec::{content_frame, done_frame};
    let trailer = |text: &[u8]| {
        let mut frame = vec![0x80];
        frame.extend_from_slice(&(text.len() as u32).to_be_bytes());
        frame.extend_from_slice(text);
        frame
    };
    let mut second = content_frame("lo").to_vec();
    second.extend_from_slice(&done_frame(5, 7));
    second.extend(trailer(b"grpc-status: 0"));
    Case {
        name: "windsurf",
        executor: Arc::new(WindsurfExecutor),
        content_type: "application/grpc-web+proto",
        first: content_frame("Hel").to_vec(),
        second,
        failing: trailer(b"grpc-status: 13\r\ngrpc-message: model exploded"),
        request: windsurf_request,
        usage: (5, 7),
    }
}

fn perplexity_case() -> Case {
    Case {
        name: "perplexity_web",
        executor: Arc::new(PerplexityWebExecutor),
        content_type: "text/event-stream",
        first: b"data: {\"blocks\":[{\"intended_usage\":\"markdown_block\",\"markdown_block\":{\"progress\":\"PENDING\",\"chunks\":[\"Hel\"]}}]}\n\n".to_vec(),
        second: b"data: {\"blocks\":[{\"intended_usage\":\"markdown_block\",\"markdown_block\":{\"progress\":\"PENDING\",\"chunks\":[\"lo\"]}}]}\n\nevent: end_of_stream\n\n".to_vec(),
        failing: b"data: {\"error_code\":\"x\",\"error_message\":\"search failed\"}\n\n".to_vec(),
        request: perplexity_request,
        // Perplexity reports no counts and Go sets none for a stream.
        usage: (0, 0),
    }
}

fn cases() -> Vec<Case> {
    vec![kiro_case(), trae_case(), windsurf_case(), perplexity_case()]
}

/// The first delta is in the client's hands while the upstream is still parked before frame 2,
/// for each client wire format; the usage arrives with the end of the stream.
async fn first_delta_precedes_second(case: Case, client: ClientFormat) {
    let mut upstream = held(case.content_type, case.first.clone(), case.second.clone()).await;
    let response = case
        .executor
        .execute((case.request)(&upstream.server.url, true, client))
        .await
        .unwrap_or_else(|error| panic!("{} execute: {error}", case.name));
    let metrics = response.metrics.clone();
    let mut stream = stream_of(response.body);
    let seen = read_until(&mut stream, "Hel").await;
    // Only now may the upstream send frame 2.
    upstream.release();
    let (rest, error) = read_rest(&mut stream).await;
    assert!(error.is_none(), "{}: {error:?}", case.name);
    let all = format!("{seen}{rest}");
    assert!(all.contains("lo"), "{}: second delta missing:\n{all}", case.name);
    let terminal = match client {
        ClientFormat::Chat => "data: [DONE]",
        ClientFormat::Claude => "message_stop",
        ClientFormat::Responses => "response.completed",
    };
    assert!(all.contains(terminal), "{}: no {terminal}:\n{all}", case.name);
    let usage = metrics.usage().unwrap_or_default();
    assert_eq!((usage.prompt_tokens, usage.completion_tokens), case.usage, "{} usage", case.name);
    assert!(metrics.ttft_ms() > 0, "{}: time to first token never recorded", case.name);
}

#[tokio::test]
async fn first_delta_reaches_a_chat_client_before_the_second_frame() {
    for case in cases() {
        first_delta_precedes_second(case, ClientFormat::Chat).await;
    }
}

#[tokio::test]
async fn first_delta_reaches_a_messages_client_before_the_second_frame() {
    for case in cases() {
        first_delta_precedes_second(case, ClientFormat::Claude).await;
    }
}

#[tokio::test]
async fn first_delta_reaches_a_responses_client_before_the_second_frame() {
    for case in cases() {
        first_delta_precedes_second(case, ClientFormat::Responses).await;
    }
}

/// Hanging up after the first delta ends the upstream call.
#[tokio::test]
async fn a_client_hang_up_stops_the_upstream_call() {
    for case in cases() {
        let upstream = held(case.content_type, case.first.clone(), case.second.clone()).await;
        let response = case
            .executor
            .execute((case.request)(&upstream.server.url, true, ClientFormat::Chat))
            .await
            .unwrap_or_else(|error| panic!("{} execute: {error}", case.name));
        let mut stream = stream_of(response.body);
        read_until(&mut stream, "Hel").await;
        drop(stream);
        tokio::time::timeout(WAIT, upstream.gone)
            .await
            .unwrap_or_else(|_| panic!("{}: the upstream call outlived the client", case.name))
            .expect("upstream observed the hang-up");
    }
}

/// A failure after output started travels in-band; the delta already sent stays sent.
#[tokio::test]
async fn an_upstream_failure_mid_stream_is_reported_in_band() {
    for case in cases() {
        let mut upstream = held(case.content_type, case.first.clone(), case.failing.clone()).await;
        let response = case
            .executor
            .execute((case.request)(&upstream.server.url, true, ClientFormat::Chat))
            .await
            .unwrap_or_else(|error| panic!("{} execute: {error}", case.name));
        let mut stream = stream_of(response.body);
        let seen = read_until(&mut stream, "Hel").await;
        upstream.release();
        let (rest, error) = read_rest(&mut stream).await;
        let all = format!("{seen}{rest}");
        let reported = match case.name {
            // A corrupt EventStream frame ends the stream with an error after the closing frames.
            "kiro" => error.is_some() && all.contains("data: [DONE]"),
            "trae" => all.contains("trae E42: boom"),
            "windsurf" => all.contains("model exploded"),
            _ => all.contains("[Error: search failed]"),
        };
        assert!(reported, "{}: failure not reported (error {error:?}):\n{all}", case.name);
    }
}

// ---- non-stream: usage reaches the record for a buffered answer ----

#[tokio::test]
async fn a_buffered_answer_reports_usage() {
    for case in cases() {
        let mut upstream = held(case.content_type, case.first.clone(), case.second.clone()).await;
        upstream.release();
        let response = case
            .executor
            .execute((case.request)(&upstream.server.url, false, ClientFormat::Chat))
            .await
            .unwrap_or_else(|error| panic!("{} execute: {error}", case.name));
        let usage = response.metrics.usage().unwrap_or_default();
        let ExecBody::Buffered(body) = response.body else {
            panic!("{}: a non-stream ask streamed", case.name);
        };
        let completion: serde_json::Value = serde_json::from_slice(&body).expect("completion");
        assert_eq!(completion["choices"][0]["message"]["content"], "Hello", "{}", case.name);
        // Perplexity folds an estimate of its own, the others report what the upstream sent.
        let want = if case.name == "perplexity_web" { (1, 2) } else { case.usage };
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), want, "{} usage", case.name);
    }
}

// ---- ACP: a fake agent process ----

#[cfg(unix)]
mod acp {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use super::*;

    fn mkfifo(path: &Path) {
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    struct Agent {
        _dir: tempfile::TempDir,
        binary: String,
        gate: PathBuf,
        /// Resolves when the agent process (the only writer of this FIFO) is gone.
        dead: tokio::task::JoinHandle<()>,
    }

    /// An agent that answers `Hel`, waits for the gate FIFO, then answers `lo` and ends the turn.
    fn agent() -> Agent {
        let dir = tempfile::tempdir().unwrap();
        let (gate, alive) = (dir.path().join("gate"), dir.path().join("alive"));
        mkfifo(&gate);
        mkfifo(&alive);
        let binary = dir.path().join("fake-agent");
        let script = format!(
            r##"#!/bin/sh
exec 3>'{alive}'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  case "$method" in
    initialize) result='"protocolVersion":1' ;;
    session/new) result='"sessionId":"s"' ;;
    session/prompt)
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"Hel"}}}}}}\n'
      read _ < '{gate}'
      printf '{{"jsonrpc":"2.0","method":"session/update","params":{{"sessionUpdate":"agent_message_chunk","content":{{"type":"text","text":"lo"}}}}}}\n'
      result='"stopReason":"end_turn"' ;;
    *) result='' ;;
  esac
  printf '{{"jsonrpc":"2.0","id":%s,"result":{{%s}}}}\n' "$id" "$result"
done
"##,
            alive = alive.display(),
            gate = gate.display(),
        );
        std::fs::write(&binary, script).unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Opening the FIFO for reading blocks until the agent opens it for writing; the read then
        // ends exactly when every writer, that is the agent process tree, is gone.
        let dead = tokio::task::spawn_blocking(move || {
            let mut file = std::fs::File::open(&alive).unwrap();
            let _ = std::io::Read::read_to_end(&mut file, &mut Vec::new());
        });
        Agent {
            binary: binary.to_string_lossy().into_owned(),
            gate,
            dead,
            _dir: dir,
        }
    }

    impl Agent {
        /// Releases the agent's second update. Writing to the FIFO blocks until the agent is at
        /// its read, so the caller awaits the handle once the agent can get there.
        fn open_gate(&self) -> tokio::task::JoinHandle<()> {
            let gate = self.gate.clone();
            tokio::task::spawn_blocking(move || std::fs::write(gate, b"go\n").unwrap())
        }
    }

    enum Lane {
        OpenCode,
        Agy,
    }

    fn request(lane: &Lane, binary: &str, stream: bool, client: ClientFormat) -> ExecRequest {
        let (provider, model, path_key, body) = match lane {
            Lane::OpenCode => (
                "opencode-acp",
                "big-pickle",
                "opencodePath",
                json!({"model":"big-pickle","messages":[{"role":"user","content":"hi"}]}),
            ),
            Lane::Agy => (
                "agy-acp",
                "gemini-3.8-flash",
                "agyPath",
                json!({"model":"gemini-3.8-flash","messages":[{"role":"user","content":"hi"}]}),
            ),
        };
        let mut req = exec(provider, model, "http://127.0.0.1:1/", ProviderFormat::OpenAi, client, body, stream);
        req.credential = "token".into();
        req.conn_data.insert(path_key.into(), json!(binary));
        let root = tempfile::tempdir().unwrap().keep();
        req.conn_data.insert("opencodeHome".into(), json!(root.join("home")));
        req.conn_data.insert("accountRoot".into(), json!(root.join("account")));
        req
    }

    async fn execute(lane: &Lane, req: ExecRequest) -> crate::ExecResponse {
        match lane {
            Lane::OpenCode => OpenCodeAcpExecutor.execute(req).await,
            Lane::Agy => AgyAcpExecutor.execute(req).await,
        }
        .expect("acp execute")
    }

    /// Go keeps an agy worker warm after a turn; the test ends its agent (a pooled worker would
    /// otherwise outlive the test) and reports whether there was one.
    async fn end_pooled_agent(lane: &Lane, req: &ExecRequest) -> usize {
        match lane {
            Lane::OpenCode => 0,
            Lane::Agy => {
                let root = req.conn_data["accountRoot"].as_str().unwrap().to_owned();
                crate::acp::pool::default_pool().close_account(&root).await
            }
        }
    }

    async fn first_delta_precedes_second(lane: Lane, client: ClientFormat) {
        let agent = agent();
        let req = request(&lane, &agent.binary, true, client);
        let probe = req.clone();
        let response = execute(&lane, req).await;
        let metrics = response.metrics.clone();
        let mut stream = stream_of(response.body);
        let seen = read_until(&mut stream, "Hel").await;
        agent.open_gate().await.unwrap();
        let (rest, error) = read_rest(&mut stream).await;
        assert!(error.is_none(), "{error:?}");
        let all = format!("{seen}{rest}");
        assert!(all.contains("lo"), "{all}");
        let terminal = match client {
            ClientFormat::Chat => "data: [DONE]",
            ClientFormat::Claude => "message_stop",
            ClientFormat::Responses => "response.completed",
        };
        assert!(all.contains(terminal), "{all}");
        // The agent reports no counts: the body-and-text estimate is what the record gets.
        let usage = metrics.usage().expect("usage reported");
        assert!(usage.prompt_tokens > 0 && usage.completion_tokens > 0, "{usage:?}");
        assert!(metrics.ttft_ms() > 0);
        // A finished opencode turn leaves no agent behind; a finished agy turn leaves its worker warm.
        let warm = end_pooled_agent(&lane, &probe).await;
        assert_eq!(warm, usize::from(matches!(lane, Lane::Agy)));
        tokio::time::timeout(WAIT, agent.dead).await.expect("agent exited").unwrap();
    }

    #[tokio::test]
    async fn opencode_acp_first_delta_reaches_every_client_before_the_second() {
        for client in [ClientFormat::Chat, ClientFormat::Claude, ClientFormat::Responses] {
            first_delta_precedes_second(Lane::OpenCode, client).await;
        }
    }

    #[tokio::test]
    async fn agy_acp_first_delta_reaches_every_client_before_the_second() {
        for client in [ClientFormat::Chat, ClientFormat::Claude, ClientFormat::Responses] {
            first_delta_precedes_second(Lane::Agy, client).await;
        }
    }

    async fn hang_up_kills_the_agent(lane: Lane) {
        let agent = agent();
        let response = execute(&lane, request(&lane, &agent.binary, true, ClientFormat::Chat)).await;
        let mut stream = stream_of(response.body);
        read_until(&mut stream, "Hel").await;
        // The agent is parked on its gate; the client goes away.
        drop(stream);
        tokio::time::timeout(WAIT, agent.dead)
            .await
            .expect("the agent outlived the client")
            .unwrap();
    }

    #[tokio::test]
    async fn opencode_acp_hang_up_kills_the_agent() {
        hang_up_kills_the_agent(Lane::OpenCode).await;
    }

    #[tokio::test]
    async fn agy_acp_hang_up_kills_the_agent() {
        hang_up_kills_the_agent(Lane::Agy).await;
    }

    #[tokio::test]
    async fn a_buffered_acp_answer_reports_usage() {
        for lane in [Lane::OpenCode, Lane::Agy] {
            let agent = agent();
            let gate = agent.open_gate();
            let req = request(&lane, &agent.binary, false, ClientFormat::Chat);
            let probe = req.clone();
            let response = execute(&lane, req).await;
            gate.await.unwrap();
            end_pooled_agent(&lane, &probe).await;
            let usage: Usage = response.metrics.usage().expect("usage reported");
            let ExecBody::Buffered(body) = response.body else {
                panic!("buffered ask streamed");
            };
            let completion: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(completion["choices"][0]["message"]["content"], "Hello");
            assert!(usage.completion_tokens > 0);
        }
    }
}
