#![allow(clippy::type_complexity)]
mod common;

use common::openai_to_gemini;
use busbar_translator::gemini::{
    GeminiStreamState, ensure_openai_hydrogen_output_floor, stores::NoStores,
    translate_gemini_chunk_to_openai,
};
use serde_json::{Value, json};

fn stream(chunk: &str, state: &mut GeminiStreamState) -> Vec<Value> {
    let chunk: Value = serde_json::from_str(chunk).expect("chunk json");
    translate_gemini_chunk_to_openai(&chunk, state, &NoStores)
        .iter()
        .filter_map(|event| serde_json::from_str(&event.data).ok())
        .collect()
}

fn finish_reason(frames: &[Value]) -> String {
    frames
        .iter()
        .filter_map(|frame| {
            frame
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
        })
        .rfind(|reason| !reason.is_empty())
        .unwrap_or_default()
        .to_owned()
}

// go: internal/translator/gemini_tool_calls_stream_test.go::TestTranslateGeminiChunkToOpenAI_ParallelToolCalls
#[test]
fn gemini_chunk_parallel_tool_calls_get_distinct_indexes_and_tool_calls_finish() {
    let mut state = GeminiStreamState {
        message_id: "msg-tools".into(),
        model: "gemini-test".into(),
        ..Default::default()
    };
    let frames = stream(
        r#"{"candidates":[{"content":{"role":"model","parts":[
            {"functionCall":{"name":"read_file","args":{"path":"a.go"}}},
            {"functionCall":{"name":"read_file","args":{"path":"b.go"}}}]},
            "finishReason":"STOP"}],
            "usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":5}}"#,
        &mut state,
    );
    let indexes: Vec<i64> = frames
        .iter()
        .flat_map(|frame| {
            frame
                .pointer("/choices/0/delta/tool_calls")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|call| call["index"].as_i64())
        .collect();
    assert_eq!(indexes, [0, 1], "tool_call indexes");
    assert_eq!(finish_reason(&frames), "tool_calls");
    assert_eq!(state.tool_call_count, 2);
}

// go: internal/translator/gemini_tool_calls_stream_test.go::TestTranslateGeminiChunkToOpenAI_TextStopUnchanged
#[test]
fn gemini_chunk_text_turn_still_finishes_with_stop() {
    let mut state = GeminiStreamState {
        message_id: "msg-text".into(),
        model: "gemini-test".into(),
        ..Default::default()
    };
    let frames = stream(
        r#"{"candidates":[{"content":{"parts":[{"text":"hi"}]},"finishReason":"STOP"}]}"#,
        &mut state,
    );
    assert_eq!(finish_reason(&frames), "stop");
}

// go: internal/translator/gemini_test.go::TestTranslateOpenAIToGemini_CarriesToolCallIDs
#[test]
fn openai_to_gemini_carries_tool_call_ids_on_call_and_response() {
    let body = json!({
        "model": "antigravity/claude-opus-4-6-thinking",
        "messages": [
            {"role": "user", "content": "List files."},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "call_abc123", "type": "function", "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}}]},
            {"role": "tool", "tool_call_id": "call_abc123", "content": "file1.txt"},
            {"role": "user", "content": "How many files?"}
        ]
    });
    let out = openai_to_gemini(&body);
    let parts: Vec<&Value> = out["contents"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|c| c["parts"].as_array().unwrap())
        .collect();
    let call_id = parts
        .iter()
        .find_map(|p| p.pointer("/functionCall").filter(|c| c["name"] == "bash"))
        .map(|c| c["id"].clone());
    let response_id = parts
        .iter()
        .find_map(|p| {
            p.pointer("/functionResponse")
                .filter(|c| c["name"] == "bash")
        })
        .map(|c| c["id"].clone());
    assert_eq!(call_id, Some(json!("call_abc123")), "functionCall id");
    assert_eq!(
        response_id,
        Some(json!("call_abc123")),
        "functionResponse id"
    );
}

// go: internal/translator/gemini_tool_media_test.go::TestOpenAIToGemini_ToolResultMediaParts
#[test]
fn openai_to_gemini_tool_result_media_parts() {
    struct Case {
        name: &'static str,
        content: &'static str,
        result: &'static str,
        inline: &'static [(&'static str, &'static str)],
        file_uri: &'static str,
        wire: &'static str,
        no_inline: bool,
    }
    let cases = [
        Case {
            name: "text-only",
            content: r#""captured""#,
            result: r#"{"output":"captured"}"#,
            inline: &[],
            file_uri: "",
            wire: "",
            no_inline: true,
        },
        Case {
            name: "text blocks",
            content: r#"[{"type":"text","text":"captured"}]"#,
            result: r#"{"output":"captured"}"#,
            inline: &[],
            file_uri: "",
            wire: "",
            no_inline: true,
        },
        Case {
            name: "image only",
            content: r#"[{"type":"image_url","image_url":{"url":"data:image/png;base64,QUJD"}}]"#,
            result: r#"{"output":""}"#,
            inline: &[("image/png", "QUJD")],
            file_uri: "",
            wire: r#""inlineData":{"data":"QUJD","mimeType":"image/png"}"#,
            no_inline: false,
        },
        Case {
            name: "text and image",
            content: r#"[{"type":"text","text":"captured"},{"type":"image_url","image_url":{"url":"data:image/png;base64,QUJD"}}]"#,
            result: r#"{"output":"captured"}"#,
            inline: &[("image/png", "QUJD")],
            file_uri: "",
            wire: r#""inlineData":{"data":"QUJD","mimeType":"image/png"}"#,
            no_inline: false,
        },
        Case {
            name: "pdf",
            content: r#"[{"type":"file","file":{"file_data":"data:application/pdf;base64,JVBER"}}]"#,
            result: r#"{"output":""}"#,
            inline: &[("application/pdf", "JVBER")],
            file_uri: "",
            wire: r#""inlineData":{"data":"JVBER","mimeType":"application/pdf"}"#,
            no_inline: false,
        },
        Case {
            name: "remote image",
            content: r#"[{"type":"text","text":"shot"},{"type":"image_url","image_url":{"url":"https://example.com/shot.png"}}]"#,
            result: r#"{"output":"shot"}"#,
            inline: &[],
            file_uri: "https://example.com/shot.png",
            wire: r#""fileUri":"https://example.com/shot.png""#,
            no_inline: false,
        },
    ];
    for case in cases {
        let content: Value = serde_json::from_str(case.content).unwrap();
        let body = json!({
            "model": "gemini-2.5-flash",
            "messages": [
                {"role": "user", "content": "screenshot the page"},
                {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": "browser_screenshot", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "call_1", "content": content}
            ]
        });
        let out = openai_to_gemini(&body);
        let wire = out.to_string();
        let parts = out["contents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| {
                c["parts"]
                    .as_array()
                    .is_some_and(|p| p.iter().any(|p| p.get("functionResponse").is_some()))
            })
            .unwrap_or_else(|| panic!("{}: no functionResponse in {wire}", case.name))["parts"]
            .as_array()
            .unwrap()
            .clone();
        let response = &parts[0]["functionResponse"];
        assert_eq!(response["name"], "browser_screenshot", "{}", case.name);
        assert_eq!(
            response["response"]["result"].to_string(),
            case.result,
            "{}",
            case.name
        );
        let want = 1 + case.inline.len() + usize::from(!case.file_uri.is_empty());
        assert_eq!(parts.len(), want, "{}: {wire}", case.name);
        for (i, (mime, data)) in case.inline.iter().enumerate() {
            let inline = &parts[1 + i]["inlineData"];
            assert_eq!(inline["mimeType"], *mime, "{}", case.name);
            assert_eq!(inline["data"], *data, "{}", case.name);
        }
        if !case.file_uri.is_empty() {
            assert_eq!(
                parts.last().unwrap()["fileData"]["fileUri"],
                case.file_uri,
                "{}",
                case.name
            );
        }
        assert!(
            case.wire.is_empty() || wire.contains(case.wire),
            "{}: outbound payload missing {}: {wire}",
            case.name,
            case.wire
        );
        assert!(
            !case.no_inline || !wire.contains("\"inlineData\""),
            "{}: text-only result grew inlineData: {wire}",
            case.name
        );
    }
}

// go: internal/translator/hydrogen_openai_floor_test.go::TestEnsureOpenAIHydrogenOutputFloor
#[test]
fn ensure_openai_hydrogen_output_floor_table() {
    let cases: [(&str, &str, Option<(&str, i64)>); 9] = [
        (
            "small max_tokens",
            r#"{"model":"gemini-4-hydrogen","max_tokens":300,"messages":[]}"#,
            Some(("max_tokens", 65535)),
        ),
        (
            "absent max_tokens",
            r#"{"model":"gemini-4-hydrogen","messages":[]}"#,
            Some(("max_tokens", 65535)),
        ),
        (
            "max_completion_tokens",
            r#"{"model":"gemini-4-hydrogen","max_completion_tokens":500}"#,
            Some(("max_completion_tokens", 65535)),
        ),
        (
            "low effort",
            r#"{"model":"gemini-4-hydrogen","max_tokens":300,"reasoning_effort":"low"}"#,
            Some(("max_tokens", 8192)),
        ),
        (
            "medium effort",
            r#"{"model":"gemini-4-hydrogen","max_tokens":300,"reasoning_effort":"medium"}"#,
            Some(("max_tokens", 16384)),
        ),
        (
            "large max_tokens",
            r#"{"model":"gemini-4-hydrogen","max_tokens":100000}"#,
            None,
        ),
        (
            "at the floor",
            r#"{"model":"gemini-4-hydrogen","max_tokens":65535}"#,
            None,
        ),
        (
            "other gemini model",
            r#"{"model":"gemini-3.8-flash","max_tokens":300}"#,
            None,
        ),
        ("invalid json", r#"{"model":"gemini-4-hydrogen","#, None),
    ];
    for (name, body, want) in cases {
        let got = ensure_openai_hydrogen_output_floor(body.as_bytes());
        match (got, want) {
            (None, None) => {}
            (Some(out), Some((field, tokens))) => {
                let out: Value = serde_json::from_slice(&out).expect("floored body is JSON");
                assert_eq!(out[field], tokens, "{name}: {out}");
            }
            (got, want) => panic!("{name}: got {got:?}, want {want:?}"),
        }
    }
}

// go: internal/translator/hydrogen_openai_floor_test.go::TestEnsureOpenAIHydrogenOutputFloorCappedByMaxOutput
#[test]
fn hydrogen_max_output_keeps_the_floor_inside_the_cap() {
    let max_output = busbar_providers::caps::get_model_token_limits("gemini-4-hydrogen").1;
    assert!(
        max_output >= 65535,
        "hydrogen maxOutput = {max_output}, expected >= 65535"
    );
}
