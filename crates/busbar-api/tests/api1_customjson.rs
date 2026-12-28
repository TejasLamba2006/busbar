use busbar_policy::customjson::{self, AuthType, Config};
use serde_json::{Value, json};

const ENDPOINT: &str = "https://api.example.com/api/run?version=2";

fn raw_config(overrides: Value) -> Vec<u8> {
    let mut config = json!({
        "method": "POST",
        "authType": "bearer",
        "authHeader": "X-API-Key",
        "headers": {"X-App": "busbar"},
        "requestTemplate": {
            "project_id": "{{prompt}}", "history": "{{messages}}", "model": "{{model}}", "stream": "{{stream}}"
        },
        "responsePath": "data.answers[0].text"
    });
    for (key, value) in overrides.as_object().unwrap() {
        config[key] = value.clone();
    }
    serde_json::to_vec(&config).unwrap()
}

fn normalized(raw: &[u8]) -> Config {
    customjson::normalize(raw, ENDPOINT).unwrap()
}

fn decoded(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap()
}

#[test]
// go: internal/customjson/customjson_test.go::TestBuildRequestPreservesTypesAndInterpolatesText
fn build_request_preserves_types_and_interpolates_text() {
    let content = "Example \"input\"\n基础";
    let raw = raw_config(json!({"requestTemplate": {
        "project_id": "{{prompt}}", "history": "{{messages}}", "model": "{{model}}", "stream": "{{stream}}",
        "name": "{{request.project_id}}", "greeting": "Input: {{ prompt }}", "enabled": true, "limit": 3
    }}));
    let config = normalized(&raw);
    let body = r#"{"messages":[{"role":"user","content":"Example \"input\"\n基础"}],"project_id":"demo-project"}"#.as_bytes();
    let actual = decoded(&customjson::build_request(&config, "assistant", body).unwrap());
    assert_eq!(
        actual,
        json!({
            "project_id": content,
            "history": [{"role":"user","content":content}],
            "model":"assistant", "stream":false, "name":"demo-project",
            "greeting":format!("Input: {content}"), "enabled":true, "limit":3
        })
    );
}

#[test]
// go: internal/customjson/customjson_test.go::TestBuildRequestUsesLatestUserTextParts
fn build_request_uses_latest_user_text_parts() {
    let config = normalized(&raw_config(json!({})));
    let body = br#"{"messages":[{"role":"user","content":"old"},{"role":"user","content":[{"type":"text","text":"hello"},{"type":"image_url","image_url":{}},{"type":"text","text":"world"}]},{"role":"assistant","content":"reply"}]}"#;
    let actual = decoded(&customjson::build_request(&config, "assistant", body).unwrap());
    assert_eq!(actual["project_id"], "hello\nworld");
}

#[test]
// go: internal/customjson/customjson_test.go::TestBuildRequestDefaultTemplate
fn build_request_default_template() {
    let config = normalized(b"{}");
    let output = customjson::build_request(
        &config,
        "chat-model",
        br#"{"messages":[{"role":"user","content":"hello"}]}"#,
    )
    .unwrap();
    assert_eq!(
        decoded(&output),
        json!({"model":"chat-model","messages":[{"role":"user","content":"hello"}]})
    );
    assert_eq!(
        customjson::extract_text(
            &config,
            br#"{"choices":[{"message":{"content":"hello back"}}]}"#
        )
        .unwrap(),
        "hello back"
    );
}

#[test]
// go: internal/customjson/customjson_test.go::TestBuildRequestMissingVariableFails
fn build_request_missing_variable_fails() {
    let config = normalized(&raw_config(
        json!({"requestTemplate":{"project_id":"{{request.missing}}"}}),
    ));
    let error = customjson::build_request(&config, "x", br#"{"messages":[]}"#).unwrap_err();
    assert!(error.contains("missing template value"), "{error}");
}

#[test]
// go: internal/customjson/customjson_test.go::TestNormalizeRejectsInvalidConfiguration
fn normalize_rejects_invalid_configuration() {
    for (field, value) in [
        ("requestTemplate", json!([])),
        ("requestTemplate", json!({"x":"{{secret}}"})),
        ("requestTemplate", json!({"x":"{{request.__proto__}}"})),
        ("requestTemplate", json!({"__proto__":{"polluted":true}})),
        ("requestTemplate", json!({"x":"{{prompt}"})),
        ("responsePath", json!("data.*")),
        ("responsePath", json!("constructor")),
        ("responsePath", json!("  ")),
        ("headers", json!({"Authorization":"secret"})),
        ("headers", json!({"X-App":"x\r\ny"})),
        ("method", json!("TRACE")),
        ("authType", json!("unknown")),
    ] {
        assert!(
            customjson::normalize(&raw_config(json!({field:value})), ENDPOINT).is_err(),
            "accepted {field}={value}"
        );
    }
    let mut nested = json!("{{prompt}}");
    for _ in 0..33 {
        nested = json!({"x":nested});
    }
    assert!(
        customjson::normalize(&raw_config(json!({"requestTemplate":nested})), ENDPOINT).is_err()
    );
    assert!(customjson::normalize(b"null", ENDPOINT).is_err());
}

#[test]
// go: internal/customjson/customjson_test.go::TestNormalizeRejectsInvalidEndpoint
fn normalize_rejects_invalid_endpoint() {
    for endpoint in [
        "",
        "file:///etc/passwd",
        "https://user:secret@example.com",
        "javascript:alert(1)",
        "https://example.com/#fragment",
    ] {
        assert!(
            customjson::normalize(&raw_config(json!({})), endpoint).is_err(),
            "accepted {endpoint}"
        );
    }
}

#[test]
// go: internal/customjson/customjson_test.go::TestNormalizeDropsUndocumentedFields
fn normalize_drops_undocumented_fields() {
    let config = normalized(&raw_config(json!({"script":"alert(1)"})));
    assert!(
        !String::from_utf8(config_marshal(&config))
            .unwrap()
            .contains("script")
    );
}

fn config_marshal(config: &Config) -> Vec<u8> {
    serde_json::to_vec(config).unwrap()
}

#[test]
// go: internal/customjson/customjson_test.go::TestExtractText
fn extract_text_handles_paths_root_scalars_and_missing_fields() {
    let config = normalized(&raw_config(json!({})));
    assert_eq!(
        customjson::extract_text(&config, br#"{"data":{"answers":[{"text":"OK"}]}}"#).unwrap(),
        "OK"
    );
    let whole = Config {
        response_path: "$".into(),
        ..Config::default()
    };
    for raw in ["false", "0", "{\"project\":\"demo-project\"}"] {
        assert_eq!(
            customjson::extract_text(&whole, raw.as_bytes()).unwrap(),
            raw
        );
    }
    for raw in ["{}", r#"{"data":{"answers":[{"text":null}]}}"#, "<html>"] {
        assert!(
            customjson::extract_text(&config, raw.as_bytes()).is_err(),
            "accepted {raw}"
        );
    }
}

#[test]
// go: internal/customjson/customjson_test.go::TestFromConnection
fn from_connection_revalidates_and_returns_endpoint() {
    let data = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "apiType":customjson::API_TYPE,
        "baseUrl":ENDPOINT,
        "customJson":{"authType":"none","responsePath":"answer"}
    }))
    .unwrap();
    assert!(customjson::is_connection(&data));
    let (config, endpoint) = customjson::from_connection(&data).unwrap();
    assert_eq!(endpoint, ENDPOINT);
    assert_eq!(config.auth_type, AuthType::None);
    assert_eq!(config.response_path, "answer");
    let invalid =
        serde_json::from_value::<serde_json::Map<String, Value>>(json!({"baseUrl":"file:///bad"}))
            .unwrap();
    assert!(customjson::from_connection(&invalid).is_err());
}
