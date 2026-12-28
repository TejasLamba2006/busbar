//! Tunnel supervisor for the life of the process (Go `internal/app/tunnel_watchdog.go`).
//!
//! It restores a tunnel that was enabled before the process started and, while enabled,
//! recovers it after a network change, a laptop waking from sleep, or cloudflared exiting on
//! its own. Without it the tunnel is only ever started by the dashboard's enable button: a
//! gateway restarted with an enabled tunnel stays down until someone opens the page.
//!
//! The watchdog stops with the other background jobs. Like Go it leaves the detached
//! cloudflared running: that child surviving the gateway is how a restart finds it again
//! through the PID file.

use std::sync::Arc;

use busbar_api::system::tunnel::{
    CloudflareOptions, Credentials, Gate, Options, Watchdog, service_for,
};
use busbar_db::repo::Repo;

/// A gate that reads one boolean from the settings row every time it is asked, so a dashboard
/// toggle takes effect on the next tick without a gateway restart. A failed read reports false:
/// a supervisor that acts on a settings read it could not make would restart tunnels against an
/// unknown configuration.
pub(crate) fn setting_flag(repo: Arc<Repo>, key: &'static str) -> Gate {
    Arc::new(move || {
        repo.get_settings_raw()
            .ok()
            .and_then(|settings| settings.get(key).and_then(serde_json::Value::as_bool))
            .unwrap_or(false)
    })
}

/// What a named or auto tunnel needs to be run again, from the settings the enable saved. The
/// watchdog never keeps a token of its own, so without this a restart can only bring back a
/// quick tunnel, whatever the operator had configured.
fn saved_credentials(repo: Arc<Repo>) -> Credentials {
    Arc::new(move || {
        let settings = repo.get_settings_raw().unwrap_or_default();
        let text = |key: &str| {
            settings
                .get(key)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        Options {
            token: text("tunnelToken"),
            custom_domain: text("tunnelCustomDomain"),
            cloudflare: CloudflareOptions {
                api_token: text("tunnelCfApiToken"),
                account_id: text("tunnelCfAccountId"),
                zone: text("tunnelCfZone"),
                hostname: text("tunnelCustomDomain"),
            },
            ..Options::default()
        }
    })
}

pub fn start(state: &crate::AppState) {
    let service = service_for(&state.config);
    let settings = state.repo.get_settings_raw().unwrap_or_default();
    // The mapping service the operator configured applies to a restart too, not only to the
    // dashboard's enable.
    if let Some(url) = settings.get("tunnelWorkerUrl").and_then(serde_json::Value::as_str) {
        service.set_worker_url(url);
    }
    let watchdog = Arc::new(
        Watchdog::new(service, setting_flag(state.repo.clone(), "tunnelEnabled"))
            .with_system_tailscale(setting_flag(state.repo.clone(), "tailscaleEnabled"))
            .with_credentials(saved_credentials(state.repo.clone())),
    );
    watchdog.start();
    tracing::info!("tunnel watchdog started");
    let mut shutdown = state.shutdown.subscribe();
    tokio::spawn(async move {
        let _ = shutdown.recv().await;
        watchdog.stop().await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use busbar_db::{Db, schema::ensure_core_schema};
    use serde_json::{Map, Value, json};

    fn repo() -> (tempfile::NamedTempFile, Db, Arc<Repo>) {
        let file = tempfile::NamedTempFile::new().unwrap();
        let db = Db::open(file.path()).unwrap();
        ensure_core_schema(&db).unwrap();
        let repo = Arc::new(Repo::new(db.clone()));
        (file, db, repo)
    }

    fn save(repo: &Repo, settings: Value) {
        let Value::Object(map) = settings else { unreachable!() };
        let updates: Map<String, Value> = map;
        repo.update_settings_raw(&updates).unwrap();
    }

    // go: internal/app/tunnel_watchdog_test.go::TestTunnelSettingFlagFollowsSavedSettings
    #[test]
    fn tunnel_setting_flag_follows_saved_settings() {
        let (_file, _db, repo) = repo();
        let flag = setting_flag(repo.clone(), "tunnelEnabled");
        assert!(!flag(), "tunnelEnabled reports true before anything saved it");
        save(&repo, json!({"tunnelEnabled": true}));
        assert!(flag(), "gate did not follow the saved tunnelEnabled=true");
        save(&repo, json!({"tunnelEnabled": false}));
        assert!(!flag(), "gate did not follow the saved tunnelEnabled=false");
    }

    // go: internal/app/tunnel_watchdog_test.go::TestTunnelSettingFlagSurvivesReadError
    #[test]
    fn tunnel_setting_flag_survives_read_error() {
        let (_file, db, repo) = repo();
        let flag = setting_flag(repo.clone(), "tunnelEnabled");
        save(&repo, json!({"tunnelEnabled": true}));
        assert!(flag());
        // A settings table that cannot be read must not read as "enabled".
        db.with(|conn| {
            conn.execute_batch("DROP TABLE settings").unwrap();
            Ok(())
        })
        .unwrap();
        assert!(!flag(), "gate reports enabled after the settings read failed");
    }

    // The saved credentials are what lets a restart bring back a named tunnel.
    #[test]
    fn saved_credentials_read_the_settings_the_enable_saved() {
        let (_file, _db, repo) = repo();
        save(
            &repo,
            json!({"tunnelToken": "tok", "tunnelCustomDomain": "router.example.com", "tunnelCfApiToken": "cf", "tunnelCfZone": "example.com"}),
        );
        let options = saved_credentials(repo)();
        assert_eq!(options.token, "tok");
        assert_eq!(options.custom_domain, "router.example.com");
        assert_eq!(options.cloudflare.api_token, "cf");
        assert_eq!(options.cloudflare.hostname, "router.example.com");
        assert_eq!(options.cloudflare.zone, "example.com");
    }
}
