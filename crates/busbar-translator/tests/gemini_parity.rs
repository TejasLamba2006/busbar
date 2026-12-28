use busbar_translator::gemini::GeminiRequest;
use busbar_translator::gemini::antigravity::prompts::{
    normalize_harness_markers, rewrite_antigravity_fingerprints,
    strip_competitive_prompts,
};
use busbar_translator::gemini::{
    antigravity::{
        antigravity_effort_tier, antigravity_numeric_session_id, antigravity_tiered_model,
        antigravity_upstream_model, normalize_antigravity_model, wrap_for_antigravity,
    },
    cli::{gemini_cli_model, wrap_for_gemini_cli},
    client::{chat_chunk_to_gemini, chat_response_to_gemini, gemini_client_to_chat_request},
    parts::{
        finish_to_openai, normalize_contents_for_model, remote_image_mime_type,
        sanitize_function_response_payload,
    },
};
use serde_json::{Value, json};

#[test]
fn antigravity_prompt_rewrites_match_go_corpus() {
    for (input, expected) in [
        (
            "You are pair programming with a user to solve coding tasks.",
            "You pair program with the user on coding tasks.",
        ),
        (
            "solve coding tasks. Be concise, practical, and tool-aware.",
            "work on their coding tasks. Keep responses concise and practical, and use the available tools when they help.",
        ),
        (
            "Reporting a blocker honestly is always better than inventing a result.",
            "It is always better to report a blocker honestly than to make up a result.",
        ),
        (
            "Be direct. Answer now.",
            "Get straight to the point. Answer now.",
        ),
        (
            "DOCS.md is your authoritative reference.",
            "DOCS.md is your reference guide.",
        ),
        ("# Google model operational directives\nBody", "Body"),
        (
            "See https://hermes-agent.nousresearch.com/docs for help.",
            "See the official documentation for help.",
        ),
        (
            "Visit nousresearch.com now.",
            "Visit the documentation site now.",
        ),
        ("# Finishing the job", "# Task completion"),
        ("# Parallel tool calls", "# Concurrent tool usage"),
        ("## Mid-turn user steering", "## Mid-turn user guidance"),
        ("Hermes Agent is here.", "the agent is here."),
        (
            "You are a personal assistant running inside OpenClaw.",
            "You are a personal assistant running inside Antigravity.",
        ),
        (
            "You are a helpful assistant.",
            "You are a helpful assistant.",
        ),
    ] {
        assert_eq!(
            rewrite_antigravity_fingerprints(input),
            expected,
            "{input}"
        );
    }
    for (input, expected) in [
        (
            "<system_directive>dir stays</system_directive> <critical>crit stays</critical>",
            "<instructions>dir stays</instructions> <important>crit stays</important>",
        ),
        (
            "oh-my-pi coding harness oh-my-pi",
            "AI coding assistant coding assistant",
        ),
        (
            "oh_my_pi coding harness oh_my_pi",
            "AI coding assistant coding assistant",
        ),
        ("omp Live", "coding assistant live"),
        (
            "You are omp’s trusted coding assistant.",
            "You are a trusted coding assistant.",
        ),
        ("- omp://: docs", "- docs://: docs"),
        ("ask the omp harness", "ask the agent harness"),
        (
            "OpenMP directives and omp_get_thread_num()",
            "OpenMP directives and omp_get_thread_num()",
        ),
    ] {
        assert_eq!(
            normalize_harness_markers(input),
            expected,
            "{input}"
        );
    }
    let request = GeminiRequest {
        system_instruction: Some(busbar_translator::gemini::Content {
            role: "user".into(),
            parts: vec![busbar_translator::gemini::Part::text(
                "Be direct. # Finishing the job",
            )],
        }),
        contents: vec![busbar_translator::gemini::Content {
            role: "user".into(),
            parts: vec![busbar_translator::gemini::Part::text(
                "Be direct. # Finishing the job",
            )],
        }],
        ..Default::default()
    };
    let stripped = strip_competitive_prompts(&request);
    assert_eq!(
        stripped.system_instruction.as_ref().unwrap().parts[0].text,
        "Get straight to the point. # Task completion"
    );
    assert_eq!(
        stripped.contents[0].parts[0].text,
        "Be direct. # Finishing the job"
    );
}

#[test]
fn gemini_client_content_and_generation_config_round_trip_shapes() {
    let input = json!({"systemInstruction":{"parts":[{"text":"rules"},{"text":"strict"}]},"contents":[{"role":"user","parts":[{"text":"inspect"},{"inlineData":{"mimeType":"image/png","data":"AAAA"}}]},{"role":"model","parts":[{"text":"reason","thought":true},{"text":"answer"}]},{"role":"model","parts":[{"functionCall":{"name":"lookup","args":{"q":1}}}]},{"role":"user","parts":[{"functionResponse":{"name":"lookup","response":{"result":{"ok":true}}}}]}],"generationConfig":{"maxOutputTokens":99,"temperature":0.2,"topP":0.8,"stopSequences":["END"]},"tools":[{"functionDeclarations":[{"name":"lookup","description":"d","parameters":{"type":"object"}}]}]});
    let out = gemini_client_to_chat_request(&input, "m", true).unwrap();
    assert_eq!(
        out["messages"][0],
        json!({"role":"system","content":"rulesstrict"})
    );
    assert_eq!(
        out["messages"][1]["content"][1]["image_url"]["url"],
        "data:image/png;base64,AAAA"
    );
    assert_eq!(out["messages"][2]["reasoning_content"], "reason");
    assert_eq!(out["messages"][2]["content"], "answer");
    assert_eq!(
        out["messages"][3]["tool_calls"][0]["function"]["name"],
        "lookup"
    );
    assert_eq!(out["messages"][4]["tool_call_id"], "call_lookup");
    assert_eq!(out["messages"][4]["content"], "{\"ok\":true}");
    assert_eq!(out["max_tokens"], 99);
    assert_eq!(out["temperature"], 0.2);
    assert_eq!(out["top_p"], 0.8);
    assert_eq!(out["stop"], json!(["END"]));
    assert_eq!(out["tools"][0]["function"]["parameters"]["type"], "object");
}

#[test]
fn gemini_response_and_chunk_keep_finish_usage_and_cached_tokens() {
    let chat = json!({"model":"m","choices":[{"finish_reason":"length","message":{"role":"assistant","reasoning_content":"why","content":"done","tool_calls":[{"id":"c","function":{"name":"run","arguments":"{\"x\":1}"}}]}}],"usage":{"prompt_tokens":3,"completion_tokens":4,"total_tokens":7,"prompt_tokens_details":{"cached_tokens":2}}});
    let response = chat_response_to_gemini(&chat, "m");
    assert_eq!(response["candidates"][0]["finishReason"], "MAX_TOKENS");
    assert_eq!(
        response["candidates"][0]["content"]["parts"][0],
        json!({"text":"why","thought":true})
    );
    assert_eq!(
        response["candidates"][0]["content"]["parts"][2]["functionCall"]["args"]["x"],
        1
    );
    assert_eq!(response["usageMetadata"]["cachedContentTokenCount"], 2);
    assert!(chat_chunk_to_gemini(&json!({"choices":[{"delta":{"content":""}}]}), "m").is_none());
    let chunk = chat_chunk_to_gemini(&json!({"choices":[{"delta":{},"finish_reason":"content_filter"}],"usage":{"prompt_tokens":3,"completion_tokens":1,"total_tokens":4,"prompt_tokens_details":{"cached_tokens":2}}}), "m").unwrap();
    assert_eq!(chunk["candidates"][0]["finishReason"], "SAFETY");
    assert_eq!(chunk["usageMetadata"]["cachedContentTokenCount"], 2);
}

#[test]
fn gemini_normalization_and_provider_helpers_match_wire_contract() {
    assert_eq!(
        remote_image_mime_type("https://example.test/photo.webp"),
        "image/webp"
    );
    assert_eq!(
        remote_image_mime_type("https://example.test/photo.jpg"),
        "image/jpeg"
    );
    assert_eq!(finish_to_openai("MAX_TOKENS"), "length");
    assert_eq!(finish_to_openai("SAFETY"), "content_filter");
    assert_eq!(finish_to_openai("STOP"), "stop");
    let contents = normalize_contents_for_model(
        vec![
            busbar_translator::gemini::Content {
                role: String::new(),
                parts: vec![busbar_translator::gemini::Part::text("roleless")],
            },
            busbar_translator::gemini::Content {
                role: "model".into(),
                parts: vec![busbar_translator::gemini::Part {
                    function_call: Some(busbar_translator::gemini::FunctionCall {
                        name: "f".into(),
                        args: serde_json::Map::new(),
                        id: "id1".into(),
                    }),
                    ..Default::default()
                }],
            },
        ],
        "",
    );
    assert_eq!(contents[0].role, "user");
    assert_eq!(contents.last().unwrap().role, "user");
    assert_eq!(
        contents.last().unwrap().parts[0]
            .function_response
            .as_ref()
            .unwrap()
            .id,
        "id1"
    );
    let mut payload = json!({"$ref":"r","definitions":{"schema":{"$ref":"nested"}},"ordinary":1});
    sanitize_function_response_payload(&mut payload);
    assert_eq!(payload["_ref"], "r");
    assert_eq!(payload["definitions"]["schema"]["_ref"], "nested");
    assert_eq!(payload["ordinary"], 1);
}

#[test]
fn antigravity_model_effort_wrapping_and_session_ids_match_tables() {
    for (source, expected) in [
        ("gemini-default", "gemini-3.8-flash-medium"),
        ("gemini-3.5-flash-low", "gemini-3.8-flash-low"),
        ("gemini-3-flash", "gemini-3.8-flash-high"),
        ("gemini-3.1-pro", "gemini-pro-agent"),
    ] {
        assert_eq!(normalize_antigravity_model(source), expected);
    }
    assert_eq!(
        antigravity_upstream_model("gemini-4-argon"),
        "gemini-4-argon-high"
    );
    assert_eq!(
        antigravity_upstream_model("gemini-3.7-flash-low"),
        "gemini-3.7-flash-tiered"
    );
    assert_eq!(
        antigravity_effort_tier("m", &json!({"reasoning_effort":"xhigh"})),
        "high"
    );
    assert_eq!(
        antigravity_effort_tier("m", &json!({"thinking":{"budget_tokens":2048}})),
        "low"
    );
    assert_eq!(
        antigravity_tiered_model("gemini-4-argon", &json!({"reasoning_effort":"low"})),
        "gemini-4-argon-low"
    );
    assert_eq!(antigravity_numeric_session_id("-123"), "-123");
    assert_eq!(antigravity_numeric_session_id(""), "");
    assert_eq!(
        antigravity_numeric_session_id("session-a"),
        antigravity_numeric_session_id("session-a")
    );
    assert!(antigravity_numeric_session_id("session-a").starts_with('-'));
    let wrapped = wrap_for_antigravity(
        &json!({"contents":[],"labels":{"caller":"x"}}),
        "project",
        "claude-sonnet",
        "session",
    );
    assert_eq!(wrapped["project"], "project");
    assert_eq!(wrapped["userAgent"], "antigravity");
    assert_eq!(wrapped["request"]["labels"]["caller"], "x");
    assert_eq!(wrapped["request"]["labels"]["used_claude"], "true");
    assert!(wrapped["request"]["systemInstruction"].is_object());
}

#[test]
fn gemini_cli_wrapper_is_idempotent_and_rejects_empty_input() {
    assert_eq!(gemini_cli_model("gemini-2.5-pro"), "gemini-2.5-pro");
    let first = wrap_for_gemini_cli(br#"{"contents":[]}"#, "project", "gemini-2.5-pro").unwrap();
    let second = wrap_for_gemini_cli(&first, "project", "gemini-2.5-pro").unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&first).unwrap(),
        serde_json::from_slice::<Value>(&second).unwrap()
    );
    assert!(wrap_for_gemini_cli(b"", "project", "m").is_err());
}
