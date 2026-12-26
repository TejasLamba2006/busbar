//! Local node health sweep, payload builders and scheduler-starvation monitor.

use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::IpAddr,
    sync::{Mutex, RwLock},
    time::{Duration, SystemTime},
};
use tokio::sync::watch;
use url::Url;

/// Local provider node health row.
#[derive(Debug, Clone, Serialize)]
pub struct NodeStatus {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
    pub healthy: bool,
    #[serde(rename = "consecutiveFailures")]
    pub consecutive_failures: u32,
    #[serde(rename = "responseTimeMs", skip_serializing_if = "Option::is_none")]
    pub response_time_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}
/// Ordered node-health cache with optimistic default for unknown IDs.
#[derive(Default)]
pub struct NodeHealth {
    rows: RwLock<BTreeMap<String, NodeStatus>>,
}
impl NodeHealth {
    /// Stores latest node status.
    pub fn update(&self, status: NodeStatus) {
        self.rows
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(status.id.clone(), status);
    }
    /// Returns ID-sorted status snapshot.
    pub fn snapshot(&self) -> Vec<NodeStatus> {
        let mut rows: Vec<NodeStatus> = self
            .rows
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        rows
    }
    /// Removes nodes absent from current local-node set.
    pub fn retain_ids(&self, ids: &[String]) {
        let ids: HashSet<_> = ids.iter().map(String::as_str).collect();
        self.rows
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|id, _| ids.contains(id.as_str()));
    }
}
/// Failure-count indexed probe interval.
pub fn next_probe_delay(failures: i32) -> Duration {
    Duration::from_secs(
        [30, 60, 120, 300]
            .get(failures.max(0) as usize)
            .copied()
            .unwrap_or(300),
    )
}
/// Identifies loopback, localhost and private local-node URLs.
pub fn is_local_node_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    let Ok(ip) = host.parse::<IpAddr>() else {
        return false;
    };
    match ip {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
    }
}
/// Provider node subset needed by local health sweep.
#[derive(Debug, Clone)]
pub struct LocalNode {
    pub id: String,
    pub node_type: String,
    pub prefix: String,
    pub base_url: String,
}
/// Asynchronous data source for health sweep.
#[async_trait::async_trait]
pub trait HealthSources: Send + Sync {
    /// Reads nodes.
    async fn nodes(&self) -> Result<Vec<LocalNode>, String>;
    /// Providers used by active connections.
    async fn active_providers(&self) -> Result<HashSet<String>, String>;
    /// Providers with visible models.
    async fn model_providers(&self) -> Result<HashSet<String>, String>;
}
/// Async local-node models probe.
#[async_trait::async_trait]
pub trait NodeProbe: Send + Sync {
    /// GETs models endpoint and returns status.
    async fn get_models(&self, url: &str, timeout: Duration) -> Result<u16, String>;
}
/// Reqwest probe implementation.
pub struct HttpNodeProbe {
    pub client: reqwest::Client,
}
#[async_trait::async_trait]
impl NodeProbe for HttpNodeProbe {
    async fn get_models(&self, base: &str, timeout: Duration) -> Result<u16, String> {
        let url = format!("{}/models", base.trim_end_matches('/'));
        let response = tokio::time::timeout(timeout, self.client.get(url).send())
            .await
            .map_err(|_| "probe timed out".to_owned())?
            .map_err(|e| e.to_string())?;
        Ok(response.status().as_u16())
    }
}
/// Filters to local nodes addressable by a unique prefix/type or exact ID.
pub fn routable_local_nodes(
    nodes: &[LocalNode],
    active: &HashSet<String>,
    models: &HashSet<String>,
) -> Vec<LocalNode> {
    let local: Vec<_> = nodes
        .iter()
        .filter(|n| !n.id.is_empty() && !n.base_url.is_empty() && is_local_node_url(&n.base_url))
        .cloned()
        .collect();
    let (mut types, mut prefixes) = (
        HashMap::<String, usize>::new(),
        HashMap::<String, usize>::new(),
    );
    for n in &local {
        if !n.node_type.is_empty() {
            *types.entry(n.node_type.clone()).or_default() += 1
        }
        if !n.prefix.is_empty() {
            *prefixes.entry(n.prefix.clone()).or_default() += 1
        }
    }
    local
        .into_iter()
        .filter(|n| {
            active.contains(&n.id)
                || models.contains(&n.id)
                || (!n.prefix.is_empty()
                    && prefixes.get(&n.prefix) == Some(&1)
                    && models.contains(&n.prefix))
                || (!n.node_type.is_empty()
                    && types.get(&n.node_type) == Some(&1)
                    && (active.contains(&n.node_type) || models.contains(&n.node_type)))
        })
        .collect()
}
/// Probes one node; HTTP 401 counts as healthy.
pub async fn check_node(
    probe: &dyn NodeProbe,
    node: &LocalNode,
    previous: &NodeStatus,
) -> NodeStatus {
    let start = tokio::time::Instant::now();
    let result = probe
        .get_models(&node.base_url, Duration::from_secs(5))
        .await;
    let common = |healthy, failures, response_time_ms, last_error| NodeStatus {
        id: node.id.clone(),
        prefix: (!node.prefix.is_empty()).then(|| node.prefix.clone()),
        healthy,
        consecutive_failures: failures,
        response_time_ms,
        last_error,
    };
    match result {
        Ok(status) if status < 400 || status == 401 => {
            common(true, 0, Some(start.elapsed().as_millis() as u64), None)
        }
        Ok(status) => common(
            false,
            previous.consecutive_failures.saturating_add(1),
            Some(start.elapsed().as_millis() as u64),
            Some(format!("HTTP {status}")),
        ),
        Err(error) => common(
            false,
            previous.consecutive_failures.saturating_add(1),
            None,
            Some(error),
        ),
    }
}
/// Runs one local probe pass, updating health rows and pruning stale nodes.
pub async fn sweep(
    sources: &dyn HealthSources,
    probe: &dyn NodeProbe,
    cache: &NodeHealth,
) -> Result<(), String> {
    let nodes = sources.nodes().await?;
    let active = sources.active_providers().await?;
    let models = sources.model_providers().await?;
    let local = routable_local_nodes(&nodes, &active, &models);
    cache.retain_ids(&local.iter().map(|n| n.id.clone()).collect::<Vec<_>>());
    futures::future::join_all(local.iter().map(|node| async move {
        let previous = cache
            .snapshot()
            .into_iter()
            .find(|s| s.id == node.id)
            .unwrap_or(NodeStatus {
                id: node.id.clone(),
                prefix: None,
                healthy: true,
                consecutive_failures: 0,
                response_time_ms: None,
                last_error: None,
            });
        cache.update(check_node(probe, node, &previous).await)
    }))
    .await;
    Ok(())
}
/// Starts after initial delay and then uses max node failure count for cadence.
pub async fn run_sweep(
    mut shutdown: watch::Receiver<bool>,
    sources: &dyn HealthSources,
    probe: &dyn NodeProbe,
    cache: &NodeHealth,
) {
    if wait_or_shutdown(&mut shutdown, Duration::from_secs(15)).await {
        return;
    }
    loop {
        let _ = sweep(sources, probe, cache).await;
        let failures = cache
            .snapshot()
            .iter()
            .map(|s| s.consecutive_failures as i32)
            .max()
            .unwrap_or(0);
        if wait_or_shutdown(&mut shutdown, next_probe_delay(failures)).await {
            return;
        }
    }
}
/// Cumulative scheduler stall counters.
#[derive(Debug, Default, Clone, Copy, Serialize, PartialEq, Eq)]
pub struct StallStats {
    pub count: u64,
    #[serde(rename = "maxMs")]
    pub max_ms: u64,
}
#[derive(Default)]
struct StallInner {
    stats: StallStats,
    peak_ms: u64,
    last_warn: Option<SystemTime>,
}
/// Stall sampler and lag health state.
#[derive(Default)]
pub struct StallRecorder {
    inner: Mutex<StallInner>,
}
impl StallRecorder {
    /// Records positive drift and reports if threshold crossed.
    pub fn record_tick(&self, drift: Duration, threshold: Duration) -> bool {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let ms = drift.as_millis().min(u128::from(u64::MAX)) as u64;
        s.peak_ms = s.peak_ms.max(ms);
        if drift < threshold {
            return false;
        }
        s.stats.count = s.stats.count.saturating_add(1);
        s.stats.max_ms = s.stats.max_ms.max(ms);
        true
    }
    /// Reads cumulative stalls.
    pub fn snapshot(&self) -> StallStats {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).stats
    }
    /// Consumes worst drift since prior health sample.
    pub fn sample_slow_lag(&self) -> u64 {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut s.peak_ms)
    }
    /// Returns whether warning is due; warns at most once per ten seconds.
    pub fn observe_slow_lag(&self, now: SystemTime) -> bool {
        let mut s = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if s.peak_ms < 200
            || s.last_warn.is_some_and(|at| {
                now.duration_since(at).unwrap_or_default() < Duration::from_secs(10)
            })
        {
            return false;
        }
        s.last_warn = Some(now);
        true
    }
}
/// Runs one-second drift sampler until shutdown; zero threshold disables it.
pub async fn run_stall_recorder(
    mut shutdown: watch::Receiver<bool>,
    recorder: &StallRecorder,
    threshold: Duration,
) {
    if threshold.is_zero() {
        return;
    }
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    let mut previous = tokio::time::Instant::now();
    loop {
        tokio::select! {_=ticker.tick()=>{let now=tokio::time::Instant::now();let drift=now.saturating_duration_since(previous).saturating_sub(Duration::from_secs(1));previous=now;recorder.record_tick(drift,threshold);},changed=shutdown.changed()=>if changed.is_err()||*shutdown.borrow(){return}}
    }
}
async fn wait_or_shutdown(shutdown: &mut watch::Receiver<bool>, duration: Duration) -> bool {
    tokio::select! {_=tokio::time::sleep(duration)=>false,changed=shutdown.changed()=>changed.is_err()||*shutdown.borrow()}
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Sources {
        nodes: Vec<LocalNode>,
        active: HashSet<String>,
    }
    #[async_trait::async_trait]
    impl HealthSources for Sources {
        async fn nodes(&self) -> Result<Vec<LocalNode>, String> {
            Ok(self.nodes.clone())
        }
        async fn active_providers(&self) -> Result<HashSet<String>, String> {
            Ok(self.active.clone())
        }
        async fn model_providers(&self) -> Result<HashSet<String>, String> {
            Ok(HashSet::new())
        }
    }
    struct Probe;
    #[async_trait::async_trait]
    impl NodeProbe for Probe {
        async fn get_models(&self, url: &str, _: Duration) -> Result<u16, String> {
            if url.contains("127.0.0.2") {
                Err("offline".into())
            } else {
                Ok(200)
            }
        }
    }
    #[test]
    fn selection_and_delay_match_health_schedule() {
        assert_eq!(next_probe_delay(-1), Duration::from_secs(30));
        assert_eq!(next_probe_delay(2), Duration::from_secs(120));
        assert_eq!(next_probe_delay(99), Duration::from_secs(300));
        assert!(is_local_node_url("http://192.168.1.2/v1"));
        assert!(!is_local_node_url("https://example.test"));
        let nodes = vec![
            LocalNode {
                id: "up".into(),
                node_type: String::new(),
                prefix: String::new(),
                base_url: "http://127.0.0.1".into(),
            },
            LocalNode {
                id: "unused".into(),
                node_type: String::new(),
                prefix: String::new(),
                base_url: "http://localhost".into(),
            },
        ];
        let got = routable_local_nodes(&nodes, &HashSet::from(["up".into()]), &HashSet::new());
        assert_eq!(got.len(), 1);
    }
    #[tokio::test]
    async fn sweep_updates_and_prunes_routable_nodes() {
        let cache = NodeHealth::default();
        let source = Sources {
            nodes: vec![
                LocalNode {
                    id: "up".into(),
                    node_type: String::new(),
                    prefix: "u".into(),
                    base_url: "http://127.0.0.1".into(),
                },
                LocalNode {
                    id: "dead".into(),
                    node_type: String::new(),
                    prefix: "d".into(),
                    base_url: "http://127.0.0.2".into(),
                },
                LocalNode {
                    id: "unused".into(),
                    node_type: String::new(),
                    prefix: String::new(),
                    base_url: "http://localhost".into(),
                },
            ],
            active: HashSet::from(["up".into(), "dead".into()]),
        };
        sweep(&source, &Probe, &cache).await.unwrap();
        assert_eq!(cache.snapshot().len(), 2);
        assert!(
            cache
                .snapshot()
                .iter()
                .any(|s| s.id == "dead" && !s.healthy)
        );
    }
    #[test]
    fn stall_stats_peak_reset_and_warning_rate_limit() {
        let recorder = StallRecorder::default();
        assert!(!recorder.record_tick(Duration::from_millis(120), Duration::from_secs(5)));
        assert_eq!(recorder.sample_slow_lag(), 120);
        assert_eq!(recorder.sample_slow_lag(), 0);
        assert!(recorder.record_tick(Duration::from_secs(6), Duration::from_secs(5)));
        assert_eq!(
            recorder.snapshot(),
            StallStats {
                count: 1,
                max_ms: 6000
            }
        );
        let now = SystemTime::now();
        assert!(recorder.observe_slow_lag(now));
        assert!(!recorder.observe_slow_lag(now + Duration::from_secs(5)));
        assert!(recorder.observe_slow_lag(now + Duration::from_secs(11)));
    }
}
