mod common;

use common::{Reply, call, fixture, spawn_mock};
use serde_json::{Value, json};

fn request(path: &str) -> Value {
    let base = json!({"model":"openai/gpt-4o", "template_params":{"name":"Ada"}});
    match path {
        "/chat/completions" | "/messages" => {
            let mut request = base;
            request["messages"] = json!([{"role":"user","content":"template://greeting"}]);
            request
        }
        "/responses" => {
            let mut request = base;
            request["input"] =
                json!([{ "type":"message", "role":"user", "content":"template://greeting" }]);
            request
        }
        _ => unreachable!(),
    }
}

fn content(body: &Value) -> &Value {
    let content = &body["messages"][0]["content"];
    content
        .as_array()
        .and_then(|blocks| blocks.first())
        .and_then(|block| block.get("text"))
        .unwrap_or(content)
}

fn assert_expanded(body: &Value) {
    assert_eq!(content(body), "Hello Ada!");
    assert!(body.get("template_params").is_none());
}

async fn exercise(path: &str, enabled: bool) {
    let upstream = spawn_mock(|_, _| Reply::ok("template route answered")).await;
    let f = fixture();
    f.upstream_conn("openai", "prompt-template-route", 1, &upstream.url);
    f.repo
        .save_prompt_template("greeting", "Hello {{name}}!", &[], None)
        .expect("save active template");
    if enabled {
        f.repo
            .update_settings_raw(&serde_json::Map::from_iter([(
                "promptTemplatesEnabled".into(),
                Value::Bool(true),
            )]))
            .expect("enable prompt templates");
    }

    let (status, _, response) = call(&f.app(), path, &request(path)).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{path}: {response}");
    let upstream_body = &upstream.bodies.lock()[0];
    if enabled {
        assert_expanded(upstream_body);
    } else {
        assert_eq!(content(upstream_body), "template://greeting");
        if path != "/messages" {
            assert_eq!(upstream_body["template_params"]["name"], "Ada");
        }
    }
}

// go: internal/handlers/chat/prompt_templates_test.go::TestExpandChatTemplatesExpandsFullContentMatch
#[tokio::test]
async fn active_prompt_templates_expand_for_chat_messages_and_responses_routes() {
    for path in ["/chat/completions", "/messages", "/responses"] {
        exercise(path, true).await;
    }
}

// go: internal/handlers/chat/prompt_templates_test.go::TestExpandChatTemplatesFlagOffLeavesBodyUntouched
#[tokio::test]
async fn disabled_prompt_templates_leave_chat_messages_and_responses_routes_unchanged() {
    for path in ["/chat/completions", "/messages", "/responses"] {
        exercise(path, false).await;
    }
}
