//! Codex tool namespaces on wires that only know flat function names.
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// What a Responses client declared about its tools, kept to replay the calls in its own terms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientTools {
    /// Names carrying freeform custom-tool input.
    pub custom: Vec<String>,
    /// Wire name to the `(namespace, name)` the client declared.
    pub namespaced: BTreeMap<String, (String, String)>,
}

/// Wire names of the declared `(namespace, name)` pairs.
#[derive(Default)]
pub(super) struct Namespaces(BTreeMap<(String, String), String>);

impl Namespaces {
    /// A name only one tool declares goes out as it is; a shared one gets a stable alias per
    /// namespace, so two servers offering `search` stay two tools.
    pub(super) fn of(tools: &[Value]) -> Self {
        let (mut plain, mut pairs) = (Vec::new(), Vec::new());
        for tool in tools {
            collect(tool, None, &mut plain, &mut pairs);
        }
        let wire = |pair: &(String, String)| {
            let shared = plain.contains(&pair.1)
                || pairs.iter().any(|other| other.1 == pair.1 && other.0 != pair.0);
            if shared { alias(pair) } else { pair.1.clone() }
        };
        Self(pairs.iter().map(|pair| (pair.clone(), wire(pair))).collect())
    }

    /// The wire name of `name`; `None` when that namespace declares no such tool.
    pub(super) fn wire(&self, namespace: &str, name: &str) -> Option<&str> {
        self.0.get(&(namespace.to_owned(), name.to_owned())).map(String::as_str)
    }

    pub(super) fn into_wire_names(self) -> BTreeMap<String, (String, String)> {
        self.0.into_iter().map(|(pair, wire)| (wire, pair)).collect()
    }
}

/// The non-blank namespace of a declaration, call or choice.
pub(super) fn namespace_of(item: &Value, key: &str) -> Option<String> {
    item.get(key)
        .and_then(Value::as_str)
        .filter(|namespace| !namespace.trim().is_empty())
        .map(str::to_owned)
}

/// The declared name without the `functions.` spelling some clients add.
pub(super) fn bare_name(tool: &Value) -> &str {
    let raw = tool
        .get("name")
        .or_else(|| tool.pointer("/function/name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    raw.strip_prefix("functions.").unwrap_or(raw)
}

/// The tools of a `namespace` group, whichever key carries them.
pub(super) fn children(group: &Value) -> impl Iterator<Item = &Value> {
    ["tools", "functions", "items"]
        .into_iter()
        .filter_map(|key| group.get(key).and_then(Value::as_array))
        .flatten()
}

fn collect(tool: &Value, namespace: Option<&str>, plain: &mut Vec<String>, pairs: &mut Vec<(String, String)>) {
    if tool.get("type").and_then(Value::as_str) == Some("namespace") {
        let own = namespace_of(tool, "name");
        for child in children(tool) {
            collect(child, own.as_deref().or(namespace), plain, pairs);
        }
        return;
    }
    let name = bare_name(tool);
    if name.trim().is_empty() {
        return;
    }
    match namespace {
        Some(namespace) => pairs.push((namespace.to_owned(), name.to_owned())),
        None => plain.push(name.to_owned()),
    }
}

/// At most 56 characters of `[A-Za-z0-9_-]`, the same for the same pair on every turn.
fn alias((namespace, name): &(String, String)) -> String {
    let label: String = name
        .chars()
        .take(28)
        .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') { ch } else { '_' })
        .collect();
    let digest = Sha256::digest(json!([namespace, name]).to_string());
    let hash: String = digest[..12].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("ns_{label}_{hash}")
}

#[cfg(test)]
mod tests {
    use super::super::{ResponsesTranslator, chat_response_to_responses_for, responses_to_chat_request};
    use super::*;
    use crate::StreamTranslator;
    use busbar_core::sse::SseEvent;

    fn request(body: Value) -> (Value, ClientTools) {
        let converted = responses_to_chat_request(body.to_string().as_bytes()).unwrap();
        (serde_json::from_slice(&converted.body).unwrap(), ClientTools { custom: converted.custom_tool_names, namespaced: converted.namespaced })
    }

    fn names(body: &Value) -> Vec<String> {
        body["tools"].as_array().unwrap().iter().map(|tool| tool["function"]["name"].as_str().unwrap().to_owned()).collect()
    }

    fn call(name: &str, arguments: &str) -> Value {
        json!({"index":0,"id":"call_1","type":"function","function":{"name":name,"arguments":arguments}})
    }

    /// The item the client receives for a call to `name`, from a JSON answer and from a stream.
    fn replayed(tools: &ClientTools, name: &str, arguments: &str) -> Value {
        let answer = json!({"id":"c","choices":[{"index":0,"message":{"role":"assistant","tool_calls":[call(name, arguments)]},"finish_reason":"tool_calls"}]});
        let whole: Value = serde_json::from_slice(&chat_response_to_responses_for(answer.to_string().as_bytes(), tools).unwrap()).unwrap();
        let mut stream = ResponsesTranslator::new("m", false);
        stream.set_client_tools(tools);
        let chunk = json!({"id":"c","choices":[{"index":0,"delta":{"tool_calls":[call(name, arguments)]},"finish_reason":"tool_calls"}]});
        let mut events = stream.feed(SseEvent::data(chunk.to_string()));
        events.extend(stream.finish());
        let items: Vec<Value> = events
            .iter()
            .filter_map(|event| serde_json::from_str::<Value>(&event.data).ok())
            .filter(|event| event["type"].as_str().is_some_and(|kind| kind.starts_with("response.output_item.")))
            .map(|event| event["item"].clone())
            .collect();
        assert_eq!(items[0].get("namespace"), items[1].get("namespace"), "added and done name the same tool");
        assert_eq!(items[0]["name"], items[1]["name"]);
        assert_eq!(items[1]["name"], whole["output"][0]["name"]);
        assert_eq!(items[1].get("namespace"), whole["output"][0].get("namespace"));
        whole["output"][0].clone()
    }

    #[test]
    fn a_namespaced_call_comes_back_under_its_namespace() {
        let (body, tools) = request(json!({"input":[
            {"type":"additional_tools","role":"developer","tools":[{"type":"namespace","name":"functions","tools":[{"type":"custom","name":"exec"}]}]},
            {"role":"user","content":"hi"}],
            "tools":[{"type":"namespace","name":"collaboration","tools":[{"type":"function","name":"spawn_agent"}]},{"type":"function","name":"plain"}]}));
        assert_eq!(names(&body), ["spawn_agent", "plain", "exec"]);
        let spawn = replayed(&tools, "spawn_agent", r#"{"message":"x"}"#);
        assert_eq!((&spawn["type"], &spawn["namespace"]), (&json!("function_call"), &json!("collaboration")));
        let exec = replayed(&tools, "exec", r#"{"input":"text(1);"}"#);
        assert_eq!((&exec["type"], &exec["namespace"], &exec["input"]), (&json!("custom_tool_call"), &json!("functions"), &json!("text(1);")));
        assert!(replayed(&tools, "plain", "{}").get("namespace").is_none());
    }

    #[test]
    fn the_same_name_in_two_namespaces_stays_two_tools() {
        let search = json!({"type":"function","name":"search","description":"Find it"});
        let group = |name: &str| json!({"type":"namespace","name":name,"tools":[search]});
        let declared = json!([group("mcp__docs"), group("mcp__web"), search, group("mcp__docs")]);
        let ask = json!({"input":[
            {"type":"function_call","namespace":"mcp__web","name":"search","call_id":"old","arguments":"{}"},
            {"type":"function_call_output","call_id":"old","output":"ok"}],
            "tools":declared,"tool_choice":{"type":"function","namespace":"mcp__docs","name":"search"}});
        let (body, tools) = request(ask.clone());
        let names = names(&body);
        assert_eq!(names.len(), 3, "a repeated declaration is sent once: {names:?}");
        assert_eq!(names[2], "search");
        assert!(names[..2].iter().all(|name| name.starts_with("ns_search_") && name.len() <= 64), "{names:?}");
        assert_eq!(body["tools"][0]["function"]["description"], "Namespace: mcp__docs.\n\nFind it");
        assert_eq!(body["messages"][0]["tool_calls"][0]["function"]["name"], names[1]);
        assert_eq!(body["tool_choice"], json!({"type":"function","function":{"name":names[0]}}));
        for (wire, namespace) in [(&names[0], "mcp__docs"), (&names[1], "mcp__web")] {
            let item = replayed(&tools, wire, "{}");
            assert_eq!((&item["name"], &item["namespace"]), (&json!("search"), &json!(namespace)));
        }
        assert!(replayed(&tools, "search", "{}").get("namespace").is_none());
        assert_eq!(request(ask).0, body, "aliases are stable between turns");
    }

    #[test]
    fn a_choice_of_an_undeclared_namespaced_tool_is_refused() {
        let body = json!({"input":"hi","tools":[{"type":"namespace","name":"a","tools":[{"type":"function","name":"f"}]}],
            "tool_choice":{"type":"function","namespace":"b","name":"f"}});
        assert!(responses_to_chat_request(body.to_string().as_bytes()).is_err());
    }
}
