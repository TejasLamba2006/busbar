use busbar_resilience::healthz::{self, HealthSources, LocalNode, NodeHealth, NodeProbe, NodeStatus};
use std::{collections::HashSet, time::Duration};

// go: internal/healthz/healthz_test.go::TestCheckNodeVerdicts
#[tokio::test]
async fn go_check_node_verdicts() {
    struct Probe;
    #[async_trait::async_trait]
    impl NodeProbe for Probe {
        async fn get_models(&self, url: &str, _: Duration) -> Result<u16, String> {
            match url {
                "http://ok" => Ok(200),
                "http://auth" => Ok(401),
                "http://bad" => Ok(500),
                _ => Err("offline".into()),
            }
        }
    }
    for (url, previous, healthy, failures, error) in [
        ("http://ok", 0, true, 0, None),
        ("http://auth", 0, true, 0, None),
        ("http://bad", 0, false, 1, Some("HTTP 500")),
        ("http://bad", 2, false, 3, Some("HTTP 500")),
        ("http://offline", 0, false, 1, Some("offline")),
    ] {
        let node = LocalNode {
            id: "n".into(),
            node_type: String::new(),
            prefix: String::new(),
            base_url: url.into(),
        };
        let old = NodeStatus {
            id: "n".into(),
            prefix: None,
            healthy: true,
            consecutive_failures: previous,
            response_time_ms: None,
            last_error: None,
        };
        let result = healthz::check_node(&Probe, &node, &old).await;
        assert_eq!(result.healthy, healthy);
        assert_eq!(result.consecutive_failures, failures);
        if let Some(error) = error {
            assert_eq!(result.last_error.as_deref(), Some(error));
        }
    }
}

// go: internal/healthz/healthz_test.go::TestSweepProbesRoutableNodesOnly
#[tokio::test]
async fn go_sweep_probes_routable_nodes_only() {
    struct Sources(Vec<LocalNode>);
    #[async_trait::async_trait]
    impl HealthSources for Sources {
        async fn nodes(&self) -> Result<Vec<LocalNode>, String> {
            Ok(self.0.clone())
        }
        async fn active_providers(&self) -> Result<HashSet<String>, String> {
            Ok(HashSet::from(["up".into(), "dead".into()]))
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
    let source = Sources(vec![
        LocalNode {
            id: "up".into(),
            node_type: String::new(),
            prefix: "up".into(),
            base_url: "http://127.0.0.1:8080".into(),
        },
        LocalNode {
            id: "dead".into(),
            node_type: String::new(),
            prefix: "dead".into(),
            base_url: "http://127.0.0.2:8080".into(),
        },
        LocalNode {
            id: "unused".into(),
            node_type: String::new(),
            prefix: "unused".into(),
            base_url: "http://127.0.0.1:8081".into(),
        },
    ]);
    let health = NodeHealth::default();
    health.update(NodeStatus {
        id: "stale".into(),
        prefix: None,
        healthy: true,
        consecutive_failures: 0,
        response_time_ms: None,
        last_error: None,
    });
    healthz::sweep(&source, &Probe, &health).await.unwrap();
    let rows = health.snapshot();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row.id == "up" && row.healthy));
    assert!(
        rows.iter()
            .any(|row| row.id == "dead" && !row.healthy && row.last_error.is_some())
    );
}

// go: internal/healthz/healthz_test.go::TestHealthBodyCarriesStallCounters
#[test]
fn go_health_body_carries_stall_counters() {
    let recorder = healthz::StallRecorder::default();
    recorder.record_tick(Duration::from_secs(6), Duration::from_secs(5));
    // The `/health` handler embeds this snapshot as its `stall` member.
    let encoded = serde_json::to_value(recorder.snapshot()).unwrap();
    assert_eq!(encoded["count"], 1);
    assert_eq!(encoded["maxMs"], 6000);
}

// go: internal/healthz/healthz_test.go::TestDisableNodeSweep
#[tokio::test]
async fn go_disable_node_sweep() {
    let recorder = healthz::StallRecorder::default();
    let (shutdown, rx) = tokio::sync::watch::channel(true);
    healthz::run_stall_recorder(rx, &recorder, Duration::ZERO).await;
    drop(shutdown);
    assert_eq!(recorder.snapshot().count, 0);
}
