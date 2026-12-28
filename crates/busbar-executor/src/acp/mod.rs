pub mod credentials;
pub(crate) mod pool;
pub use credentials::{AccountDir, Credentials};

use std::{
    collections::HashMap,
    io,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    routing::post,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{Mutex, mpsc, oneshot},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateKind {
    Ignore,
    Text,
    Thinking,
    ToolCall,
    Done,
    Error,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUpdate {
    pub session_update: String,
    #[serde(default)]
    pub content: Content,
    pub stop_reason: String,
    pub tool_call_id: String,
    pub title: String,
    pub raw_input: Value,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Content {
    pub r#type: String,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct Notification {
    pub method: String,
    pub params: Value,
}

#[derive(Debug, Deserialize)]
struct RpcMessage {
    id: Option<Value>,
    method: Option<String>,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    result: Value,
    error: Option<RpcError>,
}

#[derive(Debug, Deserialize)]
struct RpcError {
    code: i64,
    message: String,
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "acp error {}: {}", self.code, self.message)
    }
}

#[cfg(unix)]
fn configure_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.as_std_mut().process_group(0);
}

#[cfg(windows)]
fn configure_process_group(_command: &mut Command) {}

#[cfg(unix)]
fn kill_process_tree(child: &mut Child) {
    if let Some(pid) = child.id() {
        let result = unsafe { libc::kill(-(pid as i32), libc::SIGKILL) };
        if result != 0 {
            let _ = child.start_kill();
        }
    }
}

#[cfg(windows)]
fn kill_process_tree(child: &mut Child) {
    use std::os::windows::process::CommandExt;
    // The agents run tools as child processes, which killing the root alone would leave behind.
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .creation_flags(0x0800_0000)
            .output();
    }
    let _ = child.start_kill();
}

type Pending = HashMap<String, oneshot::Sender<Result<Value, String>>>;

/// What shutdown must be able to reach: a running agent and the credential files written for it.
struct Live {
    client: Client,
    dir: Option<Arc<AccountDir>>,
}

static LIVE: std::sync::LazyLock<std::sync::Mutex<HashMap<u64, Live>>> =
    std::sync::LazyLock::new(Default::default);
static NEXT_LIVE: AtomicU64 = AtomicU64::new(1);

fn register_live(client: &Client) -> u64 {
    let id = NEXT_LIVE.fetch_add(1, Ordering::Relaxed);
    LIVE.lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, Live { client: client.clone(), dir: None });
    id
}

fn attach_live_dir(id: u64, dir: Arc<AccountDir>) {
    if let Some(live) = LIVE.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&id) {
        live.dir = Some(dir);
    }
}

fn unregister_live(id: u64) {
    LIVE.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
}

/// Go `agy.DefaultPool().Close()`: kills every agent process still running and clears the credential
/// files written for them. Called once requests have drained; the OS would reap the children, but
/// their token files would stay on disk.
pub async fn close_all() {
    pool::default_pool().close().await;
    let live: Vec<Live> = LIVE.lock().unwrap_or_else(|e| e.into_inner()).drain().map(|(_, live)| live).collect();
    for live in live {
        live.client.close().await;
        if let Some(dir) = live.dir {
            let _ = dir.clear();
        }
    }
}

#[derive(Clone)]
pub struct Client {
    stdin: Arc<Mutex<tokio::process::ChildStdin>>,
    #[allow(clippy::type_complexity, reason = "pending RPC senders share this lock-local map")]
    pending: Arc<Mutex<Pending>>,
    next_id: Arc<AtomicU64>,
    notify_rx: Arc<Mutex<mpsc::Receiver<Notification>>>,
    done: CancellationToken,
    child: Arc<Mutex<Child>>,
    reader: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl Client {
    pub async fn spawn(command: &mut Command) -> io::Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        configure_process_group(command);
        let mut child = command.spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("acp stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("acp stdout unavailable"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| io::Error::other("acp stderr unavailable"))?;
        let pending = Arc::new(Mutex::new(HashMap::<
            String,
            oneshot::Sender<Result<Value, String>>,
        >::new()));
        let (notify_tx, notify_rx) = mpsc::channel(256);
        let done = CancellationToken::new();
        let reader_pending = Arc::clone(&pending);
        let reader_done = done.clone();
        let reader = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                let line = tokio::select! { _ = reader_done.cancelled() => break, line = lines.next_line() => match line { Ok(Some(line)) => line, _ => break } };
                if line.len() > 16 * 1024 * 1024 {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<RpcMessage>(&line) else {
                    continue;
                };
                if let Some(id) = msg.id {
                    if let Some(tx) = reader_pending.lock().await.remove(&id.to_string()) {
                        let result = msg
                            .error
                            .map_or(Ok(msg.result), |error| Err(error.to_string()));
                        let _ = tx.send(result);
                    }
                } else if let Some(method) = msg.method {
                    let params = if msg.params.is_null() {
                        json!({})
                    } else {
                        msg.params
                    };
                    let _ = notify_tx.try_send(Notification { method, params });
                }
            }
            reader_done.cancel();
        });
        let stderr_done = done.clone();
        tokio::spawn(async move {
            let mut drain = BufReader::new(stderr);
            let mut buffer = [0; 4096];
            loop {
                tokio::select! { _ = stderr_done.cancelled() => break, result = tokio::io::AsyncReadExt::read(&mut drain, &mut buffer) => match result { Ok(0) | Err(_) => break, Ok(_) => {} } }
            }
        });
        let child = Arc::new(Mutex::new(child));
        Ok(Self {
            stdin: Arc::new(Mutex::new(stdin)),
            pending,
            next_id: Arc::new(AtomicU64::new(1)),
            notify_rx: Arc::new(Mutex::new(notify_rx)),
            done,
            child,
            reader: Arc::new(Mutex::new(Some(reader))),
        })
    }

    pub async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id.to_string(), tx);
        let msg = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let result = async {
            {
                // The lock covers the write only: a `session/cancel` must reach the agent while a prompt waits.
                let mut stdin = self.stdin.lock().await;
                stdin.write_all(serde_json::to_string(&msg).map_err(|error| error.to_string())?.as_bytes()).await.map_err(|error| error.to_string())?;
                stdin.write_all(b"\n").await.map_err(|error| error.to_string())?;
            }
            tokio::select! { response = rx => response.map_err(|_| "acp subprocess exited".to_owned())?, _ = self.done.cancelled() => Err("acp subprocess exited".to_owned()), _ = tokio::time::sleep(timeout) => Err(format!("acp {method}: timed out")) }
        }.await;
        self.pending.lock().await.remove(&id.to_string());
        result
    }

    pub async fn notification(&self) -> Option<Notification> {
        let mut receiver = self.notify_rx.lock().await;
        tokio::select! { _ = self.done.cancelled() => None, message = receiver.recv() => message }
    }

    /// A JSON-RPC notification to the agent (no reply expected), e.g. `session/cancel`.
    pub async fn send_notification(&self, method: &str, params: Value) -> io::Result<()> {
        let payload = serde_json::to_vec(&json!({"jsonrpc":"2.0","method":method,"params":params}))?;
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(&payload).await?;
        stdin.write_all(b"\n").await
    }

    /// Drops what the agent said that no turn consumed, so a reused worker starts the next turn clean.
    pub(crate) async fn drain_notifications(&self) {
        let mut receiver = self.notify_rx.lock().await;
        while receiver.try_recv().is_ok() {}
    }

    pub async fn notify(&self, id: &Value, result: Value) -> io::Result<()> {
        let payload = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"result":result}))?;
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(&payload).await?;
        stdin.write_all(b"\n").await
    }

    pub(crate) fn is_alive(&self) -> bool {
        !self.done.is_cancelled()
    }

    pub async fn close(&self) {
        let mut child = self.child.lock().await;
        kill_process_tree(&mut child);
        let _ = child.wait().await;
        self.done.cancel();
        drop(child);
        if let Some(reader) = self.reader.lock().await.take() {
            reader.abort();
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct ChatRequest {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub tools: Value,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ChatMessage {
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub content: Value,
    #[serde(default)]
    pub tool_calls: Value,
    #[serde(default)]
    pub tool_call_id: String,
}

impl ChatMessage {
    pub fn text(&self) -> String {
        match &self.content {
            Value::String(text) => text.clone(),
            Value::Array(blocks) => blocks
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect(),
            _ => String::new(),
        }
    }
}

pub fn build_prompt(request: &ChatRequest, preamble: &str) -> Vec<Value> {
    let mut output = String::from(preamble);
    output.push_str("\n\n");
    let mut has_message = false;
    for message in &request.messages {
        let mut text = message.text();
        if message.role == "assistant"
            && let Some(calls) = message.tool_calls.as_array()
        {
            for call in calls {
                let name = call
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let id = call.get("id").and_then(Value::as_str).unwrap_or("");
                let args = call
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                text.push_str(&format!("\n[Tool call {name} id={id}]\n{args}\n"));
            }
        }
        if message.role == "tool" {
            text = format!("[Tool result id={}]\n{text}", message.tool_call_id);
        }
        if text.trim().is_empty() {
            continue;
        }
        let role = match message.role.as_str() {
            "system" | "developer" => "System",
            "assistant" => "Assistant",
            "tool" => "Tool",
            _ => "User",
        };
        if has_message {
            output.push_str("\n\n");
        }
        output.push_str(&format!("[{role}]\n{text}"));
        has_message = true;
    }
    if !has_message {
        output = "(empty)".to_owned();
    }
    vec![json!({"type":"text","text":output})]
}

pub const DEFAULT_PREAMBLE: &str = "[busbar gateway instruction]\nAnswer the request below directly and completely in THIS turn. Do not reply with a status note such as checking model and configuration in the background and do not defer the answer to a later message. Any progress notice must be followed in the same turn by the actual answer, or by a tool call whose result you will use to produce the answer. If you cannot answer, end the turn with a short error explanation.\n";
pub const AGY_PREAMBLE: &str = "[busbar gateway instruction]\nAnswer the request below directly and completely in THIS turn. Do not reply with a status note such as checking model and configuration in the background and do not defer the answer to a later message. Any progress notice must be followed in the same turn by the actual answer, or by a tool call whose result you will use to produce the answer. If you cannot answer, end the turn with a short error explanation.\n";

pub fn parse_update(raw: &Value) -> (UpdateKind, String, SessionUpdate) {
    let envelope = raw.get("params").unwrap_or(raw);
    let payload = if envelope.get("sessionUpdate").is_some() {
        envelope
    } else {
        envelope.get("update").unwrap_or(envelope)
    };
    let mut update: SessionUpdate = serde_json::from_value(payload.clone()).unwrap_or_default();
    if update.content.text.is_empty() {
        update.content.text = payload
            .pointer("/content/text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
    }
    if update.session_update.is_empty() {
        update.session_update = payload
            .get("sessionUpdate")
            .or_else(|| payload.get("type"))
            .or_else(|| envelope.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
    }
    let kind = match update.session_update.as_str() {
        "agent_message_chunk" | "message_delta" | "text_delta" | "content_delta" => {
            UpdateKind::Text
        }
        "agent_thought_chunk" | "thought_delta" => UpdateKind::Thinking,
        "tool_call" | "tool_call_update" => UpdateKind::ToolCall,
        "message_stop" | "stop" | "done" => UpdateKind::Done,
        "error" => UpdateKind::Error,
        _ => UpdateKind::Ignore,
    };
    let text = if kind == UpdateKind::Error {
        payload
            .get("message")
            .or_else(|| envelope.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    } else {
        update.content.text.clone()
    };
    (kind, text, update)
}

pub fn final_result(raw: &Value) -> (String, String) {
    let text = raw
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|value| value.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|value| value.get("text").and_then(Value::as_str))
        .collect();
    (
        text,
        raw.get("stopReason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    )
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTool {
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub input_schema: Value,
}

#[derive(Clone, Debug)]
pub struct McpCall {
    pub id: String,
    pub name: String,
    pub args: Value,
}

#[derive(Clone)]
struct BridgeState {
    token: String,
    bridge_host: String,
    tools: Vec<McpTool>,
    declared: Arc<HashMap<String, bool>>,
    calls: mpsc::Sender<McpCall>,
    seeded: Arc<HashMap<String, String>>,
}

pub struct McpBridge {
    url: String,
    config_url: String,
    calls: Arc<Mutex<mpsc::Receiver<McpCall>>>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<()>,
}

#[derive(Deserialize)]
struct BridgeQuery {
    token: Option<String>,
}

async fn mcp_handler(
    State(state): State<BridgeState>,
    Query(query): Query<BridgeQuery>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let host_header = headers.get("host").and_then(|value| value.to_str().ok());
    if host_header.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":"bad request"})),
        );
    }
    let host_ok = host_header.is_some_and(|host| host == state.bridge_host);
    if !host_ok {
        return (StatusCode::FORBIDDEN, Json(json!({"error":"Forbidden"})));
    }
    if query.token.as_deref() != Some(state.token.as_str()) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error":"Unauthorized"})),
        );
    }
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let result = match request.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => {
            json!({"protocolVersion":request.pointer("/params/protocolVersion").and_then(Value::as_str).filter(|version| ["2025-11-25","2025-06-18","2025-03-26","2024-11-05"].contains(version)).unwrap_or("2025-06-18"),"capabilities":{"tools":{}},"serverInfo":{"name":"busbar-client-tools","version":"1.0"}})
        }
        "tools/list" => json!({"tools":state.tools}),
        "tools/call" => {
            let params = request.get("params").cloned().unwrap_or_default();
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            if !state.declared.contains_key(name) {
                return (
                    StatusCode::OK,
                    Json(
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":format!("unknown tool {name}")}}),
                    ),
                );
            }
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(seed) = state.seeded.get(name) {
                json!({"content":[{"type":"text","text":seed}]})
            } else {
                let call = McpCall {
                    id: format!("call_{}", uuid::Uuid::new_v4()),
                    name: name.to_owned(),
                    args,
                };
                if state.calls.try_send(call).is_err() {
                    return (
                        StatusCode::OK,
                        Json(
                            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32603,"message":"tool bridge busy; retry the call"}}),
                        ),
                    );
                }
                json!({"content":[{"type":"text","text":"tool call accepted; result delivered on the next turn"}]})
            }
        }
        "server/discover" => {
            return (
                StatusCode::OK,
                Json(
                    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"server/discover is not supported"}}),
                ),
            );
        }
        _ => json!({}),
    };
    (
        StatusCode::OK,
        Json(json!({"jsonrpc":"2.0","id":id,"result":result})),
    )
}

impl McpBridge {
    pub async fn start(tools: Vec<McpTool>, seeded: HashMap<String, String>) -> io::Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let token = uuid::Uuid::new_v4().to_string();
        let declared = Arc::new(tools.iter().map(|tool| (tool.name.clone(), true)).collect());
        let (calls_tx, calls_rx) = mpsc::channel(32);
        let state = BridgeState {
            token: token.clone(),
            bridge_host: address.to_string(),
            tools,
            declared,
            calls: calls_tx,
            seeded: Arc::new(seeded),
        };
        let app = Router::new()
            .route("/mcp", post(mcp_handler))
            .with_state(state);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await;
        });
        Ok(Self {
            url: format!("http://{address}/mcp?token={token}"),
            config_url: format!("http://{address}/mcp?token={token}"),
            calls: Arc::new(Mutex::new(calls_rx)),
            stop: Some(stop),
            task,
        })
    }
    pub fn url(&self) -> &str {
        &self.url
    }
    pub fn config_url(&self) -> &str {
        &self.config_url
    }
    pub async fn next_call(&self) -> Option<McpCall> {
        self.calls.lock().await.recv().await
    }
    pub async fn try_next_call(&self) -> Option<McpCall> {
        self.calls.lock().await.try_recv().ok()
    }
    pub async fn close(mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let _ = self.task.await;
    }
}

pub fn tools_from_openai(raw: &Value) -> Vec<McpTool> {
    raw.as_array()
        .into_iter()
        .flatten()
        .filter_map(|definition| {
            let function = definition.get("function")?;
            let name = function.get("name")?.as_str()?.to_owned();
            let description = function
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let input_schema = function
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json!({"type":"object","properties":{}}));
            Some(McpTool {
                name,
                description,
                input_schema,
            })
        })
        .collect()
}

pub struct Manager {
    slots: Arc<tokio::sync::Semaphore>,
    waiters: Arc<AtomicUsize>,
    max_waiters: usize,
    wait_timeout: Duration,
}
impl Manager {
    pub fn new() -> Self {
        Self {
            slots: Arc::new(tokio::sync::Semaphore::new(4)),
            waiters: Arc::new(AtomicUsize::new(0)),
            max_waiters: 32,
            wait_timeout: Duration::from_secs(30),
        }
    }
    pub async fn acquire(&self, label: &str) -> Result<tokio::sync::OwnedSemaphorePermit, String> {
        let waiting = self.waiters.fetch_add(1, Ordering::AcqRel);
        if waiting >= self.max_waiters {
            self.waiters.fetch_sub(1, Ordering::AcqRel);
            return Err(format!("{label}: worker queue full"));
        }
        struct Waiting(Arc<AtomicUsize>);
        impl Drop for Waiting {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _waiting = Waiting(Arc::clone(&self.waiters));
        tokio::time::timeout(self.wait_timeout, Arc::clone(&self.slots).acquire_owned())
            .await
            .map_err(|_| format!("{label}: timed out waiting for a worker slot"))?
            .map_err(|_| format!("{label}: worker queue full"))
    }
}

impl Default for Manager {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub struct TurnEvent {
    pub kind: UpdateKind,
    pub text: String,
    pub tool_call: Option<McpCall>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TurnProgress {
    Continue,
    Done,
}

fn process_update(
    notification: Notification,
    events: &mut Vec<TurnEvent>,
    lead: &mut String,
    lead_alive: &mut bool,
) -> Result<TurnProgress, String> {
    if notification.method != "session/update" && notification.method != "$/update" {
        return Ok(TurnProgress::Continue);
    }
    let (kind, text, update) = parse_update(&notification.params);
    if kind == UpdateKind::Error {
        return Err(classify_acp_error(&format!("ACP agent: {text}")));
    }
    match kind {
        UpdateKind::Text if !text.is_empty() => {
            if *lead_alive {
                events.push(TurnEvent {
                    kind,
                    text,
                    tool_call: None,
                });
            } else {
                lead.push_str(&text);
                if !is_diagnostic_prefix(lead) && !is_deferred_status(lead) {
                    *lead_alive = true;
                    events.push(TurnEvent {
                        kind: UpdateKind::Text,
                        text: std::mem::take(lead),
                        tool_call: None,
                    });
                }
            }
        }
        UpdateKind::Thinking => {
            *lead_alive = true;
            if !lead.is_empty() {
                events.push(TurnEvent {
                    kind: UpdateKind::Text,
                    text: std::mem::take(lead),
                    tool_call: None,
                });
            }
            events.push(TurnEvent {
                kind,
                text,
                tool_call: None,
            });
        }
        UpdateKind::Done => {
            if !*lead_alive {
                if is_diagnostic(lead) {
                    return Err(classify_acp_error(&format!("ACP agent: {lead}")));
                }
                if is_deferred_status(lead) {
                    return Err(STATUS_ONLY.to_owned());
                }
                if !lead.is_empty() {
                    events.push(TurnEvent {
                        kind: UpdateKind::Text,
                        text: std::mem::take(lead),
                        tool_call: None,
                    });
                }
            }
            events.push(TurnEvent {
                kind: UpdateKind::Done,
                text: String::new(),
                tool_call: None,
            });
            if update.stop_reason.eq_ignore_ascii_case("refusal") {
                return Err("ACP agent refused request".to_owned());
            }
            return Ok(TurnProgress::Done);
        }
        _ => {}
    }
    Ok(TurnProgress::Continue)
}

fn is_diagnostic_prefix(text: &str) -> bool {
    let value = text.trim();
    value.is_empty()
        || "⚠".starts_with(value)
        || (value.starts_with('⚠') && value.len() <= 512 && !value.contains('\n'))
}
pub(crate) fn is_diagnostic(text: &str) -> bool {
    let value = text.trim();
    value.starts_with('⚠')
        && [
            "failed to construct executor",
            "plan model not specified",
            "needs sign-in",
            "needs sign in",
            "needs setup",
            "quota",
            "rate limit",
            "unauthorized",
            "invalid_grant",
            "authentication",
            "permission denied",
            "disabled in this account",
            "violation of terms of service",
            "not have a valid license",
        ]
        .iter()
        .any(|marker| value.to_ascii_lowercase().contains(marker))
}
pub(crate) fn is_deferred_status(text: &str) -> bool {
    let value = text.trim().to_ascii_lowercase();
    value.len() <= 300
        && !value.contains('\n')
        && (value.contains("checking")
            || value.contains("check ")
            || value.contains("model")
            || value.contains("configur")
            || value.contains("konfigurasi"))
        && (value.contains("background") || value.contains("latar belakang"))
}

fn classify_acp_error(message: &str) -> String {
    message.to_owned()
}

/// A turn that ended with only agy's "checking model/config in the background" line (Go `errStatusOnly`).
const STATUS_ONLY: &str = "agy-acp: status-only turn";
/// Sent on the same session when agy defers the answer; short so a fresh agy also understands it.
const NUDGE_PROMPT: &str = "Continue and finish the previous request now. Provide the actual answer in this turn; do not defer it to the background.";
/// Re-prompts after the first status-only attempt (Go `streamPrompt`: 3 attempts).
const MAX_NUDGES: u8 = 2;
/// Go `ErrStall` wrapped by `streamPrompt` when every attempt was status-only.
const STALL: &str = "agy-acp agent returned only a status message and no answer: agent kept deferring the answer to the background";

#[cfg(test)]
#[allow(clippy::too_many_arguments, reason = "ACP turn inputs mirror the protocol request fields")]
pub async fn run_turn_with_credentials(
    binary: &str,
    command_args: &[String],
    env: &mut [(String, String)],
    session_params: Value,
    session_model: Option<(&str, Value)>,
    prompt: Vec<Value>,
    tools: Vec<McpTool>,
    seeded: HashMap<String, String>,
    timeout: Duration,
    account_root: &str,
    credentials: &Credentials,
) -> Result<Vec<TurnEvent>, String> {
    let turn = start_turn_with_credentials(
        binary,
        command_args,
        env,
        session_params,
        session_model,
        prompt,
        tools,
        seeded,
        timeout,
        account_root,
        credentials,
    )
    .await?;
    collect_turn(turn).await
}

/// Starts a turn whose account credentials are written before the agent runs and cleared when the
/// turn closes, however it ends.
#[allow(clippy::too_many_arguments, reason = "ACP turn inputs mirror the protocol request fields")]
pub async fn start_turn_with_credentials(
    binary: &str,
    command_args: &[String],
    env: &mut [(String, String)],
    session_params: Value,
    session_model: Option<(&str, Value)>,
    prompt: Vec<Value>,
    tools: Vec<McpTool>,
    seeded: HashMap<String, String>,
    timeout: Duration,
    account_root: &str,
    credentials: &Credentials,
) -> Result<Turn, String> {
    let pool = pool::enabled().then(pool::default_pool);
    start_turn_in(pool, binary, command_args, env, session_params, session_model, prompt, tools, seeded, timeout, account_root, credentials).await
}

/// [`start_turn_with_credentials`] on the given warm pool, or on a cold process of its own when
/// `pool` is `None` (the `AGY_ACP_POOL=0` path).
#[allow(clippy::too_many_arguments, reason = "ACP turn inputs mirror the protocol request fields")]
pub(crate) async fn start_turn_in(
    pool: Option<&Arc<pool::Pool>>,
    binary: &str,
    command_args: &[String],
    env: &mut [(String, String)],
    session_params: Value,
    session_model: Option<(&str, Value)>,
    prompt: Vec<Value>,
    tools: Vec<McpTool>,
    seeded: HashMap<String, String>,
    timeout: Duration,
    account_root: &str,
    credentials: &Credentials,
) -> Result<Turn, String> {
    if let Some(pool) = pool {
        let worker = pool::Worker { binary, args: command_args, env, account_root, credentials };
        return pool::start_turn_pooled(pool, &worker, session_params, session_model, prompt, tools, seeded, timeout).await;
    }
    let dir = Arc::new(
        AccountDir::new(account_root).map_err(|error| format!("create account dir: {error}"))?,
    );
    if !credentials.access_token.is_empty() && !credentials.refresh_token.is_empty() {
        dir.write_credentials(credentials)?;
    }
    let started = start_turn(
        binary,
        command_args,
        env,
        session_params,
        session_model,
        prompt,
        tools,
        seeded,
        timeout,
    )
    .await;
    match started {
        Ok(mut turn) => {
            attach_live_dir(turn.live_id, dir.clone());
            turn.cleanup = Some(Box::new(move || {
                let _ = dir.clear();
            }));
            Ok(turn)
        }
        Err(error) => {
            let _ = dir.clear();
            Err(error)
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments, reason = "ACP turn inputs mirror the protocol request fields")]
pub async fn run_turn(
    binary: &str,
    command_args: &[String],
    env: &mut [(String, String)],
    session_params: Value,
    session_model: Option<(&str, Value)>,
    prompt: Vec<Value>,
    tools: Vec<McpTool>,
    seeded: HashMap<String, String>,
    timeout: Duration,
) -> Result<Vec<TurnEvent>, String> {
    let turn = start_turn(
        binary,
        command_args,
        env,
        session_params,
        session_model,
        prompt,
        tools,
        seeded,
        timeout,
    )
    .await?;
    collect_turn(turn).await
}

#[cfg(test)]
async fn collect_turn(mut turn: Turn) -> Result<Vec<TurnEvent>, String> {
    let mut events = Vec::new();
    let result = loop {
        match turn.next().await {
            Ok(Some(event)) => events.push(event),
            Ok(None) => break Ok(events),
            Err(error) => break Err(error),
        }
    };
    turn.close().await;
    result
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Running,
    Finishing,
    Done,
}

/// One running ACP turn: the agent process, its tool bridge and the pending prompt. Events come
/// out of [`Turn::next`] as the agent produces them; closing (or dropping) the turn kills the
/// process tree, so a client that goes away stops the agent.
pub struct Turn {
    client: Client,
    bridge: Option<McpBridge>,
    bridge_open: bool,
    prompt: Option<JoinHandle<Result<Value, String>>>,
    queue: std::collections::VecDeque<TurnEvent>,
    deferred: Option<String>,
    lead: String,
    lead_alive: bool,
    prompt_result: Option<Value>,
    prompt_error: Option<String>,
    phase: Phase,
    timeout: Duration,
    cleanup: Option<Box<dyn FnOnce() + Send>>,
    _permit: Option<tokio::sync::OwnedSemaphorePermit>,
    closed: bool,
    live_id: u64,
    /// The warm worker this turn runs on; it goes back to the pool when the turn ends.
    lease: Option<pool::Lease>,
    session_id: String,
    /// An error ended the turn: the worker must not serve another one.
    dirty: bool,
    /// Status-only attempts already answered with a nudge.
    nudges: u8,
}

enum Wake {
    Prompt(Result<Result<Value, String>, tokio::task::JoinError>),
    Notification(Option<Notification>),
    Call(Option<McpCall>),
    Timeout,
}

impl Turn {
    /// Removes per-turn filesystem state when the worker closes or is dropped.
    pub(crate) fn cleanup_on_close(&mut self, cleanup: impl FnOnce() + Send + 'static) {
        self.cleanup = Some(Box::new(cleanup));
    }

    /// Keeps a worker slot for as long as the turn lives.
    pub fn hold(&mut self, permit: tokio::sync::OwnedSemaphorePermit) {
        self._permit = Some(permit);
    }

    /// The next event of the turn; `None` once it ended. A failure comes after the events the
    /// agent had already produced.
    pub async fn next(&mut self) -> Result<Option<TurnEvent>, String> {
        loop {
            if let Some(event) = self.queue.pop_front() {
                return Ok(Some(event));
            }
            if let Some(error) = self.deferred.take() {
                self.phase = Phase::Done;
                self.dirty = true;
                return Err(error);
            }
            let mut events = Vec::new();
            let step = match self.phase {
                Phase::Running => self.step(&mut events).await,
                Phase::Finishing => {
                    self.phase = Phase::Done;
                    self.finish_up(&mut events)
                }
                Phase::Done => return Ok(None),
            };
            self.queue.extend(events);
            match step {
                Ok(()) => {}
                Err(error) if error == STATUS_ONLY && self.nudges < MAX_NUDGES => self.nudge(),
                Err(error) if error == STATUS_ONLY => self.deferred = Some(STALL.to_owned()),
                Err(error) => self.deferred = Some(error),
            }
        }
    }

    /// agy answered with a status line only: asks again on the same session instead of ending the
    /// turn with nothing (Go `streamPrompt`). The held status line is dropped, never shown.
    fn nudge(&mut self) {
        self.nudges += 1;
        if let Some(stale) = self.prompt.take() {
            stale.abort();
        }
        self.lead.clear();
        self.lead_alive = false;
        self.prompt_result = None;
        self.prompt_error = None;
        let params = json!({"sessionId":self.session_id,"prompt":[{"type":"text","text":NUDGE_PROMPT}]});
        let (client, timeout) = (self.client.clone(), self.timeout);
        self.prompt = Some(tokio::spawn(async move { client.call("session/prompt", params, timeout).await }));
        self.phase = Phase::Running;
    }

    /// One wake-up of the turn: a prompt answer, an agent notification, a tool call or a timeout.
    async fn step(&mut self, events: &mut Vec<TurnEvent>) -> Result<(), String> {
        let timeout = self.timeout;
        let wake = {
            let bridge = self.bridge.as_ref().filter(|_| self.bridge_open);
            let Some(prompt) = self.prompt.as_mut() else {
                self.phase = Phase::Finishing;
                return Ok(());
            };
            tokio::select! {
                response = prompt => Wake::Prompt(response),
                notification = self.client.notification() => Wake::Notification(notification),
                call = async { match bridge { Some(bridge) => bridge.next_call().await, None => std::future::pending().await } } => Wake::Call(call),
                _ = tokio::time::sleep(timeout) => Wake::Timeout,
            }
        };
        match wake {
            Wake::Prompt(response) => {
                self.prompt = None;
                self.phase = Phase::Finishing;
                match response.map_err(|error| format!("acp prompt task: {error}"))? {
                    Ok(result) => self.prompt_result = Some(result),
                    Err(error) => {
                        self.prompt_error = Some(error);
                        return Ok(());
                    }
                }
                while let Ok(notification) = self.client.notify_rx.lock().await.try_recv() {
                    match process_update(notification, events, &mut self.lead, &mut self.lead_alive)? {
                        TurnProgress::Continue => {}
                        TurnProgress::Done => {
                            self.prompt_result = None;
                            break;
                        }
                    }
                }
                if let Some(bridge) = &self.bridge
                    && let Some(call) = bridge.try_next_call().await
                {
                    events.push(TurnEvent {
                        kind: UpdateKind::ToolCall,
                        text: String::new(),
                        tool_call: Some(call),
                    });
                    self.prompt_result = None;
                }
                Ok(())
            }
            Wake::Notification(None) => Err("acp subprocess exited".to_owned()),
            Wake::Notification(Some(notification)) => {
                if let TurnProgress::Done =
                    process_update(notification, events, &mut self.lead, &mut self.lead_alive)?
                {
                    self.prompt_result = None;
                    self.phase = Phase::Finishing;
                }
                Ok(())
            }
            Wake::Call(Some(call)) => {
                events.push(TurnEvent {
                    kind: UpdateKind::ToolCall,
                    text: String::new(),
                    tool_call: Some(call),
                });
                self.phase = Phase::Finishing;
                Ok(())
            }
            Wake::Call(None) => {
                self.bridge_open = false;
                Ok(())
            }
            Wake::Timeout => Err("acp session/prompt: timed out".to_owned()),
        }
    }

    /// The events a finished prompt still owes: its final text, the done marker, its failure.
    fn finish_up(&mut self, events: &mut Vec<TurnEvent>) -> Result<(), String> {
        if let Some(error) = self.prompt_error.take() {
            return Err(classify_acp_error(&error));
        }
        let lead = &mut self.lead;
        if let Some(result) = self.prompt_result.take() {
            let (text, stop) = final_result(&result);
            if !text.is_empty() {
                let full_text = format!("{lead}{text}");
                if !self.lead_alive && is_deferred_status(&full_text) {
                    return Err(STATUS_ONLY.to_owned());
                }
                if !self.lead_alive && is_diagnostic(&full_text) {
                    return Err(classify_acp_error(&format!("agy-acp: {full_text}")));
                }
                if !lead.is_empty() {
                    events.push(TurnEvent { kind: UpdateKind::Text, text: std::mem::take(lead), tool_call: None });
                }
                events.push(TurnEvent { kind: UpdateKind::Text, text, tool_call: None });
            } else if !self.lead_alive {
                if is_diagnostic(lead) { return Err(classify_acp_error(&format!("agy-acp: {lead}"))); }
                if is_deferred_status(lead) { return Err(STATUS_ONLY.to_owned()); }
                if !lead.is_empty() { events.push(TurnEvent { kind: UpdateKind::Text, text: std::mem::take(lead), tool_call: None }); }
            }
            if stop.eq_ignore_ascii_case("refusal") { return Err("ACP agent refused request".to_owned()); }
            events.push(TurnEvent { kind: UpdateKind::Done, text: String::new(), tool_call: None });
            match stop.to_ascii_lowercase().as_str() {
                "" | "end_turn" | "stop" | "cancelled" | "max_tokens" | "length" => {}
                other => return Err(format!("ACP agent stopped with {other}")),
            }
        }
        Ok(())
    }

    /// Ends the turn: the agent's process tree is killed, its tool bridge and credentials torn down.
    /// A pooled worker is cancelled and handed back instead, unless the turn failed.
    pub async fn close(mut self) {
        self.closed = true;
        self.teardown().await;
    }

    fn teardown(&mut self) -> impl Future<Output = ()> + Send + use<> {
        unregister_live(self.live_id);
        let prompt = self.prompt.take();
        let client = self.client.clone();
        let bridge = self.bridge.take();
        let cleanup = self.cleanup.take();
        let lease = self.lease.take();
        let session_id = std::mem::take(&mut self.session_id);
        let dirty = self.dirty;
        async move {
            match lease {
                Some(lease) => {
                    if let Some(bridge) = bridge {
                        bridge.close().await;
                    }
                    lease.finish(&session_id, prompt, dirty).await;
                }
                None => {
                    if let Some(prompt) = prompt {
                        prompt.abort();
                    }
                    client.close().await;
                    if let Some(bridge) = bridge {
                        bridge.close().await;
                    }
                }
            }
            if let Some(cleanup) = cleanup {
                cleanup();
            }
        }
    }
}

impl Drop for Turn {
    /// A turn dropped without `close` (the client hung up mid-stream) still stops the agent.
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        let work = self.teardown();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(work);
        }
    }
}

/// Spawns the agent, opens a session and submits the prompt (Go `RunTurn`'s setup); the answer
/// is read with [`Turn::next`].
#[allow(clippy::too_many_arguments, reason = "ACP turn inputs mirror the protocol request fields")]
pub async fn start_turn(
    binary: &str,
    command_args: &[String],
    env: &mut [(String, String)],
    session_params: Value,
    session_model: Option<(&str, Value)>,
    prompt: Vec<Value>,
    tools: Vec<McpTool>,
    seeded: HashMap<String, String>,
    timeout: Duration,
) -> Result<Turn, String> {
    start_turn_resolving(
        binary,
        command_args,
        env,
        AGY_LAUNCH,
        session_params,
        session_model,
        None,
        prompt,
        tools,
        seeded,
        timeout,
    )
    .await
}

/// Reads the `session/new` answer and settles the model-selection params from it (the CLI's own
/// catalogue); an `Err` fails the turn before the prompt is sent.
pub type ModelResolver<'a> = &'a (dyn Fn(&Value, &mut Value) -> Result<(), String> + Sync);

/// [`start_turn`] with the model-selection params resolved against what `session/new` offers.
#[allow(clippy::too_many_arguments, reason = "ACP turn inputs mirror the protocol request fields")]
pub async fn start_turn_resolving(
    binary: &str,
    command_args: &[String],
    env: &mut [(String, String)],
    launch: Launch<'_>,
    session_params: Value,
    session_model: Option<(&str, Value)>,
    resolve_model: Option<ModelResolver<'_>>,
    prompt: Vec<Value>,
    tools: Vec<McpTool>,
    seeded: HashMap<String, String>,
    timeout: Duration,
) -> Result<Turn, String> {
    let bridge = if tools.is_empty() {
        None
    } else {
        Some(
            McpBridge::start(tools, seeded)
                .await
                .map_err(|error| format!("mcp bridge: {error}"))?,
        )
    };
    let mut session_params = session_params;
    if let Some(bridge) = &bridge {
        for (_, value) in env
            .iter_mut()
            .filter(|(key, _)| key == "OPENCODE_CONFIG_CONTENT")
        {
            *value = value.replace("bridge-url", bridge.config_url());
        }
        if let Some(servers) = session_params
            .get_mut("mcpServers")
            .and_then(Value::as_array_mut)
        {
            servers.push(json!({"name":"router_client_tools","url":bridge.url()}));
        }
    }
    let mut command = build_command(binary, command_args, env, launch);
    let client = match Client::spawn(&mut command).await {
        Ok(client) => client,
        Err(error) => {
            if let Some(bridge) = bridge {
                bridge.close().await;
            }
            return Err(format!("acp start: {error}"));
        }
    };
    let setup = async {
        initialize(&client, timeout).await?;
        open_session(&client, session_params, session_model, resolve_model, timeout).await
    }.await;
    let session_id = match setup {
        Ok(session_id) => session_id,
        Err(error) => {
            client.close().await;
            if let Some(bridge) = bridge {
                bridge.close().await;
            }
            return Err(error);
        }
    };
    Ok(begin_turn(client, bridge, session_id, prompt, timeout, None))
}

/// How an agent process is started: the ambient variables it must not inherit (the lane's
/// isolation variables and credentials; the given environment is set after they are removed) and
/// the directory it runs in.
#[derive(Clone, Copy)]
pub struct Launch<'a> {
    pub strip: &'a [&'a str],
    pub dir: Option<&'a str>,
}

/// Go agy `buildCommand`.
pub const AGY_LAUNCH: Launch<'static> = Launch {
    strip: &[
        "HOME",
        "USERPROFILE",
        "SSH_CONNECTION",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_STATE_HOME",
        "BROWSER",
        "AGY_CLI_DISABLE_AUTO_UPDATE",
        "GEMINI_API_KEY",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "ANTIGRAVITY_APP_DATA_DIR",
    ],
    dir: None,
};

/// Go opencode `buildCommand` (the run directory is the turn home, set by the caller).
pub const OPENCODE_STRIP: &[&str] = &[
    "HOME",
    "USERPROFILE",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "OPENCODE_CONFIG",
    "OPENCODE_CONFIG_CONTENT",
    "OPENCODE_CONFIG_DIR",
    "OPENCODE_CONFIG_PROJECT_DISABLE",
    "OPENCODE_API_KEY",
    "OPENCODE_BIN_PATH",
    "OPENCODE_PRINT_LOGS",
];

/// The command that starts an agent: the ambient environment minus `launch.strip`, plus the given
/// one. A connection proxy in the given environment replaces the ambient proxy variables.
pub(crate) fn build_command(binary: &str, command_args: &[String], env: &[(String, String)], launch: Launch<'_>) -> Command {
    let mut command = Command::new(busbar_core::platform::program(binary));
    command.args(command_args);
    if let Some(dir) = launch.dir {
        command.current_dir(dir);
    }
    for key in launch.strip {
        command.env_remove(key);
    }
    if env.iter().any(|(key, _)| key == "HTTP_PROXY") {
        for key in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
            "NO_PROXY",
            "no_proxy",
        ] {
            command.env_remove(key);
        }
    }
    command.envs(env.iter().cloned());
    command
}

async fn initialize(client: &Client, timeout: Duration) -> Result<(), String> {
    client
        .call("initialize", json!({"protocolVersion":1,"clientInfo":{"name":"busbar","version":"1.0"},"clientCapabilities":{}}), timeout)
        .await
        .map(|_| ())
}

/// `session/new` plus the model switch; returns the session id.
async fn open_session(
    client: &Client,
    session_params: Value,
    mut session_model: Option<(&str, Value)>,
    resolve_model: Option<ModelResolver<'_>>,
    timeout: Duration,
) -> Result<String, String> {
    let session = client.call("session/new", session_params, timeout).await?;
    let session_id = session.get("sessionId").and_then(Value::as_str).ok_or_else(|| "acp session/new returned no sessionId".to_owned())?.to_owned();
    if let (Some(resolve), Some((_, params))) = (resolve_model, session_model.as_mut()) {
        resolve(&session, params)?;
    }
    if let Some((method, mut params)) = session_model {
        if let Some(object) = params.as_object_mut() {
            object.insert("sessionId".to_owned(), json!(session_id));
        }
        if let Err(error) = client.call(method, params, timeout).await
            && !error.contains("acp error -32601") {
                return Err(error);
            }
    }
    Ok(session_id)
}

/// Submits the prompt on an opened session and wraps the running exchange into a [`Turn`].
fn begin_turn(
    client: Client,
    bridge: Option<McpBridge>,
    session_id: String,
    prompt: Vec<Value>,
    timeout: Duration,
    lease: Option<pool::Lease>,
) -> Turn {
    let prompt_params = json!({"sessionId":session_id,"prompt":prompt});
    let prompt_client = client.clone();
    let prompt_task = tokio::spawn(async move {
        prompt_client
            .call("session/prompt", prompt_params, timeout)
            .await
    });
    let live_id = if lease.is_none() { register_live(&client) } else { 0 };
    Turn {
        client,
        live_id,
        bridge_open: bridge.is_some(),
        bridge,
        prompt: Some(prompt_task),
        queue: std::collections::VecDeque::new(),
        deferred: None,
        lead: String::new(),
        lead_alive: false,
        prompt_result: None,
        prompt_error: None,
        phase: Phase::Running,
        timeout,
        cleanup: None,
        _permit: None,
        closed: false,
        lease,
        session_id,
        dirty: false,
        nudges: 0,
    }
}

/// The proxy environment of a child CLI: the connection's own proxy, else the global outbound
/// proxy setting. The CLI dials hosts of its own, so the setting is asked about a public host;
/// a setting that cannot be dialed is an error, never a direct start.
pub async fn proxy_env(proxy_url: Option<&str>) -> busbar_core::Result<Vec<(String, String)>> {
    let global;
    // The setting's own exclusions go with its proxy.
    let mut excluded = String::new();
    let proxy = match proxy_url.filter(|value| !value.is_empty()) {
        Some(own) => Some(own),
        None => {
            global = crate::pool::global_proxy("https://provider.invalid", &crate::pool::process_env)?;
            if let Some(setting) = busbar_core::outbound_proxy::current() {
                excluded = format!(",{}", setting.no_proxy);
            }
            global.as_deref()
        }
    };
    let bypass = |name| std::env::var(name).unwrap_or_default() + &excluded;
    Ok(proxy_env_with_bypass(proxy, &bypass("NO_PROXY"), &bypass("no_proxy")))
}

pub(crate) fn proxy_env_with_bypass(
    proxy_url: Option<&str>,
    no_proxy: &str,
    no_proxy_lower: &str,
) -> Vec<(String, String)> {
    let Some(proxy) = proxy_url.filter(|value| !value.is_empty()) else {
        return Vec::new();
    };
    let merge = |existing: &str| {
        let mut entries: Vec<String> = existing
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .collect();
        for host in ["127.0.0.1", "localhost", "::1"] {
            if !entries.iter().any(|value| value.eq_ignore_ascii_case(host)) {
                entries.push(host.to_owned());
            }
        }
        entries.join(",")
    };
    vec![
        ("HTTP_PROXY".into(), proxy.into()),
        ("http_proxy".into(), proxy.into()),
        ("HTTPS_PROXY".into(), proxy.into()),
        ("https_proxy".into(), proxy.into()),
        ("NO_PROXY".into(), merge(no_proxy)),
        ("no_proxy".into(), merge(no_proxy_lower)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_build_prompt() {
        let request: ChatRequest = serde_json::from_value(json!({"messages":[{"role":"user","content":"hello"},{"role":"assistant","tool_calls":[{"id":"c1","function":{"name":"search","arguments":"{}"}}]},{"role":"tool","tool_call_id":"c1","content":"found"}]})).expect("valid request");
        let prompt = build_prompt(&request, "pre");
        assert!(
            prompt[0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("[User]\nhello")
                    && text.contains("[Tool call search id=c1]")
                    && text.contains("[Tool result id=c1]\nfound"))
        );
    }

    #[test]
    fn test_parse_update() {
        let raw = json!({"method":"session/update","params":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"delta"}}});
        let (kind, text, _) = parse_update(&raw);
        assert_eq!(kind, UpdateKind::Text);
        assert_eq!(text, "delta");
    }

    #[test]
    fn test_parse_final_result() {
        let (text, stop) = final_result(
            &json!({"stopReason":"end_turn","content":[{"type":"text","text":"one"},{"type":"image","text":"skip"},{"type":"text","text":" two"}]}),
        );
        assert_eq!(text, "one two");
        assert_eq!(stop, "end_turn");
    }

    #[test]
    fn test_tools_from_openai() {
        let tools = tools_from_openai(
            &json!([{"type":"function","function":{"name":"lookup","description":"d","parameters":{"type":"object"}}}]),
        );
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].name, "lookup");
        assert_eq!(tools[0].input_schema["type"], "object");
    }

    #[tokio::test]
    async fn test_manager_acquire_releases_slot() {
        let manager = Manager::new();
        let permit = manager.acquire("test").await.expect("first worker");
        assert_eq!(manager.slots.available_permits(), 3);
        drop(permit);
        assert_eq!(manager.slots.available_permits(), 4);
    }

    #[test]
    fn test_proxy_env() {
        let env = proxy_env_with_bypass(
            Some("http://proxy.local:8080"),
            "example.internal",
            "example.internal",
        );
        assert!(env.iter().any(|(key, value)| key == "NO_PROXY"
            && value.contains("example.internal")
            && value.contains("127.0.0.1")
            && value.contains("localhost")));
    }

    #[tokio::test]
    async fn test_mcp_bridge_protects_and_dispatches() {
        let bridge = McpBridge::start(
            vec![McpTool {
                name: "lookup".into(),
                description: String::new(),
                input_schema: json!({"type":"object"}),
            }],
            HashMap::new(),
        )
        .await
        .expect("bridge");
        let url = bridge.url().to_owned();
        use reqwest::StatusCode as HttpStatus;
        let without_token = reqwest::Client::new()
            .post(url.split('?').next().expect("url"))
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .expect("request");
        assert_eq!(without_token.status(), HttpStatus::UNAUTHORIZED);
        let foreign = reqwest::Client::new()
            .post(&url)
            .header("host", "attacker.example")
            .json(&json!({"jsonrpc":"2.0","id":3,"method":"tools/list"}))
            .send()
            .await
            .expect("foreign host request");
        assert_eq!(foreign.status(), HttpStatus::FORBIDDEN);
        let response = reqwest::Client::new().post(&url).json(&json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"lookup","arguments":{"q":"x"}}})).send().await.expect("request");
        assert_eq!(response.status(), HttpStatus::OK);
        let call = tokio::time::timeout(Duration::from_secs(1), bridge.next_call())
            .await
            .expect("call timeout")
            .expect("tool call");
        assert_eq!(call.name, "lookup");
        assert_eq!(call.args["q"], "x");
        let seeded = McpBridge::start(
            vec![McpTool {
                name: "lookup".into(),
                description: String::new(),
                input_schema: json!({"type":"object"}),
            }],
            HashMap::from([("lookup".to_owned(), "seeded".to_owned())]),
        )
        .await
        .expect("seeded bridge");
        let seeded_response = reqwest::Client::new().post(seeded.url()).json(&json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"lookup","arguments":{}}})).send().await.expect("seeded call");
        let body: Value = seeded_response.json().await.expect("seeded response");
        assert_eq!(
            body.pointer("/result/content/0/text")
                .and_then(Value::as_str),
            Some("seeded")
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(20), seeded.next_call())
                .await
                .is_err()
        );
        seeded.close().await;
        assert_eq!(call.name, "lookup");
        assert_eq!(call.args["q"], "x");
        bridge.close().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_run_turn_fake_child() {
        let dir = std::env::temp_dir().join(format!("nr-acp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let executable = dir.join("fake-acp");
        std::fs::write(
            &executable,
            r##"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([^"]*\)".*/\1/p')
  case "$method" in
    initialize) result='"protocolVersion":1' ;;
    session/new) result='"sessionId":"s"' ;;
    session/prompt) result='"stopReason":"end_turn","content":[{"type":"text","text":"hello"}]' ;;
    *) result='' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":{%s}}\n' "$id" "$result"
done
"##,
        )
        .expect("write fake child");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700))
            .expect("chmod fake child");
        let prompt = build_prompt(
            &ChatRequest {
                model: String::new(),
                messages: vec![],
                tools: Value::Null,
            },
            "pre",
        );
        let events = run_turn(
            executable.to_str().expect("utf8 path"),
            &[],
            &mut Vec::new(),
            json!({"mcpServers":[]}),
            None,
            prompt,
            vec![],
            HashMap::new(),
            Duration::from_secs(3),
        )
        .await
        .expect("fake ACP turn");
        assert_eq!(
            events
                .iter()
                .find(|event| event.kind == UpdateKind::Text)
                .map(|event| event.text.as_str()),
            Some("hello")
        );
        let _ = std::fs::remove_dir_all(dir);
    }
}
