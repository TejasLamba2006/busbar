use super::super::types::{Content, InlineData, Part};
use serde_json::{Value, json};

/// Reports whether model name targets image generation.
pub fn is_antigravity_image_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.contains("image") || model.contains("imagen")
}

/// Parses image aspect suffix such as `-16x9` or `-1024x768`.
pub fn parse_image_config(model: &str) -> (String, String) {
    let Some((base, shape)) = model.rsplit_once('-') else {
        return (model.to_owned(), "1:1".into());
    };
    let Some((w, h)) = shape.split_once('x') else {
        return (model.to_owned(), "1:1".into());
    };
    let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) else {
        return (model.to_owned(), "1:1".into());
    };
    if w == 0 || h == 0 {
        return (model.to_owned(), "1:1".into());
    }
    if w <= 16 && h <= 16 {
        return (base.to_owned(), format!("{w}:{h}"));
    }
    let gcd = gcd(w, h);
    (base.to_owned(), format!("{}:{}", w / gcd, h / gcd))
}
fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Folds Gemini system instruction into first user content, preserving rest of body.
pub fn move_system_instruction_to_contents(body: &Value) -> Option<Value> {
    let instruction = body
        .get("systemInstruction")
        .or_else(|| body.get("system_instruction"))?;
    let parts = instruction.get("parts")?.as_array()?;
    if parts.is_empty() {
        return None;
    }
    let mut out = body.clone();
    let contents = out
        .get("contents")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut merged = parts.clone();
    if let Some(first) = contents.first() {
        merged.extend(
            first
                .get("parts")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        );
    }
    let first = json!({"role":"user","parts":merged});
    let mut contents = contents;
    if contents.is_empty() {
        contents.push(first);
    } else {
        contents[0] = first;
    }
    out["contents"] = json!(contents);
    out.as_object_mut()?.remove("systemInstruction");
    out.as_object_mut()?.remove("system_instruction");
    Some(out)
}

/// Builds the Antigravity image-generation envelope. `session_id` scopes the conversation and
/// trajectory UUIDs; with none the project id stands in.
pub fn wrap_antigravity_image_request(
    prompt: &str,
    base64_input: &str,
    project_id: &str,
    model: &str,
    aspect_ratio: &str,
    session_id: &str,
) -> Value {
    let mut parts = Vec::new();
    if !base64_input.is_empty() {
        parts.push(Part {
            inline_data: Some(InlineData {
                mime_type: "image/png".into(),
                data: base64_input.into(),
            }),
            ..Part::default()
        });
    }
    if !prompt.is_empty() {
        parts.push(Part::text(prompt));
    }
    let session = if session_id.is_empty() {
        project_id
    } else {
        session_id
    };
    let mut config = json!({"temperature":1.0,"topP":0.95,"topK":40,"maxOutputTokens":8192,"imageConfig":{"aspectRatio":aspect_ratio}});
    if super::is_hydrogen_model(model)
        && let Some(cfg) = config.as_object_mut()
    {
        for key in super::SAMPLING_PARAMS {
            cfg.remove(key);
        }
    }
    let request_id = super::antigravity_build_request_id(session, model, "image_gen", 1);
    let labels = super::antigravity_identity_for_id(&request_id, model);
    json!({
        "project": project_id,
        "model": model,
        "userAgent": "antigravity",
        "requestType": "image_gen",
        "requestId": request_id,
        "request": {
            "contents": [Content { role: "user".into(), parts }],
            "generationConfig": config,
            "sessionId": session,
            "labels": labels,
        }
    })
}

/// Converts image inline parts in Gemini response to OpenAI image response JSON.
pub fn format_antigravity_image_response(response: &Value, prompt: &str) -> Value {
    let response = super::unwrap_antigravity_response(response);
    let images = response
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            p.pointer("/inlineData/data")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|s| json!({"b64_json":s}))
        })
        .collect::<Vec<_>>();
    let data = if images.is_empty() {
        vec![json!({"b64_json":"","revised_prompt":prompt})]
    } else {
        images
    };
    json!({"created":chrono::Utc::now().timestamp(),"data":data})
}

/// Replaces every Gemini thought-signature value recursively, for a backend that rejected a
/// history signature as corrupted (the default signature is known-valid).
pub fn replace_thought_signatures(value: &mut Value, replacement: &str) {
    match value {
        Value::Object(obj) => {
            for key in ["thoughtSignature", "thought_signature"] {
                if let Some(slot) = obj.get_mut(key) {
                    *slot = Value::String(replacement.to_owned());
                }
            }
            for item in obj.values_mut() {
                replace_thought_signatures(item, replacement);
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| replace_thought_signatures(item, replacement)),
        _ => {}
    }
}

/// Removes Gemini thought-signature members recursively from JSON value.
pub fn strip_thought_signatures(value: &mut Value) {
    match value {
        Value::Object(obj) => {
            obj.remove("thoughtSignature");
            obj.remove("thought_signature");
            for item in obj.values_mut() {
                strip_thought_signatures(item);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(strip_thought_signatures),
        _ => {}
    }
}
