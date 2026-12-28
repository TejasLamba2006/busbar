use std::sync::LazyLock;

use busbar_db::{repo::Repo, settings::SettingsData};
use regex::Regex;
use serde_json::{Map, Value};

const TEMPLATE_MARKER: &str = "template://";
const PROMPT_TEMPLATES_ENV: &str = "BUSBAR_PROMPT_TEMPLATES";
/// The name the 9Router builds read; the Busbar one wins.
const PROMPT_TEMPLATES_OLD_ENV: &str = "9ROUTER_PROMPT_TEMPLATES";
const PROMPT_TEMPLATES_UPSTREAM_ENV: &str = "OMNIROUTE_PROMPT_TEMPLATES";

static TEMPLATE_REF: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^template://([A-Za-z0-9][A-Za-z0-9._-]*)$").expect("template reference pattern")
});
static TEMPLATE_SLOT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\{\{\s*([A-Za-z_][A-Za-z0-9_]*)\s*\}\}").expect("template slot pattern")
});

pub fn enabled(settings: Option<&SettingsData>) -> bool {
    for name in [PROMPT_TEMPLATES_ENV, PROMPT_TEMPLATES_OLD_ENV, PROMPT_TEMPLATES_UPSTREAM_ENV] {
        if let Ok(value) = std::env::var(name)
            && !value.is_empty()
        {
            return matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            );
        }
    }
    settings.is_some_and(|settings| settings.prompt_templates_enabled)
}

pub fn expand(body: &mut Value, repo: &Repo, enabled: bool) -> Result<(), String> {
    if !enabled {
        return Ok(());
    }
    let Some(object) = body.as_object() else {
        return Ok(());
    };

    let mut message_hits = Vec::new();
    if let Some(messages) = object.get("messages").and_then(Value::as_array) {
        for (index, message) in messages.iter().enumerate() {
            if let Some(reference) = message
                .get("content")
                .and_then(Value::as_str)
                .and_then(template_slug)
            {
                message_hits.push((index, reference.to_owned()));
            }
        }
    }

    let mut input_hits = Vec::new();
    if let Some(input) = object.get("input") {
        match input {
            Value::String(content) => {
                if let Some(reference) = template_slug(content) {
                    input_hits.push((None, reference.to_owned()));
                }
            }
            Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    if let Some(reference) = item
                        .get("content")
                        .and_then(Value::as_str)
                        .and_then(template_slug)
                    {
                        input_hits.push((Some(index), reference.to_owned()));
                    }
                }
            }
            _ => {}
        }
    }

    if message_hits.is_empty() && input_hits.is_empty() {
        return Ok(());
    }

    let params = template_params(object.get("template_params"))?;
    let mut expanded_messages = Vec::with_capacity(message_hits.len());
    for (index, slug) in message_hits {
        expanded_messages.push((index, render_template(repo, &slug, &params)?));
    }
    let mut expanded_inputs = Vec::with_capacity(input_hits.len());
    for (index, slug) in input_hits {
        expanded_inputs.push((index, render_template(repo, &slug, &params)?));
    }

    if let Some(messages) = body
        .get_mut("messages")
        .and_then(Value::as_array_mut)
    {
        for (index, content) in expanded_messages {
            messages[index]["content"] = Value::String(content);
        }
    }
    if let Some(input) = body.get_mut("input") {
        match input {
            Value::String(content) => {
                if let Some((None, expanded)) = expanded_inputs.first() {
                    *content = expanded.clone();
                }
            }
            Value::Array(items) => {
                for (index, content) in expanded_inputs {
                    if let Some(index) = index {
                        items[index]["content"] = Value::String(content);
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(object) = body.as_object_mut() {
        object.remove("template_params");
    }
    Ok(())
}

fn template_slug(content: &str) -> Option<&str> {
    if !content.starts_with(TEMPLATE_MARKER) {
        return None;
    }
    TEMPLATE_REF
        .captures(content)
        .and_then(|captures| captures.get(1))
        .map(|slug| slug.as_str())
}

fn template_params(value: Option<&Value>) -> Result<Map<String, Value>, String> {
    let Some(value) = value else {
        return Ok(Map::new());
    };
    let Some(params) = value.as_object() else {
        return Err("template_params: Expected an object of string values".into());
    };
    for (key, value) in params {
        if !value.is_string() {
            return Err(format!("template_params.{key}: Expected a string"));
        }
    }
    Ok(params.clone())
}

fn render_template(repo: &Repo, slug: &str, params: &Map<String, Value>) -> Result<String, String> {
    let template = repo
        .get_active_prompt_template(slug)
        .ok()
        .flatten()
        .map(|template| template.content)
        .filter(|content| !content.is_empty())
        .ok_or_else(|| format!("Unknown template: {slug}"))?;
    let mut missing = std::collections::BTreeSet::new();
    let mut result = String::with_capacity(template.len());
    let mut end = 0;
    for captures in TEMPLATE_SLOT.captures_iter(&template) {
        let slot = captures.get(0).expect("matched template slot");
        let name = captures.get(1).expect("captured template variable").as_str();
        result.push_str(&template[end..slot.start()]);
        if let Some(value) = params.get(name).and_then(Value::as_str) {
            result.push_str(value);
        } else {
            missing.insert(name);
            result.push_str(slot.as_str());
        }
        end = slot.end();
    }
    result.push_str(&template[end..]);
    if !missing.is_empty() {
        return Err(format!(
            "Missing template parameters: {}",
            missing.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    Ok(result)
}
