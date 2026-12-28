mod common;

use std::sync::Arc;

use async_trait::async_trait;
use common::{Reply, fixture, spawn_mock};
use busbar_auth::{
    token_refresh::{RefreshedToken, TokenRefresher},
    vault::{RepoVault, Vault},
};
use busbar_db::{
    SqlExt,
    repo::{Obj, SealSlot},
};
use serde_json::{Value, json};

struct Rotating;

#[async_trait]
impl TokenRefresher for Rotating {
    async fn refresh(
        &self,
        _provider: &str,
        _connection: &serde_json::Map<String, Value>,
    ) -> Result<RefreshedToken, busbar_core::Error> {
        Ok(RefreshedToken {
            access_token: "rotated-at-secret".into(),
            refresh_token: Some("rotated-rt-secret".into()),
            expires_at: Some(4_102_444_800),
            extra: Default::default(),
        })
    }
}

// go: internal/handlers/chat/gemini_oauth_seal_test.go::TestChatOAuthRefresh_VaultSealedConnections
#[tokio::test]
async fn chat_oauth_refresh_vault_sealed_connections() {
    let upstream = spawn_mock(|_, _| Reply::ok("refreshed")).await;
    let mut f = fixture();
    f.repo.set_vault(Some(Arc::new(RepoVault(
        Vault::new(b"01234567890123456789012345678901").expect("vault key"),
    ))));
    let data = json!({"apiKey":"expired-at-secret","accessToken":"expired-at-secret","refreshToken":"initial-rt-secret","expiresAt":"2020-01-01T00:00:00Z","baseUrl":upstream.url,"allowPrivateNetworking":true});
    f.repo
        .create_provider_connection(
            "conn-vault",
            "deepseek",
            "oauth",
            "Vault test",
            Some(1),
            &serde_json::from_value::<Obj>(data).expect("connection data"),
        )
        .expect("create sealed OAuth connection");
    f.exec(
        "UPDATE providerConnections SET expiresAt=? WHERE id=?",
        vec!["2020-01-01T00:00:00Z".into(), "conn-vault".into()],
    );
    f.state = f.state.clone().with_token_refresher(Arc::new(Rotating));

    let (status, _, _) = common::call(
        &f.app(),
        "/chat/completions",
        &common::chat("deepseek/deepseek-chat"),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::OK);
    let raw =
        f.db.with(|connection| {
            connection
                .query_row(
                    "SELECT data FROM providerConnections WHERE id=?",
                    ["conn-vault"],
                    |row| row.get::<_, String>(0),
                )
                .db()
        })
        .expect("raw connection data");
    assert!(
        !raw.contains("rotated-at-secret") && !raw.contains("rotated-rt-secret"),
        "refreshed tokens stored plaintext: {raw}"
    );
    let hydrated = f
        .repo
        .get_provider_connection_by_id("conn-vault")
        .expect("hydrate query")
        .expect("connection");
    assert!(
        hydrated.data.contains("rotated-at-secret") && hydrated.data.contains("rotated-rt-secret"),
        "hydrated tokens missing: {}",
        hydrated.data
    );
    assert!(
        f.repo
            .get_connection_sealed("conn-vault", SealSlot::Token)
            .expect("token seal")
            .is_some()
    );
    assert!(
        f.repo
            .get_connection_sealed("conn-vault", SealSlot::Refresh)
            .expect("refresh seal")
            .is_some()
    );
}
