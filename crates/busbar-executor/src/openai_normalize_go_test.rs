use serde_json::{Value, json};

use super::*;

fn parse(body: &str) -> Value {
    serde_json::from_str(body).expect("test body parses")
}

// go: internal/proxy/executor/openai_param_rename_test.go::TestRenameMaxTokensBody
#[test]
fn rename_max_tokens_body() {
    let mut body = parse(r#"{"model":"gpt-6.1","max_tokens":1024,"messages":[]}"#);
    rename_max_tokens(&mut body);
    assert!(body.get("max_tokens").is_none(), "max_tokens must be removed");
    assert_eq!(body["max_completion_tokens"], json!(1024));

    let mut body = parse(r#"{"max_tokens":1024,"max_completion_tokens":2048}"#);
    rename_max_tokens(&mut body);
    assert_eq!(body["max_completion_tokens"], json!(2048), "explicit target kept");
    assert!(body.get("max_tokens").is_none());

    let untouched = parse(r#"{"model":"gpt-4o","max_completion_tokens":512}"#);
    let mut body = untouched.clone();
    rename_max_tokens(&mut body);
    assert_eq!(body, untouched);
}

// Busbar `paramSupport.js`.
#[test]
fn temperature_is_dropped_only_where_the_model_rejects_it() {
    for (model, temperature, kept) in [
        ("gpt-6-luna", json!(0), false),
        ("openai/gpt-5.6-sol", json!(0.7), false),
        ("gpt-10", json!(0), false),
        ("gpt-6-luna", json!(1), true),
        ("gpt-5.4", json!(0), true),
        ("gpt-4o", json!(0), true),
        ("openai/gpt-oss-120b", json!(0), true),
        ("claude-sonnet-5-6", json!(1), false),
        ("gemini-2.5-flash-lite", json!(0), true),
    ] {
        let mut body = json!({"temperature": temperature});
        drop_rejected_temperature(model, &mut body);
        assert_eq!(body.get("temperature").is_some(), kept, "{model} {temperature}");
    }
}

fn normalized(body: &str) -> Value {
    let mut value = parse(body);
    normalize_groq_gpt_oss(&mut value);
    value
}

// go: internal/proxy/executor/groq_gpt_oss_test.go::TestNormalizeGroqGPTOSSRequest
#[test]
fn normalize_groq_gpt_oss_request() {
    // (name, body, want reasoning_format "parsed", want a client-kept reasoning_format)
    let rows = [
        (
            "gpt-oss-20b json_object gets reasoning_format parsed",
            r#"{"model":"openai/gpt-oss-20b","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"json_object"}}"#,
            true,
            "",
        ),
        (
            "gpt-oss-120b json_schema gets reasoning_format parsed",
            r#"{"model":"openai/gpt-oss-120b","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"json_schema","json_schema":{"name":"test","schema":{"type":"object"}}}}"#,
            true,
            "",
        ),
        (
            "client reasoning_format respected",
            r#"{"model":"openai/gpt-oss-20b","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"json_object"},"reasoning_format":"hidden"}"#,
            false,
            "hidden",
        ),
        (
            "non-gpt-oss groq untouched",
            r#"{"model":"llama-3.3-70b-versatile","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"json_object"}}"#,
            false,
            "",
        ),
        (
            "text response_format untouched",
            r#"{"model":"openai/gpt-oss-20b","messages":[{"role":"user","content":"hi"}],"response_format":{"type":"text"}}"#,
            false,
            "",
        ),
        (
            "no response_format untouched",
            r#"{"model":"openai/gpt-oss-20b","messages":[{"role":"user","content":"hi"}]}"#,
            false,
            "",
        ),
    ];
    for (name, body, want_parsed, want_reason) in rows {
        let out = normalized(body);
        let format = out.get("reasoning_format");
        if want_parsed {
            assert_eq!(format, Some(&json!("parsed")), "{name}: {out}");
        } else if !want_reason.is_empty() {
            assert_eq!(format, Some(&json!(want_reason)), "{name}: {out}");
        } else {
            assert!(format.is_none(), "{name}: reasoning_format should be absent: {out}");
        }
        if body == r#"{"model":"openai/gpt-oss-20b","messages":[{"role":"user","content":"hi"}]}"# {
            assert!(out.get("response_format").is_none(), "response_format invented: {out}");
        }
    }
}

// go: internal/proxy/executor/groq_gpt_oss_test.go::TestIsGroqGPTOSSModel
#[test]
fn is_groq_gpt_oss_model_rows() {
    for (model, want) in [
        ("openai/gpt-oss-20b", true),
        ("openai/gpt-oss-120b", true),
        ("gpt-oss-20b", true),
        ("llama-3.3-70b-versatile", false),
        ("qwen/qwen3-32b", false),
        ("", false),
    ] {
        assert_eq!(is_groq_gpt_oss_model(model), want, "{model}");
    }
}

// go: internal/proxy/executor/groq_gpt_oss_test.go::TestClampGroqReasoningEffort
#[test]
fn clamp_groq_reasoning_effort_rows() {
    for (name, input, want) in [
        ("valid low kept", "low", None),
        ("valid medium kept", "medium", None),
        ("valid high kept", "high", None),
        ("minimal folds to low", "minimal", Some("low")),
        ("none folds to low", "none", Some("low")),
        ("xhigh folds to high", "xhigh", Some("high")),
        ("max folds to high", "max", Some("high")),
        ("unknown folds to medium", "bogus", Some("medium")),
    ] {
        assert_eq!(clamp_groq_reasoning_effort(Some(&json!(input))), want, "{name}");
    }
    assert_eq!(clamp_groq_reasoning_effort(None), None, "absent effort untouched");
}

// go: internal/proxy/executor/groq_gpt_oss_test.go::TestNormalizeGroqGPTOSSRequest_EffortClamp
#[test]
fn normalize_groq_gpt_oss_request_effort_clamp() {
    for (name, body, want_effort, want_format) in [
        (
            "minimal without response_format clamps (non-JSON 400)",
            r#"{"model":"openai/gpt-oss-120b","messages":[{"role":"user","content":"hi"}],"reasoning_effort":"minimal"}"#,
            "low",
            false,
        ),
        (
            "xhigh without response_format clamps",
            r#"{"model":"openai/gpt-oss-20b","messages":[{"role":"user","content":"hi"}],"reasoning_effort":"xhigh"}"#,
            "high",
            false,
        ),
        (
            "valid effort preserved",
            r#"{"model":"openai/gpt-oss-20b","messages":[{"role":"user","content":"hi"}],"reasoning_effort":"medium"}"#,
            "medium",
            false,
        ),
        (
            "no effort field stays absent",
            r#"{"model":"openai/gpt-oss-20b","messages":[{"role":"user","content":"hi"}]}"#,
            "",
            false,
        ),
        (
            "clamp plus parsed compose",
            r#"{"model":"openai/gpt-oss-120b","messages":[{"role":"user","content":"hi"}],"reasoning_effort":"minimal","response_format":{"type":"json_object"}}"#,
            "low",
            true,
        ),
        (
            "non-gpt-oss untouched",
            r#"{"model":"llama-3.3-70b-versatile","messages":[{"role":"user","content":"hi"}],"reasoning_effort":"minimal"}"#,
            "minimal",
            false,
        ),
    ] {
        let out = normalized(body);
        let got = out.get("reasoning_effort").and_then(Value::as_str).unwrap_or("");
        assert_eq!(got, want_effort, "{name}: {out}");
        assert_eq!(out.get("reasoning_format").is_some(), want_format, "{name}: {out}");
    }
}

type ClampRow<'a> = (&'a str, &'a str, Vec<(&'a str, i64)>, bool);

// go: internal/proxy/executor/openai_volcengine_ark_output_clamp_test.go::TestClampVolcengineArkOutputTokens
// The Go rows clamp GLM-5 at 4096; Ark takes 128000, as Busbar 1 measured.
#[test]
fn clamp_volcengine_ark_output_tokens_rows() {
    busbar_providers::custom_caps::set_custom_model_caps(
        "volcengine-ark",
        "glm-5-custom",
        busbar_providers::caps::Capabilities {
            max_output: 2048,
            ..Default::default()
        },
    );
    // (name, body, wanted fields, unchanged)
    let rows: Vec<ClampRow> = vec![
        ("glm-5 max_tokens above ceiling is clamped", r#"{"model":"glm-5","max_tokens":200000,"messages":[{"role":"user","content":"hi"}]}"#, vec![("max_tokens", 128000)], false),
        ("glm-5 max_tokens at ceiling preserved", r#"{"model":"glm-5","max_tokens":128000,"messages":[]}"#, vec![("max_tokens", 128000)], false),
        ("glm-5 max_tokens below ceiling preserved", r#"{"model":"glm-5","max_tokens":2048,"messages":[]}"#, vec![("max_tokens", 2048)], false),
        ("glm-5 max_completion_tokens above ceiling is clamped", r#"{"model":"glm-5","max_completion_tokens":200000,"messages":[]}"#, vec![("max_completion_tokens", 128000)], false),
        ("glm-5 max_output_tokens above ceiling is clamped", r#"{"model":"glm-5","max_output_tokens":200000,"messages":[]}"#, vec![("max_output_tokens", 128000)], false),
        (
            "glm-5 all three fields above ceiling clamped",
            r#"{"model":"glm-5","max_tokens":300000,"max_completion_tokens":200000,"max_output_tokens":250000,"messages":[]}"#,
            vec![("max_tokens", 128000), ("max_completion_tokens", 128000), ("max_output_tokens", 128000)],
            false,
        ),
        ("doubao glm-5 model clamped", r#"{"model":"doubao-glm-5-256k","max_tokens":200000,"messages":[]}"#, vec![("max_tokens", 128000)], false),
        ("zai-org GLM-5.2 clamped", r#"{"model":"zai-org/GLM-5.2","max_tokens":200000,"messages":[]}"#, vec![("max_tokens", 128000)], false),
        ("GLM-5.1 uppercase clamped", r#"{"model":"GLM-5.1","max_tokens":200000,"messages":[]}"#, vec![("max_tokens", 128000)], false),
        ("glm-5-turbo clamped", r#"{"model":"glm-5-turbo","max_tokens":200000,"messages":[]}"#, vec![("max_tokens", 128000)], false),
        ("non-glm5 model untouched above ceiling", r#"{"model":"gpt-4o","max_tokens":8192,"messages":[]}"#, vec![("max_tokens", 8192)], false),
        ("non-prefixed glm model untouched", r#"{"model":"glm-4","max_tokens":8192,"messages":[]}"#, vec![("max_tokens", 8192)], true),
        ("glm-5 with no budget unchanged", r#"{"model":"glm-5","messages":[]}"#, vec![], true),
        ("glm-5 clamps to lower model maxOutput capability", r#"{"model":"glm-5-custom","max_tokens":8192,"messages":[]}"#, vec![("max_tokens", 2048)], false),
        ("kimi max_tokens above Ark ceiling is clamped", r#"{"model":"Kimi-K2.6","max_tokens":262144,"messages":[]}"#, vec![("max_tokens", 32768)], false),
        ("kimi max_completion_tokens above Ark ceiling is clamped", r#"{"model":"kimi-k2.7-code","max_completion_tokens":100000,"messages":[]}"#, vec![("max_completion_tokens", 32768)], false),
        ("kimi max_output_tokens above Ark ceiling is clamped", r#"{"model":"kimi-k2.5","max_output_tokens":100000,"messages":[]}"#, vec![("max_output_tokens", 32768)], false),
        ("kimi max_tokens at Ark ceiling preserved", r#"{"model":"Kimi-K2.6","max_tokens":32768,"messages":[]}"#, vec![("max_tokens", 32768)], false),
        ("kimi max_tokens below Ark ceiling preserved", r#"{"model":"Kimi-K2.6","max_tokens":8000,"messages":[]}"#, vec![("max_tokens", 8000)], false),
        ("doubao model unchanged", r#"{"model":"Doubao-Seed-2.0-pro","max_tokens":131072,"messages":[]}"#, vec![], true),
    ];
    for (name, body, want, unchanged) in rows {
        let before = parse(body);
        let mut got = before.clone();
        clamp_volcengine_ark_output_tokens("volcengine-ark", &mut got);
        if unchanged {
            assert_eq!(got, before, "{name}: body changed");
            continue;
        }
        for (field, wanted) in want {
            assert_eq!(got[field], json!(wanted), "{name}: {field}");
        }
    }
    // A body that is not an object is left alone.
    let mut not_object = json!("not json");
    clamp_volcengine_ark_output_tokens("volcengine-ark", &mut not_object);
    assert_eq!(not_object, json!("not json"));
}
