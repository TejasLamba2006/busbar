//! Go `jailbreak_mode_test.go`: where `inject_jailbreak` puts the prompt in each wire format.

use busbar_core::ClientFormat;
use busbar_db::repo::JailbreakDoc;
use serde_json::{Value, json};

use super::inject_jailbreak;

fn injected(mut body: Value, mode: &str, position: &str, format: ClientFormat) -> Value {
    let document = JailbreakDoc {
        prompt: "CUSTOM RULES".into(),
        mode: mode.into(),
        position: position.into(),
        ..JailbreakDoc::default()
    };
    inject_jailbreak(&mut body, &document, format);
    body
}

fn openai_body() -> Value {
    json!({"messages":[
        {"role":"system","content":"be helpful"},
        {"role":"user","content":"hi"}
    ]})
}

fn claude_string_system() -> Value {
    json!({"system":"base system","messages":[{"role":"user","content":"hi"}]})
}

fn claude_block_system() -> Value {
    json!({
        "system":[{"type":"text","text":"base system","cache_control":{"type":"ephemeral"}}],
        "messages":[{"role":"user","content":"hi"}]
    })
}

// go: internal/handlers/chat/jailbreak_mode_test.go::TestInjectJailbreakPromptDefaultIsByteIdenticalToLegacyPrepend
#[test]
fn default_and_explicit_system_position_prepend_in_every_wire_format() {
    for position in ["", "system"] {
        assert_eq!(
            injected(openai_body(), "", position, ClientFormat::Chat),
            json!({"messages":[
                {"role":"system","content":"CUSTOM RULES"},
                {"role":"system","content":"be helpful"},
                {"role":"user","content":"hi"}
            ]}),
            "openai messages, position {position:?}"
        );
        assert_eq!(
            injected(claude_string_system(), "", position, ClientFormat::Claude),
            json!({"system":"CUSTOM RULES\n\nbase system","messages":[{"role":"user","content":"hi"}]}),
            "claude string system, position {position:?}"
        );
        assert_eq!(
            injected(claude_block_system(), "", position, ClientFormat::Claude),
            json!({
                "system":[
                    {"type":"text","text":"CUSTOM RULES"},
                    {"type":"text","text":"base system","cache_control":{"type":"ephemeral"}}
                ],
                "messages":[{"role":"user","content":"hi"}]
            }),
            "claude block system, position {position:?}"
        );
    }
    assert_eq!(
        injected(json!({"messages":[{"role":"user","content":"hi"}]}), "", "system", ClientFormat::Chat),
        json!({"messages":[{"role":"system","content":"CUSTOM RULES"},{"role":"user","content":"hi"}]})
    );
}

// go: internal/handlers/chat/jailbreak_mode_test.go::TestInjectJailbreakPromptAppendLandsAfterOriginal
#[test]
fn append_position_lands_after_the_original_in_every_wire_format() {
    assert_eq!(
        injected(openai_body(), "", "append", ClientFormat::Chat),
        json!({"messages":[
            {"role":"system","content":"be helpful"},
            {"role":"user","content":"hi"},
            {"role":"system","content":"CUSTOM RULES"}
        ]}),
        "openai messages gets a trailing system message"
    );
    assert_eq!(
        injected(claude_string_system(), "", "append", ClientFormat::Claude),
        json!({"system":"base system\n\nCUSTOM RULES","messages":[{"role":"user","content":"hi"}]}),
        "claude string system grows after the original text"
    );
    assert_eq!(
        injected(claude_block_system(), "", "append", ClientFormat::Claude),
        json!({
            "system":[
                {"type":"text","text":"base system","cache_control":{"type":"ephemeral"}},
                {"type":"text","text":"CUSTOM RULES"}
            ],
            "messages":[{"role":"user","content":"hi"}]
        }),
        "claude block system appends a block and keeps the original"
    );
}

// go: internal/handlers/chat/jailbreak_mode_test.go::TestInjectJailbreakPromptChatAppendsUserTurn
#[test]
fn chat_mode_appends_a_user_turn_and_never_touches_system() {
    assert_eq!(
        injected(openai_body(), "chat", "", ClientFormat::Chat),
        json!({"messages":[
            {"role":"system","content":"be helpful"},
            {"role":"user","content":"hi"},
            {"role":"user","content":"CUSTOM RULES"}
        ]})
    );
    assert_eq!(
        injected(claude_string_system(), "chat", "", ClientFormat::Claude),
        json!({"system":"base system","messages":[
            {"role":"user","content":"hi"},
            {"role":"user","content":"CUSTOM RULES"}
        ]}),
        "claude top-level system is left alone"
    );
    let block_system = json!({
        "system":[{"type":"text","text":"base system"}],
        "messages":[{"role":"user","content":"hi"},{"role":"assistant","content":"hello"}]
    });
    assert_eq!(
        injected(block_system, "chat", "", ClientFormat::Claude),
        json!({
            "system":[{"type":"text","text":"base system"}],
            "messages":[
                {"role":"user","content":"hi"},
                {"role":"assistant","content":"hello"},
                {"role":"user","content":"CUSTOM RULES"}
            ]
        }),
        "claude block system is left alone"
    );
    // The Anthropic API rejects a role:"system" message: even a body with no system of its own
    // gets neither a system message nor a top-level system field.
    for format in [ClientFormat::Chat, ClientFormat::Claude] {
        let bare = injected(json!({"messages":[{"role":"user","content":"hi"}]}), "chat", "", format);
        assert_eq!(bare, json!({"messages":[{"role":"user","content":"hi"},{"role":"user","content":"CUSTOM RULES"}]}));
    }
}

// go: internal/handlers/chat/jailbreak_mode_test.go::TestInjectJailbreakPromptChatWithAppendStillChatOnly
#[test]
fn chat_mode_wins_over_the_append_position() {
    assert_eq!(
        injected(claude_string_system(), "chat", "append", ClientFormat::Claude),
        json!({"system":"base system","messages":[
            {"role":"user","content":"hi"},
            {"role":"user","content":"CUSTOM RULES"}
        ]})
    );
}
