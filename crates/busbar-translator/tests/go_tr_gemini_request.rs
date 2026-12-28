mod common;

use common::openai_to_gemini;
use busbar_translator::gemini::{
    parts::remote_image_mime_type, parts::sanitize_function_response_payload, response_format,
};
use serde_json::{Value, json};

fn translate(body: &str) -> Value {
    openai_to_gemini(&serde_json::from_str(body).expect("fixture json"))
}

fn thinking_config(out: &Value) -> &Value {
    out.pointer("/generationConfig/thinkingConfig")
        .unwrap_or_else(|| panic!("expected thinkingConfig in {out}"))
}

fn max_tokens(out: &Value) -> f64 {
    out.pointer("/generationConfig/maxOutputTokens")
        .and_then(Value::as_f64)
        .unwrap_or_else(|| panic!("expected maxOutputTokens in {out}"))
}

fn request(model: &str, extra: &str) -> String {
    format!(r#"{{"model":"{model}",{extra}"messages":[{{"role":"user","content":"hi"}}]}}"#)
}

// go: internal/translator/gemini_thinking_test.go::TestTranslateOpenAIToGeminiWritesMaxOutputTokens
#[test]
fn thinking_effort_writes_a_positive_output_budget() {
    let out = translate(&request(
        "gemini-2.5-flash",
        r#""reasoning_effort":"high","#,
    ));
    assert!(max_tokens(&out) > 0.0);
}

// go: internal/translator/gemini_thinking_test.go::TestTranslateOpenAIToGemini_ThinkingParity
#[test]
fn thinking_parity() {
    let out = translate(&request(
        "gemini-2.5-flash",
        r#""reasoning_effort":"high","#,
    ));
    let tc = thinking_config(&out);
    assert_eq!(
        (&tc["thinkingBudget"], &tc["includeThoughts"]),
        (&json!(24576), &json!(true))
    );
    assert_eq!(max_tokens(&out), 32768.0);

    let out = translate(&request("gemini-3-pro", r#""reasoning_effort":"high","#));
    let tc = thinking_config(&out);
    assert_eq!(
        (&tc["thinkingLevel"], &tc["includeThoughts"]),
        (&json!("high"), &json!(true))
    );
    assert_eq!(max_tokens(&out), 65535.0);

    let out = translate(&request("gemini-3-pro", r#""reasoning_effort":"auto","#));
    assert_eq!(thinking_config(&out)["thinkingLevel"], "high");
    let out = translate(&request(
        "gemini-2.5-flash",
        r#""reasoning_effort":"auto","#,
    ));
    assert_eq!(thinking_config(&out)["thinkingBudget"], -1);

    let out = translate(&request(
        "gemini-2.5-flash",
        r#""reasoning_effort":"none","#,
    ));
    let tc = thinking_config(&out);
    assert_eq!(
        (&tc["thinkingBudget"], &tc["includeThoughts"]),
        (&json!(0), &json!(false))
    );
    let out = translate(&request("gemini-3-pro", r#""reasoning_effort":"none","#));
    let tc = thinking_config(&out);
    assert_eq!(
        (&tc["thinkingLevel"], &tc["includeThoughts"]),
        (&json!("minimal"), &json!(false))
    );

    let out = translate(&request("gemini-3-pro", ""));
    assert!(out.pointer("/generationConfig/thinkingConfig").is_none());

    let out = translate(&request(
        "gemini-3-pro",
        r#""reasoning_effort":"high","max_tokens":100000,"#,
    ));
    assert_eq!(max_tokens(&out), 100000.0);
}

// go: internal/translator/gemini_thinking_test.go::TestTranslateOpenAIToGemini_IncludeThoughtsDefault
#[test]
fn include_thoughts_defaults() {
    for (model, effort, level, include) in [
        ("gemini-3.8-flash", "high", "high", true),
        ("gemini-4-argon", "high", "high", true),
        ("gemini-3-pro", "none", "minimal", false),
        ("gemini-3.8-flash", "none", "low", true),
    ] {
        let out = translate(&request(
            model,
            &format!(r#""reasoning_effort":"{effort}","#),
        ));
        let tc = thinking_config(&out);
        assert_eq!(tc["thinkingLevel"], level, "{model} {effort}");
        assert_eq!(tc["includeThoughts"], include, "{model} {effort}");
    }
}

// go: internal/translator/gemini_thinking_test.go::TestTranslateOpenAIToGemini_IncludeThoughtsOptOut
#[test]
fn include_thoughts_opt_out() {
    for (model, extra, level, include) in [
        (
            "gemini-3.8-flash",
            r#""reasoning_effort":"high","include_thoughts":false,"#,
            "high",
            false,
        ),
        (
            "gemini-3.8-flash",
            r#""reasoning_effort":"high","includeThoughts":false,"#,
            "high",
            false,
        ),
        (
            "gemini-3.8-flash",
            r#""reasoning_effort":"none","include_thoughts":false,"#,
            "low",
            false,
        ),
        (
            "gemini-3-pro",
            r#""reasoning_effort":"high","includeThoughts":true,"#,
            "high",
            true,
        ),
        (
            "gemini-3-pro",
            r#""reasoning_effort":"medium","#,
            "medium",
            true,
        ),
    ] {
        let out = translate(&request(model, extra));
        let tc = thinking_config(&out);
        assert_eq!(tc["thinkingLevel"], level, "{extra}");
        assert_eq!(tc["includeThoughts"], include, "{extra}");
    }
}

fn response_payload(out: &Value) -> Value {
    out["contents"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|c| c["parts"].as_array().cloned().unwrap_or_default())
        .find_map(|p| p.pointer("/functionResponse/response/result").cloned())
        .expect("functionResponse part")
}

fn tool_result(content: &str) -> Value {
    translate(&json!({"model": "gemini-3.8-flash", "messages": [
        {"role": "user", "content": "go"},
        {"role": "assistant", "content": "", "tool_calls": [{"id": "call_s", "type": "function", "function": {"name": "webfetch", "arguments": "{}"}}]},
        {"role": "tool", "tool_call_id": "call_s", "content": content}]}).to_string())
}

// go: internal/translator/gemini_function_response_test.go::TestTranslateOpenAIToGemini_RenamesReservedResponseKeys
#[test]
fn reserved_ref_keys_are_renamed_in_tool_results() {
    let out = tool_result(
        r##"{"schema":{"$ref":"#/$defs/Node","title":"kept","nested":{"items":[{"$ref":"#/$defs/Item"}]}}}"##,
    );
    assert!(!out.to_string().contains(r#""$ref""#), "{out}");
    let schema = &response_payload(&out)["schema"];
    assert_eq!(schema["_ref"], "#/$defs/Node");
    assert_eq!(schema["title"], "kept");
    assert_eq!(schema["nested"]["items"][0]["_ref"], "#/$defs/Item");
}

// go: internal/translator/gemini_function_response_test.go::TestTranslateOpenAIToGemini_LeavesOrdinaryResultsUnchanged
#[test]
fn ordinary_tool_results_are_unchanged() {
    let payload = response_payload(&tool_result(r#"{"ok":true,"rows":[1,2]}"#));
    assert_eq!(payload["ok"], true);
    assert_eq!(payload["rows"], json!([1, 2]));
}

// go: internal/translator/gemini_function_response_test.go::TestSanitizeGeminiFunctionResponsePayload
#[test]
fn sanitizer_renames_ref_everywhere_it_nests() {
    let cases = [
        (json!("plain text"), json!("plain text")),
        (json!({"a": 1}), json!({"a": 1})),
        (json!({"$ref": "#/$defs/A"}), json!({"_ref": "#/$defs/A"})),
        (
            json!({"allOf": [{"$ref": "#/$defs/B"}]}),
            json!({"allOf": [{"_ref": "#/$defs/B"}]}),
        ),
        (
            json!({"$ref": "#/$defs/C", "definitions": {"$ref": "#/$defs/D"}}),
            json!({"_ref": "#/$defs/C", "definitions": {"_ref": "#/$defs/D"}}),
        ),
        (
            json!([[{"x": {"$ref": "#/$defs/E"}}]]),
            json!([[{"x": {"_ref": "#/$defs/E"}}]]),
        ),
        (
            json!({"$schema": "x", "$id": "y"}),
            json!({"$schema": "x", "$id": "y"}),
        ),
    ];
    for (mut input, want) in cases {
        sanitize_function_response_payload(&mut input);
        assert_eq!(input, want);
    }
}

// go: internal/translator/gemini_function_response_test.go::TestSanitizeGeminiFunctionResponsePayload_DoesNotMutateInput
#[test]
fn sanitizer_works_on_a_copy_when_the_caller_keeps_the_original() {
    // The Rust sanitizer rewrites in place, so a caller that needs the original clones first;
    // the clone is what changes.
    let original = json!({"$ref": "#/$defs/A", "keep": "yes"});
    let mut copy = original.clone();
    sanitize_function_response_payload(&mut copy);
    assert_eq!(copy["_ref"], "#/$defs/A");
    assert_eq!(original["$ref"], "#/$defs/A");
    assert!(original.get("_ref").is_none());
}

// go: internal/translator/gemini_vision_test.go::TestOpenAIToGemini_HttpImageUrl_FileData
#[test]
fn http_image_url_becomes_file_data() {
    let out = translate(
        r#"{"model":"gemini-2.5-flash","messages":[{"role":"user","content":[
            {"type":"text","text":"What is in this image?"},
            {"type":"image_url","image_url":{"url":"https://example.com/photo.jpg"}}]}]}"#,
    );
    let contents = out["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 1);
    let parts = contents[0]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["text"], "What is in this image?");
    assert_eq!(
        parts[1]["fileData"]["fileUri"],
        "https://example.com/photo.jpg"
    );
    assert_eq!(parts[1]["fileData"]["mimeType"], "image/jpeg");
}

// go: internal/translator/gemini_vision_test.go::TestOpenAIToGemini_RemoteImageMimeType
#[test]
fn remote_image_mime_types() {
    for (url, want) in [
        ("https://example.com/photo.jpg?x=1", "image/jpeg"),
        ("https://example.com/a.webp", "image/webp"),
        ("http://example.com/a.gif", "image/gif"),
        ("https://example.com/a.bmp", "image/bmp"),
        ("https://example.com/a.tiff", "image/png"),
        ("https://example.com/photo", "image/png"),
        ("https://example.com/A.JPG", "image/jpeg"),
    ] {
        assert_eq!(remote_image_mime_type(url), want, "{url}");
    }
}

// go: internal/translator/gemini_vision_test.go::TestOpenAIToGemini_InputAudio
#[test]
fn input_audio_becomes_inline_data() {
    let out = translate(
        r#"{"model":"gemini-2.5-flash","messages":[{"role":"user","content":[
            {"type":"input_audio","input_audio":{"data":"dGVzdGF1ZGlv","format":"mp3"}}]}]}"#,
    );
    let parts = out["contents"][0]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0]["inlineData"]["mimeType"], "audio/mpeg");
    assert_eq!(parts[0]["inlineData"]["data"], "dGVzdGF1ZGlv");
}

// go: internal/translator/gemini_structured_test.go::TestGeminiResponseFormat
#[test]
fn response_format_cases() {
    type Want<'a> = Option<(&'a str, Option<&'a str>)>;
    let cases: [(&str, Want); 10] = [
        ("", None),
        ("null", None),
        (
            r#"{"type":"json_object"}"#,
            Some(("application/json", None)),
        ),
        (
            r#"{"type":"json_schema","json_schema":{"name":"resp","schema":{"type":"OBJECT","properties":{"name":{"type":"STRING"}}}}}"#,
            Some(("application/json", Some(r#""type":"object""#))),
        ),
        (
            r#"{"type":"json_schema","json_schema":{"schema":{"type":"ARRAY","items":{"type":"OBJECT","properties":{"v":{"type":"BOOLEAN"}}}}}}"#,
            Some(("application/json", Some(r#""type":"array""#))),
        ),
        (
            r#"{"type":"json_schema","json_schema":{"name":"resp"}}"#,
            Some(("application/json", None)),
        ),
        (
            r#"{"type":"json_schema","json_schema":{"schema":null}}"#,
            Some(("application/json", None)),
        ),
        (r#"{"type":"csv"}"#, None),
        (r#"{"type":"#, None),
        (r#""json_object""#, None),
    ];
    for (raw, want) in cases {
        let value = serde_json::from_str::<Value>(raw).unwrap_or(Value::Null);
        let got = response_format(&value);
        match want {
            None => assert!(got.is_none(), "{raw}: {got:?}"),
            Some((mime, schema)) => {
                let (got_mime, got_schema) =
                    got.unwrap_or_else(|| panic!("{raw}: expected a format"));
                assert_eq!(got_mime, mime, "{raw}");
                match schema {
                    Some(fragment) => assert!(
                        got_schema.expect("schema").to_string().contains(fragment),
                        "{raw}"
                    ),
                    None => assert!(got_schema.is_none(), "{raw}"),
                }
            }
        }
    }
}

// go: internal/translator/gemini_structured_test.go::TestGeminiResponseFormatLowercasesOnlyTypeKeys
#[test]
fn response_format_lowercases_only_type_keys() {
    let (_, schema) = response_format(&json!({"type": "json_schema", "json_schema": {"schema": {
        "type": "OBJECT",
        "properties": {"status": {"type": "STRING", "enum": ["OBJECT", "active"]}}
    }}}))
    .unwrap();
    let status = &schema.unwrap()["properties"]["status"];
    assert_eq!(status["type"], "string");
    assert_eq!(status["enum"], json!(["OBJECT", "active"]));
}

// go: internal/translator/gemini_structured_test.go::TestTranslateOpenAIToGeminiCarriesResponseFormat
#[test]
fn request_carries_response_format() {
    let with = |format: &str| {
        translate(&format!(
            r#"{{"model":"gemini-2.5-pro","messages":[{{"role":"user","content":"hi"}}],"response_format":{format}}}"#
        ))
    };
    let out = with(
        r#"{"type":"json_schema","json_schema":{"name":"r","schema":{"type":"OBJECT","properties":{"a":{"type":"STRING"}}}}}"#,
    );
    assert_eq!(
        out["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert!(out["generationConfig"].get("responseJsonSchema").is_some());
    let out = with(r#"{"type":"json_object"}"#);
    assert_eq!(
        out["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert!(out["generationConfig"].get("responseJsonSchema").is_none());
    let out =
        translate(r#"{"model":"gemini-2.5-pro","messages":[{"role":"user","content":"hi"}]}"#);
    assert!(out.pointer("/generationConfig/responseMimeType").is_none());
}
