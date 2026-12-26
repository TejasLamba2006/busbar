use serde_json::Value;

const MAX_DEPTH: usize = 8;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeTextTarget {
    pub path: Vec<NativePathSegment>,
    pub original: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativePathSegment {
    Key(String),
    Index(usize),
}
#[derive(Debug, Clone, PartialEq)]
pub struct NativeProjection {
    pub messages: Vec<Value>,
    pub targets: Vec<NativeTextTarget>,
}
/// Projects eligible Responses function outputs to OpenAI tool-result messages.
pub fn project_responses(body: &Value) -> Option<NativeProjection> {
    let input = body.get("input")?.as_array()?;
    let has_native = input.iter().any(|item| {
        item.get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t != "message")
    });
    if !has_native {
        return None;
    }
    let mut p = NativeProjection {
        messages: Vec::new(),
        targets: Vec::new(),
    };
    for (i, item) in input.iter().enumerate() {
        if item.get("type").and_then(Value::as_str) == Some("function_call_output") {
            let Some(output) = item.get("output") else {
                continue;
            };
            let mut path = vec![
                NativePathSegment::Key("input".into()),
                NativePathSegment::Index(i),
                NativePathSegment::Key("output".into()),
            ];
            visit(output, &mut path, 0, &mut p);
        }
    }
    (!p.messages.is_empty()).then_some(p)
}
fn visit(v: &Value, path: &mut Vec<NativePathSegment>, depth: usize, p: &mut NativeProjection) {
    if depth > MAX_DEPTH {
        return;
    }
    match v {
        Value::String(s) => {
            if s.trim().is_empty() || serde_json::from_str::<Value>(s).is_ok() {
                return;
            }
            let id = format!("headroom-tool-{}", p.messages.len());
            p.messages
                .push(serde_json::json!({"role":"tool","tool_call_id":id,"content":s}));
            p.targets.push(NativeTextTarget {
                path: path.clone(),
                original: s.clone(),
            });
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                path.push(NativePathSegment::Index(i));
                visit(x, path, depth + 1, p);
                path.pop();
            }
        }
        Value::Object(o) => {
            if o.get("type")
                .and_then(Value::as_str)
                .is_some_and(|t| t != "text" && t != "input_text")
            {
                return;
            }
            for key in ["result", "output", "content", "text"] {
                if let Some(x) = o.get(key) {
                    path.push(NativePathSegment::Key(key.into()));
                    visit(x, path, depth + 1, p);
                    path.pop();
                }
            }
        }
        _ => {}
    }
}
/// Validates and applies shortened tool responses to projected native leaves.
pub fn apply_projected(
    projection: &NativeProjection,
    response: &[Value],
    body: &mut Value,
) -> bool {
    if response.len() != projection.messages.len() {
        return false;
    }
    let mut edits = Vec::new();
    for (i, message) in response.iter().enumerate() {
        let Some(expected_id) = projection.messages[i]
            .get("tool_call_id")
            .and_then(Value::as_str)
        else {
            return false;
        };
        if message.get("role").and_then(Value::as_str) != Some("tool")
            || message.get("tool_call_id").and_then(Value::as_str) != Some(expected_id)
        {
            return false;
        }
        let Some(text) = message.get("content").and_then(Value::as_str) else {
            return false;
        };
        if !text.trim().is_empty() && text.len() < projection.targets[i].original.len() {
            edits.push((projection.targets[i].path.clone(), text.to_owned()));
        }
    }
    for (path, text) in edits {
        let mut current = &mut *body;
        for segment in &path {
            current = match segment {
                NativePathSegment::Key(k) => {
                    let Some(v) = current.get_mut(k) else {
                        return false;
                    };
                    v
                }
                NativePathSegment::Index(i) => {
                    let Some(v) = current.get_mut(*i) else {
                        return false;
                    };
                    v
                }
            };
        }
        *current = Value::String(text);
    }
    true
}
