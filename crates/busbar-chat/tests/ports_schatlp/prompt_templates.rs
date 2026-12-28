//! Go `prompt_templates_test.go`.

use busbar_chat::prompt_templates::{enabled, expand};
use serde_json::{Map, Value, json};

use crate::common::{Fixture, call, fixture};

const ENV: &str = "9ROUTER_PROMPT_TEMPLATES";

/// The env switch is process-wide: tests that set it take this lock.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct EnvGuard {
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl EnvGuard {
    fn lock() -> Self {
        let lock = ENV_LOCK.blocking_lock();
        unsafe { std::env::remove_var(ENV) };
        Self { _lock: lock }
    }
    async fn lock_async() -> Self {
        let lock = ENV_LOCK.lock().await;
        unsafe { std::env::remove_var(ENV) };
        Self { _lock: lock }
    }
    fn set(&self, value: &str) {
        unsafe { std::env::set_var(ENV, value) };
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        unsafe { std::env::remove_var(ENV) };
    }
}

fn save(f: &Fixture, slug: &str, content: &str) {
    f.repo
        .save_prompt_template(slug, content, &[], None)
        .expect("save template");
}

/// Go `expandChatTemplates`: the settings flag and the env override decide, then the body expands.
fn expand_chat_templates(f: &Fixture, body: &str) -> Result<Value, String> {
    let mut value: Value = serde_json::from_str(body).expect("body json");
    let settings = busbar_db::settings::get_settings(&f.db).ok();
    expand(&mut value, &f.repo, enabled(settings.as_ref()))?;
    Ok(value)
}

fn set_settings_flag(f: &Fixture, on: bool) {
    f.repo
        .update_settings_raw(&Map::from_iter([(
            "promptTemplatesEnabled".to_owned(),
            Value::Bool(on),
        )]))
        .expect("settings");
}

fn chat_body(model: &str, content: &str) -> Value {
    json!({"model": model, "stream": false, "messages": [{"role": "user", "content": content}]})
}

fn error_of(body: &str) -> (String, String) {
    let value: Value = serde_json::from_str(body).expect("error json");
    let code = match &value["error"]["code"] {
        Value::String(code) => code.clone(),
        Value::Number(_) => "400".to_owned(),
        _ => String::new(),
    };
    (code, value["error"]["message"].as_str().unwrap_or_default().to_owned())
}

// go: internal/handlers/chat/prompt_templates_test.go::TestExpandChatTemplatesEnvWinsOverSettings
#[test]
fn env_wins_over_settings() {
    let env = EnvGuard::lock();
    let f = fixture();
    save(&f, "greeting", "Hello {{name}}!");
    let body = r#"{"model":"m","messages":[{"role":"user","content":"template://greeting"}],"template_params":{"name":"Ada"}}"#;
    let original: Value = serde_json::from_str(body).unwrap();

    set_settings_flag(&f, true);
    let out = expand_chat_templates(&f, body).expect("settings-on expansion");
    assert_eq!(out["messages"][0]["content"], "Hello Ada!", "{out}");

    env.set("0");
    assert_eq!(expand_chat_templates(&f, body).unwrap(), original, "env falsy wins over settings on");

    set_settings_flag(&f, false);
    env.set("1");
    let out = expand_chat_templates(&f, body).expect("env-truthy expansion");
    assert_eq!(out["messages"][0]["content"], "Hello Ada!", "{out}");
}

// go: internal/handlers/chat/prompt_templates_test.go::TestExpandChatTemplatesUnknownSlug
#[test]
fn unknown_slug_is_a_400_naming_the_slug() {
    let env = EnvGuard::lock();
    env.set("1");
    let f = fixture();
    let err = expand_chat_templates(
        &f,
        r#"{"model":"m","messages":[{"role":"user","content":"template://nope"}]}"#,
    )
    .unwrap_err();
    assert_eq!(err, "Unknown template: nope");
}

// go: internal/handlers/chat/prompt_templates_test.go::TestExpandChatTemplatesLeavesPartialMatches
#[test]
fn partial_matches_are_left_alone() {
    let env = EnvGuard::lock();
    env.set("1");
    let f = fixture();
    let body = r#"{"model":"m","messages":[{"role":"user","content":"see template://greeting for details"}]}"#;
    let original: Value = serde_json::from_str(body).unwrap();
    assert_eq!(expand_chat_templates(&f, body).unwrap(), original);
}

// go: internal/handlers/chat/prompt_templates_test.go::TestExpandChatTemplatesMissingParamIs400
#[test]
fn a_missing_param_is_a_400_listing_the_slots_sorted() {
    let env = EnvGuard::lock();
    env.set("1");
    let f = fixture();
    save(&f, "greeting", "Hello {{name}} from {{city}}");
    let err = expand_chat_templates(
        &f,
        r#"{"model":"m","messages":[{"role":"user","content":"template://greeting"}],"template_params":{"name":"Ada"}}"#,
    )
    .unwrap_err();
    assert_eq!(err, "Missing template parameters: city");
    let err = expand_chat_templates(
        &f,
        r#"{"model":"m","messages":[{"role":"user","content":"template://greeting"}]}"#,
    )
    .unwrap_err();
    assert_eq!(err, "Missing template parameters: city, name");
}

// go: internal/handlers/chat/prompt_templates_test.go::TestExpandChatTemplatesSinglePass
#[test]
fn inserted_values_are_data_and_never_rescanned() {
    let env = EnvGuard::lock();
    env.set("1");
    let f = fixture();
    save(&f, "t", "Value: {{a}}");
    let out = expand_chat_templates(
        &f,
        r#"{"model":"m","messages":[{"role":"user","content":"template://t"}],"template_params":{"a":"{{b}}","b":"gotcha"}}"#,
    )
    .expect("single pass");
    let text = out.to_string();
    assert!(text.contains("Value: {{b}}") && !text.contains("gotcha"), "{text}");
}

// go: internal/handlers/chat/prompt_templates_test.go::TestExpandChatTemplatesParamsValidation
#[test]
fn template_params_shape_is_validated() {
    let env = EnvGuard::lock();
    env.set("1");
    let f = fixture();
    save(&f, "greeting", "Hello {{name}}");
    for (name, params, want) in [
        ("non-object", r#""template_params":"x""#, "template_params: Expected an object of string values"),
        ("array", r#""template_params":["x"]"#, "template_params: Expected an object of string values"),
        ("null", r#""template_params":null"#, "template_params: Expected an object of string values"),
        ("number value", r#""template_params":{"name":5}"#, "template_params.name: Expected a string"),
    ] {
        let body = format!(
            r#"{{"model":"m","messages":[{{"role":"user","content":"template://greeting"}}],{params}}}"#
        );
        assert_eq!(expand_chat_templates(&f, &body).unwrap_err(), want, "{name}");
    }
}

// go: internal/handlers/chat/prompt_templates_test.go::TestExpandChatTemplatesNonStringContentUntouched
#[test]
fn block_array_content_is_never_expanded() {
    let env = EnvGuard::lock();
    env.set("1");
    let f = fixture();
    let body = r#"{"model":"m","messages":[{"role":"user","content":[{"type":"text","text":"template://greeting"}]}]}"#;
    let original: Value = serde_json::from_str(body).unwrap();
    assert_eq!(expand_chat_templates(&f, body).unwrap(), original);
}

async fn unknown_template_rejected(path: &str) {
    let env = EnvGuard::lock_async().await;
    env.set("1");
    let f = fixture();
    let (status, _, body) = call(&f.app(), path, &chat_body("m1", "template://nope")).await;
    assert_eq!(status.as_u16(), 400, "{body}");
    assert_eq!(
        error_of(&body),
        ("invalid_template".to_owned(), "Unknown template: nope".to_owned())
    );
}

// go: internal/handlers/chat/prompt_templates_test.go::TestHandleChatCompletionsUnknownTemplateRejected
#[tokio::test]
async fn chat_completions_rejects_an_unknown_template() {
    unknown_template_rejected("/chat/completions").await;
}

// go: internal/handlers/chat/prompt_templates_test.go::TestHandleMessagesUnknownTemplateRejected
#[tokio::test]
async fn messages_rejects_an_unknown_template() {
    unknown_template_rejected("/messages").await;
}

// go: internal/handlers/chat/prompt_templates_test.go::TestHandleChatCompletionsFlagOffPassthrough
#[tokio::test]
async fn flag_off_requests_are_not_refused_as_template_errors() {
    let _env = EnvGuard::lock_async().await;
    let f = fixture();
    let (_, _, body) = call(
        &f.app(),
        "/chat/completions",
        &chat_body("no-such-model-xyz", "template://nope"),
    )
    .await;
    let (code, message) = error_of(&body);
    assert!(
        code != "invalid_template" && message != "Unknown template: nope",
        "flag-off request answered a template error: {body}"
    );
}
