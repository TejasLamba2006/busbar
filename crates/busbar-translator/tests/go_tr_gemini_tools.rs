mod common;

use common::{MemStores, openai_to_gemini, openai_to_gemini_with};
use busbar_translator::gemini::{
    GeminiStreamState, finish_to_openai,
    stores::{GeminiStores, NoStores},
    translate_gemini_chunk_to_openai, translate_gemini_response_to_openai,
};
use serde_json::{Value, json};

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("fixture json")
}

fn tool_request(tool_choice: Value, message: &str) -> Value {
    json!({
        "model": "gemini-3.5-flash",
        "messages": [{"role": "user", "content": message}],
        "tools": [{"type": "function", "function": {"name": "get_weather", "parameters": {"type": "object"}}}],
        "tool_choice": tool_choice,
    })
}

// go: internal/translator/gemini_tool_preserve_test.go::TestPreserveToolChoice
#[test]
fn tool_choice_required_maps_to_mode_any() {
    let out =
        openai_to_gemini(&tool_request(json!("required"), "What is the weather?")).to_string();
    assert!(out.contains("functionDeclarations"), "{out}");
    assert!(out.contains(r#""mode":"ANY""#), "{out}");
}

// go: internal/translator/gemini_tool_preserve_test.go::TestPreserveToolChoiceAuto
#[test]
fn tool_choice_auto_maps_to_validated() {
    let out = openai_to_gemini(&tool_request(json!("auto"), "What is the weather?")).to_string();
    assert!(out.contains("functionDeclarations"), "{out}");
    assert!(out.contains(r#""mode":"VALIDATED""#), "{out}");
}

// go: internal/translator/gemini_tool_preserve_test.go::TestPreserveToolChoiceNone
#[test]
fn tool_choice_none_sends_no_tools_but_mode_none() {
    let out = openai_to_gemini(&tool_request(json!("none"), "Hello")).to_string();
    assert!(!out.contains("functionDeclarations"), "{out}");
    assert!(out.contains(r#""mode":"NONE""#), "{out}");
}

// go: internal/translator/gemini_tool_preserve_test.go::TestPreserveToolChoiceObjectDoesNotBreakUnmarshal
#[test]
fn object_tool_choice_keeps_the_declarations() {
    let choice = json!({"type": "function", "function": {"name": "get_weather"}});
    let out = openai_to_gemini(&tool_request(choice, "Hello")).to_string();
    assert!(out.contains("functionDeclarations"), "{out}");
}

// go: internal/translator/gemini_tool_preserve_test.go::TestPreserveFunctionResponseInOpenAIToGemini
#[test]
fn tool_result_becomes_a_function_response() {
    let body = json!({
        "model": "gemini-3.5-flash",
        "messages": [
            {"role": "user", "content": "What is the weather in Jakarta?"},
            {"role": "assistant", "content": "", "tool_calls": [{"id": "call_1", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"location\":\"Jakarta\"}"}}]},
            {"role": "tool", "tool_call_id": "call_1", "content": "{\"temperature\": 32}"}
        ],
        "tools": [{"type": "function", "function": {"name": "get_weather",
            "parameters": {"type": "object", "properties": {"location": {"type": "string"}}}}}]
    });
    let out = openai_to_gemini(&body).to_string();
    assert!(out.contains("functionResponse"), "{out}");
    assert!(out.contains("get_weather"), "{out}");
}

// go: internal/translator/gemini_tool_preserve_test.go::TestTranslateGeminiResponseFunctionCallPreserved
#[test]
fn gemini_response_function_call_becomes_tool_calls() {
    let response = parse(
        r#"{"candidates":[{"content":{"role":"model","parts":[{"text":"Calling weather tool..."},
        {"functionCall":{"name":"get_weather","args":{"location":"Jakarta"},"id":"call_1"}}]},"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":20}}"#,
    );
    let (out, _) = translate_gemini_response_to_openai(&response, &NoStores).unwrap();
    let text = out.to_string();
    assert!(
        text.contains("tool_calls") && text.contains("get_weather"),
        "{text}"
    );
    assert_eq!(out["choices"][0]["finish_reason"], "tool_calls");
}

fn stream_chunk(
    chunk: &str,
    state: &mut GeminiStreamState,
    stores: &dyn GeminiStores,
) -> Vec<Value> {
    translate_gemini_chunk_to_openai(&parse(chunk), state, stores)
        .iter()
        .filter_map(|event| serde_json::from_str(&event.data).ok())
        .collect()
}

// go: internal/translator/gemini_tool_preserve_test.go::TestTranslateGeminiChunkFunctionCallPreserved
#[test]
fn gemini_chunk_function_call_becomes_a_tool_call_delta() {
    let mut state = GeminiStreamState::default();
    let frames = stream_chunk(
        r#"{"candidates":[{"content":{"role":"model","parts":[{"functionCall":{"name":"search_web","args":{"query":"test"},"id":"call_search_1"}}]},"finishReason":"STOP","index":0}]}"#,
        &mut state,
        &NoStores,
    );
    let text = Value::Array(frames).to_string();
    assert!(
        text.contains("tool_calls") && text.contains("search_web"),
        "{text}"
    );
}

fn names_of(request: &Value) -> (Vec<String>, Vec<String>) {
    let mut calls = Vec::new();
    let mut responses = Vec::new();
    for part in request["contents"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["parts"].as_array().cloned().unwrap_or_default())
    {
        if let Some(name) = part.pointer("/functionCall/name").and_then(Value::as_str) {
            calls.push(name.to_owned());
        }
        if let Some(name) = part
            .pointer("/functionResponse/name")
            .and_then(Value::as_str)
        {
            responses.push(name.to_owned());
        }
    }
    (calls, responses)
}

// go: internal/translator/gemini_tool_names_test.go::TestTranslateOpenAIToGemini_ToolResultNamePairsWithItsCall
#[test]
fn tool_result_name_pairs_with_its_own_call() {
    let call = |id: &str, name: &str| json!({"role": "assistant", "tool_calls": [{"id": id, "type": "function", "function": {"name": name, "arguments": "{}"}}]});
    let result =
        |id: &str, content: &str| json!({"role": "tool", "tool_call_id": id, "content": content});
    let cases = [
        (
            json!([
                call("call_x", "edit"),
                result("call_x", "1"),
                call("call_x", "bash"),
                result("call_x", "2")
            ]),
            vec!["edit", "bash"],
            vec!["edit", "bash"],
        ),
        (
            json!([
                {"role": "assistant", "tool_calls": [
                    {"id": "dup", "type": "function", "function": {"name": "one", "arguments": "{}"}},
                    {"id": "dup", "type": "function", "function": {"name": "two", "arguments": "{}"}}]},
                result("dup", "1"), result("dup", "2")
            ]),
            vec!["one", "two"],
            vec!["one", "two"],
        ),
        (
            json!([
                call("call_a", "alpha"),
                result("call_a", "1"),
                call("call_b", "beta"),
                result("call_b", "2")
            ]),
            vec!["alpha", "beta"],
            vec!["alpha", "beta"],
        ),
        (
            json!([
                call("call_z", "alpha"),
                result("call_z", "1"),
                result("call_z", "2")
            ]),
            vec!["alpha"],
            vec!["alpha", "alpha"],
        ),
    ];
    for (messages, want_calls, want_responses) in cases {
        let out = openai_to_gemini(&json!({"messages": messages}));
        let (calls, responses) = names_of(&out);
        assert_eq!(calls, want_calls, "{messages}");
        assert_eq!(responses, want_responses, "{messages}");
    }
}

const FINISH_REASONS: [(&str, &str); 26] = [
    ("STOP", "stop"),
    ("MAX_TOKENS", "length"),
    ("SAFETY", "content_filter"),
    ("RECITATION", "content_filter"),
    ("BLOCKLIST", "content_filter"),
    ("PROHIBITED_CONTENT", "content_filter"),
    ("LANGUAGE", "content_filter"),
    ("SPII", "content_filter"),
    ("IMAGE_SAFETY", "content_filter"),
    ("IMAGE_PROHIBITED_CONTENT", "content_filter"),
    ("IMAGE_RECITATION", "content_filter"),
    ("MALFORMED_FUNCTION_CALL", "stop"),
    ("UNEXPECTED_TOOL_CALL", "stop"),
    ("TOO_MANY_TOOL_CALLS", "stop"),
    ("MISSING_THOUGHT_SIGNATURE", "stop"),
    ("MALFORMED_RESPONSE", "stop"),
    ("NO_IMAGE", "stop"),
    ("IMAGE_OTHER", "stop"),
    ("CONTINUATION", "stop"),
    ("OTHER", "stop"),
    ("FINISH_REASON_UNSPECIFIED", "stop"),
    ("", "stop"),
    ("stop", "stop"),
    ("max_tokens", "length"),
    ("language", "content_filter"),
    ("image_safety", "content_filter"),
];

// go: internal/translator/gemini_tool_names_test.go::TestGeminiFinishToOpenAI
#[test]
fn gemini_finish_reasons_map_to_openai() {
    for (reason, want) in FINISH_REASONS {
        assert_eq!(finish_to_openai(reason), want, "{reason}");
    }
}

// go: internal/translator/gemini_tool_names_test.go::TestTranslateGeminiResponseToOpenAI_FinishReasons
#[test]
fn buffered_translation_reports_the_mapped_finish_reason() {
    for (reason, want) in &FINISH_REASONS[..16] {
        let body = parse(&format!(
            r#"{{"candidates":[{{"content":{{"parts":[{{"text":"hi"}}]}},"finishReason":"{reason}"}}]}}"#
        ));
        let (out, _) = translate_gemini_response_to_openai(&body, &NoStores).unwrap();
        assert_eq!(out["choices"][0]["finish_reason"], *want, "{reason}");
    }
}

// go: internal/translator/gemini_tool_names_test.go::TestTranslateGeminiChunkToOpenAI_FinishReasons
#[test]
fn streamed_translation_reports_the_mapped_finish_reason() {
    for (reason, want) in &FINISH_REASONS[..16] {
        let mut state = GeminiStreamState::default();
        let frames = stream_chunk(
            &format!(
                r#"{{"candidates":[{{"content":{{"parts":[{{"text":"hi"}}]}},"finishReason":"{reason}","index":0}}]}}"#
            ),
            &mut state,
            &NoStores,
        );
        let finish = frames
            .iter()
            .rev()
            .find_map(|f| {
                f.pointer("/choices/0/finish_reason")
                    .and_then(Value::as_str)
            })
            .unwrap_or_default();
        assert_eq!(finish, *want, "{reason}");
    }
}

fn streamed_ids(chunk: &str, stores: &dyn GeminiStores) -> Vec<String> {
    let mut state = GeminiStreamState::default();
    stream_chunk(chunk, &mut state, stores)
        .iter()
        .flat_map(|f| {
            f.pointer("/choices/0/delta/tool_calls")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
        })
        .filter_map(|call| call["id"].as_str().map(str::to_owned))
        .collect()
}

fn tool_only_result(stores: &dyn GeminiStores, id: &str) -> Value {
    let body = json!({"model": "gemini-test", "messages": [{"role": "tool", "tool_call_id": id, "content": "result"}]});
    let out = openai_to_gemini_with(&body, stores);
    out["contents"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["parts"].as_array().cloned().unwrap_or_default())
        .find_map(|p| p.get("functionResponse").cloned())
        .unwrap_or_else(|| panic!("no functionResponse in {out}"))
}

// go: internal/translator/gemini_tool_call_id_test.go::TestGeminiOpaqueToolCallIDRoundTrip
#[test]
fn opaque_tool_call_ids_round_trip_through_the_store() {
    for gemini_id in ["call_abc123", ""] {
        let stores = MemStores::default();
        let id_field = if gemini_id.is_empty() {
            String::new()
        } else {
            format!(r#","id":"{gemini_id}""#)
        };
        let chunk = format!(
            r#"{{"candidates":[{{"content":{{"parts":[{{"functionCall":{{"name":"read_file","args":{{"path":"a.go"}}{id_field}}}}}]}},"finishReason":"STOP"}}]}}"#
        );
        let ids = streamed_ids(&chunk, &stores);
        assert_eq!(ids.len(), 1, "{ids:?}");
        let id = &ids[0];
        if gemini_id.is_empty() {
            assert!(
                id.ends_with("_0"),
                "generated id {id} must end in the first call's index"
            );
        } else {
            assert_eq!(id, gemini_id);
        }
        let response = tool_only_result(&stores, id);
        assert_eq!(response["name"], "read_file", "{id}");
        assert_eq!(response["id"], *id);
    }
}

// go: internal/translator/gemini_tool_call_id_test.go::TestGeminiNonStreamToolCallIDRoundTrip
#[test]
fn non_stream_tool_call_ids_round_trip_through_the_store() {
    for gemini_id in ["call_abc123", ""] {
        let stores = MemStores::default();
        let id_field = if gemini_id.is_empty() {
            String::new()
        } else {
            format!(r#","id":"{gemini_id}""#)
        };
        let body = parse(&format!(
            r#"{{"candidates":[{{"content":{{"parts":[{{"functionCall":{{"name":"read_file","args":{{"path":"a.go"}}{id_field}}}}}]}},"finishReason":"STOP"}}]}}"#
        ));
        let (out, _) = translate_gemini_response_to_openai(&body, &stores).unwrap();
        let id = out["choices"][0]["message"]["tool_calls"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        if !gemini_id.is_empty() {
            assert_eq!(id, gemini_id);
        }
        let response = tool_only_result(&stores, &id);
        assert_eq!(response["name"], "read_file", "{id}");
        assert_eq!(response["id"], id);
    }
}

// go: internal/translator/gemini_tool_call_id_test.go::TestGeminiToolCallNameResolvesThroughThoughtSignatureSuffix
#[test]
fn tool_call_name_resolves_through_the_thought_signature_suffix() {
    let stores = MemStores::default();
    let chunk = r#"{"candidates":[{"content":{"parts":[{"thoughtSignature":"SIG123","functionCall":{"name":"read_file","args":{"path":"a.go"}}}]},"finishReason":"STOP"}]}"#;
    let ids = streamed_ids(chunk, &stores);
    let id = &ids[0];
    assert!(id.contains("__ts__"), "{id}");
    let response = tool_only_result(&stores, id);
    assert_eq!(response["name"], "read_file");
    // The suffix is a transport encoding and must not reach Gemini.
    assert_eq!(response["id"], id.split("__ts__").next().unwrap());
}

// go: internal/translator/gemini_tool_call_id_test.go::TestGeminiToolResultNamePrefersTheRequestOverTheStore
#[test]
fn request_turn_outranks_the_stored_tool_name() {
    let stores = MemStores::default();
    stores.store_tool_call_name("call_abc123", "read_file", "");
    let body = json!({"model": "gemini-test", "messages": [
        {"role": "assistant", "content": "", "tool_calls": [{"id": "call_abc123", "type": "function", "function": {"name": "write_file", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "call_abc123", "content": "written"}
    ]});
    let out = openai_to_gemini_with(&body, &stores);
    assert_eq!(names_of(&out).1, ["write_file"]);
}

// go: internal/translator/gemini_tool_call_id_test.go::TestGeminiUnknownToolCallIDFallsThroughToTheID
#[test]
fn unknown_tool_call_id_is_used_verbatim_as_the_name() {
    let body = json!({"model": "gemini-test", "messages": [
        {"role": "assistant", "content": "", "tool_calls": [{"id": "call_9_alpha", "type": "function", "function": {"name": "alpha", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "call_nope", "content": "1"}
    ]});
    let out = openai_to_gemini_with(&body, &MemStores::default());
    assert_eq!(names_of(&out).1, ["call_nope"]);
}

// go: internal/translator/gemini_tool_call_id_test.go::TestGeminiParallelToolCallIDsAreDistinct
#[test]
fn parallel_tool_call_ids_are_distinct_and_each_reaches_its_tool() {
    let stores = MemStores::default();
    let chunk = r#"{"candidates":[{"content":{"parts":[
        {"functionCall":{"name":"read_file","args":{"path":"a.go"}}},
        {"functionCall":{"name":"write_file","args":{"path":"b.go"}}},
        {"functionCall":{"name":"read_file","args":{"path":"c.go"}}}]},"finishReason":"STOP"}]}"#;
    let ids = streamed_ids(chunk, &stores);
    assert_eq!(ids.len(), 3, "{ids:?}");
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    assert_eq!(unique.len(), 3, "parallel calls share an id: {ids:?}");
    for (id, want) in ids.iter().zip(["read_file", "write_file", "read_file"]) {
        assert_eq!(tool_only_result(&stores, id)["name"], want, "{id}");
    }
}

fn call_and_response_ids(request: &Value) -> (Vec<String>, Vec<String>) {
    let mut calls = Vec::new();
    let mut responses = Vec::new();
    for part in request["contents"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["parts"].as_array().cloned().unwrap_or_default())
    {
        if let Some(id) = part.pointer("/functionCall/id").and_then(Value::as_str) {
            calls.push(id.to_owned());
        }
        if let Some(id) = part.pointer("/functionResponse/id").and_then(Value::as_str) {
            responses.push(id.to_owned());
        }
    }
    (calls, responses)
}

// go: internal/translator/gemini_tool_call_id_uniquify_test.go::TestTranslateOpenAIToGemini_UniquifiesReplayedToolCallID
#[test]
fn replayed_tool_call_ids_are_made_unique_per_occurrence() {
    let call = |args: &str| json!({"role": "assistant", "content": "", "tool_calls": [{"id": "call_51859", "type": "function", "function": {"name": "read_file", "arguments": args}}]});
    let result =
        |content: &str| json!({"role": "tool", "tool_call_id": "call_51859", "content": content});
    let body = json!({"model": "gemini-3.8-flash", "messages": [
        {"role": "user", "content": "read a.go"},
        call("{\"path\":\"a.go\"}"), result("package a"), call("{\"path\":\"b.go\"}"), result("package b")]});
    let (calls, responses) = call_and_response_ids(&openai_to_gemini(&body));
    assert_eq!(calls.len(), 2);
    assert_ne!(calls[0], calls[1]);
    assert_eq!(calls[0], "call_51859");
    assert_eq!(responses, calls);
}

// go: internal/translator/gemini_tool_call_id_uniquify_test.go::TestTranslateOpenAIToGemini_UniqueIDsPassThroughUnchanged
#[test]
fn unique_tool_call_ids_pass_through_unchanged() {
    let body = json!({"model": "gemini-3.8-flash", "messages": [
        {"role": "user", "content": "run both"},
        {"role": "assistant", "content": "", "tool_calls": [
            {"id": "call_a", "type": "function", "function": {"name": "f", "arguments": "{}"}},
            {"id": "call_b", "type": "function", "function": {"name": "g", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "call_a", "content": "1"},
        {"role": "tool", "tool_call_id": "call_b", "content": "2"}]});
    let (calls, responses) = call_and_response_ids(&openai_to_gemini(&body));
    assert_eq!(calls, ["call_a", "call_b"]);
    assert_eq!(responses, ["call_a", "call_b"]);
}

// go: internal/translator/gemini_tool_call_id_uniquify_test.go::TestTranslateOpenAIToGemini_UniquifierKeepsCounting
#[test]
fn uniquifier_does_not_collide_with_client_ids_ending_in_a_counter() {
    // call_x, call_x-2 (client supplied), call_x, call_x: a naive "-2" suffix would repeat.
    let turn = |id: &str| {
        json!([
        {"role": "assistant", "content": "", "tool_calls": [{"id": id, "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": id, "content": "r"}])
    };
    let mut messages = vec![json!({"role": "user", "content": "go"})];
    for id in ["call_x", "call_x-2", "call_x", "call_x"] {
        messages.extend(turn(id).as_array().unwrap().clone());
    }
    let (calls, _) = call_and_response_ids(&openai_to_gemini(
        &json!({"model": "gemini-3.8-flash", "messages": messages}),
    ));
    let unique: std::collections::HashSet<_> = calls.iter().collect();
    assert_eq!(unique.len(), calls.len(), "{calls:?}");
    assert_eq!(calls[0], "call_x");
    assert_ne!(calls[2], calls[1]);
}

// go: internal/translator/gemini_tool_call_id_uniquify_test.go::TestTranslateOpenAIToGemini_UniquifiedIDKeepsNoSuffix
#[test]
fn uniquified_ids_never_carry_the_thought_signature_suffix() {
    let turn = |id: &str, content: &str| {
        json!([
        {"role": "assistant", "content": "", "tool_calls": [{"id": id, "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": id, "content": content}])
    };
    let mut messages = vec![json!({"role": "user", "content": "twice"})];
    messages.extend(turn("call_x__ts__SIG1", "1").as_array().unwrap().clone());
    messages.extend(turn("call_x__ts__SIG2", "2").as_array().unwrap().clone());
    let out = openai_to_gemini(&json!({"model": "gemini-3.8-flash", "messages": messages}));
    assert!(!out.to_string().contains("__ts__"), "{out}");
    let (calls, responses) = call_and_response_ids(&out);
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls.iter().collect::<std::collections::HashSet<_>>().len(),
        2
    );
    assert_eq!(responses, calls);
}
