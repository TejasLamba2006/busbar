//! Warm agent workers (Go `agy.Pool`). A cold turn pays process spawn, `initialize` and
//! `session/new` before the first prompt byte; a worker kept alive between turns with a prepared
//! session pays only `session/prompt`. Every knob is a cap: a hard worker total and an idle TTL.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tokio::task::JoinHandle;

use super::{
    AGY_LAUNCH, AccountDir, Client, Credentials, McpBridge, McpTool, Turn, begin_turn, build_command, initialize, open_session,
};

const MAX_WORKERS: usize = 4;
const IDLE_TTL: Duration = Duration::from_secs(300);
const HANDSHAKE_TTL: Duration = Duration::from_secs(30);
/// How long a cancelled prompt may take to settle before its worker is given up.
const CANCEL_SETTLE: Duration = Duration::from_secs(2);

/// What identifies a reusable worker: same account dir, binary, arguments and environment.
/// Credentials are compared separately so a rotated token pair replaces the worker.
pub(crate) struct Worker<'a> {
    pub binary: &'a str,
    pub args: &'a [String],
    pub env: &'a [(String, String)],
    pub account_root: &'a str,
    pub credentials: &'a Credentials,
}

impl Worker<'_> {
    fn config(&self) -> String {
        let mut parts = vec![self.account_root.to_owned(), self.binary.to_owned()];
        parts.extend(self.args.iter().cloned());
        parts.extend(self.env.iter().map(|(key, value)| format!("{key}={value}")));
        parts.join("\0")
    }
}

pub(crate) fn cred_key(credentials: &Credentials) -> String {
    format!("{}\0{}", credentials.access_token, credentials.refresh_token)
}

/// The text-only session a worker prepares for its next turn. `key` names the model choice.
struct Spec {
    params: Value,
    model: Option<(String, Value)>,
    key: String,
}

impl Spec {
    fn new(params: &Value, model: Option<&(&str, Value)>) -> Self {
        let model = model.map(|(method, params)| ((*method).to_owned(), params.clone()));
        let key = match &model {
            Some((method, model_params)) => format!("{params}\0{method}\0{model_params}"),
            None => params.to_string(),
        };
        Self { params: params.clone(), model, key }
    }
}

struct Entry {
    config: String,
    /// `None` while the process starts.
    client: Option<Client>,
    dir: Arc<AccountDir>,
    spec: Arc<Spec>,
    /// A session created ahead for the next text-only turn, and the model choice it was made with.
    sid: Option<String>,
    prepared_for: String,
    cred_key: String,
    /// Bumped on every lease; a refill from an older generation is dropped.
    generation: u64,
    last_used: Instant,
    in_use: bool,
}

impl Entry {
    fn alive(&self) -> bool {
        self.client.as_ref().is_some_and(Client::is_alive)
    }

    /// Kills the worker and clears its credential files.
    async fn dispose(self) {
        if let Some(client) = &self.client {
            client.close().await;
        }
        let _ = self.dir.clear();
    }
}

#[derive(Default)]
struct State {
    entries: HashMap<u64, Entry>,
    next_key: u64,
}

pub(crate) struct Pool {
    state: Mutex<State>,
    max: usize,
    ttl: Duration,
}

static DEFAULT: LazyLock<Arc<Pool>> = LazyLock::new(|| Pool::new(0, Duration::ZERO));

/// Go `agy.DefaultPool()`: the process-wide pool.
pub(crate) fn default_pool() -> &'static Arc<Pool> {
    &DEFAULT
}

/// Go `poolEnabled`: `AGY_ACP_POOL` = 0/false/off restores the cold spawn-per-turn path.
pub(crate) fn enabled() -> bool {
    enabled_value(&std::env::var("AGY_ACP_POOL").unwrap_or_default())
}

fn enabled_value(value: &str) -> bool {
    !matches!(value.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off")
}

#[cfg(test)]
#[test]
fn kill_switch_spellings() {
    for (value, on) in [("", true), ("1", true), ("on", true), ("0", false), ("false", false), (" OFF ", false)] {
        assert_eq!(enabled_value(value), on, "AGY_ACP_POOL={value:?}");
    }
}

impl Pool {
    /// Zero options pick the defaults.
    pub(crate) fn new(max: usize, ttl: Duration) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State::default()),
            max: if max == 0 { MAX_WORKERS } else { max },
            ttl: if ttl.is_zero() { IDLE_TTL } else { ttl },
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.state().entries.len()
    }

    /// The credential pairs of the pooled workers.
    #[cfg(test)]
    pub(crate) fn cred_keys(&self) -> Vec<String> {
        self.state().entries.values().map(|entry| entry.cred_key.clone()).collect()
    }

    /// Whether an idle worker holds a prepared session.
    #[cfg(test)]
    pub(crate) fn has_ready_session(&self) -> bool {
        self.state().entries.values().any(|entry| entry.sid.is_some() && !entry.in_use)
    }

    /// Drops dead and idle-expired workers.
    fn sweep(&self, state: &mut State, doomed: &mut Vec<Entry>) {
        let now = Instant::now();
        let stale: Vec<u64> = state
            .entries
            .iter()
            .filter(|(_, entry)| !entry.in_use && (!entry.alive() || now.duration_since(entry.last_used) > self.ttl))
            .map(|(key, _)| *key)
            .collect();
        doomed.extend(stale.into_iter().filter_map(|key| state.entries.remove(&key)));
    }

    /// Makes room for a new account when the pool is full.
    fn evict_oldest_idle(state: &mut State, doomed: &mut Vec<Entry>) {
        let oldest = state.entries.iter().filter(|(_, entry)| !entry.in_use).min_by_key(|(_, entry)| entry.last_used).map(|(key, _)| *key);
        doomed.extend(oldest.and_then(|key| state.entries.remove(&key)));
    }

    /// Kills the workers of one account root (tests: a warm worker would outlive its test).
    #[cfg(test)]
    pub(crate) async fn close_account(&self, account_root: &str) -> usize {
        let prefix = format!("{account_root}\0");
        let doomed: Vec<Entry> = {
            let mut state = self.state();
            let keys: Vec<u64> = state.entries.iter().filter(|(_, entry)| entry.config.starts_with(&prefix)).map(|(key, _)| *key).collect();
            keys.into_iter().filter_map(|key| state.entries.remove(&key)).collect()
        };
        let closed = doomed.len();
        for entry in doomed {
            entry.dispose().await;
        }
        closed
    }

    /// Empties the pool: every worker is killed and its credential files cleared.
    pub(crate) async fn close(&self) {
        let entries: Vec<Entry> = self.state().entries.drain().map(|(_, entry)| entry).collect();
        for entry in entries {
            entry.dispose().await;
        }
    }

    /// A warm worker for `worker`, spawned when none is idle. The lease holds it exclusively.
    async fn acquire(self: &Arc<Self>, worker: &Worker<'_>, spec: &Arc<Spec>, text_only: bool) -> Result<Lease, String> {
        let dir = Arc::new(AccountDir::new(worker.account_root).map_err(|error| format!("create account dir: {error}"))?);
        let config = worker.config();
        let cred_key = cred_key(worker.credentials);
        let mut doomed = Vec::new();
        let outcome = {
            let mut state = self.state();
            self.sweep(&mut state, &mut doomed);
            let candidates: Vec<u64> =
                state.entries.iter().filter(|(_, entry)| entry.config == config && !entry.in_use && entry.alive()).map(|(key, _)| *key).collect();
            let mut leased = None;
            for key in candidates {
                if state.entries[&key].cred_key != cred_key {
                    // The token pair rotated: the running worker cached the old one.
                    doomed.extend(state.entries.remove(&key));
                    continue;
                }
                let Some(entry) = state.entries.get_mut(&key) else { continue };
                entry.in_use = true;
                entry.generation += 1;
                entry.spec = spec.clone();
                let prepared = entry.sid.take();
                let prepared_for = std::mem::take(&mut entry.prepared_for);
                let sid = prepared.filter(|_| text_only && prepared_for == spec.key);
                let client = entry.client.clone().expect("an alive worker has a client");
                leased = Some(Lease::new(self, key, client, sid));
                break;
            }
            if let Some(lease) = leased {
                Outcome::Leased(lease)
            } else {
                if state.entries.len() >= self.max {
                    Self::evict_oldest_idle(&mut state, &mut doomed);
                }
                if state.entries.len() >= self.max {
                    Outcome::Full
                } else {
                    state.next_key += 1;
                    let key = state.next_key;
                    state.entries.insert(
                        key,
                        Entry {
                            config,
                            client: None,
                            dir: dir.clone(),
                            spec: spec.clone(),
                            sid: None,
                            prepared_for: String::new(),
                            cred_key,
                            generation: 0,
                            last_used: Instant::now(),
                            in_use: true,
                        },
                    );
                    Outcome::Reserved(key)
                }
            }
        };
        for entry in doomed {
            entry.dispose().await;
        }
        match outcome {
            Outcome::Leased(lease) => {
                lease.client.drain_notifications().await;
                Ok(lease)
            }
            Outcome::Full => Err("agy-acp: warm pool full".to_owned()),
            Outcome::Reserved(key) => self.spawn(key, worker, &dir).await,
        }
    }

    /// Starts the worker of a reserved slot and runs `initialize` under the handshake cap. The
    /// process belongs to the pool, not the turn; if the caller goes away mid-way the slot is
    /// removed and the process killed.
    async fn spawn(self: &Arc<Self>, key: u64, worker: &Worker<'_>, dir: &AccountDir) -> Result<Lease, String> {
        let mut slot = Slot { pool: self.clone(), key, armed: true };
        let credentials = worker.credentials;
        if !credentials.access_token.is_empty() && !credentials.refresh_token.is_empty()
            && let Err(error) = dir.write_credentials(credentials)
        {
            slot.abandon().await;
            return Err(error);
        }
        let mut command = build_command(worker.binary, worker.args, worker.env, AGY_LAUNCH);
        let client = match Client::spawn(&mut command).await {
            Ok(client) => client,
            Err(error) => {
                slot.abandon().await;
                return Err(format!("acp start: {error}"));
            }
        };
        let attached = match self.state().entries.get_mut(&key) {
            Some(entry) => {
                entry.client = Some(client.clone());
                true
            }
            None => false,
        };
        if !attached {
            client.close().await;
            return Err("agy-acp: warm pool closed".to_owned());
        }
        if let Err(error) = initialize(&client, HANDSHAKE_TTL).await {
            slot.abandon().await;
            return Err(error);
        }
        slot.armed = false;
        Ok(Lease::new(self, key, client, None))
    }

    /// Returns a healthy worker to the pool and refills its prepared session in the background.
    /// A dirty or dead worker is discarded instead.
    async fn release(self: &Arc<Self>, key: u64, dirty: bool) {
        let (removed, refill_gen) = {
            let mut state = self.state();
            match state.entries.get_mut(&key) {
                None => (None, None),
                Some(entry) if !dirty && entry.alive() => {
                    entry.in_use = false;
                    entry.last_used = Instant::now();
                    (None, entry.sid.is_none().then_some(entry.generation))
                }
                Some(_) => (state.entries.remove(&key), None),
            }
        };
        if let Some(entry) = removed {
            entry.dispose().await;
        }
        if let Some(generation) = refill_gen {
            tokio::spawn(refill(self.clone(), key, generation));
        }
    }
}

enum Outcome {
    Leased(Lease),
    Reserved(u64),
    Full,
}

/// A slot that is being filled; if it is never completed (the caller gave up mid-spawn) it goes away.
struct Slot {
    pool: Arc<Pool>,
    key: u64,
    armed: bool,
}

impl Slot {
    async fn abandon(mut self) {
        self.armed = false;
        let removed = self.pool.state().entries.remove(&self.key);
        if let Some(entry) = removed {
            entry.dispose().await;
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let removed = self.pool.state().entries.remove(&self.key);
        if let (Some(entry), Ok(handle)) = (removed, tokio::runtime::Handle::try_current()) {
            handle.spawn(entry.dispose());
        }
    }
}

/// Pre-creates the next text-only session so the following turn skips `session/new` entirely.
/// `generation` guards against a stale refill landing on a slot that has since been re-leased. A failure
/// leaves no prepared session; the next turn then creates its own inline.
async fn refill(pool: Arc<Pool>, key: u64, generation: u64) {
    let (client, spec) = {
        let state = pool.state();
        let Some(entry) = state.entries.get(&key) else { return };
        if entry.in_use || entry.generation != generation || !entry.alive() || entry.sid.is_some() {
            return;
        }
        let Some(client) = entry.client.clone() else { return };
        (client, entry.spec.clone())
    };
    let model = spec.model.as_ref().map(|(method, params)| (method.as_str(), params.clone()));
    let Ok(sid) = open_session(&client, spec.params.clone(), model, None, HANDSHAKE_TTL).await else {
        return;
    };
    let mut state = pool.state();
    if let Some(entry) = state.entries.get_mut(&key)
        && !entry.in_use
        && entry.generation == generation
        && entry.alive()
        && entry.sid.is_none()
    {
        entry.sid = Some(sid);
        entry.prepared_for = spec.key.clone();
    }
}

/// A checked-out worker. Dropping it without [`Lease::release`] discards the worker.
pub(crate) struct Lease {
    pool: Arc<Pool>,
    key: u64,
    client: Client,
    /// The prepared session, `None` when the turn must create its own.
    sid: Option<String>,
    done: bool,
}

impl Lease {
    fn new(pool: &Arc<Pool>, key: u64, client: Client, sid: Option<String>) -> Self {
        Self { pool: pool.clone(), key, client, sid, done: false }
    }

    /// Hands the worker back; `dirty` (an error ended the turn) discards it.
    pub(crate) async fn release(mut self, dirty: bool) {
        self.done = true;
        self.pool.release(self.key, dirty).await;
    }

    /// Ends a turn on this worker. A prompt still running is cancelled with `session/cancel` and
    /// given a moment to settle; a worker that does not settle is discarded. The caller going away
    /// is not the worker's fault: a cancelled turn keeps its worker.
    pub(crate) async fn finish(self, session_id: &str, prompt: Option<JoinHandle<Result<Value, String>>>, mut dirty: bool) {
        if let Some(mut prompt) = prompt {
            let sent = self.client.send_notification("session/cancel", json!({"sessionId": session_id})).await.is_ok();
            if !sent || tokio::time::timeout(CANCEL_SETTLE, &mut prompt).await.is_err() {
                prompt.abort();
                dirty = true;
            }
        }
        self.client.drain_notifications().await;
        self.release(dirty).await;
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let (pool, key) = (self.pool.clone(), self.key);
            handle.spawn(async move { pool.release(key, true).await });
        }
    }
}

/// A turn on a warm worker (Go `runPooledTurn`): the prepared session is reused when the turn is
/// text-only and made with the same model choice; otherwise a session is created, with the tool
/// bridge for a tool turn. The worker returns to the pool when the turn closes.
#[allow(clippy::too_many_arguments, reason = "ACP turn inputs mirror the protocol request fields")]
pub(crate) async fn start_turn_pooled(
    pool: &Arc<Pool>,
    worker: &Worker<'_>,
    session_params: Value,
    session_model: Option<(&str, Value)>,
    prompt: Vec<Value>,
    tools: Vec<McpTool>,
    seeded: HashMap<String, String>,
    timeout: Duration,
) -> Result<Turn, String> {
    let spec = Arc::new(Spec::new(&session_params, session_model.as_ref()));
    let text_only = tools.is_empty();
    let mut lease = pool.acquire(worker, &spec, text_only).await?;
    let mut bridge = None;
    let session_id = match lease.sid.take() {
        Some(sid) => sid,
        None => {
            let mut params = session_params;
            if !text_only {
                match McpBridge::start(tools, seeded).await {
                    Ok(started) => {
                        if let Some(servers) = params.get_mut("mcpServers").and_then(Value::as_array_mut) {
                            servers.push(json!({"name":"router_client_tools","url":started.url()}));
                        }
                        bridge = Some(started);
                    }
                    Err(error) => {
                        lease.release(true).await;
                        return Err(format!("mcp bridge: {error}"));
                    }
                }
            }
            match open_session(&lease.client, params, session_model, None, timeout).await {
                Ok(sid) => sid,
                Err(error) => {
                    if let Some(bridge) = bridge {
                        bridge.close().await;
                    }
                    lease.release(true).await;
                    return Err(error);
                }
            }
        }
    };
    let client = lease.client.clone();
    Ok(begin_turn(client, bridge, session_id, prompt, timeout, Some(lease)))
}
