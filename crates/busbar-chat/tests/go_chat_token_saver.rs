use axum::{Router, routing::post};
use busbar_chat::token_saver::{SaverRequest, apply_token_savers, is_bypass_value, saver_settings};
use busbar_db::settings::SettingsData;
use busbar_tokensaver::{CavemanScope, TokenSaverConfig, TokenSaverSettings, prompts};
use serde_json::{Value, json};

fn off() -> TokenSaverConfig {
    TokenSaverConfig::new(false, false, false)
}

async fn run(config: &TokenSaverConfig, body: &mut Value) -> busbar_chat::token_saver::SaverOutcome {
    apply_token_savers(config, body, SaverRequest::default()).await
}

fn text(body: &Value) -> String {
    body.to_string()
}

fn rtk_settings() -> TokenSaverSettings {
    TokenSaverSettings {
        rtk_enabled: true,
        rtk_deduplicate: true,
        rtk_max_lines: 250,
        rtk_max_chars: 10 * 1024 * 1024,
        ..TokenSaverSettings::default()
    }
}

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_AllOff
#[tokio::test]
async fn apply_token_savers_all_off() {
    let original = json!({"messages":[{"role":"user","content":"hello"}]});
    let mut body = original.clone();
    let outcome = run(&off(), &mut body).await;
    assert_eq!(body, original);
    assert_eq!(
        (outcome.orig_tokens, outcome.saved_tokens, outcome.saved_pct),
        (0, 0, 0)
    );
}

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_RTKOnly
#[tokio::test]
async fn apply_token_savers_rtk_only() {
    let config = off();
    config.set_rtk(true);
    config.update_from_settings(&rtk_settings());
    let original =
        json!({"messages":[{"role":"tool","content":"repetitive log line\n".repeat(300)}]});
    let mut body = original.clone();
    let outcome = run(&config, &mut body).await;
    assert_ne!(body, original, "expected RTK to modify body");
    assert!(outcome.orig_tokens > 0 && outcome.saved_tokens > 0 && outcome.saved_pct > 0);
}

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_CavemanInjects
#[tokio::test]
async fn apply_token_savers_caveman_injects() {
    let config = off();
    config.set_caveman(true, None);
    let mut body = json!({"messages":[{"role":"user","content":"hi"}]});
    run(&config, &mut body).await;
    let rendered = text(&body);
    assert!(
        rendered.contains("terse") || rendered.contains("caveman"),
        "expected caveman prompt injected, got {rendered}"
    );
}

#[tokio::test]
async fn caveman_input_mode_off_leaves_user_text_unchanged() {
    let config = off();
    config.set_caveman(true, None);
    let user = "Hi, can you please sort this list? Thanks!";
    let mut body = json!({"messages":[{"role":"user","content":user}]});
    run(&config, &mut body).await;
    let messages = body["messages"].as_array().unwrap();
    assert!(messages.iter().any(|message| message["content"] == user), "{body}");
}
// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_PonytailInjects
#[tokio::test]
async fn apply_token_savers_ponytail_injects() {
    let config = off();
    config.set_ponytail(true, None);
    let mut body = json!({"messages":[{"role":"user","content":"hi"}]});
    run(&config, &mut body).await;
    let probe = &prompts::get_ponytail_prompt("full")[..20];
    assert!(
        body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains(probe)
    );
}

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_ADHDInjects
#[tokio::test]
async fn apply_token_savers_adhd_injects() {
    let config = off();
    config.set_adhd(true, None);
    let mut body = json!({"messages":[{"role":"user","content":"hi"}]});
    run(&config, &mut body).await;
    assert!(text(&body).contains("I have ADHD — action-first output"));

    config.set_adhd(true, Some("lite"));
    let mut lite = json!({"messages":[{"role":"user","content":"hi"}]});
    run(&config, &mut lite).await;
    assert!(text(&lite).contains("I have ADHD (lite)"));
}

async fn headroom_mock(reply: &'static str) -> String {
    let router = Router::new().route(
        "/v1/compress",
        post(move || async move { ([("content-type", "application/json")], reply) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    format!("http://{address}")
}

fn headroom_settings(url: &str, rtk: bool) -> TokenSaverSettings {
    TokenSaverSettings {
        rtk_enabled: rtk,
        headroom_enabled: true,
        headroom_url: url.into(),
        headroom_engine: "external".into(),
        headroom_timeout_ms: 2000,
        ..TokenSaverSettings::default()
    }
}

fn long_body() -> Value {
    json!({"model":"m","messages":[{"role":"user","content":"a long paragraph worth compressing if it were enabled at all today"}]})
}

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_HeadroomOffByDefault
#[tokio::test]
async fn apply_token_savers_headroom_off_by_default() {
    let original = json!({"messages":[{"role":"user","content":"a long paragraph worth compressing if it were enabled"}]});
    let mut body = original.clone();
    run(&off(), &mut body).await;
    assert_eq!(body, original, "headroom must be off by default");
}

const COMPRESSED: &str = r#"{"messages":[{"role":"user","content":"short"}],"tokens_before":900,"tokens_after":3,"tokens_saved":897}"#;

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_HeadroomCompressesWhenEnabled
// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_HeadroomRecordsTokenSavings
#[tokio::test]
async fn apply_token_savers_headroom_compresses_and_records_savings() {
    let url = headroom_mock(COMPRESSED).await;
    let config = off();
    config.update_from_settings(&headroom_settings(&url, false));
    let original = long_body();
    let mut body = original.clone();
    let outcome = run(&config, &mut body).await;
    assert_ne!(
        body, original,
        "body was not replaced by the compressed one"
    );
    assert!(text(&body).contains("\"short\""));
    assert!(
        outcome.saved_tokens > 0,
        "headroom compressed the body but reported 0 tokens saved"
    );
    assert!(outcome.orig_tokens > outcome.saved_tokens);
    assert!((1..=100).contains(&outcome.saved_pct));
}

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_HeadroomSavingsStackOnRTK
#[tokio::test]
async fn apply_token_savers_headroom_savings_stack_on_rtk() {
    let url = headroom_mock(r#"{"messages":[{"role":"user","content":"short"}]}"#).await;
    let config = off();
    config.update_from_settings(&headroom_settings(&url, true));
    let original = long_body();
    let mut body = original.clone();
    let outcome = run(&config, &mut body).await;
    assert_ne!(body, original);
    assert!(outcome.saved_tokens > 0 && outcome.orig_tokens > 0);
    assert!(outcome.saved_tokens < outcome.orig_tokens);
    assert!((1..=100).contains(&outcome.saved_pct));
}

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_HeadroomFailsOpen
#[tokio::test]
async fn apply_token_savers_headroom_fails_open() {
    let dead = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let config = off();
    config.update_from_settings(&TokenSaverSettings {
        headroom_timeout_ms: 300,
        ..headroom_settings(&dead, false)
    });
    let original =
        json!({"model":"m","messages":[{"role":"user","content":"still has to go through"}]});
    let mut body = original.clone();
    run(&config, &mut body).await;
    assert_eq!(body, original, "a dead proxy must leave the body untouched");
}

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_BypassHeader
#[tokio::test]
async fn apply_token_savers_bypass_leaves_body_untouched() {
    for value in [
        "false", "0", "off", "bypass", "FALSE", "Off", "BYPASS", " 0 ", " Off ",
    ] {
        assert!(is_bypass_value(value), "{value:?}");
        let config = off();
        config.set_rtk(true);
        config.update_from_settings(&rtk_settings());
        config.set_caveman(true, None);
        let log: String = (0..200)
            .map(|i| format!("repeated log line {i}\n"))
            .collect();
        let original = json!({"messages":[{"role":"tool","content":log}]});
        let mut body = original.clone();
        let outcome = apply_token_savers(
            &config,
            &mut body,
            SaverRequest {
                bypass: true,
                ..SaverRequest::default()
            },
        )
        .await;
        assert_eq!(body, original, "{value:?}");
        assert_eq!(
            (outcome.orig_tokens, outcome.saved_tokens, outcome.saved_pct),
            (0, 0, 0)
        );
    }
}

// go: internal/handlers/chat/fallback_test.go::TestApplyTokenSavers_NonBypassValueStillProcessed
#[tokio::test]
async fn apply_token_savers_command_matched_rtk_runs_without_bypass() {
    let config = off();
    config.set_rtk(true);
    let mut body = json!({"messages":[
        {"role":"assistant","tool_calls":[{"id":"call_1","type":"function","function":{"name":"bash","arguments":"{\"command\":\"git branch\"}"}}]},
        {"role":"tool","tool_call_id":"call_1","content":format!("  main\n* feature/rtk\n  release\n{}", "noise line\n".repeat(200))}
    ]});
    let outcome = run(&config, &mut body).await;
    assert!(
        outcome.saved_tokens > 0,
        "expected command-matched RTK savings"
    );
    let content = body["messages"][1]["content"].as_str().unwrap();
    assert!(
        content.contains("feature/rtk"),
        "RTK lost the branch name: {content:?}"
    );
    assert!(
        !content.contains("noise line"),
        "command-matched RTK filter did not run: {content:?}"
    );
}

// go: internal/handlers/chat/fallback_test.go::TestIsTokenSaverBypassValue
#[test]
fn is_token_saver_bypass_value_cases() {
    for value in [
        "false", "0", "off", "bypass", "FALSE", "Off", "BYPASS", " 0 ", " Off ",
    ] {
        assert!(is_bypass_value(value), "{value:?}");
    }
    for value in ["", "true", "1", "on", "yes", "maybe"] {
        assert!(!is_bypass_value(value), "{value:?}");
    }
}

// The settings row must reach the saver chain: a full-state refresh from stored settings.
#[tokio::test]
async fn stored_caveman_setting_reaches_the_chain() {
    let config = off();
    let settings = SettingsData {
        caveman_enabled: true,
        ..SettingsData::default()
    };
    config.update_from_settings(&saver_settings(&settings));
    assert!(config.caveman_enabled());
    let mut body = json!({"messages":[{"role":"user","content":"hi"}]});
    run(&config, &mut body).await;
    assert_ne!(body, json!({"messages":[{"role":"user","content":"hi"}]}));
}

// go: internal/handlers/shared/tokensaver_test.go::TestNewTokenSaverConfig
#[test]
fn new_token_saver_config() {
    let none = TokenSaverConfig::new(false, false, false);
    assert!(!none.rtk_enabled() && !none.caveman_enabled() && !none.ponytail_enabled());
    let all = TokenSaverConfig::new(true, true, true);
    assert!(all.rtk_enabled() && all.caveman_enabled() && all.ponytail_enabled());
    let mixed = TokenSaverConfig::new(true, false, true);
    assert!(mixed.rtk_enabled() && !mixed.caveman_enabled() && mixed.ponytail_enabled());
}

// go: internal/handlers/shared/tokensaver_test.go::TestSetRTK
// go: internal/handlers/shared/tokensaver_test.go::TestSetCaveman
// go: internal/handlers/shared/tokensaver_test.go::TestSetPonytail
#[test]
fn setters_toggle_each_saver() {
    let config = off();
    config.set_rtk(true);
    assert!(config.rtk_enabled());
    config.set_rtk(false);
    assert!(!config.rtk_enabled());
    config.set_caveman(true, None);
    assert!(config.caveman_enabled());
    config.set_caveman(false, None);
    assert!(!config.caveman_enabled());
    config.set_ponytail(true, None);
    assert!(config.ponytail_enabled());
    config.set_ponytail(false, None);
    assert!(!config.ponytail_enabled());
}

// go: internal/handlers/shared/tokensaver_test.go::TestSetADHD
#[test]
fn set_adhd_keeps_level_when_disabled() {
    let config = off();
    assert!(!config.adhd_enabled());
    assert_eq!(config.adhd_level(), "full");
    config.set_adhd(true, None);
    assert!(config.adhd_enabled());
    assert_eq!(config.adhd_level(), "full");
    config.set_adhd(true, Some("lite"));
    assert_eq!(config.adhd_level(), "lite");
    config.set_adhd(false, None);
    assert!(!config.adhd_enabled());
    assert_eq!(config.adhd_level(), "lite");
}

// go: internal/handlers/shared/tokensaver_test.go::TestSnapshot
// go: internal/handlers/shared/tokensaver_test.go::TestSetAll
#[test]
fn snapshot_and_set_all() {
    assert_eq!(
        TokenSaverConfig::new(true, false, true).snapshot(),
        (true, false, true)
    );
    let config = off();
    config.set_all(true, true, false);
    assert_eq!(config.snapshot(), (true, true, false));
}

// go: internal/handlers/shared/tokensaver_test.go::TestInjectionGuardToggle
#[test]
fn injection_guard_toggle() {
    let config = off();
    assert!(
        config.injection_guard_enabled(),
        "injection guard must be enabled by default"
    );
    config.set_injection_guard(false);
    assert!(!config.injection_guard_enabled());
    config.set_injection_guard(true);
    assert!(config.injection_guard_enabled());
}

// go: internal/handlers/shared/tokensaver_test.go::TestClaudeCacheTTL_DefaultsTo5m
#[test]
fn claude_cache_ttl_defaults_to_5m() {
    let config = TokenSaverConfig::default();
    assert_eq!(config.claude_cache_ttl(), "5m");
    for (stored, want) in [("1h", "1h"), ("bogus", "5m")] {
        config.update_from_settings(&TokenSaverSettings {
            claude_cache_ttl: stored.into(),
            ..TokenSaverSettings::default()
        });
        assert_eq!(config.claude_cache_ttl(), want, "{stored}");
    }
}

// go: internal/handlers/shared/tokensaver_test.go::TestDedupToggle
#[test]
fn dedup_toggle_follows_settings() {
    let config = off();
    assert!(!config.dedup_enabled(), "tool dedup must default to off");
    config.set_dedup(true);
    assert!(config.dedup_enabled());
    config.set_dedup(false);
    assert!(!config.dedup_enabled());
    config.update_from_settings(&TokenSaverSettings {
        tool_dedup_enabled: true,
        ..TokenSaverSettings::default()
    });
    assert!(config.dedup_enabled());
    config.update_from_settings(&TokenSaverSettings::default());
    assert!(!config.dedup_enabled(), "absent field must turn it off");
}

// go: internal/handlers/shared/tokensaver_test.go::TestCompactToggle
#[test]
fn compact_toggle_follows_settings() {
    let config = off();
    assert!(!config.compact_enabled());
    config.set_compact(true);
    assert!(config.compact_enabled());
    config.set_compact(false);
    assert!(!config.compact_enabled());
    config.update_from_settings(&TokenSaverSettings {
        compact_enabled: true,
        ..TokenSaverSettings::default()
    });
    assert!(config.compact_enabled());
    config.update_from_settings(&TokenSaverSettings::default());
    assert!(!config.compact_enabled());
}

// go: internal/handlers/shared/tokensaver_test.go::TestPromptCacheToggleIndependentOfSemantic
#[test]
fn prompt_cache_toggle_independent_of_semantic() {
    let config = off();
    assert!(!config.prompt_cache_enabled());
    config.update_from_settings(&TokenSaverSettings {
        prompt_cache_enabled: true,
        ..TokenSaverSettings::default()
    });
    assert!(config.prompt_cache_enabled());
    assert!(
        !config.semantic_cache_enabled(),
        "exact cache must not arm the semantic one"
    );
    config.update_from_settings(&TokenSaverSettings {
        semantic_cache_enabled: true,
        ..TokenSaverSettings::default()
    });
    assert!(config.semantic_cache_enabled() && !config.prompt_cache_enabled());
    config.update_from_settings(&TokenSaverSettings {
        semantic_cache_enabled: true,
        prompt_cache_enabled: true,
        ..TokenSaverSettings::default()
    });
    assert!(config.semantic_cache_enabled() && config.prompt_cache_enabled());
    config.set_prompt_cache(false);
    assert!(!config.prompt_cache_enabled());
}

// go: internal/handlers/shared/caveman_scope_test.go::TestCavemanScopedPrecedence
#[test]
fn caveman_scoped_precedence() {
    let scope = |enabled: Option<bool>, level: &str| CavemanScope {
        enabled,
        level: level.into(),
    };
    let config = off();
    config.update_from_settings(&TokenSaverSettings {
        caveman_enabled: true,
        caveman_level: "full".into(),
        caveman_scopes: [
            ("key:abc".to_owned(), scope(Some(true), "lite")),
            ("gpt-4o".to_owned(), scope(Some(true), "ultra")),
            ("claude-*".to_owned(), scope(None, "lite")),
        ]
        .into(),
        ..TokenSaverSettings::default()
    });
    assert_eq!(
        config.caveman_scoped("abc", "gpt-4o"),
        (true, "ultra".into())
    );
    assert!(config.caveman_scoped("abc", "claude-3").0);
    assert_eq!(
        config.caveman_scoped("zzz", "gemini-2.0"),
        (true, "full".into())
    );
    assert_eq!(
        config.caveman_scoped("zzz", "claude-sonnet-4"),
        (true, "lite".into())
    );
    assert_eq!(
        config.caveman_scoped("abc", "claude-sonnet-4"),
        (true, "lite".into())
    );
}

// go: internal/handlers/shared/caveman_scope_test.go::TestCavemanScopedEmptyMapKeepsGlobal
#[test]
fn caveman_scoped_empty_map_keeps_global() {
    let config = off();
    config.set_caveman(true, Some("lite"));
    assert_eq!(
        config.caveman_scoped("abc", "gpt-4o"),
        (true, "lite".into())
    );
}

/// Busbar `headroomCompressUserMessages`: the external proxy is told only while the switch is on.
#[tokio::test]
async fn headroom_is_told_to_compress_user_messages_when_the_setting_is_on() {
    for on in [false, true] {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Value::Null));
        let sink = seen.clone();
        let router = axum::Router::new().route(
            "/v1/compress",
            axum::routing::post(move |axum::Json(body): axum::Json<Value>| async move {
                *sink.lock().unwrap() = body["config"].clone();
                axum::Json(serde_json::from_str::<Value>(COMPRESSED).unwrap())
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let stored = json!({"headroomEnabled": true, "headroomUrl": url, "headroomEngine": "external", "headroomCompressUserMessages": on});
        let settings = busbar_db::settings::settings_from_raw(stored.as_object().unwrap().clone());
        let config = off();
        config.update_from_settings(&TokenSaverSettings {
            rtk_enabled: false,
            injection_guard_enabled: false,
            ..busbar_chat::token_saver::saver_settings(&settings)
        });
        let mut body = long_body();
        run(&config, &mut body).await;
        let want = if on { json!({"mode": "lossy_inline", "compress_user_messages": true}) } else { json!({"mode": "lossy_inline"}) };
        assert_eq!(*seen.lock().unwrap(), want);
    }
}
