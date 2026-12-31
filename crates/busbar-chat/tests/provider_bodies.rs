//! Bodies a provider refuses or bills in full, seen on the wire. Found by sending the same
//! requests through Busbar 1 and Busbar 2.

mod common;
use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};

/// The body the upstream receives for `body`, sent to `path` with the model `provider/model`.
async fn sent(provider: &str, model: &str, path: &str, mut body: Value) -> Value {
    let upstream = spawn_mock(|_, _| Reply::ok("ok")).await;
    let fixture = fixture();
    let data = json!({"apiKey": "sk-fake", "baseUrl": upstream.url, "allowPrivateNetworking": true});
    fixture.insert_conn(provider, "c", 0, &data.to_string());
    body["model"] = json!(format!("{provider}/{model}"));
    call(&fixture.app(), path, &body).await;
    let bodies = upstream.bodies.lock();
    bodies.first().cloned().unwrap_or_else(|| panic!("{provider}/{model}: nothing was sent"))
}

fn hi() -> Value {
    json!([{"role": "user", "content": "hi"}])
}

#[tokio::test]
async fn github_claude_gets_the_tool_choice_as_an_object() {
    let tools = json!([{"name": "run", "description": "Run it", "input_schema": {"type": "object", "properties": {}}}]);
    for (choice, want) in [
        (json!({"type": "auto"}), json!({"type": "auto"})),
        (json!({"type": "none"}), json!({"type": "none"})),
        // Opus 5.5 takes no forced tool.
        (json!({"type": "tool", "name": "run"}), json!({"type": "auto"})),
        (
            json!({"type": "any", "disable_parallel_tool_use": true}),
            json!({"type": "auto", "disable_parallel_tool_use": true}),
        ),
    ] {
        let body = json!({"max_tokens": 900, "messages": hi(), "tools": tools, "tool_choice": choice});
        let sent = sent("github", "claude-opus-5.5", "/messages", body).await;
        assert_eq!(sent["tool_choice"], want, "{choice}");
    }
}

#[tokio::test]
async fn claude_before_4_6_gets_a_thinking_budget_in_place_of_adaptive() {
    for (provider, model) in [
        ("anthropic", "claude-sonnet-4-5-20250929"),
        ("anthropic", "claude-opus-4-5"),
        ("anthropic", "claude-haiku-4-5"),
        ("github", "claude-sonnet-4.5"),
    ] {
        for (effort, budget) in [("low", 1_024), ("high", 24_576)] {
            let body = json!({"max_tokens": 8_000, "messages": hi(), "thinking": {"type": "adaptive"}, "output_config": {"effort": effort}});
            let sent = sent(provider, model, "/messages", body).await;
            assert_eq!(sent["thinking"], json!({"type": "enabled", "budget_tokens": budget}), "{model} {effort}");
            assert!(sent["max_tokens"].as_i64() > Some(budget), "{model} {effort}: {sent}");
            assert!(sent.get("output_config").is_none(), "{model} {effort}: {sent}");
        }
    }
    // The highest effort stays within the 64,000 tokens the model can write.
    let body = json!({"max_tokens": 8_000, "messages": hi(), "thinking": {"type": "adaptive"}, "output_config": {"effort": "max"}});
    let sent_max = sent("anthropic", "claude-sonnet-4-5-20250929", "/messages", body).await;
    assert_eq!((&sent_max["max_tokens"], &sent_max["thinking"]["budget_tokens"]), (&json!(64_000), &json!(62_976)));
    let body = json!({"max_tokens": 8_000, "messages": hi(), "thinking": {"type": "adaptive"}, "output_config": {"effort": "high"}});
    let newer = sent("anthropic", "claude-sonnet-4-6", "/messages", body).await;
    assert_eq!(newer["thinking"], json!({"type": "adaptive"}));
    assert_eq!(newer["output_config"], json!({"effort": "high"}));
}

#[tokio::test]
async fn deepseek_gets_a_reasoning_text_on_every_answer_from_all_clients() {
    let messages = json!([
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "run", "input": {}}]},
        {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "ok"}]}
    ]);
    let schema = json!({"type": "object", "properties": {}});
    let claude = json!({"max_tokens": 900, "messages": messages, "tools": [{"name": "run", "input_schema": schema}]});
    let responses = json!({"tools": [{"type": "function", "name": "run", "parameters": schema}], "input": [
        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]},
        {"type": "function_call", "call_id": "call_1", "name": "run", "arguments": "{}"},
        {"type": "function_call_output", "call_id": "call_1", "output": "ok"}
    ]});
    for provider in ["openrouter", "openai-compatible-chat-x"] {
        for (path, body) in [("/messages", &claude), ("/responses", &responses)] {
            let sent = sent(provider, "deepseek-v4-pro", path, body.clone()).await;
            assert_eq!(sent["messages"][1]["role"], "assistant", "{provider} {path}: {sent}");
            assert_eq!(sent["messages"][1]["reasoning_content"], " ", "{provider} {path}: {sent}");
        }
    }
    // The client's own thinking text goes on as it is.
    let mut own = claude.clone();
    let thinking = json!({"type": "thinking", "thinking": "Run it.", "signature": "s"});
    own["messages"][1]["content"].as_array_mut().expect("blocks").insert(0, thinking);
    let sent = sent("openrouter", "deepseek-v4-pro", "/messages", own).await;
    assert_eq!(sent["messages"][1]["reasoning_content"], "Run it.");
}

#[tokio::test]
async fn the_highest_effort_is_one_the_model_has() {
    let ask = |path: &str, effort: &str| match path {
        "/messages" => json!({"max_tokens": 900, "messages": hi(), "thinking": {"type": "adaptive"}, "output_config": {"effort": effort}}),
        "/responses" => json!({"input": "hi", "reasoning": {"effort": effort}}),
        _ => json!({"messages": hi(), "reasoning_effort": effort}),
    };
    for path in ["/chat/completions", "/responses", "/messages"] {
        for effort in ["xhigh", "max"] {
            for model in ["gemini-4-argon", "gemini-2.5-pro"] {
                let sent = sent("gemini", model, path, ask(path, effort)).await;
                assert_eq!(sent["reasoning_effort"], "high", "{model} {path} {effort}");
            }
        }
    }
    for (provider, model, want) in [
        ("openai", "gpt-6-luna", "xhigh"),
        ("openrouter", "anthropic/claude-opus-5.5", "max"),
        ("openrouter", "deepseek/deepseek-v4-pro", "max"),
    ] {
        let sent = sent(provider, model, "/messages", ask("/messages", "max")).await;
        assert_eq!(sent["reasoning_effort"], want, "{provider}/{model}");
    }
}

#[tokio::test]
async fn claude_caches_the_conversation_of_a_chat_or_responses_client() {
    let schema = json!({"type": "object", "properties": {}});
    let chat = json!({
        "messages": [
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": "one"},
            {"role": "assistant", "content": "two"},
            {"role": "user", "content": "three"}
        ],
        "tools": [{"type": "function", "function": {"name": "run", "parameters": schema}}]
    });
    let responses = json!({
        "instructions": "Be brief.",
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "one"}]},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "two"}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "three"}]}
        ],
        "tools": [{"type": "function", "name": "run", "parameters": schema}]
    });
    for (path, body) in [("/chat/completions", chat), ("/responses", responses)] {
        let sent = sent("github", "claude-opus-5.5", path, body).await;
        let mark = json!({"type": "ephemeral"});
        assert_eq!(sent["system"], json!([{"type": "text", "text": "Be brief.", "cache_control": mark}]), "{path}");
        assert_eq!(sent["tools"][0]["cache_control"], mark, "{path}");
        assert_eq!(sent["messages"][1]["content"][0]["cache_control"], mark, "{path}: {sent}");
        assert_eq!(sent.to_string().matches("cache_control").count(), 3, "{path}: {sent}");
    }
}
