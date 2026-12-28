//! Boot of the tamper-evident audit trail (Go `app/audit_boot.go`).

use std::{sync::Arc, time::Duration};

use busbar_db::repo::{AUDIT_TENANT, AuditStore, Repo};
use busbar_policy::audit::{Config, OtlpExporter, Recorder, Sweeper, derive_key, resolve_otlp_config};
use rand::RngCore;

/// Running audit trail; [`AuditTrail::stop`] drains it after the listener closed.
pub struct AuditTrail {
    recorder: Arc<Recorder>,
    sweeper: Option<Sweeper>,
    repo: Arc<Repo>,
}

impl AuditTrail {
    pub fn stop(self) {
        if let Some(sweeper) = &self.sweeper {
            sweeper.stop(Duration::from_secs(3));
        }
        self.recorder.stop(Duration::from_secs(5));
        let _ = self.repo.set_audit_writer(None);
    }
}

/// The chain key must survive restarts, or every stored row would read as modified. Source order:
/// `ROUTER_MASTER_KEY` when valid, else a random 32-byte key persisted in settings on first boot.
fn resolve_chain_key(repo: &Repo) -> Result<(Vec<u8>, &'static str), String> {
    let env = std::env::var(busbar_auth::vault::MASTER_KEY_ENV).unwrap_or_default();
    if let Ok(master) = busbar_auth::vault::decode_master_key(&env) {
        return Ok((derive_key(&master), "master_key"));
    }
    if let Some(stored) = repo.audit_chain_key().map_err(|e| e.to_string())? {
        return Ok((derive_key(&stored), "settings"));
    }
    let mut fresh = [0u8; busbar_auth::vault::KEY_SIZE];
    rand::rng().fill_bytes(&mut fresh);
    // Not persisted would mean a chain that fails to verify after restart: fail closed instead.
    repo.set_audit_chain_key(&fresh).map_err(|e| e.to_string())?;
    Ok((derive_key(&fresh), "settings"))
}

/// Starts the recorder and retention sweeper; failure only disables auditing, never the gateway.
pub fn start(repo: &Arc<Repo>) -> Option<AuditTrail> {
    let (key, source) = match resolve_chain_key(repo) {
        Ok(resolved) => resolved,
        Err(error) => {
            tracing::error!(%error, "audit chain key unavailable; audit trail disabled");
            return None;
        }
    };
    let store = Arc::new(AuditStore(repo.clone()));
    let instance_id = busbar_policy::audit::new_instance_id();
    let exporter = match resolve_otlp_config(env!("CARGO_PKG_VERSION"), &instance_id, &|key| {
        std::env::var(key).unwrap_or_default()
    }) {
        Ok(Some(config)) => Some(Arc::new(OtlpExporter::new(config)) as Arc<dyn busbar_policy::audit::Exporter>),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(%error, "audit OTLP export disabled");
            None
        }
    };
    let recorder = Arc::new(Recorder::new(
        store.clone(),
        exporter,
        Config {
            key,
            default_tenant_id: AUDIT_TENANT.into(),
            instance_id,
            ..Default::default()
        },
    ));
    if let Err(error) = repo.set_audit_writer(Some(recorder.clone())) {
        tracing::warn!(%error, "audit recorder flag not set");
    }
    let days = repo.get_audit_retention_days().unwrap_or(0);
    let sweeper = u64::try_from(days)
        .ok()
        .filter(|days| *days > 0)
        .and_then(|days| Sweeper::new(store, Duration::from_secs(days * 86_400)));
    if let Some(sweeper) = &sweeper {
        sweeper.start();
    }
    tracing::info!(key_source = source, chain_id = recorder.chain_id(), retention_days = days, "audit trail started");
    Some(AuditTrail {
        recorder,
        sweeper,
        repo: repo.clone(),
    })
}
