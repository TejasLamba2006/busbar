use chrono::Utc;
use busbar_api::ApiState;
use busbar_chat::service::{RefreshMode, refresh_oauth_connection};
use busbar_db::repo::ProviderConnection;
use serde_json::{Value, json};
use std::time::Duration;

const DEFAULT_INTERVAL_MINUTES: u64 = 5;
const REFRESH_LEAD_SECONDS: i64 = 30 * 60;

pub fn start_background_refresh(state: ApiState) {
    tokio::spawn(async move {
        let mut shutdown = state.shutdown.subscribe();
        tokio::select! {
            _ = shutdown.recv() => return,
            _ = tokio::time::sleep(Duration::from_secs(10)) => {}
        }
        loop {
            run_refresh_tick(&state).await;
            let seconds = refresh_interval(&state);
            tokio::select! {
                _ = shutdown.recv() => break,
                _ = tokio::time::sleep(Duration::from_secs(seconds)) => {}
            }
        }
    });
}

fn refresh_interval(state: &ApiState) -> u64 {
    state
        .repo
        .get_settings_raw()
        .ok()
        .and_then(|settings| {
            settings
                .get("oauthRefreshIntervalMinutes")
                .and_then(Value::as_u64)
        })
        .filter(|minutes| (1..=1440).contains(minutes))
        .unwrap_or(DEFAULT_INTERVAL_MINUTES)
        * 60
}

async fn run_refresh_tick(state: &ApiState) {
    let connections = match state.repo.get_provider_connections("", true) {
        Ok(connections) => connections,
        Err(err) => {
            tracing::warn!(%err, "OAuth refresh: loading connections failed");
            return;
        }
    };
    let due = connections
        .into_iter()
        .filter(|connection| refresh_candidate(connection, Utc::now()))
        .collect::<Vec<_>>();
    let mut shutdown = state.shutdown.subscribe();
    for (index, connection) in due.iter().enumerate() {
        if state.draining.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if let Err(error) = refresh_connection(state, connection).await {
            tracing::warn!(
                connection = %connection.id,
                provider = %connection.provider,
                message = %busbar_chat::service::refresh_failure_message(&connection.provider, &error),
                "OAuth refresh failed"
            );
        }
        if index + 1 < due.len() && !wait_between_refreshes(&connection.provider, &mut shutdown).await {
            return;
        }
    }
}

fn refresh_candidate(connection: &ProviderConnection, now: chrono::DateTime<Utc>) -> bool {
    if !connection.auth_type.replace('_', "").eq_ignore_ascii_case("oauth") || connection.is_active == 0 {
        return false;
    }
    let data: serde_json::Map<String, Value> = serde_json::from_str(&connection.data).unwrap_or_default();
    if data.get("refreshToken").and_then(Value::as_str).is_none_or(str::is_empty)
        || data.get("testStatus").and_then(Value::as_str) == Some("reauth_required")
        || data.get("oauthLockedUntil").and_then(crate::refresher::parse_expiry).is_some_and(|until| until > now)
    {
        return false;
    }
    let Some(expires_at) = data.get("expiresAt").and_then(crate::refresher::parse_expiry) else {
        return false;
    };
    expires_at.timestamp() - now.timestamp() < REFRESH_LEAD_SECONDS
}

fn sensitive_provider(provider: &str) -> bool {
    matches!(provider, "antigravity" | "gemini-cli" | "agy-acp")
}

async fn wait_between_refreshes(
    provider: &str,
    shutdown: &mut tokio::sync::broadcast::Receiver<()>,
) -> bool {
    let delay = if sensitive_provider(provider) {
        Duration::from_secs(12)
    } else {
        Duration::from_millis(1500)
    };
    tokio::select! {
        _ = shutdown.recv() => false,
        _ = tokio::time::sleep(delay) => true,
    }
}

async fn refresh_connection(
    state: &ApiState,
    connection: &ProviderConnection,
) -> Result<bool, busbar_core::Error> {
    if !connection.auth_type.replace('_', "").eq_ignore_ascii_case("oauth") || connection.is_active == 0 {
        return Ok(false);
    }
    let data: serde_json::Map<String, Value> = serde_json::from_str(&connection.data).unwrap_or_default();
    if data
        .get("oauthLockedUntil")
        .and_then(crate::refresher::parse_expiry)
        .is_some_and(|until| until > Utc::now())
        || data.get("testStatus").and_then(Value::as_str) == Some("reauth_required")
        || data.get("refreshToken").and_then(Value::as_str).is_none_or(str::is_empty)
    {
        return Ok(false);
    }
    let Some(expires_at) = data.get("expiresAt").and_then(crate::refresher::parse_expiry) else {
        return Ok(false);
    };
    if expires_at.timestamp() - Utc::now().timestamp() >= REFRESH_LEAD_SECONDS {
        return Ok(false);
    }
    let result = refresh_oauth_connection(
        &state.chat,
        &connection.id,
        RefreshMode::Expired { lead_seconds: REFRESH_LEAD_SECONDS },
    ).await?;
    let Some(current) = result else { return Ok(false) };
    let current_data: serde_json::Map<String, Value> = serde_json::from_str(&current.data).unwrap_or_default();
    if !current_data.contains_key("expiresAt") {
        let expires = json!((Utc::now() + chrono::Duration::seconds(3600)).to_rfc3339());
        state.repo.edit_connection_data(&current.id, |data| {
            let missing = !data.contains_key("expiresAt");
            if missing {
                data.insert("expiresAt".into(), expires);
            }
            missing
        })?;
    }
    Ok(current_data.get("accessToken").and_then(Value::as_str) != data.get("accessToken").and_then(Value::as_str))
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use busbar_auth::token_refresh::{RefreshedToken, TokenRefresher};
    use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};

    struct CountingRefresher {
        calls: AtomicUsize,
        response: Mutex<RefreshedToken>,
        dead_grant: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl TokenRefresher for CountingRefresher {
        async fn refresh(
            &self,
            _provider: &str,
            _connection: &serde_json::Map<String, Value>,
        ) -> Result<RefreshedToken, busbar_core::Error> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.dead_grant.load(Ordering::SeqCst) {
                return Err(busbar_core::Error::Upstream {
                    status: 400,
                    body: r#"{"error":"invalid_grant"}"#.into(),
                });
            }
            Ok(self.response.lock().unwrap().clone())
        }
    }

    fn fixture(expires_in: Option<i64>) -> (ApiState, tempfile::TempDir, Arc<CountingRefresher>, String) {
        let dir = tempfile::tempdir().unwrap();
        let db = busbar_db::Db::open(dir.path().join("refresh.sqlite")).unwrap();
        busbar_db::schema::ensure_core_schema(&db).unwrap();
        let repo = Arc::new(busbar_db::repo::Repo::new(db.clone()));
        // Refresh locks and dead grants are shared by the whole process: every fixture is its own account.
        let id = format!("oauth-refresh-{}", dir.path().file_name().unwrap().to_string_lossy());
        let data = serde_json::Map::from_iter([
            ("accessToken".into(), json!("old-access")),
            ("refreshToken".into(), json!(format!("old-refresh-{id}"))),
            ("expiresAt".into(), json!((Utc::now() + chrono::Duration::minutes(1)).to_rfc3339())),
        ]);
        repo.create_provider_connection(&id, "antigravity", "oauth", "test", None, &data).unwrap();
        let refresher = Arc::new(CountingRefresher {
            calls: AtomicUsize::new(0),
            dead_grant: std::sync::atomic::AtomicBool::new(false),
            response: Mutex::new(RefreshedToken {
                access_token: "fresh-access".into(),
                refresh_token: Some("fresh-refresh".into()),
                expires_at: expires_in.map(|seconds| Utc::now().timestamp() + seconds),
                ..Default::default()
            }),
        });
        let chat = busbar_chat::ChatState::new(db.clone(), repo.clone()).with_token_refresher(refresher.clone());
        let state = ApiState::from(busbar_api::ApiParts {
            config: Arc::new(busbar_core::config::Config::isolated()), db, repo: repo.clone(),
            auth: busbar_auth::AuthState { repo, jwt_secret: Arc::from("test"), cli_token: Arc::from("test"), initial_password: None },
            http: reqwest::Client::new(), token_refresher: Arc::new(busbar_auth::token_refresh::NoRefresher), chat,
            console_log: busbar_api::system::install_console_log(), shutdown: tokio::sync::broadcast::channel(1).0,
            draining: Arc::new(std::sync::atomic::AtomicBool::new(false)), process_runner: busbar_api::system::process::default_runner(),
        });
        (state, dir, refresher, id)
    }

    #[tokio::test]
    async fn background_refresh_uses_shared_entry_and_persists_rotated_row() {
        let (state, _dir, refresher, id) = fixture(Some(3600));
        let row = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
        assert!(refresh_connection(&state, &row).await.unwrap());
        let data: serde_json::Map<String, Value> = serde_json::from_str(&state.repo.get_provider_connection_by_id(&id).unwrap().unwrap().data).unwrap();
        assert_eq!(refresher.calls.load(Ordering::SeqCst), 1);
        assert_eq!(data["accessToken"], "fresh-access");
        assert_eq!(data["refreshToken"], "fresh-refresh");
    }

    #[tokio::test]
    async fn background_and_chat_refresh_race_spends_refresh_token_once() {
        let (state, _dir, refresher, id) = fixture(Some(3600));
        let row = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
        let chat = refresh_oauth_connection(
            &state.chat,
            &id,
            RefreshMode::Expired { lead_seconds: REFRESH_LEAD_SECONDS },
        );
        let background = refresh_connection(&state, &row);
        let (chat_row, background_result) = tokio::join!(chat, background);
        assert!(chat_row.unwrap().is_some());
        let _ = background_result.unwrap();
        assert_eq!(refresher.calls.load(Ordering::SeqCst), 1);
        let stored = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
        let data: serde_json::Map<String, Value> = serde_json::from_str(&stored.data).unwrap();
        assert_eq!(data["accessToken"], "fresh-access");
        assert_eq!(data["refreshToken"], "fresh-refresh");
    }

    #[tokio::test]
    async fn background_refresh_adopts_newer_row_without_reusing_old_token() {
        let (state, _dir, refresher, id) = fixture(Some(3600));
        let row = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
        let mut rotated = serde_json::from_str::<serde_json::Map<String, Value>>(&row.data).unwrap();
        rotated.insert("accessToken".into(), json!("already-rotated"));
        rotated.insert("refreshToken".into(), json!("already-spent"));
        rotated.insert("expiresAt".into(), json!((Utc::now() + chrono::Duration::hours(1)).to_rfc3339()));
        state.repo.update_connection_data(&id, &rotated).unwrap();
        assert!(refresh_connection(&state, &row).await.unwrap());
        assert_eq!(refresher.calls.load(Ordering::SeqCst), 0);
        let stored: serde_json::Map<String, Value> = serde_json::from_str(&state.repo.get_provider_connection_by_id(&id).unwrap().unwrap().data).unwrap();
        assert_eq!(stored["refreshToken"], "already-spent");
    }

    #[tokio::test]
    async fn background_refresh_parks_dead_grant_and_skips_next_tick() {
        let (state, _dir, refresher, id) = fixture(Some(3600));
        refresher.dead_grant.store(true, Ordering::SeqCst);
        let row = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
        assert!(refresh_connection(&state, &row).await.is_err());
        let parked = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
        assert!(!refresh_candidate(&parked, Utc::now()));
        assert!(parked.data.contains("reauth_required"));
        assert_eq!(refresher.calls.load(Ordering::SeqCst), 1);
        assert!(!refresh_connection(&state, &parked).await.unwrap());
        assert_eq!(refresher.calls.load(Ordering::SeqCst), 1);
    }
    #[tokio::test(start_paused = true)]
    async fn refresh_delay_obeys_provider_spacing_and_shutdown() {
        let (_state, _dir, _refresher, _id) = fixture(Some(3600));
        let (_send, mut shutdown) = tokio::sync::broadcast::channel(1);
        let delay = tokio::spawn(async move { wait_between_refreshes("codex", &mut shutdown).await });
        tokio::time::advance(Duration::from_millis(1499)).await;
        assert!(!delay.is_finished());
        tokio::time::advance(Duration::from_millis(1)).await;
        assert!(delay.await.unwrap());

        let (send, mut shutdown) = tokio::sync::broadcast::channel(1);
        let delay = tokio::spawn(async move { wait_between_refreshes("antigravity", &mut shutdown).await });
        tokio::time::advance(Duration::from_secs(11)).await;
        assert!(!delay.is_finished());
        let _ = send.send(());
        assert!(!delay.await.unwrap());
    }
}

#[cfg(test)]
#[path = "background_go_tests.rs"]
mod go_tests;
