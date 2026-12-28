use crate::common::*;
use serde_json::{Value, json};

const CODEX_SCHEMA_ERROR_EVENT: &str = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Invalid schema for function 'Artifact': '^\\p{Cc}...' is not a 'regex'"}}"#;

const CODEX_COMPLETED: &str = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_codex\",\"output\":[{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"codex-ok\"}]}]}}\n\n";

fn sse(events: &[&str]) -> String {
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

async fn codex_connection(env: &Env, up: &Upstream, id: &str) {
    env.add_connection_data(
        id,
        "codex",
        "Codex Integration",
        json!({"apiKey": "sk-codex", "baseUrl": format!("{}/responses", up.url)}),
    );
    let stored = env
        .repo
        .get_provider_connection_by_id(id)
        .expect("read")
        .expect("stored");
    assert!(
        stored.data.contains(&format!("{}/responses", up.url)),
        "Codex fake upstream URL was not persisted"
    );
}

/// `codexResponsesEnv`: a Codex connection answering one `response.completed` event.
async fn codex_responses_env(saver: bool) -> (Env, Upstream) {
    let env = Env::new();
    if saver {
        env.patch_settings(json!({"cavemanEnabled": true}));
    }
    let up = env
        .upstream(|_| Reply::new(200, "text/event-stream", CODEX_COMPLETED))
        .await;
    codex_connection(&env, &up, "conn-codex").await;
    (env, up)
}

fn codex_responses_body() -> Value {
    json!({
        "model": "cx/gpt-6-sol",
        "stream": true,
        "input": [
            {"type": "message", "role": "developer", "content": [{"type": "input_text", "text": "be terse"}]},
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "ping"}]},
        ],
    })
}

fn has_additional_tools(body: &Value) -> bool {
    body["input"]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item["type"] == "additional_tools"))
}

const INTERLEAVED_EVENTS: [&str; 12] = [
    r#"{"type":"response.created","response":{"id":"resp_interleaved","object":"response","status":"in_progress","output":[]}}"#,
    r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_read","type":"function_call","call_id":"call_read","name":"lookup_document","arguments":"","status":"in_progress"}}"#,
    r#"{"type":"response.output_item.added","output_index":1,"item":{"id":"fc_search","type":"function_call","call_id":"call_search","name":"list_entries","arguments":"","status":"in_progress"}}"#,
    r#"{"type":"response.function_call_arguments.delta","item_id":"fc_read","output_index":0,"delta":"{\"path\":"}"#,
    r#"{"type":"response.function_call_arguments.delta","item_id":"fc_search","output_index":1,"delta":"{\"pattern\":"}"#,
    r#"{"type":"response.function_call_arguments.delta","item_id":"fc_read","output_index":0,"delta":"\"/src/main.go\"}"}"#,
    r#"{"type":"response.function_call_arguments.delta","item_id":"fc_search","output_index":1,"delta":"\"*.go\"}"}"#,
    r#"{"type":"response.function_call_arguments.done","item_id":"fc_search","output_index":1,"arguments":"{\"pattern\":\"*.go\"}"}"#,
    r#"{"type":"response.function_call_arguments.done","item_id":"fc_read","output_index":0,"arguments":"{\"path\":\"/src/main.go\"}"}"#,
    r#"{"type":"response.output_item.done","output_index":1,"item":{"id":"fc_search","type":"function_call","call_id":"call_search","name":"list_entries","arguments":"{\"pattern\":\"*.go\"}","status":"completed"}}"#,
    r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"fc_read","type":"function_call","call_id":"call_read","name":"lookup_document","arguments":"{\"path\":\"/src/main.go\"}","status":"completed"}}"#,
    r#"{"type":"response.completed","response":{"id":"resp_interleaved","object":"response","status":"completed","output":[{"id":"fc_read","type":"function_call","call_id":"call_read","name":"lookup_document","arguments":"{\"path\":\"/src/main.go\"}","status":"completed"},{"id":"fc_search","type":"function_call","call_id":"call_search","name":"list_entries","arguments":"{\"pattern\":\"*.go\"}","status":"completed"}],"usage":{"input_tokens":12,"output_tokens":8,"total_tokens":20}}}"#,
];

fn interleaved_want() -> std::collections::BTreeMap<String, (String, String)> {
    [
        ("call_read", "lookup_document", r#"{"path":"/src/main.go"}"#),
        ("call_search", "list_entries", r#"{"pattern":"*.go"}"#),
    ]
    .into_iter()
    .map(|(id, name, args)| (id.to_owned(), (name.to_owned(), args.to_owned())))
    .collect()
}

fn check_interleaved_chat(res: &Res) {
    let body = res.json();
    let choices = body["choices"].as_array().cloned().unwrap_or_default();
    assert_eq!(choices.len(), 1, "chat choices: {}", res.trunc());
    let mut calls = std::collections::BTreeMap::new();
    for call in choices[0]["message"]["tool_calls"]
        .as_array()
        .cloned()
        .unwrap_or_default()
    {
        let id = call["id"].as_str().unwrap_or_default().to_owned();
        let value = (
            call["function"]["name"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            call["function"]["arguments"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        );
        assert!(
            calls.insert(id.clone(), value).is_none(),
            "duplicate chat call ID {id:?}: {}",
            res.trunc()
        );
    }
    assert_eq!(
        calls,
        interleaved_want(),
        "chat calls; response: {}",
        res.trunc()
    );
}

fn check_interleaved_messages(res: &Res) {
    let mut blocks: std::collections::BTreeMap<i64, (String, String, String)> = Default::default();
    for payload in sse_data_lines(&res.text()) {
        if payload == "[DONE]" {
            continue;
        }
        let event: Value = serde_json::from_str(&payload)
            .unwrap_or_else(|e| panic!("invalid Messages event {payload:?}: {e}"));
        let index = event["index"].as_i64().unwrap_or_default();
        if event["type"] == "content_block_start" && event["content_block"]["type"] == "tool_use" {
            let block = &event["content_block"];
            let entry = (
                block["id"].as_str().unwrap_or_default().to_owned(),
                block["name"].as_str().unwrap_or_default().to_owned(),
                String::new(),
            );
            assert!(
                blocks.insert(index, entry).is_none(),
                "duplicate tool block index {index}: {}",
                res.trunc()
            );
        }
        if event["type"] == "content_block_delta" && event["delta"]["type"] == "input_json_delta" {
            let block = blocks.get_mut(&index).unwrap_or_else(|| {
                panic!("tool delta before start at index {index}: {}", res.trunc())
            });
            block
                .2
                .push_str(event["delta"]["partial_json"].as_str().unwrap_or_default());
        }
    }
    let mut calls = std::collections::BTreeMap::new();
    for (id, name, args) in blocks.into_values() {
        assert!(
            calls.insert(id.clone(), (name, args)).is_none(),
            "duplicate Messages tool ID {id:?}"
        );
    }
    assert_eq!(
        calls,
        interleaved_want(),
        "Messages calls; stream: {}",
        res.trunc()
    );
}

fn check_interleaved_responses(res: &Res) {
    let got: Vec<String> = sse_data_lines(&res.text())
        .into_iter()
        .filter(|payload| payload != "[DONE]")
        .filter(|payload| {
            serde_json::from_str::<Value>(payload)
                .unwrap_or_else(|e| panic!("invalid Responses event {payload:?}: {e}"))["type"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("response."))
        })
        .collect();
    let want: Vec<String> = INTERLEAVED_EVENTS
        .iter()
        .map(|event| (*event).to_owned())
        .collect();
    assert_eq!(got, want, "Responses upstream events changed");
}

// go: internal/integration/codex_interleaved_arguments_test.go::TestCodexInterleavedArgumentsClientFormats
#[tokio::test]
#[ignore = "blocked: non-stream chat on a Codex Responses SSE upstream is returned as SSE instead of one folded chat.completion JSON (Go proxy/executor codex fold); busbar-executor codex"]
async fn codex_interleaved_arguments_client_formats() {
    let env = Env::new();
    let body = sse(&INTERLEAVED_EVENTS);
    let up = env
        .upstream(move |_| Reply::new(200, "text/event-stream", body.clone()))
        .await;
    codex_connection(&env, &up, "conn-codex-interleaved").await;

    let res = env
        .post("/v1/chat/completions", &chat_body("cx/gpt-6-sol", false))
        .await;
    res.assert_status(200);
    assert_eq!(up.count(), 1);
    assert_eq!(up.last().model(), "gpt-6-sol");
    check_interleaved_chat(&res);

    let res = env
        .post("/v1/messages", &claude_messages_body("cx/gpt-6-sol", true))
        .await;
    res.assert_status(200);
    assert_eq!(up.count(), 2);
    assert_eq!(up.last().model(), "gpt-6-sol");
    check_interleaved_messages(&res);

    let res = env.post("/v1/responses", &codex_responses_body()).await;
    res.assert_status(200);
    assert_eq!(up.count(), 3);
    assert_eq!(up.last().model(), "gpt-6-sol");
    check_interleaved_responses(&res);
}

// go: internal/integration/codex_classic_tools_test.go::TestCodexClassicParallelToolsThroughRouter
#[tokio::test]
#[ignore = "blocked: non-stream chat on a Codex Responses SSE upstream is returned as SSE instead of one folded chat.completion JSON (Go proxy/executor codex fold); busbar-executor codex"]
async fn codex_classic_parallel_tools_through_router() {
    let env = Env::new();
    let body = sse(&INTERLEAVED_EVENTS);
    let up = env
        .upstream(move |_| Reply::new(200, "text/event-stream", body.clone()))
        .await;
    codex_connection(&env, &up, "conn-codex-classic").await;
    for model in ["gpt-5.6-luna", "gpt-5.6-sol", "gpt-6-luna", "gpt-6.1-sol"] {
        let mut request = chat_body(&format!("cx/{model}"), false);
        request["tools"] = json!([
            {"type": "function", "function": {"name": "lookup_document", "parameters": {"type": "object"}}},
            {"type": "function", "function": {"name": "list_entries", "parameters": {"type": "object"}}},
        ]);
        let res = env.post("/v1/chat/completions", &request).await;
        assert_eq!(res.status, 200, "{model}: {}", res.trunc());
        check_interleaved_chat(&res);
        let req = up.last();
        assert_eq!(req.model(), model);
        assert_eq!(
            req.header("x-openai-internal-codex-responses-lite"),
            "",
            "{model}: unexpected Lite header"
        );
        let payload = req.json();
        assert_eq!(
            payload["tools"].as_array().map_or(0, Vec::len),
            2,
            "{model}: top-level tools"
        );
        assert_ne!(
            payload["parallel_tool_calls"],
            json!(false),
            "{model}: parallel_tool_calls was disabled"
        );
        assert!(
            !has_additional_tools(&payload),
            "{model}: classic request unexpectedly contains Lite additional_tools"
        );
    }
}

// go: internal/integration/codex_classic_tools_test.go::TestCodexResponsesClientChoosesWireShape
#[tokio::test]
#[ignore = "blocked: explicit additional_tools input must switch the Codex upstream to the Lite wire shape + header (Go proxy/executor codex_lite*.go); busbar-executor codex"]
async fn codex_responses_client_chooses_wire_shape() {
    for (name, model, lite) in [
        ("5.6 luna uses classic", "gpt-5.6-luna", false),
        ("5.6 sol uses classic", "gpt-5.6-sol", false),
        ("6 luna uses classic", "gpt-6-luna", false),
        ("explicit additional_tools stays lite", "gpt-6-luna", true),
    ] {
        let (env, up) = codex_responses_env(false).await;
        let mut body = codex_responses_body();
        body["model"] = json!(format!("cx/{model}"));
        let tool = json!({"type": "function", "name": "lookup_document", "parameters": {"type": "object"}});
        if lite {
            body["input"] = json!([
                {"type": "additional_tools", "role": "developer", "tools": [tool]},
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "ping"}]},
            ]);
            body["parallel_tool_calls"] = json!(false);
        } else {
            body["tools"] = json!([tool]);
        }
        env.post("/v1/responses", &body).await.assert_status(200);
        let req = up.last();
        let sent = req.json();
        assert_eq!(
            has_additional_tools(&sent),
            lite,
            "{name}: additional_tools present"
        );
        assert_eq!(
            req.header("x-openai-internal-codex-responses-lite") == "true",
            lite,
            "{name}: Lite header"
        );
        if lite {
            assert_eq!(
                sent["parallel_tool_calls"],
                json!(false),
                "{name}: Lite must explicitly disable parallel_tool_calls"
            );
        } else {
            assert!(
                sent["tools"].as_array().map_or(0, Vec::len) == 1
                    && sent["parallel_tool_calls"] != json!(false),
                "{name}: classic request lost tools or disabled parallel calls: {}",
                req.text()
            );
        }
    }
}

// go: internal/integration/codex_classic_tools_test.go::TestCodexClassicHonorsParallelToolCallsFalse
#[tokio::test]
async fn codex_classic_honors_parallel_tool_calls_false() {
    let (env, up) = codex_responses_env(false).await;
    for path in ["/v1/chat/completions", "/v1/responses"] {
        let mut body = if path == "/v1/responses" {
            codex_responses_body()
        } else {
            chat_body("cx/gpt-6-luna", true)
        };
        body["model"] = json!("cx/gpt-6-luna");
        body["parallel_tool_calls"] = json!(false);
        env.post(path, &body).await.assert_status(200);
        let req = up.last();
        assert_eq!(
            req.header("x-openai-internal-codex-responses-lite"),
            "",
            "{path}: unexpected Lite header"
        );
        assert_eq!(
            req.json()["parallel_tool_calls"],
            json!(false),
            "{path}: not preserved: {}",
            req.text()
        );
    }
}

// go: internal/integration/codex_failed_turn_test.go::TestCodexFailedStreamIsNotServedAsEmptySuccess
#[tokio::test]
async fn codex_failed_stream_is_not_served_as_empty_success() {
    let failing = format!("data: {CODEX_SCHEMA_ERROR_EVENT}\n\ndata: [DONE]\n\n");
    let env = Env::new();
    let up = env
        .upstream({
            let failing = failing.clone();
            move |_| Reply::new(200, "text/event-stream", failing.clone())
        })
        .await;
    codex_connection(&env, &up, "conn-codex").await;
    let res = env
        .post("/v1/messages", &json!({"model": "cx/gpt-6-sol", "max_tokens": 64, "stream": true, "messages": [{"role": "user", "content": "ping"}]}))
        .await;
    res.assert_status(200);
    let body = res.text();
    assert!(
        body.contains(r#""type":"error""#),
        "no in-band error frame reached the Claude client: {}",
        res.trunc()
    );
    assert!(
        !body.contains("end_turn"),
        "failed turn was closed as a success (end_turn): {}",
        res.trunc()
    );

    let env = Env::new();
    let up = env
        .upstream(move |_| Reply::new(200, "text/event-stream", failing.clone()))
        .await;
    codex_connection(&env, &up, "conn-codex").await;
    let res = env
        .post("/v1/chat/completions", &chat_body("cx/gpt-6-sol", true))
        .await;
    res.assert_status(200);
    let body = res.text();
    assert!(
        body.contains(r#""error""#),
        "no in-band error frame reached the OpenAI client: {}",
        res.trunc()
    );
    assert!(
        !body.contains(r#""finish_reason":"stop""#),
        "failed turn was closed as a success: {}",
        res.trunc()
    );
}

// go: internal/integration/codex_failed_turn_test.go::TestCodexHealthyStreamStillServesItsContent
#[tokio::test]
async fn codex_healthy_stream_still_serves_its_content() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::new(200, "text/event-stream", "data: {\"type\":\"response.output_text.delta\",\"delta\":\"codex-ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_codex\",\"status\":\"completed\",\"output\":[]}}\n\n")
        })
        .await;
    codex_connection(&env, &up, "conn-codex").await;
    let res = env
        .post("/v1/chat/completions", &chat_body("cx/gpt-6-sol", true))
        .await;
    res.assert_status(200);
    let body = res.text();
    assert!(
        body.contains("codex-ok"),
        "healthy turn lost its content: {}",
        res.trunc()
    );
    assert!(
        body.contains("[DONE]"),
        "healthy turn lost its terminator: {}",
        res.trunc()
    );
}

// go: internal/integration/codex_lite_header_test.go::TestCodexExplicitLiteHeaderThroughRouter
#[tokio::test]
#[ignore = "blocked: X-OpenAI-Internal-Codex-Responses-Lite request header / additional_tools Lite wire shape not implemented (Go proxy/executor codex_lite*.go); busbar-executor codex"]
async fn codex_explicit_lite_header_through_router() {
    for (name, endpoint, header, search, lite) in [
        ("responses header", "/v1/responses", "true", false, true),
        ("chat header", "/v1/chat/completions", "true", false, true),
        ("false header", "/v1/responses", "false", false, false),
        (
            "hosted search wins over header",
            "/v1/responses",
            "true",
            true,
            false,
        ),
    ] {
        let (env, up) = codex_responses_env(false).await;
        let mut body = if endpoint == "/v1/chat/completions" {
            chat_body("cx/gpt-6-luna", true)
        } else {
            codex_responses_body()
        };
        if search {
            body["tools"] = json!([{"type": "web_search"}]);
        }
        let res = env
            .req(axum::http::Method::POST, endpoint)
            .json(&body)
            .header("x-openai-internal-codex-responses-lite", header)
            .send()
            .await;
        assert_eq!(res.status, 200, "{name}: {}", res.trunc());
        let sent = up.last();
        let payload = sent.json();
        let got = sent.header("x-openai-internal-codex-responses-lite") == "true";
        assert!(
            got == lite && has_additional_tools(&payload) == lite,
            "{name}: header={got} prefix={} want lite={lite}: {}",
            has_additional_tools(&payload),
            sent.text()
        );
        if search {
            let tools = payload["tools"].as_array().cloned().unwrap_or_default();
            assert!(
                tools.len() == 1 && tools[0]["type"] == "web_search",
                "{name}: hosted search lost: {}",
                sent.text()
            );
        }
    }
}

// go: internal/integration/codex_named_outputs_test.go::TestCodexPreservesNamedFunctionOutputThroughRouter
#[tokio::test]
async fn codex_preserves_named_function_output_through_router() {
    for (name, header) in [("classic", ""), ("explicit lite", "true")] {
        let (env, up) = codex_responses_env(false).await;
        let mut body = codex_responses_body();
        body["model"] = json!("cx/gpt-6.1-sol");
        body["input"] = json!([
            {"role": "user", "content": "Use the supplied tool context."},
            {"type": "function_call_output", "name": "lookup_fixture", "output": "synthetic fixture result"},
        ]);
        let res = env
            .req(axum::http::Method::POST, "/v1/responses")
            .json(&body)
            .header("x-openai-internal-codex-responses-lite", header)
            .send()
            .await;
        assert!(
            res.status == 200 && res.text().contains(r#""response.completed""#),
            "{name}: named result did not complete: HTTP {}",
            res.status
        );
        let sent = up.last().json();
        let mut found = false;
        for item in sent["input"].as_array().cloned().unwrap_or_default() {
            if item["type"] != "function_call_output" {
                continue;
            }
            found = true;
            assert!(
                item.get("call_id").is_none(),
                "{name}: name-addressed result acquired call_id {}",
                item["call_id"]
            );
            assert!(
                item["name"] == "lookup_fixture" && item["output"] == "synthetic fixture result",
                "{name}: named result changed: {item}"
            );
        }
        assert!(found, "{name}: named result did not reach the upstream");
    }
}

// go: internal/integration/codex_parallel_tools_test.go::TestCodexParallelToolArgumentsReachChatClientOnce
#[tokio::test]
async fn codex_parallel_tool_arguments_reach_chat_client_once() {
    let env = Env::new();
    let events = sse(&[
        r#"{"type":"response.output_item.added","output_index":0,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read","arguments":""}}"#,
        r#"{"type":"response.output_item.added","output_index":1,"item":{"id":"fc_2","type":"function_call","call_id":"call_2","name":"glob","arguments":""}}"#,
        r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","call_id":"call_1","name":"read","output_index":0,"delta":"{\"path\":"}"#,
        r#"{"type":"response.function_call_arguments.delta","item_id":"fc_2","output_index":1,"delta":"{\"pattern\":"}"#,
        r#"{"type":"response.function_call_arguments.delta","item_id":"fc_1","output_index":0,"delta":"\"/home/pestit\"}"}"#,
        r#"{"type":"response.function_call_arguments.delta","item_id":"fc_2","output_index":1,"delta":"\"*\"}"}"#,
        r#"{"type":"response.function_call_arguments.done","item_id":"fc_1","output_index":0,"arguments":"{\"path\":\"/home/pestit\"}"}"#,
        r#"{"type":"response.output_item.done","output_index":0,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"read","arguments":"{\"path\":\"/home/pestit\"}"}}"#,
        r#"{"type":"response.function_call_arguments.done","item_id":"fc_2","output_index":1,"arguments":"{\"pattern\":\"*\"}"}"#,
        r#"{"type":"response.output_item.done","output_index":1,"item":{"id":"fc_2","type":"function_call","call_id":"call_2","name":"glob","arguments":"{\"pattern\":\"*\"}"}}"#,
        r#"{"type":"response.completed","response":{"id":"resp_1","status":"completed","output":[]}}"#,
    ]);
    let up = env
        .upstream(move |_| Reply::new(200, "text/event-stream", events.clone()))
        .await;
    codex_connection(&env, &up, "conn-codex").await;
    let res = env
        .post("/v1/chat/completions", &chat_body("cx/gpt-6-sol", true))
        .await;
    res.assert_status(200);
    assert_eq!(up.last().model(), "gpt-6-sol");

    let mut assembled: std::collections::BTreeMap<i64, (String, String, String)> =
        Default::default();
    for payload in sse_data_lines(&res.text()) {
        if payload == "[DONE]" {
            continue;
        }
        let chunk: Value = serde_json::from_str(&payload)
            .unwrap_or_else(|e| panic!("invalid SSE payload {payload:?}: {e}"));
        for choice in chunk["choices"].as_array().cloned().unwrap_or_default() {
            for part in choice["delta"]["tool_calls"]
                .as_array()
                .cloned()
                .unwrap_or_default()
            {
                let current = assembled
                    .entry(part["index"].as_i64().unwrap_or_default())
                    .or_default();
                current.0.push_str(part["id"].as_str().unwrap_or_default());
                current
                    .1
                    .push_str(part["function"]["name"].as_str().unwrap_or_default());
                current
                    .2
                    .push_str(part["function"]["arguments"].as_str().unwrap_or_default());
            }
        }
    }
    assert_eq!(
        assembled.len(),
        2,
        "got {assembled:?}; stream: {}",
        res.trunc()
    );
    for (i, want) in [
        ("call_1", "read", r#"{"path":"/home/pestit"}"#),
        ("call_2", "glob", r#"{"pattern":"*"}"#),
    ]
    .into_iter()
    .enumerate()
    {
        let got = &assembled[&(i as i64)];
        assert_eq!(
            (got.0.as_str(), got.1.as_str(), got.2.as_str()),
            want,
            "call {i}; stream: {}",
            res.trunc()
        );
    }
}

fn assert_codex_input_shape(body: &str) {
    let payload: Value =
        serde_json::from_str(body).unwrap_or_else(|e| panic!("decode upstream body {body:?}: {e}"));
    let input = payload["input"].as_array().cloned().unwrap_or_default();
    assert!(
        !input.is_empty(),
        "upstream body has an empty input[]: {body}"
    );
    for (i, item) in input.iter().enumerate() {
        match item["type"].as_str().unwrap_or_default() {
            "additional_tools" => {}
            "message" => assert!(
                item["content"].is_array(),
                "input[{i}].content is not an array: {item}"
            ),
            kind => panic!(
                "input[{i}].type = {kind:?}, want \"message\" (Codex rejects a bare Chat turn): {body}"
            ),
        }
    }
}

// go: internal/integration/codex_responses_tokensaver_test.go::TestCodexResponsesClientWithoutTokenSaverKeepsValidInputShape
#[tokio::test]
async fn codex_responses_client_without_token_saver_keeps_valid_input_shape() {
    let (env, up) = codex_responses_env(false).await;
    env.post("/v1/responses", &codex_responses_body())
        .await
        .assert_status(200);
    let sent = up.last();
    assert_eq!(sent.path, "/responses");
    assert_codex_input_shape(&sent.text());
}

// go: internal/integration/codex_responses_tokensaver_test.go::TestCodexResponsesClientWithTokenSaverKeepsValidInputShape
#[tokio::test]
async fn codex_responses_client_with_token_saver_keeps_valid_input_shape() {
    let (env, up) = codex_responses_env(true).await;
    let res = env.post("/v1/responses", &codex_responses_body()).await;
    res.assert_status(200);
    let sent = up.last();
    assert_codex_input_shape(&sent.text());
    assert!(
        sent.text().contains("ping"),
        "the client prompt must survive the token saver: {}",
        sent.text()
    );
    assert!(
        res.text().contains("response.completed"),
        "client must receive the Responses stream: {}",
        res.trunc()
    );
}

const TIER_STREAM: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"status\":\"completed\",\"output\":[]}}\n\n";

async fn codex_tier_env() -> (Env, Upstream) {
    let env = Env::new();
    let up = env
        .upstream(|_| Reply::new(200, "text/event-stream", TIER_STREAM))
        .await;
    codex_connection(&env, &up, "conn-codex").await;
    (env, up)
}

fn sent_body(up: &Upstream) -> Value {
    assert_eq!(
        up.count(),
        1,
        "upstream received {} requests, want exactly 1",
        up.count()
    );
    up.last().json()
}

fn assert_responses_shape(sent: &Value) {
    assert!(
        sent.get("input").is_some(),
        "upstream body has no input[]; the conversion did not run: {sent}"
    );
    assert!(
        sent.get("messages").is_none(),
        "upstream body still carries messages[]: {sent}"
    );
    assert!(
        sent.get("speed").is_none(),
        "speed is a client hint and must not reach Codex: {sent}"
    );
}

// go: internal/integration/codex_service_tier_test.go::TestCodexServiceTierSurvivesChatToResponses
#[tokio::test]
async fn codex_service_tier_survives_chat_to_responses() {
    // (name, tier sent, speed hint, expected: None = absent)
    let cases: [(&str, Option<Value>, &str, Option<Value>); 7] = [
        (
            "fast becomes priority",
            Some(json!("fast")),
            "",
            Some(json!("priority")),
        ),
        (
            "priority is kept",
            Some(json!("priority")),
            "",
            Some(json!("priority")),
        ),
        ("flex is dropped", Some(json!("flex")), "", None),
        ("standard is dropped", Some(json!("standard")), "", None),
        ("no tier stays absent", None, "", None),
        ("speed alone does not promote", None, "fast", None),
        (
            "empty string is falsy and survives",
            Some(json!("")),
            "",
            Some(json!("")),
        ),
    ];
    for (name, tier, speed, want) in cases {
        let (env, up) = codex_tier_env().await;
        let mut payload = json!({"model": "cx/gpt-6-sol", "stream": true, "messages": [{"role": "user", "content": "ping"}]});
        if let Some(tier) = tier {
            payload["service_tier"] = tier;
        }
        if !speed.is_empty() {
            payload["speed"] = json!(speed);
        }
        env.post("/v1/chat/completions", &payload)
            .await
            .assert_status(200);
        let sent = sent_body(&up);
        assert_responses_shape(&sent);
        assert_eq!(sent.get("service_tier"), want.as_ref(), "{name}");
    }
}

// go: internal/integration/codex_service_tier_test.go::TestCodexServiceTierNullIsPreserved
#[tokio::test]
async fn codex_service_tier_null_is_preserved() {
    let (env, up) = codex_tier_env().await;
    let res = env
        .post("/v1/chat/completions", &json!({"model": "cx/gpt-6-sol", "stream": true, "service_tier": null, "messages": [{"role": "user", "content": "ping"}]}))
        .await;
    res.assert_status(200);
    let sent = sent_body(&up);
    assert_responses_shape(&sent);
    assert_eq!(
        sent.get("service_tier"),
        Some(&Value::Null),
        "an explicit null must survive the conversion: {sent}"
    );
}

// go: internal/integration/codex_service_tier_test.go::TestCodexServiceTierNativeResponses
#[tokio::test]
async fn codex_service_tier_native_responses() {
    for (name, tier, want) in [
        ("fast becomes priority", "fast", Some("priority")),
        ("flex is dropped", "flex", None),
        ("priority is kept", "priority", Some("priority")),
    ] {
        let (env, up) = codex_tier_env().await;
        let res = env
            .post("/v1/responses", &json!({"model": "cx/gpt-6-sol", "stream": true, "service_tier": tier, "input": [{"role": "user", "content": [{"type": "input_text", "text": "ping"}]}]}))
            .await;
        res.assert_status(200);
        let sent = sent_body(&up);
        assert_eq!(
            sent.get("service_tier"),
            want.map(|w| json!(w)).as_ref(),
            "{name}"
        );
    }
}

// go: internal/integration/codex_service_tier_test.go::TestSiblingResponsesProviderKeepsFlex
#[tokio::test]
async fn sibling_responses_provider_keeps_flex() {
    let env = Env::new();
    let up = env
        .upstream(|_| Reply::new(200, "text/event-stream", TIER_STREAM))
        .await;
    env.add_connection_data(
        "conn-grok",
        "grok-cli",
        "Grok CLI",
        json!({"apiKey": "sk-grok", "baseUrl": format!("{}/responses", up.url)}),
    );
    let res = env
        .post("/v1/chat/completions", &json!({"model": "gcli/grok-4.5", "stream": true, "service_tier": "flex", "messages": [{"role": "user", "content": "ping"}]}))
        .await;
    res.assert_status(200);
    assert_eq!(
        sent_body(&up)["service_tier"],
        "flex",
        "the Codex rule must not leak into the shared builder"
    );
}

// go: internal/integration/codex_service_tier_test.go::TestCodexModelSuffixServiceTier
#[tokio::test]
#[ignore = "blocked: chat->codex lane keeps the `(fast)` model suffix on the wire and does not set service_tier=priority (Go handlers/chat/codex_fast.go); busbar-chat lanes/codex.rs + busbar-executor codex"]
async fn codex_model_suffix_service_tier() {
    let (env, up) = codex_tier_env().await;
    let res = env
        .post("/v1/chat/completions", &json!({"model": "cx/gpt-6.1-sol(fast)", "stream": true, "messages": [{"role": "user", "content": "ping"}]}))
        .await;
    res.assert_status(200);
    let sent = sent_body(&up);
    assert_responses_shape(&sent);
    assert_eq!(sent["model"], "gpt-6.1-sol", "suffix must be stripped");
    assert_eq!(sent["service_tier"], "priority");
}
