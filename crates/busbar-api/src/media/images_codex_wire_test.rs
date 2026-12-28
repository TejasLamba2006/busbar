use serde_json::{Value, json};

use super::*;

fn request(value: Value) -> CodexImageRequest {
    serde_json::from_value(value).unwrap()
}

/// The event stream the Responses endpoint emits for a generated image.
fn image_stream(image: &str, usage: &str) -> String {
    format!(
        "event: response.created\ndata: {{\"type\":\"response.created\",\"response\":{{\"id\":\"resp_1\"}}}}\n\n\
         event: response.image_generation_call.partial_image\ndata: {{\"partial_image_b64\":\"cG9ydGlhbA==\",\"partial_image_index\":0}}\n\n\
         event: response.output_item.done\ndata: {{\"type\":\"response.output_item.done\",\"item\":{{\"type\":\"image_generation_call\",\"result\":\"{image}\"}}}}\n\n\
         event: response.completed\ndata: {{\"type\":\"response.completed\",\"response\":{{\"id\":\"resp_1\",\"usage\":{usage}}}}}\n\n"
    )
}

// go: internal/handlers/media/codex_image_test.go::TestCodexImageModels
#[test]
fn codex_image_models_split_the_catalog_id() {
    for (name, model, want) in [
        (
            "tool model answers with the main model",
            "gpt-image-2.5",
            ("gpt-image-2.5", MAIN_MODEL, "gpt-image-2.5"),
        ),
        (
            "suffixed model strips the suffix and carries no tool",
            "gpt-5.6-sol-image",
            ("gpt-5.6-sol", "gpt-5.6-sol", ""),
        ),
        (
            "a bare id is used as-is",
            "gpt-5.6-sol",
            ("gpt-5.6-sol", "gpt-5.6-sol", ""),
        ),
    ] {
        let (clean, responses, tool) = codex_image_models(model);
        assert_eq!((clean.as_str(), responses.as_str(), tool.as_str()), want, "{name}");
    }
}

// go: internal/handlers/media/codex_image_test.go::TestCodexImageDataURL
#[test]
fn codex_image_data_url_wraps_only_bare_base64() {
    for (name, input, want) in [
        ("blank is dropped", "  ", ""),
        ("data url passes through", "data:image/webp;base64,AAA", "data:image/webp;base64,AAA"),
        ("https url passes through", "https://cdn.example/a.png", "https://cdn.example/a.png"),
        ("http url passes through", "http://cdn.example/a.png", "http://cdn.example/a.png"),
        ("bare base64 is wrapped", "AAA", "data:image/png;base64,AAA"),
    ] {
        assert_eq!(codex_image_data_url(input), want, "{name}");
    }
}

// go: internal/handlers/media/codex_image_test.go::TestNormalizeCodexImageUsage
#[test]
fn normalize_codex_image_usage_discards_unusable_counters() {
    struct Case {
        name: &'static str,
        input: &'static str,
        want: Option<(i64, i64)>,
        cached: Option<i64>,
        reasoning: Option<i64>,
    }
    let cases = [
        Case { name: "responses style counters", input: r#"{"input_tokens":10,"output_tokens":5}"#, want: Some((10, 15)), cached: None, reasoning: None },
        Case { name: "chat style counters", input: r#"{"prompt_tokens":7,"completion_tokens":3}"#, want: Some((7, 10)), cached: None, reasoning: None },
        Case { name: "explicit total is honoured", input: r#"{"input_tokens":10,"output_tokens":5,"total_tokens":99}"#, want: Some((10, 99)), cached: None, reasoning: None },
        Case {
            name: "cached and reasoning details are carried",
            input: r#"{"input_tokens":10,"output_tokens":5,"input_tokens_details":{"cached_tokens":4},"output_tokens_details":{"reasoning_tokens":2}}"#,
            want: Some((10, 15)),
            cached: Some(4),
            reasoning: Some(2),
        },
        Case { name: "missing input", input: r#"{"output_tokens":5}"#, want: None, cached: None, reasoning: None },
        Case { name: "missing output", input: r#"{"input_tokens":5}"#, want: None, cached: None, reasoning: None },
        Case { name: "negative input", input: r#"{"input_tokens":-1,"output_tokens":5}"#, want: None, cached: None, reasoning: None },
        Case { name: "fractional output", input: r#"{"input_tokens":1,"output_tokens":1.5}"#, want: None, cached: None, reasoning: None },
        Case { name: "not an object", input: r#""nope""#, want: None, cached: None, reasoning: None },
        Case {
            name: "unusable cached detail is dropped, not invented",
            input: r#"{"input_tokens":10,"output_tokens":5,"input_tokens_details":{"cached_tokens":-2}}"#,
            want: Some((10, 15)),
            cached: None,
            reasoning: None,
        },
    ];
    for case in cases {
        let raw: Value = serde_json::from_str(case.input).unwrap();
        let got = normalize_codex_image_usage(&raw);
        match case.want {
            None => assert!(got.is_none(), "{}: expected the usage to be discarded, got {got:?}", case.name),
            Some((prompt, total)) => {
                let got = got.unwrap_or_else(|| panic!("{}: expected a usage object", case.name));
                assert_eq!((got.prompt_tokens, got.total_tokens), (prompt, total), "{}", case.name);
                assert_eq!(got.cached_tokens, case.cached, "{}: cached", case.name);
                assert_eq!(got.reasoning_tokens, case.reasoning, "{}: reasoning", case.name);
            }
        }
    }
}

// go: internal/handlers/media/codex_image_test.go::TestParseCodexImageStream
#[test]
fn parse_codex_image_stream_reads_image_and_usage() {
    // usage nested under response
    let parsed = parse_codex_image_stream(image_stream("aW1hZ2U=", r#"{"input_tokens":8,"output_tokens":2}"#).as_bytes());
    assert_eq!(parsed.image, "aW1hZ2U=");
    let usage = parsed.usage.expect("usage");
    assert_eq!((usage.prompt_tokens, usage.total_tokens), (8, 10));

    // usage at the top level and response.done
    let stream = "event: response.output_item.done\n\
        data: {\"item\":{\"type\":\"image_generation_call\",\"result\":\"aW1n\"}}\n\n\
        event: response.done\n\
        data: {\"usage\":{\"input_tokens\":3,\"output_tokens\":4,\"total_tokens\":7}}\n\n";
    let parsed = parse_codex_image_stream(stream.as_bytes());
    assert_eq!(parsed.image, "aW1n");
    let usage = parsed.usage.expect("usage");
    assert_eq!((usage.prompt_tokens, usage.total_tokens), (3, 7));

    // no usage reported
    let stream = "event: response.output_item.done\n\
        data: {\"item\":{\"type\":\"image_generation_call\",\"result\":\"aW1n\"}}\n\n";
    assert!(parse_codex_image_stream(stream.as_bytes()).usage.is_none());

    // no image reported
    let stream = "event: response.completed\n\
        data: {\"response\":{\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n";
    assert_eq!(parse_codex_image_stream(stream.as_bytes()).image, "");

    // a later image wins over an earlier one
    let stream = "event: response.output_item.done\n\
        data: {\"item\":{\"type\":\"image_generation_call\",\"result\":\"first\"}}\n\n\
        event: response.output_item.done\n\
        data: {\"item\":{\"type\":\"image_generation_call\",\"result\":\"second\"}}\n\n";
    assert_eq!(parse_codex_image_stream(stream.as_bytes()).image, "second");
}

// go: internal/handlers/media/codex_image_test.go::TestParseCodexImageStream_SurfacesError
#[test]
fn parse_codex_image_stream_surfaces_the_upstream_error() {
    for (name, stream, want) in [
        (
            "response.failed with response.error.message",
            "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"Complexity 'medium' is not supported for this image model\"}}}\n\n",
            "Complexity 'medium' is not supported for this image model",
        ),
        (
            "error event with top-level error object",
            "event: error\ndata: {\"error\":{\"message\":\"account is not entitled\"}}\n\n",
            "account is not entitled",
        ),
        (
            "response.failed with item.error.message",
            "event: response.failed\ndata: {\"item\":{\"error\":{\"message\":\"quota exceeded\"}}}\n\n",
            "quota exceeded",
        ),
        (
            "response.failed with response.status_details.error.message",
            "event: response.failed\ndata: {\"type\":\"response.failed\",\"response\":{\"status_details\":{\"error\":{\"message\":\"rate limit hit for image generation\"}}}}\n\n",
            "rate limit hit for image generation",
        ),
        (
            "error event with top-level message field",
            "event: error\ndata: {\"message\":\"the upstream rejected this request\"}\n\n",
            "the upstream rejected this request",
        ),
        (
            "error event with bare string payload",
            "event: error\ndata: \"upstream exploded\"\n\n",
            "upstream exploded",
        ),
        (
            "response.failed without a message falls back",
            "event: response.failed\ndata: {\"type\":\"response.failed\"}\n\n",
            "image generation failed",
        ),
    ] {
        assert_eq!(parse_codex_image_stream(stream.as_bytes()).error, want, "{name}");
    }
}

fn tool_of(body: &Value) -> &Value {
    &body["tools"][0]
}

// go: internal/handlers/media/codex_image_test.go::TestCodexImageBody_ToolModelPinsTheImageTool
#[test]
fn codex_image_body_pins_the_image_tool_to_the_tool_model() {
    let request = request(json!({"prompt":"a red fox","size":"1024x1024","quality":"high"}));
    let (_, responses_model, tool_model) = codex_image_models("gpt-image-2.5");
    let body = codex_image_body(&request, &responses_model, &tool_model);
    assert_eq!(body["tools"].as_array().unwrap().len(), 1);
    let tool = tool_of(&body);
    assert_eq!(tool["type"], "image_generation");
    assert_eq!(tool["model"], "gpt-image-2.5");
    assert_eq!(tool["action"], "generate");
    assert_eq!(tool["size"], "1024x1024");
    assert_eq!(tool["quality"], "high");
    assert_eq!(body["tool_choice"]["type"], "image_generation");
    assert_eq!(body["stream"], true);
    assert_eq!(body["store"], false);
    // Upstream Codex rejects reasoning.effort for image models, so the tool path never sends one.
    assert!(body.get("reasoning").is_none());
}

// go: internal/handlers/media/codex_image_test.go::TestCodexImageBody_GPTImage26Models
#[test]
fn codex_image_body_carries_the_gpt_image_26_models() {
    for model in ["gpt-image-2.6-flare", "gpt-image-2.6-sunburst"] {
        let (clean, responses, tool) = codex_image_models(model);
        assert_eq!(clean, model);
        assert_eq!(responses, MAIN_MODEL);
        assert_eq!(tool, model);
        let body = codex_image_body(&request(json!({"prompt":"sunset","size":"1024x1024"})), &responses, &tool);
        assert_eq!(tool_of(&body)["model"], model);
    }
}

// go: internal/handlers/media/codex_image_test.go::TestCodexImageBody_ReferencesBecomeEditWithMarkers
#[test]
fn codex_image_body_brackets_references_with_markers() {
    let request = request(json!({"prompt":"make it blue","images":["AAA","https://cdn.example/b.png"]}));
    let (_, responses_model, tool_model) = codex_image_models("gpt-image-2.5");
    let body = codex_image_body(&request, &responses_model, &tool_model);
    assert_eq!(tool_of(&body)["action"], "edit");
    let content = body["input"][0]["content"].as_array().unwrap();
    assert_eq!(content.len(), 7, "2 bracketed references plus the prompt");
    assert_eq!(content[0]["text"], "<image name=image1>");
    let second = &content[4];
    assert_eq!(second["image_url"], "https://cdn.example/b.png");
    assert_eq!(second["detail"], IMAGE_REF_DETAIL);
}

// go: internal/handlers/media/codex_image_test.go::TestCodexImageBody_SuffixedModelCarriesNoTool
#[test]
fn codex_image_body_for_a_suffixed_model_carries_no_tool() {
    let (_, responses_model, tool_model) = codex_image_models("gpt-5.6-sol-image");
    let body = codex_image_body(&request(json!({"prompt":"a red fox"})), &responses_model, &tool_model);
    assert_eq!(body["tool_choice"], "auto");
    assert!(body.get("reasoning").is_none());
}

// go: internal/handlers/media/codex_image_test.go::TestIsCodexGpt6SolUnsupported
#[test]
fn gpt6_sol_unsupported_detection() {
    for (name, body, want) in [
        (
            "exact ChatGPT rejection message",
            "400 The 'gpt-6-sol' model is not supported when using Codex with a ChatGPT account.",
            true,
        ),
        (
            "json wrapped rejection message",
            r#"{"error":{"message":"The 'gpt-6-sol' model is not supported when using Codex with a ChatGPT account.","type":"invalid_request_error","code":"model_not_supported"}}"#,
            true,
        ),
        ("short not supported message", r#"{"error":{"message":"The 'gpt-6-sol' model is not supported"}}"#, true),
        (
            "unsupported wording variant",
            r#"{"error":{"message":"Model 'gpt-6-sol' is unsupported for this account"}}"#,
            true,
        ),
        (
            "other model unsupported",
            r#"{"error":{"message":"The 'gpt-5.6-terra' model is not supported when using Codex with a ChatGPT account."}}"#,
            false,
        ),
        (
            "rate limit error for gpt-6-sol",
            r#"{"error":{"message":"Rate limit exceeded for model gpt-6-sol"}}"#,
            false,
        ),
        (
            "missing tools parameter error",
            r#"{"error":{"message":"Tool choice 'image_generation' must be specified with 'tools' parameter"}}"#,
            false,
        ),
        ("invalid size error", r#"{"error":{"message":"Invalid size parameter"}}"#, false),
        ("empty error body", "", false),
    ] {
        assert_eq!(is_codex_gpt6_sol_unsupported(body.as_bytes()), want, "{name}");
    }
}

// go: internal/handlers/media/codex_image_test.go::TestCodexUseNativeEdit
#[test]
fn codex_use_native_edit_scope() {
    let png = "data:image/png;base64,cmVm";
    for (name, model, request_body, want) in [
        (
            "gpt image tool model with a reference is native",
            "gpt-image-2.5",
            json!({"prompt":"edit","image":png}),
            true,
        ),
        (
            "suffixed virtual model never goes native",
            "gpt-5.6-sol-image",
            json!({"prompt":"edit","image":png}),
            false,
        ),
        (
            "gpt image tool model without a reference is not an edit",
            "gpt-image-2.5",
            json!({"prompt":"generate"}),
            false,
        ),
        (
            "explicit size leaves the native scope",
            "gpt-image-2.5",
            json!({"prompt":"edit","images":[png],"size":"1024x1024"}),
            false,
        ),
        (
            "n greater than one leaves the native scope",
            "gpt-image-2.5",
            json!({"prompt":"edit","images":[png],"n":2}),
            false,
        ),
        (
            "webp leaves the native scope",
            "gpt-image-2.5",
            json!({"prompt":"edit","images":[png],"output_format":"webp"}),
            false,
        ),
        (
            "auto size and png stay native",
            "gpt-image-2.5",
            json!({"prompt":"edit","images":[png],"size":"auto","output_format":"PNG"}),
            true,
        ),
    ] {
        assert_eq!(codex_use_native_edit(model, &request(request_body)), want, "{name}");
    }
}

// go: internal/handlers/media/codex_image_test.go::TestCodexNativeEditBody
#[test]
fn codex_native_edit_body_is_the_codex_cli_image_edit_request() {
    let request = request(json!({
        "prompt":"make it blue",
        "images":["data:image/png;base64,cmVm","https://cdn.example/b.png"],
    }));
    let body = codex_native_edit_body("gpt-image-2.5", &request);
    assert_eq!(body["model"], "gpt-image-2.5");
    assert_eq!(body["prompt"], "make it blue");
    assert_eq!(body["n"], 1);
    assert_eq!(body["size"], "auto");
    assert_eq!(body["quality"], "auto");
    assert_eq!(body["background"], "auto");
    let images = body["images"].as_array().unwrap();
    assert_eq!(images.len(), 2);
    assert_eq!(images[0]["image_url"], "data:image/png;base64,cmVm");
    assert_eq!(images[1]["image_url"], "https://cdn.example/b.png", "a remote URL is untouched");
    for key in ["tools", "input", "stream", "reasoning"] {
        assert!(body.get(key).is_none(), "a native edit body must not carry {key}");
    }
}

// go: internal/handlers/media/codex_image_test.go::TestCodexNativeEditJSON
#[test]
fn codex_native_edit_json_reads_the_image_or_reports_why_not() {
    assert_eq!(
        codex_native_edit_json(br#"{"created":1,"data":[{"b64_json":"ZWRpdGVk"}]}"#).unwrap(),
        "ZWRpdGVk"
    );
    assert!(codex_native_edit_json(br#"{"created":1,"data":[]}"#).is_err(), "no image is an error");
    assert!(codex_native_edit_json(b"not json").is_err(), "invalid JSON is an error");
    let error = codex_native_edit_json(br#"{"error":{"message":"no entitlement"}}"#).unwrap_err();
    assert!(error.contains("no entitlement"), "{error}");
}

// go: internal/handlers/media/codex_image_test.go::TestCodexNativeEditURL
#[test]
fn codex_native_edit_url_is_the_images_edits_sibling_of_the_base() {
    for (name, base, want) in [
        (
            "responses endpoint",
            "https://chatgpt.com/backend-api/codex/responses",
            "https://chatgpt.com/backend-api/codex/images/edits",
        ),
        (
            "responses endpoint with trailing slash",
            "https://my.gateway.example.com/backend-api/codex/responses/",
            "https://my.gateway.example.com/backend-api/codex/images/edits",
        ),
        (
            "bare host override",
            "https://my.gateway.example.com",
            "https://my.gateway.example.com/images/edits",
        ),
        (
            "gateway path override",
            "https://my.gateway.example.com/backend-api/codex",
            "https://my.gateway.example.com/backend-api/codex/images/edits",
        ),
        (
            "already the edits endpoint",
            "https://my.gateway.example.com/backend-api/codex/images/edits",
            "https://my.gateway.example.com/backend-api/codex/images/edits",
        ),
        (
            "empty falls back to the default host",
            "",
            "https://chatgpt.com/backend-api/codex/images/edits",
        ),
    ] {
        assert_eq!(codex_native_edit_url(base), want, "{name}");
    }
}
