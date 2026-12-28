use busbar_translator::claude::{
    anchor_claude_cache, default_tool_types, sanitize_request, translate_claude_to_openai_request,
};
use busbar_translator::gemini::{
    GeminiStreamState, stores::NoStores, translate_gemini_chunk_to_openai,
    translate_gemini_response_to_openai,
};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Identical calls per case: a seam that orders members by hash emits a different
/// byte sequence within a couple of calls; twenty keeps the assertion reliable.
const BOUNDARY_RUNS: usize = 20;

/// The two values a correct translator cannot hold constant: the nanosecond
/// message id (decimal or uuid) and the wall-clock `created` stamp.
fn normalize_volatile_timestamps(text: &str) -> String {
    let id = Regex::new(r#""id":"chatcmpl-[0-9a-f-]+""#)
        .unwrap()
        .replace_all(text, r#""id":"chatcmpl-fixed""#)
        .into_owned();
    Regex::new(r#""created":\d+"#)
        .unwrap()
        .replace_all(&id, r#""created":0"#)
        .into_owned()
}

// go: internal/translator/wire_boundaries_determinism_test.go::TestTranslatorBoundariesAreDeterministic
#[test]
fn translator_boundaries_are_deterministic() {
    type Call = Box<dyn Fn() -> String>;
    let claude_passthrough = json!({"model":"m","max_tokens":16,"system":[{"type":"text","text":"s"}],
        "messages":[{"role":"user","content":[{"type":"text","text":"   "},{"type":"text","text":"hi"}]}]});
    let tool_body = json!({"model":"m","max_tokens":16,"tools":[{"name":"t","input_schema":{"type":"object"}}],
        "messages":[{"role":"user","content":"hi"}]});
    let anchor_body = json!({"model":"m","max_tokens":16,"system":[{"type":"text","text":"s"}],
        "tools":[{"name":"t","input_schema":{"type":"object"}}],"messages":[{"role":"user","content":"hi"}]});
    let budget_body = json!({"model":"m","max_tokens":16,"system":[
        {"type":"text","text":"a","cache_control":{"type":"ephemeral"}},
        {"type":"text","text":"b","cache_control":{"type":"ephemeral"}},
        {"type":"text","text":"c","cache_control":{"type":"ephemeral"}},
        {"type":"text","text":"d","cache_control":{"type":"ephemeral"}}],"messages":[{"role":"user","content":"hi"}]});
    let translate_body = json!({"model":"claude-sonnet-4-5","max_tokens":64,"stream":true,"system":"be brief",
        "messages":[{"role":"user","content":"hi"}],"tools":[{"name":"get_weather","input_schema":{"type":"object"}}],
        "tool_choice":{"type":"tool","name":"get_weather"}});
    let gemini_response = json!({"candidates":[{"content":{"parts":[{"text":"hello"},{"text":" world"}]},"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":4}});
    let gemini_chunk = json!({"candidates":[{"content":{"parts":[{"text":"hi"}]},"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}});

    // (name, call, fragment the result must contain, input the seam must have rewritten)
    let cases: Vec<(&str, Call, &str, Option<Value>)> = vec![
        (
            "claude request translation",
            Box::new(move || translate_claude_to_openai_request(&translate_body).to_string()),
            r#""tool_choice""#,
            None,
        ),
        (
            "claude passthrough sanitize",
            {
                let body = claude_passthrough.clone();
                Box::new(move || sanitize_request(&body, false).to_string())
            },
            r#""messages""#,
            Some(claude_passthrough),
        ),
        (
            "claude default tool type",
            {
                let body = tool_body.clone();
                Box::new(move || default_tool_types(&body).to_string())
            },
            r#""custom""#,
            Some(tool_body),
        ),
        (
            "claude cache anchor",
            {
                let body = anchor_body.clone();
                Box::new(move || anchor_claude_cache(&body, 100, "5m").to_string())
            },
            r#""cache_control""#,
            Some(anchor_body),
        ),
        (
            "claude cache anchor at the marker budget",
            {
                let body = budget_body.clone();
                Box::new(move || anchor_claude_cache(&body, 100, "5m").to_string())
            },
            r#""cache_control""#,
            Some(budget_body),
        ),
        (
            "gemini response to openai",
            Box::new(move || {
                translate_gemini_response_to_openai(&gemini_response, &NoStores)
                    .expect("translate")
                    .0
                    .to_string()
            }),
            r#""choices""#,
            None,
        ),
        (
            "gemini stream chunk to openai",
            Box::new(move || {
                let mut state = GeminiStreamState {
                    message_id: "chatcmpl-fixed".into(),
                    model: "gemini-2.5-pro".into(),
                    ..Default::default()
                };
                let events = translate_gemini_chunk_to_openai(&gemini_chunk, &mut state, &NoStores);
                assert!(
                    !events.is_empty(),
                    "no SSE payload: the marshal seam was not reached"
                );
                events
                    .iter()
                    .map(|event| event.data.clone())
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
            r#""chat.completion.chunk""#,
            None,
        ),
    ];
    for (name, call, want, rewritten) in cases {
        let first = normalize_volatile_timestamps(&call());
        assert!(first.contains(want), "{name}: result lacks {want}: {first}");
        // A seam that returns its input untouched would compare equal on every call and pass vacuously.
        if let Some(input) = rewritten {
            assert_ne!(
                first,
                input.to_string(),
                "{name}: the body came back unchanged, so the rewrite seam was not reached"
            );
        }
        for run in 2..=BOUNDARY_RUNS {
            let got = normalize_volatile_timestamps(&call());
            assert_eq!(
                got, first,
                "{name}: call {run} serialized differently from call 1"
            );
        }
    }
}

// go: internal/translator/tool_strict_test.go::TestToolStrictSerialization
#[test]
fn claude_tool_strict_survives_serialization_only_when_present() {
    for (strict, want) in [
        (Some(true), json!({"name": "probe", "strict": true})),
        (Some(false), json!({"name": "probe", "strict": false})),
        (None, json!({"name": "probe"})),
    ] {
        let mut tool = json!({"name": "probe"});
        if let Some(strict) = strict {
            tool["strict"] = json!(strict);
        }
        let out = sanitize_request(
            &json!({"model": "m", "max_tokens": 16, "messages": [{"role": "user", "content": "hi"}], "tools": [tool]}),
            false,
        );
        assert_eq!(out["tools"][0], want, "strict = {strict:?}");
    }
}

// go: internal/fastjson/fastjson_test.go::TestMarshalUnmarshalRoundTrip
#[test]
fn json_round_trip() {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct Sample {
        name: String,
        count: i64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tags: Vec<String>,
    }
    let sample = Sample {
        name: "busbar".into(),
        count: 42,
        tags: vec!["a".into(), "b".into()],
    };
    let data = serde_json::to_vec(&sample).unwrap();
    assert_eq!(serde_json::from_slice::<Sample>(&data).unwrap(), sample);
    let untagged = serde_json::to_string(&Sample {
        name: "n".into(),
        count: 1,
        tags: vec![],
    })
    .unwrap();
    assert_eq!(
        untagged, r#"{"name":"n","count":1}"#,
        "empty tags are omitted"
    );
}

// go: internal/fastjson/fastjson_test.go::TestMarshalNoHTMLEscape
#[test]
fn json_output_is_not_html_escaped() {
    let out = serde_json::to_string(&json!({"expr": "1 < 2 && 3 > 2"})).unwrap();
    assert!(
        !out.contains("\\u003c"),
        "output HTML-escaped unexpectedly: {out}"
    );
}

// go: internal/fastjson/fastjson_test.go::TestMarshalIsDeterministic
#[test]
fn json_map_output_is_key_sorted_and_deterministic() {
    // Upstream prompt caches key on exact request bytes. This guards the workspace's serde_json
    // configuration: enabling `preserve_order` would make Value output follow insertion order.
    let value: BTreeMap<&str, i32> = [("z", 1), ("a", 2), ("m", 3), ("b", 4)]
        .into_iter()
        .collect();
    let first = serde_json::to_string(&value).unwrap();
    assert_eq!(first, r#"{"a":2,"b":4,"m":3,"z":1}"#);
    let as_value: Value = serde_json::from_str(r#"{"z":1,"a":2,"m":3,"b":4}"#).unwrap();
    assert_eq!(
        as_value.to_string(),
        first,
        "Value maps must serialize key-sorted"
    );
    for _ in 0..50 {
        assert_eq!(serde_json::to_string(&value).unwrap(), first);
    }
}

// go: internal/fastjson/fastjson_test.go::TestUnmarshalError
#[test]
fn json_unmarshal_rejects_wrong_types() {
    #[derive(serde::Deserialize, Debug)]
    struct Sample {
        #[allow(dead_code)]
        count: i64,
    }
    assert!(serde_json::from_slice::<Sample>(br#"{"count": "not-an-int"}"#).is_err());
}

// go: internal/fastjson/fastjson_test.go::TestUnmarshalRead
#[test]
fn json_unmarshal_from_a_reader() {
    #[derive(serde::Deserialize)]
    struct Sample {
        name: String,
        count: i64,
    }
    let sample: Sample =
        serde_json::from_reader(std::io::Cursor::new(r#"{"name":"read_test","count":10}"#))
            .unwrap();
    assert_eq!((sample.name.as_str(), sample.count), ("read_test", 10));
}
