use anyhow::Context as _;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use axum::extract::FromRef;
use busbar_api::ApiState;
use busbar_auth::{AuthState, cli_token_for_data_dir, load_or_create_secret};
use busbar_chat::ChatState;
use busbar_db::{Db, repo::Repo};
use tokio::sync::broadcast;

pub use busbar_core::config::Config;

/// A clone copies one pointer, as with [`ChatState`].
#[derive(Clone)]
pub struct AppState(Arc<AppParts>);

impl From<AppParts> for AppState {
    fn from(parts: AppParts) -> Self {
        Self(Arc::new(parts))
    }
}

impl std::ops::Deref for AppState {
    type Target = AppParts;

    fn deref(&self) -> &AppParts {
        &self.0
    }
}

/// Changing a shared state changes this copy only.
impl std::ops::DerefMut for AppState {
    fn deref_mut(&mut self) -> &mut AppParts {
        Arc::make_mut(&mut self.0)
    }
}

#[derive(Clone)]
pub struct AppParts {
    pub config: Arc<busbar_core::config::Config>,
    pub db: Db,
    pub repo: Arc<Repo>,
    pub auth: AuthState,
    pub http: reqwest::Client,
    pub token_refresher: Arc<dyn busbar_auth::token_refresh::TokenRefresher>,
    pub shutdown: broadcast::Sender<()>,
    pub stop_requested: tokio_util::sync::CancellationToken,
    pub draining: Arc<AtomicBool>,
    pub chat: ChatState,
    pub console_log: busbar_api::system::ConsoleLog,
}

impl FromRef<AppState> for ApiState {
    fn from_ref(state: &AppState) -> Self {
        ApiState::from(busbar_api::ApiParts {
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
            process_runner: busbar_api::system::process::default_runner(),
        })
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
fn back_up_before_first_open(config: &busbar_core::config::Config) -> anyhow::Result<()> {
    if config.postgres_dsn().is_some() {
        return Ok(());
    }
    let db = config.db_path();
    let marker = db.with_file_name("opened-by-busbar");
    // Earlier 2.0 betas left the second name: their copy is already made.
    if marker.exists() || db.with_file_name("opened-by-rs-router").exists() {
        return Ok(());
    }
    if db.exists() {
        let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S-%f");
        let target = db.with_file_name(format!("pre-busbar-{stamp}.sqlite"));
        // Under this name until it is complete: half a copy must not pass for a backup, nor stay
        // behind on a disk it filled.
        let partial = db.with_file_name("pre-busbar.partial");
        let clear = || {
            for name in ["pre-busbar.partial", "pre-busbar.partial-journal"] {
                let _ = std::fs::remove_file(db.with_file_name(name));
            }
        };
        clear();
        let copied = (|| {
            rusqlite::Connection::open(&db)
                .and_then(|conn| conn.execute("VACUUM INTO ?1", [partial.to_string_lossy().as_ref()]))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600))?;
            }
            busbar_core::platform::restrict_to_user(&partial);
            std::fs::rename(&partial, &target)?;
            anyhow::Ok(())
        })();
        if copied.is_err() {
            clear();
        }
        copied.with_context(|| format!("back up {} to {}", db.display(), target.display()))?;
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
        Self::open_with_console_log(config, busbar_api::system::install_console_log())
    }

    pub fn open_with_console_log(
        config: busbar_core::config::Config,
        console_log: busbar_api::system::ConsoleLog,
    ) -> anyhow::Result<Self> {
        std::fs::create_dir_all(&config.data_dir)?;
        back_up_before_first_open(&config)?;
        let db = Db::open(config.db_path())?;
        busbar_db::schema::ensure_upstream_leases(&db)?;
        busbar_db::schema::ensure_core_schema(&db)?;
        // The bootstrap is the first write: SQLite creates the -wal/-shm sidecars now, with the umask.
        db.restrict_modes();
        let repo = Arc::new(Repo::new(db.clone()));
        if let Ok(raw) = repo.get_kv("providerCatalog", "modelsDev")
            && let Ok(catalog) = serde_json::from_str::<busbar_providers::catalog::SyncedCatalog>(&raw)
        {
            busbar_providers::catalog::set_synced_catalog(catalog);
        }
        busbar_chat::lanes::catalog::install_pricing_lookup();
        busbar_api::admin::load_model_caps_overrides(&repo);
        repo.reload_runtime_state();
        repo.set_vault(Some(Arc::new(busbar_auth::vault::RepoVault(
            busbar_auth::vault::Vault::new_from_env(),
        ))));
        // Same boot steps as Go app/database.go; failures warn and never block startup.
        // Go EnsureCoreSchema ends with this; it is a no-op once `_meta` records it.
        if let Err(error) = busbar_db::usage::backfill_compression_analytics(&repo, &|provider, model| {
            busbar_policy::pricing::get_pricing_for_model(provider, model).map(|price| price.input_per_1m)
        }) {
            tracing::warn!(%error, "compression analytics backfill failed");
        }
        busbar_chat::service::attach_signature_persistence(repo.clone());
        busbar_chat::service::attach_credential_persistence(repo.clone());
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
        let http = busbar_executor::egress::client();
        // Go `ProvideTokenSaverConfig`: flags/env pin these switches over the stored settings.
        let saver_flags = busbar_chat::token_saver::BootFlags {
            rtk: config.cli.rtk,
            caveman: config.cli.caveman,
            ponytail: config.cli.ponytail,
            adhd: config.cli.adhd,
            // Default on, and the stored `injectionGuardEnabled` setting stays in charge unless the
            // operator disabled the guard on the command line or in the env.
            injection_guard: config.cli.no_injection_guard.then_some(false),
        };
        let token_refresher: Arc<dyn busbar_auth::token_refresh::TokenRefresher> =
            Arc::new(busbar_oauth::OauthRefresher::new(http.clone()).with_db(db.clone()));
        Ok(Self::from(AppParts {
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
        }))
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
    use busbar_resilience::resilience::State;
    let controller = chat.resilience.clone();
    chat.tracker.set_breaker_status(Some(Arc::new(move || {
        controller
            .registry
            .all_breaker_statuses()
            .into_iter()
            .map(|breaker| busbar_policy::usagetracker::BreakerSnapshot {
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
        let config = busbar_core::config::Config {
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
        let config = busbar_core::config::Config {
            data_dir: dir.path().join(".busbar"),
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
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("pre-busbar-"))
            .collect();
        assert_eq!(copies.len(), 1);
        let v: i64 = rusqlite::Connection::open(&copies[0])
            .unwrap()
            .query_row("SELECT v FROM marker", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v, 7);
    }

    #[test]
    fn a_copy_that_fails_or_was_killed_leaves_no_half_backup() {
        let dir = tempfile::tempdir().unwrap();
        let config = busbar_core::config::Config { data_dir: dir.path().into(), ..Default::default() };
        let folder = config.db_path().parent().unwrap().to_owned();
        std::fs::create_dir_all(&folder).unwrap();
        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        };
        // Page 2 is damaged, so the copy starts and then stops, as it does on a full disk.
        let conn = rusqlite::Connection::open(config.db_path()).unwrap();
        conn.execute_batch("CREATE TABLE a(v); CREATE TABLE b(v); INSERT INTO a VALUES (7)").unwrap();
        drop(conn);
        let good = std::fs::read(config.db_path()).unwrap();
        let mut bad = good.clone();
        bad[4096..4196].fill(0xff);
        std::fs::write(config.db_path(), bad).unwrap();
        let error = format!("{:#}", back_up_before_first_open(&config).unwrap_err());
        assert!(error.contains("malformed"), "{error}");
        assert_eq!(names(), ["data.sqlite"]);

        // What a killed start leaves is no obstacle and does not stay.
        std::fs::write(config.db_path(), good).unwrap();
        std::fs::write(folder.join("pre-busbar.partial"), "half").unwrap();
        std::fs::write(folder.join("pre-busbar.partial-journal"), "half").unwrap();
        back_up_before_first_open(&config).unwrap();
        let names = names();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(names[2].starts_with("pre-busbar-") && names[2].ends_with(".sqlite"), "{names:?}");
    }
}
