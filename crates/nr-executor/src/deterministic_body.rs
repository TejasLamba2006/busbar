use serde_json::Value;

pub(crate) fn canonical_chat_body(body: Value) -> Value {
    if body.get("model").is_none() || body.get("messages").is_none() {
        return body;
    }
    let mut value = body;
    sort_objects(&mut value);
    value
}

fn sort_objects(value: &mut Value) {
    match value {
        Value::Object(map) => {
            let sorted = map
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<std::collections::BTreeMap<_, _>>();
            map.clear();
            for (key, mut value) in sorted {
                sort_objects(&mut value);
                map.insert(key, value);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(sort_objects),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_chat_body_sorts_chat_keys_and_preserves_non_chat() {
        let body: Value =
            serde_json::from_str(r#"{"messages":[],"model":"m","z":1,"a":{"y":2,"b":3}}"#).unwrap();
        let canonical = canonical_chat_body(body);
        assert_eq!(
            canonical.to_string(),
            r#"{"a":{"b":3,"y":2},"messages":[],"model":"m","z":1}"#
        );
        let other = serde_json::json!({"token":"x"});
        assert_eq!(canonical_chat_body(other.clone()), other);
    }
}
