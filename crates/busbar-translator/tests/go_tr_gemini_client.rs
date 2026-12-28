use busbar_translator::gemini::client::{
    chat_chunk_to_gemini, chat_response_to_gemini, gemini_client_to_chat_request,
};
use serde_json::{Value, json};

// go: internal/translator/gemini_client_test.go::TestGeminiClientToChatRequest
#[test]
fn gemini_client_request_conversion() {
    let input = json!({"systemInstruction":{"parts":[{"text":"be terse"}]},"contents":[{"role":"user","parts":[{"text":"hello"}]},{"role":"model","parts":[{"text":"hi there"}]},{"role":"user","parts":[{"text":"and again"}]}],"generationConfig":{"maxOutputTokens":128,"temperature":0.4,"topP":0.9}});
    let out = gemini_client_to_chat_request(&input, "deepseek/deepseek-chat", false).unwrap();
    assert_eq!(out["model"], "deepseek/deepseek-chat");
    assert_eq!(out["stream"], false);
    assert_eq!(out["messages"].as_array().unwrap().len(), 4);
    assert_eq!(
        out["messages"][0],
        json!({"role":"system","content":"be terse"})
    );
    assert_eq!(out["messages"][2]["role"], "assistant");
    assert_eq!(out["max_tokens"], 128);
}

// go: internal/translator/gemini_client_test.go::TestGeminiClientPreservesAllToolResults
#[test]
fn gemini_client_preserves_parallel_tool_results() {
    let input = json!({"contents":[{"role":"user","parts":[{"functionResponse":{"name":"get_weather","id":"call_w","response":{"result":"sunny"}}},{"functionResponse":{"name":"get_time","id":"call_t","response":{"result":"noon"}}}]}]});
    let out = gemini_client_to_chat_request(&input, "m", false).unwrap();
    assert_eq!(
        out["messages"][0],
        json!({"role":"tool","tool_call_id":"call_w","content":"\"sunny\""})
    );
    assert_eq!(
        out["messages"][1],
        json!({"role":"tool","tool_call_id":"call_t","content":"\"noon\""})
    );
    let input = json!({"contents":[{"role":"user","parts":[{"functionResponse":{"name":"get_weather","response":{"result":"sunny"}}}]}]});
    assert_eq!(
        gemini_client_to_chat_request(&input, "m", false).unwrap()["messages"][0]["tool_call_id"],
        "call_get_weather"
    );
}

// go: internal/translator/gemini_client_test.go::TestGeminiClientToolResultWithoutResponse
#[test]
fn gemini_client_tool_result_without_response_is_empty_object() {
    let input = json!({"contents":[{"role":"user","parts":[{"functionResponse":{"name":"get_weather","id":"call_w"}}]}]});
    assert_eq!(
        gemini_client_to_chat_request(&input, "m", false).unwrap()["messages"][0]["content"],
        "{}"
    );
}

// go: internal/translator/gemini_client_test.go::TestGeminiClientToolCallAndResponsePair
#[test]
fn gemini_client_tool_call_and_response_pair() {
    let input = json!({"contents":[{"role":"model","parts":[{"functionCall":{"name":"read_file","args":{"path":"/x"}}}]},{"role":"user","parts":[{"functionResponse":{"name":"read_file","response":{"result":"ok"}}}]}]});
    let out = gemini_client_to_chat_request(&input, "m", false).unwrap();
    let id = &out["messages"][0]["tool_calls"][0]["id"];
    assert_eq!(id, "call_read_file");
    assert_eq!(out["messages"][1]["tool_call_id"], *id);
    assert_eq!(out["messages"][1]["role"], "tool");
}

// go: internal/translator/gemini_client_test.go::TestGeminiClientInlineDataBecomesAnImageBlock
#[test]
fn gemini_client_inline_data_becomes_image_block() {
    let input = json!({"contents":[{"role":"user","parts":[{"text":"what is this"},{"inlineData":{"mimeType":"image/png","data":"AAAA"}}]}]});
    let content =
        &gemini_client_to_chat_request(&input, "m", false).unwrap()["messages"][0]["content"];
    assert_eq!(
        content[1],
        json!({"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}})
    );
}

// go: internal/translator/gemini_client_test.go::TestGeminiClientToolDeclarationKeepsItsSchema
#[test]
fn gemini_client_tool_declaration_keeps_schema() {
    let input = json!({"contents":[{"role":"user","parts":[{"text":"x"}]}],"tools":[{"functionDeclarations":[{"name":"read_file","description":"read","parameters":{"type":"object","properties":{"path":{"type":"string"}}}}]}]});
    let out = gemini_client_to_chat_request(&input, "m", false).unwrap();
    assert_eq!(out["tools"][0]["function"]["name"], "read_file");
    assert_eq!(
        out["tools"][0]["function"]["parameters"]["properties"]["path"]["type"],
        "string"
    );
}

// go: internal/translator/gemini_client_test.go::TestChatResponseToGeminiReportsCachedTokens
#[test]
fn chat_response_to_gemini_reports_cache_count_presence() {
    for (details, expected) in [
        (json!({"cached_tokens":800}), json!(800)),
        (json!({"cached_tokens":0}), json!(0)),
    ] {
        let chat = json!({"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000,"completion_tokens":5,"total_tokens":1005,"prompt_tokens_details":details}});
        assert_eq!(
            chat_response_to_gemini(&chat, "m")["usageMetadata"]["cachedContentTokenCount"],
            expected
        );
    }
    let chat = json!({"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1000,"completion_tokens":5,"total_tokens":1005}});
    assert!(
        chat_response_to_gemini(&chat, "m")["usageMetadata"]
            .get("cachedContentTokenCount")
            .is_none()
    );
}

// go: internal/translator/gemini_client_test.go::TestChatResponseToGeminiMapsFinishReasons
#[test]
fn chat_response_to_gemini_maps_finish_reasons() {
    for (reason, expected) in [
        ("stop", "STOP"),
        ("length", "MAX_TOKENS"),
        ("tool_calls", "STOP"),
        ("content_filter", "SAFETY"),
    ] {
        let out = chat_response_to_gemini(
            &json!({"choices":[{"message":{"content":"x"},"finish_reason":reason}]}),
            "m",
        );
        assert_eq!(out["candidates"][0]["finishReason"], expected);
    }
}

// go: internal/translator/gemini_client_test.go::TestChatChunkToGeminiDropsEmptyDeltas
#[test]
fn chat_chunk_to_gemini_drops_empty_deltas() {
    assert!(
        chat_chunk_to_gemini(
            &json!({"choices":[{"delta":{"role":"assistant"},"finish_reason":null}]}),
            "m"
        )
        .is_none()
    );
    assert_eq!(
        chat_chunk_to_gemini(
            &json!({"choices":[{"delta":{"content":"Hi"},"finish_reason":null}]}),
            "m"
        )
        .unwrap()["candidates"][0]["content"]["parts"][0]["text"],
        "Hi"
    );
    assert_eq!(
        chat_chunk_to_gemini(
            &json!({"choices":[{"delta":{"reasoning_content":"thinking"},"finish_reason":null}]}),
            "m"
        )
        .unwrap()["candidates"][0]["content"]["parts"][0]["thought"],
        true
    );
}

fn b64(text: impl AsRef<[u8]>) -> String {
    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, text)
}

fn client_chat(body: Value) -> Result<Value, busbar_core::Error> {
    gemini_client_to_chat_request(&body, "m", false)
}

fn render_blocks(content: &Value) -> Vec<String> {
    match content {
        Value::String(text) => vec![format!("text:{text}")],
        Value::Array(blocks) => blocks
            .iter()
            .map(|block| match block["type"].as_str() {
                Some("text") => format!("text:{}", block["text"].as_str().unwrap_or_default()),
                Some("image_url") => format!(
                    "image:{}",
                    block["image_url"]["url"].as_str().unwrap_or_default()
                ),
                other => format!("{other:?}"),
            })
            .collect(),
        other => vec![other.to_string()],
    }
}

// go: internal/translator/gemini_client_test.go::TestChatChunkToGeminiCachedContentTokenPresence
#[test]
fn cached_content_token_count_presence_follows_the_details_object() {
    let base = json!([{"index": 0, "delta": {}, "finish_reason": "stop"}]);
    let usage = |extra: Value| {
        let mut usage =
            json!({"prompt_tokens": 1000, "completion_tokens": 5, "total_tokens": 1005});
        if let (Some(target), Some(extra)) = (usage.as_object_mut(), extra.as_object()) {
            target.extend(extra.clone());
        }
        usage
    };
    let cases = [
        (
            usage(json!({"prompt_tokens_details": {"cached_tokens": 800}})),
            Some(800),
        ),
        (
            usage(json!({"prompt_tokens_details": {"cache_creation_tokens": 7}})),
            Some(0),
        ),
        (
            usage(json!({"prompt_tokens_details": {"cached_tokens": 0}})),
            Some(0),
        ),
        (usage(json!({"prompt_tokens_details": null})), None),
        (usage(json!({})), None),
    ];
    for (usage, want) in cases {
        let frame = chat_chunk_to_gemini(&json!({"choices": base, "usage": usage}), "m")
            .expect("final chunk kept");
        let meta = &frame["usageMetadata"];
        assert_eq!(
            (
                &meta["promptTokenCount"],
                &meta["candidatesTokenCount"],
                &meta["totalTokenCount"]
            ),
            (&json!(1000), &json!(5), &json!(1005)),
            "{usage}"
        );
        match want {
            Some(count) => assert_eq!(meta["cachedContentTokenCount"], count, "{usage}"),
            None => assert!(
                meta.get("cachedContentTokenCount").is_none(),
                "{usage}: {meta}"
            ),
        }
    }
}

// go: internal/translator/gemini_client_test.go::TestChatChunkToGeminiFinalChunkCarriesUsage
#[test]
fn final_chunk_carries_usage() {
    let frame = chat_chunk_to_gemini(
        &json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8}}),
        "m",
    )
    .expect("final chunk kept");
    assert_eq!(frame["candidates"][0]["finishReason"], "STOP");
    assert_eq!(frame["usageMetadata"]["totalTokenCount"], 8);
}

// go: internal/translator/gemini_client_test.go::TestGeminiClientToolResultPayloadByteStable
#[test]
fn tool_result_payload_is_byte_stable() {
    let body = json!({"contents": [{"role": "user", "parts": [{"functionResponse": {"name": "read_file", "id": "call_f",
        "response": {"result": {"path": "/x", "size": 12, "alpha": 1, "beta": 2, "gamma": 3}}}}]}]});
    let mut seen = std::collections::HashSet::new();
    for _ in 0..300 {
        let out = client_chat(body.clone()).unwrap();
        assert_eq!(out["messages"].as_array().unwrap().len(), 1);
        seen.insert(out["messages"][0]["content"].as_str().unwrap().to_owned());
    }
    assert_eq!(seen.len(), 1, "payload unstable: {seen:?}");
}

// go: internal/translator/gemini_client_test.go::TestGeminiClientInlineTextAttachments
#[test]
fn inline_text_attachments() {
    let doc = "# Hướng dẫn 🌿\nNội dung tiếng Việt";
    let json_doc = r#"{"ok":true,"note":"café"}"#;
    let cases: Vec<(String, Vec<String>)> = vec![
        (
            format!(r#"[{{"text":"Read this file:"}},{{"inlineData":{{"mimeType":"text/plain","data":"{}"}}}}]"#, b64(doc)),
            vec![format!("text:Read this file:\n{doc}")],
        ),
        (
            format!(r#"[{{"inlineData":{{"mimeType":"application/json","data":"{}"}}}}]"#, b64(json_doc)),
            vec![format!("text:{json_doc}")],
        ),
        (
            format!(r#"[{{"inlineData":{{"mimeType":"application/ld+json","data":"{}"}}}}]"#, b64(json_doc)),
            vec![format!("text:{json_doc}")],
        ),
        (
            format!(r#"[{{"inlineData":{{"mimeType":"TEXT/PLAIN; charset=utf-8","data":"{}"}}}}]"#, b64("café")),
            vec!["text:café".to_owned()],
        ),
        (
            r#"[{"text":"before"},{"inlineData":{"mimeType":"image/png","data":"AAAA"}},{"text":"after"}]"#.into(),
            vec!["text:before".into(), "image:data:image/png;base64,AAAA".into(), "text:after".into()],
        ),
        (
            r#"[{"inlineData":{"mimeType":"image/svg+xml","data":"PHN2Zz48L3N2Zz4="}}]"#.into(),
            vec!["image:data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=".into()],
        ),
        (
            r#"[{"inlineData":{"mimeType":"IMAGE/PNG; name=example.png","data":"iVBORw0KGgo="}}]"#.into(),
            vec!["image:data:IMAGE/PNG; name=example.png;base64,iVBORw0KGgo=".into()],
        ),
        (
            format!(
                r#"[{{"text":"look"}},{{"inlineData":{{"mimeType":"image/png","data":"AAAA"}}}},{{"inlineData":{{"mimeType":"text/plain","data":"{}"}}}},{{"text":"done"}}]"#,
                b64(doc)
            ),
            vec!["text:look".into(), "image:data:image/png;base64,AAAA".into(), format!("text:{doc}\ndone")],
        ),
    ];
    for (parts, want) in cases {
        let body: Value = serde_json::from_str(&format!(
            r#"{{"contents":[{{"role":"user","parts":{parts}}}]}}"#
        ))
        .unwrap();
        let out = client_chat(body).unwrap_or_else(|e| panic!("{parts}: {e}"));
        assert_eq!(out["messages"].as_array().unwrap().len(), 1, "{out}");
        assert_eq!(
            render_blocks(&out["messages"][0]["content"]),
            want,
            "{parts}"
        );
    }
}

const MAX_INLINE_TEXT_BYTES: usize = 1 << 20;

// go: internal/translator/gemini_client_test.go::TestGeminiClientInlineDataRejections
#[test]
fn inline_data_rejections_name_the_reason() {
    let at_bound = "a".repeat(MAX_INLINE_TEXT_BYTES);
    let cases = [
        (
            r#"[{"inlineData":{"mimeType":"application/octet-stream","data":"AAEC"}}]"#.to_owned(),
            "unsupported inline data media type",
        ),
        (
            r#"[{"inlineData":{"mimeType":"text/plain","data":"not base64!"}}]"#.to_owned(),
            "invalid inline text data",
        ),
        (
            format!(
                r#"[{{"inlineData":{{"mimeType":"text/plain","data":"{}"}}}}]"#,
                b64([0xff, 0xfe])
            ),
            "not valid UTF-8",
        ),
        (
            format!(
                r#"[{{"inlineData":{{"mimeType":"text/plain","data":"{}"}}}}]"#,
                b64(format!("{at_bound}a"))
            ),
            "exceeds 1048576 bytes",
        ),
    ];
    for (parts, want) in cases {
        let body: Value = serde_json::from_str(&format!(
            r#"{{"contents":[{{"role":"user","parts":{parts}}}]}}"#
        ))
        .unwrap();
        let err = client_chat(body).expect_err("a refused payload was accepted");
        assert!(err.to_string().contains(want), "{want}: {err}");
    }
}

// go: internal/translator/gemini_client_test.go::TestGeminiClientInlineTextAttachmentSizeBoundary
#[test]
fn inline_text_at_the_size_ceiling_is_accepted() {
    let at_bound = "a".repeat(MAX_INLINE_TEXT_BYTES);
    let body = json!({"contents": [{"role": "user", "parts": [{"inlineData": {"mimeType": "text/plain", "data": b64(&at_bound)}}]}]});
    let out = client_chat(body).expect("a payload at the ceiling is accepted");
    assert_eq!(
        out["messages"][0]["content"].as_str().map(str::len),
        Some(at_bound.len())
    );
}
