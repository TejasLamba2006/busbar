use std::{
    collections::HashSet,
    sync::{Arc, LazyLock},
};

use busbar_resilience::healthz::{HealthSources, HttpNodeProbe, LocalNode, NodeHealth, run_sweep};
use busbar_resilience::modelhealth::{
    Candidate, Candidates, HealthStore, Probe, Scheduler, Verdict,
};
use serde_json::Value;
use tokio::sync::watch;

use crate::ApiState;

static NODE_HEALTH: LazyLock<Arc<NodeHealth>> = LazyLock::new(|| Arc::new(NodeHealth::default()));

pub(super) fn node_health() -> Arc<NodeHealth> {
    NODE_HEALTH.clone()
}

pub(super) async fn spawn(state: ApiState) {
    let (stop, receiver) = watch::channel(false);
    let mut api_stop = state.shutdown.subscribe();
    let stop_on_shutdown = stop.clone();
    tokio::spawn(async move {
        let _ = api_stop.recv().await;
        let _ = stop_on_shutdown.send(true);
    });
    let sources = Arc::new(ApiHealthSources {
        state: state.clone(),
    });
    let probe = Arc::new(HttpNodeProbe {
        client: state.http.clone(),
    });
    let nodes = node_health();
    let node_receiver = receiver.clone();
    tokio::spawn(async move {
        run_sweep(
            node_receiver,
            sources.as_ref(),
            probe.as_ref(),
            nodes.as_ref(),
        )
        .await;
    });

    let store: Arc<dyn HealthStore> = Arc::new(RepoHealthStore {
        state: state.clone(),
    });
    let model_probe: Arc<dyn Probe> = Arc::new(ChatModelProbe {
        state: state.clone(),
    });
    let candidates: Arc<dyn Candidates> = Arc::new(RepoCandidates {
        state: state.clone(),
    });
    // Read on every pass so a dashboard change applies without a restart; off unless enabled.
    let config_state = state.clone();
    let scheduler = Scheduler::new(
        store,
        model_probe,
        candidates,
        Arc::new(move || {
            config_state
                .repo
                .get_settings_raw()
                .ok()
                .and_then(|settings| settings.get("modelHealth").map(busbar_resilience::modelhealth::parse_config))
                .unwrap_or_default()
        }),
    );
    tokio::spawn(async move {
        scheduler.run(receiver).await;
    });
}

struct ApiHealthSources {
    state: ApiState,
}
#[async_trait::async_trait]
impl HealthSources for ApiHealthSources {
    async fn nodes(&self) -> Result<Vec<LocalNode>, String> {
        let rows = self
            .state
            .repo
            .get_provider_nodes()
            .map_err(|error| error.to_string())?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let data =
                    serde_json::from_value::<busbar_db::repo::ProviderNodeData>(row.data).ok()?;
                Some(LocalNode {
                    id: row.id,
                    node_type: row.r#type.unwrap_or_default(),
                    prefix: data.prefix,
                    base_url: data.base_url,
                })
            })
            .collect())
    }
    async fn active_providers(&self) -> Result<HashSet<String>, String> {
        let connections = self
            .state
            .repo
            .get_provider_connections("", true)
            .map_err(|error| error.to_string())?;
        Ok(connections
            .into_iter()
            .filter_map(|connection| {
                (!connection.provider.is_empty()).then_some(connection.provider)
            })
            .collect())
    }
    async fn model_providers(&self) -> Result<HashSet<String>, String> {
        let custom_models = self
            .state
            .repo
            .get_custom_models()
            .map_err(|error| error.to_string())?;
        let mut providers: HashSet<String> = custom_models
            .into_iter()
            .filter_map(|model| (!model.provider_alias.is_empty()).then_some(model.provider_alias))
            .collect();
        if let Ok(connections) = self.state.repo.get_provider_connections("", true) {
            providers.extend(
                connections
                    .into_iter()
                    .map(|connection| connection.provider),
            );
        }
        Ok(providers)
    }
}

struct RepoHealthStore {
    state: ApiState,
}
/// Counters and the audit log live in kv scopes `modelHealth.*`, the disabled list in
/// `disabledModels`: the same rows the dashboard routes read and write.
impl HealthStore for RepoHealthStore {
    fn get(&self, scope: &str, key: &str) -> Result<Option<Value>, String> {
        let raw = self
            .state
            .repo
            .get_kv(scope, key)
            .map_err(|error| error.to_string())?;
        if raw.is_empty() {
            return Ok(None);
        }
        Ok(serde_json::from_str(&raw).ok())
    }
    fn set(&self, scope: &str, key: &str, value: Value) -> Result<(), String> {
        self.state
            .repo
            .set_kv(scope, key, &value.to_string())
            .map_err(|error| error.to_string())
    }
    fn disabled_models(&self, provider: &str) -> Result<Vec<String>, String> {
        let raw = self
            .state
            .repo
            .get_kv("disabledModels", provider)
            .map_err(|error| error.to_string())?;
        if raw.is_empty() {
            return Ok(Vec::new());
        }
        serde_json::from_str(&raw).map_err(|error| error.to_string())
    }
    fn save_disabled_models(&self, provider: &str, models: Vec<String>) -> Result<(), String> {
        self.state
            .repo
            .set_kv("disabledModels", provider, &serde_json::json!(models).to_string())
            .map_err(|error| error.to_string())
    }
}

/// Go `candidateListerFromRepo`: operator-declared LLM models, addressed by provider alias.
struct RepoCandidates {
    state: ApiState,
}
impl Candidates for RepoCandidates {
    fn candidates(&self) -> Vec<Candidate> {
        self.state
            .repo
            .get_custom_models()
            .unwrap_or_default()
            .into_iter()
            .filter(|model| {
                !model.id.is_empty()
                    && !model.provider_alias.is_empty()
                    && matches!(model.model_type.trim(), "" | "llm" | "chat" | "completion")
            })
            .map(|model| Candidate {
                provider: model.provider_alias,
                model: model.id,
            })
            .collect()
    }
}

/// Probes through the chat path the dashboard Test button uses.
struct ChatModelProbe {
    state: ApiState,
}
#[async_trait::async_trait]
impl Probe for ChatModelProbe {
    async fn probe(&self, provider: &str, model: &str) -> Verdict {
        crate::media::probe_for_health(&self.state, &format!("{provider}/{model}")).await
    }
}
