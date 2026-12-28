use busbar_chat::token_saver::{SaverRequest, apply_token_savers, saver_settings};
use busbar_db::settings::{CavemanScope, SettingsData};
use busbar_tokensaver::TokenSaverConfig;
use serde_json::json;

// go: internal/handlers/chat/caveman_scope_test.go::TestApplyTokenSavers_CavemanScoped
#[tokio::test]
async fn caveman_scopes_override_global_and_key_settings() {
    let cases = [
        (
            "global on",
            SettingsData {
                caveman_enabled: true,
                ..SettingsData::default()
            },
            "",
            "gpt-4o",
            true,
        ),
        (
            "model off",
            SettingsData {
                caveman_enabled: true,
                caveman_scopes: [(
                    "gpt-4o".into(),
                    CavemanScope {
                        enabled: Some(false),
                        level: String::new(),
                    },
                )]
                .into(),
                ..SettingsData::default()
            },
            "",
            "gpt-4o",
            false,
        ),
        (
            "key off",
            SettingsData {
                caveman_enabled: true,
                caveman_scopes: [(
                    "key:k1".into(),
                    CavemanScope {
                        enabled: Some(false),
                        level: String::new(),
                    },
                )]
                .into(),
                ..SettingsData::default()
            },
            "k1",
            "gpt-4o",
            false,
        ),
        (
            "model beats key",
            SettingsData {
                caveman_enabled: true,
                caveman_scopes: [
                    (
                        "key:k1".into(),
                        CavemanScope {
                            enabled: Some(false),
                            level: String::new(),
                        },
                    ),
                    (
                        "gpt-4o".into(),
                        CavemanScope {
                            enabled: Some(true),
                            level: String::new(),
                        },
                    ),
                ]
                .into(),
                ..SettingsData::default()
            },
            "k1",
            "gpt-4o",
            true,
        ),
        (
            "unrelated model",
            SettingsData {
                caveman_enabled: true,
                caveman_scopes: [(
                    "gpt-4o".into(),
                    CavemanScope {
                        enabled: Some(false),
                        level: String::new(),
                    },
                )]
                .into(),
                ..SettingsData::default()
            },
            "",
            "gpt-4o-mini",
            true,
        ),
    ];
    for (name, settings, key_id, model, expected) in cases {
        let config = TokenSaverConfig::new(false, settings.caveman_enabled, false);
        config.update_from_settings(&saver_settings(&settings));
        let mut body =
            json!({"messages":[{"role":"system","content":"base"},{"role":"user","content":"hi"}]});
        apply_token_savers(
            &config,
            &mut body,
            SaverRequest {
                key_id,
                model,
                ..SaverRequest::default()
            },
        )
        .await;
        assert_eq!(
            body.to_string().contains("terse caveman"),
            expected,
            "{name}: {body}"
        );
    }
}
