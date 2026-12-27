use anyhow::Context as _;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use axum::extract::FromRef;
use nr_api::ApiState;
use nr_auth::{AuthState, cli_token_for_data_dir, load_or_create_secret};
use nr_chat::ChatState;
use nr_db::{Db, repo::Repo};
use tokio::sync::broadcast;

pub use nr_core::config::Config;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<nr_core::config::Config>,
    pub db: Db,
    pub repo: Arc<Repo>,
    pub auth: AuthState,
    pub http: reqwest::Client,
    pub token_refresher: Arc<dyn nr_auth::token_refresh::TokenRefresher>,
    pub shutdown: broadcast::Sender<()>,
    pub stop_requested: tokio_util::sync::CancellationToken,
    pub draining: Arc<AtomicBool>,
    pub chat: ChatState,
    pub console_log: nr_api::system::ConsoleLog,
}

impl FromRef<AppState> for ApiState {
    fn from_ref(state: &AppState) -> Self {
        ApiState {
            config: state.config.clone(),
            db: state.db.clone(),
            repo: state.repo.clone(),
            auth: state.auth.clone(),
            http: state.http.clone(),
            token_refresher: state.token_refresher.clone(),
            chat: state.chat.clone(),
            console_log: state.console_log.clone(),
            shutdown: state.shutdown.clone(),
            draining: state.draining.clone(),
            process_runner: nr_api::system::process::default_runner(),
        }
    }
}

impl FromRef<AppState> for ChatState {
    fn from_ref(state: &AppState) -> Self {
        state.chat.clone()
    }
}

impl FromRef<AppState> for AuthState {
    fn from_ref(state: &AppState) -> Self {
        state.auth.clone()
    }
}

/// Copies an existing Busbar database once, before this server first opens (and migrates) it.
/// A failed copy stops the start.
fn back_up_before_first_open(config: &nr_core::config::Config) -> anyhow::Result<()> {
    if !config.busbar || config.postgres_dsn().is_some() {
        return Ok(());
    }
    let db = config.db_path();
    let marker = db.with_file_name("opened-by-rs-router");
    if marker.exists() {
        return Ok(());
    }
    if db.exists() {
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S-%f");
        let target = db.with_file_name(format!("pre-rs-router-{stamp}.sqlite"));
        rusqlite::Connection::open(&db)
            .and_then(|conn| conn.execute("VACUUM INTO ?1", [target.to_string_lossy().as_ref()]))
            .with_context(|| format!("back up {} to {}", db.display(), target.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600))?;
        }
        nr_core::platform::restrict_to_user(&target);
        tracing::info!(backup = %target.display(), "database copied before its first open");
    }
    if let Some(dir) = marker.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&marker, "")?;
    Ok(())
}

impl AppState {
    pub fn open(config: Config) -> anyhow::Result<Self> {
        Self::open_with_console_log(config, nr_api::system::install_console_log())
    }

    pub fn open_with_console_log(
        config: nr_core::config::Config,
        console_log: nr_api::system::ConsoleLog,
    ) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&config.data_dir)?;
        back_up_before_first_open(&config)?;
        let db = Db::open(config.db_path())?;
        nr_db::schema::ensure_upstream_leases(&db)?;
        nr_db::schema::ensure_core_schema(&db)?;
        // The bootstrap is the first write: SQLite creates the -wal/-shm sidecars now, with the umask.
        db.restrict_modes();
        let repo = Arc::new(Repo::new(db.clone()));
        if config.busbar {
            repo.stamp_busbar()?;
        }
        if let Ok(raw) = repo.get_kv("providerCatalog", "modelsDev")
            && let Ok(catalog) = serde_json::from_str::<nr_providers::catalog::SyncedCatalog>(&raw)
        {
            nr_providers::catalog::set_synced_catalog(catalog);
        }
        nr_chat::lanes::catalog::install_pricing_lookup();
        nr_api::admin::load_model_caps_overrides(&repo);
        repo.reload_runtime_state();
        repo.set_vault(Some(Arc::new(nr_auth::vault::RepoVault(
            nr_auth::vault::Vault::new_from_env(),
        ))));
        // Same boot steps as Go app/database.go; failures warn and never block startup.
        // Go EnsureCoreSchema ends with this; it is a no-op once `_meta` records it.
        if let Err(error) = nr_db::usage::backfill_compression_analytics(&repo, &|provider, model| {
            nr_policy::pricing::get_pricing_for_model(provider, model).map(|price| price.input_per_1m)
        }) {
            tracing::warn!(%error, "compression analytics backfill failed");
        }
        if let Err(error) = repo.migrate_legacy_provider_ids() {
            tracing::warn!(%error, "legacy provider id migration failed");
        }
        nr_chat::service::attach_signature_persistence(repo.clone());
        nr_chat::service::attach_credential_persistence(repo.clone());
        match repo.migrate_plaintext_credentials(&config.db_path()) {
            Ok(result) if result.sealed > 0 || !result.skipped.is_empty() => {
                tracing::info!(sealed = result.sealed, skipped = result.skipped.len(), "vault credential migration complete");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "vault plaintext credential migration skipped"),
        }
        let jwt_secret = match config.jwt_secret.as_deref() {
            Some(secret) => secret.to_owned(),
            None => load_or_create_secret(&config.data_dir.join("jwt-secret"), 32)?,
        };
        let cli_token = cli_token_for_data_dir(&config.data_dir)?;
        let auth = AuthState {
            repo: repo.clone(),
            jwt_secret: jwt_secret.into(),
            cli_token: cli_token.into(),
            initial_password: config.initial_password.clone().map(Arc::from),
        };
        let (shutdown, _) = broadcast::channel(1);
        let http = nr_executor::egress::client();
        // Go `ProvideTokenSaverConfig`: flags/env pin these switches over the stored settings.
        let saver_flags = nr_chat::token_saver::BootFlags {
            rtk: config.cli.rtk,
            caveman: config.cli.caveman,
            ponytail: config.cli.ponytail,
            adhd: config.cli.adhd,
            // Default on, and the stored `injectionGuardEnabled` setting stays in charge unless the
            // operator disabled the guard on the command line or in the env.
            injection_guard: config.cli.no_injection_guard.then_some(false),
        };
        let token_refresher: Arc<dyn nr_auth::token_refresh::TokenRefresher> =
            Arc::new(nr_oauth::OauthRefresher::new(http.clone()).with_db(db.clone()));
        Ok(Self {
            config: Arc::new(config),
            db: db.clone(),
            repo: repo.clone(),
            auth,
            http,
            token_refresher: token_refresher.clone(),
            shutdown,
            stop_requested: tokio_util::sync::CancellationToken::new(),
            draining: Arc::new(AtomicBool::new(false)),
            chat: {
                let chat = ChatState::new(db.clone(), repo.clone())
                    .with_token_refresher(token_refresher.clone());
                *chat.saver_flags.write() = saver_flags;
                install_breaker_status(&chat);
                chat
            },
            console_log,
        })
    }

    pub fn cancel(&self) {
        self.draining.store(true, Ordering::SeqCst);
        let _ = self.shutdown.send(());
    }

    pub fn request_stop(&self) {
        self.cancel();
        self.stop_requested.cancel();
    }
}

/// Go `SetupRoutes`: the usage stream reports the same resilience controller the request path
/// consults, so an operator sees an egress go OPEN beside the requests that stopped being served.
fn install_breaker_status(chat: &ChatState) {
    use nr_resilience::resilience::State;
    let controller = chat.resilience.clone();
    chat.tracker.set_breaker_status(Some(Arc::new(move || {
        controller
            .registry
            .all_breaker_statuses()
            .into_iter()
            .map(|breaker| nr_policy::usagetracker::BreakerSnapshot {
                name: breaker.name,
                state: match breaker.state {
                    State::Closed => "CLOSED",
                    State::Degraded => "DEGRADED",
                    State::Open => "OPEN",
                    State::HalfOpen => "HALF_OPEN",
                }
                .to_owned(),
                failure_count: breaker.failure_count,
                success_count: breaker.success_count,
                retry_after_ms: u64::try_from(breaker.retry_after_ms).unwrap_or(u64::MAX),
            })
            .collect()
    })));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_state() -> (tempfile::TempDir, AppState) {
        let dir = tempfile::tempdir().expect("data directory");
        let config = nr_core::config::Config {
            data_dir: dir.path().into(),
            jwt_secret: Some("test-secret".into()),
            ..Default::default()
        };
        (dir, AppState::open(config).expect("app state"))
    }

    // go: internal/shutdown/shutdown_test.go::TestRequestStopClosesBothChannels
    #[test]
    fn go_request_stop_closes_both_channels() {
        let (_dir, state) = app_state();
        let mut first = state.shutdown.subscribe();
        let mut second = state.shutdown.subscribe();
        state.request_stop();
        assert!(first.try_recv().is_ok());
        assert!(second.try_recv().is_ok());
        assert!(state.stop_requested.is_cancelled());
        assert!(state.draining.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod backup_tests {
    use super::*;

    #[test]
    fn an_existing_busbar_database_is_copied_once_before_the_first_open() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.tmp");
        std::fs::create_dir_all(&root).unwrap();
        let dir = tempfile::tempdir_in(&root).unwrap();
        let config = nr_core::config::Config {
            data_dir: dir.path().join(".busbar"),
            busbar: true,
            ..Default::default()
        };
        std::fs::create_dir_all(config.db_path().parent().unwrap()).unwrap();
        let conn = rusqlite::Connection::open(config.db_path()).unwrap();
        conn.execute_batch("CREATE TABLE marker(v); INSERT INTO marker VALUES (7)").unwrap();
        drop(conn);

        back_up_before_first_open(&config).unwrap();
        back_up_before_first_open(&config).unwrap();

        let copies: Vec<_> = std::fs::read_dir(config.db_path().parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("pre-rs-router-"))
            .collect();
        assert_eq!(copies.len(), 1);
        let v: i64 = rusqlite::Connection::open(&copies[0])
            .unwrap()
            .query_row("SELECT v FROM marker", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 7);
    }
}
