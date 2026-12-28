mod common;

use common::{Reply, call, chat, fixture, spawn_mock};
use busbar_chat::token_saver::{SaverRequest, apply_token_savers};
use busbar_tokensaver::{
    SystemPromptPair, SystemPromptPreset, SystemPromptPresetConfig, TokenSaverConfig,
    TokenSaverSettings,
};
use serde_json::{Value, json};

fn config() -> TokenSaverConfig {
    TokenSaverConfig::new(false, false, false)
}

/// Flattens whichever system-prompt shape was written, so assertions do not depend on key order.
fn first_system_text(body: &Value, claude_native: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if claude_native {
        match &body["system"] {
            Value::String(system) => parts.push(system.clone()),
            Value::Array(blocks) => parts.extend(
                blocks
                    .iter()
                    .filter_map(|block| block["text"].as_str().map(str::to_owned)),
            ),
            _ => {}
        }
    }
    for message in body["messages"].as_array().into_iter().flatten() {
        if matches!(message["role"].as_str(), Some("system" | "developer"))
            && let Some(text) = message["content"].as_str()
        {
            parts.push(text.to_owned());
        }
    }
    parts.join("\n\n")
}

fn roles(body: &Value) -> Vec<String> {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|message| message["role"].as_str().unwrap_or_default().to_owned())
        .collect()
}

async fn saved(config: &TokenSaverConfig, body: &mut Value, claude_native: bool) {
    apply_token_savers(
        config,
        body,
        SaverRequest {
            claude_native,
            ..SaverRequest::default()
        },
    )
    .await;
}

// go: internal/handlers/chat/fallback_system_prompt_test.go::TestApplyTokenSavers_SystemPromptPrefixSuffix
#[tokio::test]
async fn apply_token_savers_system_prompt_prefix_suffix() {
    let cases = [
        (
            "chat body gets prefix head and suffix tail",
            json!({"messages":[{"role":"system","content":"base"},{"role":"user","content":"hi"}]}),
            "HEAD",
            "TAIL",
            false,
            true,
            true,
        ),
        (
            "claude body writes the top-level system field",
            json!({"system":"base","messages":[{"role":"user","content":"hi"}]}),
            "HEAD",
            "TAIL",
            true,
            true,
            true,
        ),
        (
            "prefix only",
            json!({"messages":[{"role":"user","content":"hi"}]}),
            "HEAD",
            "",
            false,
            true,
            false,
        ),
        (
            "suffix only",
            json!({"messages":[{"role":"user","content":"hi"}]}),
            "",
            "TAIL",
            false,
            false,
            true,
        ),
    ];
    for (name, mut body, prefix, suffix, claude_native, want_start, want_end) in cases {
        let config = config();
        config.set_system_prompt(true, prefix, suffix);
        saved(&config, &mut body, claude_native).await;
        let system = first_system_text(&body, claude_native);
        assert!(
            !system.is_empty(),
            "{name}: no system prompt written into {body}"
        );
        if want_start {
            assert!(
                system.starts_with(prefix),
                "{name}: {system:?} must start with {prefix:?}"
            );
        }
        if want_end {
            assert!(
                system.ends_with(suffix),
                "{name}: {system:?} must end with {suffix:?}"
            );
        }
    }
}

// go: internal/handlers/chat/fallback_system_prompt_test.go::TestApplyTokenSavers_SystemPromptDisabled
#[tokio::test]
async fn apply_token_savers_system_prompt_disabled() {
    let config = config();
    config.set_system_prompt(false, "HEAD", "TAIL");
    let original = json!({"messages":[{"role":"user","content":"hi"}]});
    let mut body = original.clone();
    saved(&config, &mut body, false).await;
    assert_eq!(body, original, "disabled system prompt changed the body");
}

// go: internal/handlers/chat/fallback_system_prompt_test.go::TestApplyTokenSavers_SystemPromptEmptySlots
#[tokio::test]
async fn apply_token_savers_system_prompt_empty_slots() {
    let config = config();
    config.set_system_prompt(true, "", "");
    let original = json!({"messages":[{"role":"user","content":"hi"}]});
    let mut body = original.clone();
    saved(&config, &mut body, false).await;
    assert_eq!(
        body, original,
        "empty prefix and suffix must leave the body alone"
    );
}

// go: internal/handlers/chat/fallback_prompt_presets_test.go::TestApplyTokenSavers_CustomPromptPresets
#[tokio::test]
async fn apply_token_savers_custom_prompt_presets() {
    let pairs = vec![SystemPromptPair {
        user: "EX USER".into(),
        assistant: "EX ASSISTANT".into(),
    }];
    for (name, pairs, want) in [
        (
            "preset pairs lead the conversation",
            pairs,
            vec!["system", "user", "assistant", "user"],
        ),
        (
            "preset without pairs keeps the legacy shape",
            Vec::new(),
            vec!["system", "user"],
        ),
    ] {
        let config = config();
        config.update_from_settings(&TokenSaverSettings {
            system_prompt_enabled: true,
            system_prompt_prefix: "SYS".into(),
            system_prompt_presets: Some(SystemPromptPresetConfig {
                active: "Default".into(),
                presets: vec![SystemPromptPreset {
                    name: "Default".into(),
                    system: "SYS".into(),
                    pairs: pairs.clone(),
                }],
            }),
            ..TokenSaverSettings::default()
        });
        let mut body = json!({"messages":[{"role":"user","content":"hi"}]});
        saved(&config, &mut body, false).await;
        assert_eq!(roles(&body), want, "{name}: {body}");
        let rendered = body.to_string();
        if pairs.is_empty() {
            assert!(
                !rendered.contains("EX USER"),
                "{name}: a preset without pairs must not prepend example turns: {rendered}"
            );
        } else {
            let (example, original) = (rendered.find("EX USER"), rendered.find(r#""hi""#));
            assert!(
                example.is_some() && example < original,
                "{name}: example turns must lead the original messages: {rendered}"
            );
        }
    }
}

const GLOBAL_PROMPT_SETTINGS: &str = r#"{"systemPromptEnabled":true,"systemPromptPrefix":"GLOBAL PREFIX","systemPromptSuffix":"GLOBAL SUFFIX"}"#;

fn system_text_of_sent(body: &Value) -> String {
    first_system_text(body, false)
}

// go: internal/handlers/chat/combo_custom_prompt_test.go::TestComboCustomPrompt_InjectedWhenSet
#[tokio::test]
async fn combo_custom_prompt_injected_when_set() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.raw_settings(GLOBAL_PROMPT_SETTINGS);
    f.upstream_conn("openai", "conn-custom-prompt", 1, &upstream.url);
    f.repo
        .create_combo(
            "cp1",
            "combo-with-prompt",
            Some("fallback"),
            r#"["openai/gpt-4o"]"#,
            "CUSTOM SYSTEM PROMPT",
            "",
        )
        .expect("combo");
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("combo-with-prompt")).await;
    assert_eq!(status, 200, "{body}");
    let sent = upstream.bodies.lock()[0].to_string();
    assert!(
        sent.contains("CUSTOM SYSTEM PROMPT"),
        "combo custom prompt not injected into body: {sent}"
    );
    assert!(
        !sent.contains("GLOBAL PREFIX") && !sent.contains("GLOBAL SUFFIX"),
        "global system prompt should be skipped when combo custom prompt is set: {sent}"
    );
}

// go: internal/handlers/chat/combo_custom_prompt_test.go::TestComboCustomPrompt_FallsBackToGlobal
#[tokio::test]
async fn combo_custom_prompt_falls_back_to_global() {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let f = fixture();
    f.raw_settings(GLOBAL_PROMPT_SETTINGS);
    f.upstream_conn("openai", "conn-custom-prompt", 1, &upstream.url);
    f.repo
        .create_combo(
            "cp2",
            "combo-no-prompt",
            Some("fallback"),
            r#"["openai/gpt-4o"]"#,
            "",
            "",
        )
        .expect("combo");
    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("combo-no-prompt")).await;
    assert_eq!(status, 200, "{body}");
    let sent: Value = upstream.bodies.lock()[0].clone();
    let system = system_text_of_sent(&sent);
    assert!(
        system.contains("GLOBAL PREFIX"),
        "global prefix not applied as fallback: {sent}"
    );
    assert!(
        system.contains("GLOBAL SUFFIX"),
        "global suffix not applied as fallback: {sent}"
    );
    assert!(
        !system.contains("CUSTOM SYSTEM PROMPT"),
        "combo custom prompt should not appear when not set: {system:?}"
    );
}
