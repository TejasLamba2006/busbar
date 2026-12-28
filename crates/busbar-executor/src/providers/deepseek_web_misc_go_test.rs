//! 1:1 ports of the smaller DeepSeek Web Go tests: tool shapes, transcript replay, streamed
//! tool calls, call ids, prompt bound, byte-stable rendering, thinking shapes, the schema cache,
//! channel switching, the tool-call wire shape.

use super::deepseek_web_test::*;
use super::delivery::{self, Rendered};
use super::prompt::{self, Envelope};
use super::stream::Accumulator;
use super::tools::{self, SchemaCache, ToolRequest, ToolSpec};
use super::*;
use serde_json::{Map, Value, json};

const TWO_CITY_ANSWER: &str = "<\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} calls>\n\
<\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} invoke name=\"read\">\n\
<\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} parameter name=\"path\" string=\"true\">https://wttr.in/Jakarta?format=j1</\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} parameter>\n\
</\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} invoke>\n\
<\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} invoke name=\"read\">\n\
<\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} parameter name=\"path\" string=\"true\">https://wttr.in/Tokyo?format=j1</\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} parameter>\n\
</\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} invoke>\n\
</\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} calls>";

const LEAKED_CRONJOB_BLOCK: &str = "<｜｜DSML｜｜ parameter>\n\
<｜｜DSML｜｜ invoke>\n\
<｜｜DSML｜｜ parameter name=\"command\" string=\"true\">cd /tmp/rev-651 && sed -n 1060,1130p internal/handlers/chat/fallback.go</｜｜DSML｜｜ parameter>\n\
</｜｜DSML｜｜ invoke>\n\
</｜｜DSML｜｜ calls>";

fn read_tool() -> ToolSpec {
    ToolSpec {
        name: "read".into(),
        description: "read a file or url".into(),
        parameters: None,
    }
}

fn parse_tools_str(text: &str) -> Result<Vec<ToolSpec>, String> {
    let value: serde_json::Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    tools::parse_tools(Some(&value))
}

fn parse_tools(body: &str) -> Vec<ToolSpec> {
    parse_tools_str(body).unwrap_or_else(|error| panic!("parse tools: {error}"))
}

// ---- deepseek_web_toolshape_test.go ----------------------------------------------------

// go: internal/proxy/executor/deepseek_web_toolshape_test.go::TestDeepSeekToolSpecReadsClaudeShape
#[test]
fn go_deepseek_tool_spec_reads_claude_shape() {
    let specs = parse_tools(
        r#"[{"name":"web_search","description":"search the web",
          "input_schema":{"type":"object","properties":{"query":{"type":"string"}}}}]"#,
    );
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "web_search");
    assert!(
        specs[0].parameters.is_some(),
        "input_schema did not become the parameter schema"
    );
    let rendered = tools::render_tools(&specs, "");
    assert!(
        rendered.contains("web_search"),
        "the tool never reached the prompt:\n{rendered}"
    );
}

// go: internal/proxy/executor/deepseek_web_toolshape_test.go::TestDeepSeekDSMLMatchesClaudeShapedDeclaration
#[test]
fn go_deepseek_dsml_matches_claude_shaped_declaration() {
    let specs = parse_tools(r#"[{"name":"web_search","input_schema":{"type":"object"}}]"#);
    let answer = "<｜｜DSML｜｜ invoke name=\"web_search\">\
<｜｜DSML｜｜ parameter name=\"query\" string=\"true\">jakarta<｜｜DSML｜｜ parameter>\
<｜｜DSML｜｜ invoke>";
    let calls = tools::extract_tool_calls(answer, &specs, "");
    assert!(
        !calls.is_empty(),
        "a call against a Claude-shaped declaration was rejected"
    );
    assert!(
        calls[0].arguments.contains("jakarta"),
        "arguments = {}",
        calls[0].arguments
    );
}

// go: internal/proxy/executor/deepseek_web_toolshape_test.go::TestDeepSeekToolSpecReadsOpenAIShape
#[test]
fn go_deepseek_tool_spec_reads_open_ai_shape() {
    let specs = parse_tools(
        r#"[{"type":"function","function":{"name":"web_search","description":"d","parameters":{"type":"object"}}}]"#,
    );
    assert!(
        specs.len() == 1 && specs[0].name == "web_search",
        "OpenAI shape broken: {specs:?}"
    );
}

// go: internal/proxy/executor/deepseek_web_toolshape_test.go::TestDeepSeekToolSpecReadsMixedShapes
#[test]
fn go_deepseek_tool_spec_reads_mixed_shapes() {
    let specs = parse_tools(
        r#"[
          {"type":"function","function":{"name":"a_tool","parameters":{"type":"object"}}},
          {"name":"b_tool","input_schema":{"type":"object"}}
        ]"#,
    );
    assert_eq!(specs.len(), 2);
    assert_eq!(
        (specs[0].name.as_str(), specs[1].name.as_str()),
        ("a_tool", "b_tool")
    );
}

// go: internal/proxy/executor/deepseek_web_toolshape_test.go::TestDeepSeekToolSpecPrefersNestedShape
#[test]
fn go_deepseek_tool_spec_prefers_nested_shape() {
    let specs = parse_tools(
        r#"[{"type":"function","name":"flat_name","function":{"name":"nested_name","parameters":{"type":"object"}}}]"#,
    );
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].name, "nested_name");
    assert!(
        specs[0].parameters.is_some(),
        "the nested schema was dropped"
    );
}

// go: internal/proxy/executor/deepseek_web_toolshape_test.go::TestDeepSeekToolSpecRejectsMalformedDeclaration
#[test]
fn go_deepseek_tool_spec_rejects_malformed_declaration() {
    assert!(
        parse_tools_str(r#"{"name":"#).is_err(),
        "a truncated declaration must not parse"
    );
    assert!(
        ToolSpec::parse(&json!([])).is_err(),
        "an array is not a tool declaration"
    );
}

// go: internal/proxy/executor/deepseek_web_toolshape_test.go::TestDeepSeekToolSpecReadsStringifiedSchema
#[test]
fn go_deepseek_tool_spec_reads_stringified_schema() {
    let schema = json!("{\"type\":\"object\"}");
    assert!(
        tools::schema_text(Some(&schema)).contains(r#""type""#),
        "a stringified schema did not render as a schema"
    );
}

// ---- deepseek_web_transcript_test.go ----------------------------------------------------

const REAL_LEAKED_TURN: &str = "<\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} calls>\n\
<\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} invoke name=\"read\">\n\
<\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} parameter name=\"path\" string=\"true\">https://wttr.in/Tokyo?format=j1</\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} parameter>\n\
<\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} parameter name=\"i\" string=\"true\">Fetching Tokyo weather JSON</\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} parameter>\n\
</\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} invoke>\n\
</\u{FF5C}\u{FF5C}DSML\u{FF5C}\u{FF5C} calls>";

fn tool_turn(content: &str) -> Value {
    json!({"role":"tool","content":content,"tool_call_id":"call_1","name":"read"})
}

// go: internal/proxy/executor/deepseek_web_transcript_test.go::TestDeepSeekTranscriptDoesNotReplayLeakedMarkup
#[test]
fn go_deepseek_transcript_does_not_replay_leaked_markup() {
    let messages = [
        user("bisa kamu cek cuaca hari ini di jakarta dan tokyo"),
        assistant(REAL_LEAKED_TURN),
        tool_turn("Jakarta: 32C"),
    ];
    let prompt = prompt::messages_to_prompt(&messages, 0, false);
    assert!(
        !prompt.contains("DSML"),
        "the transcript replayed the leaked markup:\n{prompt}"
    );
    assert!(
        prompt.contains("[called read]"),
        "the turn was dropped instead of recorded as a call:\n{prompt}"
    );
}

// go: internal/proxy/executor/deepseek_web_transcript_test.go::TestDeepSeekTranscriptDropsReplayedJSONCall
#[test]
fn go_deepseek_transcript_drops_replayed_json_call() {
    let leaked = r#"Sure, let me look that up. {"name": "read", "arguments": {"path": "https://wttr.in/Jakarta"}}"#;
    let messages = [user("cuaca?"), assistant(leaked), tool_turn("32C")];
    let prompt = prompt::messages_to_prompt(&messages, 0, false);
    assert!(
        !prompt.contains(r#""arguments""#),
        "the transcript replayed a JSON call object:\n{prompt}"
    );
    assert!(
        prompt.contains("let me look that up"),
        "the prose around the object was lost:\n{prompt}"
    );
}

// go: internal/proxy/executor/deepseek_web_transcript_test.go::TestDeepSeekTranscriptKeepsOrdinaryProse
#[test]
fn go_deepseek_transcript_keeps_ordinary_prose() {
    let messages = [user("halo"), assistant("Halo! Ada yang bisa saya bantu?")];
    let prompt = prompt::messages_to_prompt(&messages, 0, false);
    assert!(
        prompt.contains("Ada yang bisa saya bantu?"),
        "ordinary prose was dropped:\n{prompt}"
    );
}

// go: internal/proxy/executor/deepseek_web_transcript_test.go::TestDeepSeekTranscriptKeepsNonCallJSON
#[test]
fn go_deepseek_transcript_keeps_non_call_json() {
    let messages = [
        user("apa itu JSON?"),
        assistant(r#"Contohnya {"name": "Bima", "kota": "Jakarta"}"#),
    ];
    let prompt = prompt::messages_to_prompt(&messages, 0, false);
    assert!(
        prompt.contains(r#""kota""#),
        "a non-call JSON fragment was removed:\n{prompt}"
    );
}

// go: internal/proxy/executor/deepseek_web_transcript_test.go::TestDeepSeekTranscriptRendersRecordedCall
#[test]
fn go_deepseek_transcript_renders_recorded_call() {
    let call = json!([{"id":"call_1","type":"function","function":
        {"name":"read","arguments":"{\"path\":\"https://wttr.in/Jakarta\"}"}}]);
    let messages = [
        user("cuaca?"),
        json!({"role":"assistant","content":"","tool_calls":call}),
        tool_turn("32C"),
    ];
    let prompt = prompt::messages_to_prompt(&messages, 0, false);
    assert!(
        prompt.contains(r#"[called read with {"path":"https://wttr.in/Jakarta"}]"#),
        "the recorded call was not rendered:\n{prompt}"
    );
}

// go: internal/proxy/executor/deepseek_web_transcript_test.go::TestDeepSeekTranscriptKeepsProseBeforeMarkup
#[test]
fn go_deepseek_transcript_keeps_prose_before_markup() {
    let messages = [
        user("cuaca?"),
        assistant(&format!("Let me check that.\n{REAL_LEAKED_TURN}")),
    ];
    let prompt = prompt::messages_to_prompt(&messages, 0, false);
    assert!(!prompt.contains("DSML"), "markup survived:\n{prompt}");
    assert!(
        prompt.contains("Let me check that."),
        "prose before the block was lost:\n{prompt}"
    );
}

// ---- deepseek_web_stream_test.go ---------------------------------------------------------

fn data_frames(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|payload| payload.trim() != "[DONE]")
        .map(|payload| {
            serde_json::from_str(payload)
                .unwrap_or_else(|error| panic!("frame is not JSON: {error}\n{payload}"))
        })
        .collect()
}

fn tool_calls_of(chunk: &Value) -> Vec<Value> {
    chunk["choices"][0]["delta"]["tool_calls"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn two_city_calls() -> Vec<ToolRequest> {
    let calls = tools::extract_tool_calls(TWO_CITY_ANSWER, &[read_tool()], "");
    assert_eq!(calls.len(), 2, "extracted {} calls, want 2", calls.len());
    calls
}

fn streamed_body(model: &str, calls: &[ToolRequest], preamble: &str) -> String {
    let rendered = Rendered::Sse(delivery::streamed_tool_call_chunks(model, calls, preamble));
    String::from_utf8(rendered.to_bytes().to_vec()).unwrap()
}

// go: internal/proxy/executor/deepseek_web_stream_test.go::TestDeepSeekStreamedCallsCarryTheirIndex
#[test]
fn go_deepseek_streamed_calls_carry_their_index() {
    let body = streamed_body("deepseek-v4-flash", &two_city_calls(), "");
    let mut indices = Vec::new();
    for chunk in data_frames(&body) {
        for call in tool_calls_of(&chunk) {
            let index = call["index"].as_f64().unwrap_or_else(|| {
                panic!("a streamed tool call has no index, so a client cannot tell it from the next: {call}")
            });
            indices.push(index);
        }
    }
    assert_eq!(
        indices.len(),
        2,
        "streamed {} indexed calls, want 2",
        indices.len()
    );
    assert_eq!(indices, [0.0, 1.0]);
}

// go: internal/proxy/executor/deepseek_web_stream_test.go::TestDeepSeekStreamedCallsAreSeparateFrames
#[test]
fn go_deepseek_streamed_calls_are_separate_frames() {
    let body = streamed_body("m", &two_city_calls(), "");
    let with_calls = data_frames(&body)
        .iter()
        .filter(|chunk| !tool_calls_of(chunk).is_empty())
        .count();
    assert_eq!(
        with_calls, 2,
        "{with_calls} frames carried calls, want one frame per call"
    );
}

// go: internal/proxy/executor/deepseek_web_stream_test.go::TestDeepSeekStreamedArgumentsAreOneValidObject
#[test]
fn go_deepseek_streamed_arguments_are_one_valid_object() {
    let body = streamed_body("m", &two_city_calls(), "");
    let mut seen = 0;
    for chunk in data_frames(&body) {
        for call in tool_calls_of(&chunk) {
            let arguments = call["function"]["arguments"].as_str().unwrap_or_default();
            assert!(
                serde_json::from_str::<Value>(arguments).is_ok_and(|value| value.is_object()),
                "call {} arguments are not a single JSON object: {arguments:?}",
                call["index"]
            );
            seen += 1;
        }
    }
    assert_eq!(seen, 2, "checked {seen} calls, want 2");
}

// go: internal/proxy/executor/deepseek_web_stream_test.go::TestDeepSeekStreamedTurnEndsProperly
#[test]
fn go_deepseek_streamed_turn_ends_properly() {
    let body = streamed_body("m", &two_city_calls(), "Let me check.");
    assert!(
        body.contains("data: [DONE]"),
        "the stream has no terminator; a client waits forever"
    );
    let chunks = data_frames(&body);
    assert!(!chunks.is_empty(), "no frames");
    assert_eq!(
        chunks.last().unwrap()["choices"][0]["finish_reason"],
        json!("tool_calls")
    );
    assert_eq!(
        chunks[0]["choices"][0]["delta"]["content"],
        json!("Let me check."),
        "first frame content"
    );
    assert_eq!(
        super::sse_headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );
}

/// Cuts `text` at fixed byte offsets the way Go does, moving a cut left off a character.
fn cut_at<'a>(text: &'a str, offsets: &[usize]) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut start = 0;
    for &offset in offsets {
        let mut end = offset.min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        parts.push(&text[start..end]);
        start = end;
    }
    parts.push(&text[start..]);
    parts
}

// go: internal/proxy/executor/deepseek_web_stream_test.go::TestDeepSeekStreamedNoToolsScrubsDSML
#[tokio::test]
async fn go_deepseek_streamed_no_tools_scrubs_dsml() {
    let answer = format!("Baik, saya cek dulu.\n{LEAKED_CRONJOB_BLOCK}\nIni hasilnya.");
    let fragments: Vec<Value> = cut_at(&answer, &[20, 40, 80])
        .into_iter()
        .map(|part| json!({"type":"RESPONSE","content":part}))
        .collect();
    let events = [
        json!({"v":{"response":{"fragments":fragments}}}).to_string(),
        r#"{"p":"response/status","v":"FINISHED"}"#.to_owned(),
    ];
    let body = format!("data: {}\n\n", events.join("\n\ndata: "));
    let accumulator = Arc::new(Mutex::new(Accumulator::new("m")));
    let relay = delivery::stream_to_client(raw_upstream(&body), "m".into(), accumulator);
    futures::pin_mut!(relay);
    let mut out = String::new();
    while let Some(item) = relay.next().await {
        out.push_str(&String::from_utf8_lossy(
            &item.unwrap_or_else(|failure| panic!("stream: {}", failure.failure)),
        ));
    }
    assert!(
        !out.contains("DSML"),
        "markup survived into the streamed content:\n{out}"
    );
    let content: String = data_frames(&out)
        .iter()
        .filter_map(|chunk| {
            chunk["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    assert!(
        content.contains("Baik, saya cek dulu.") && content.contains("Ini hasilnya."),
        "prose around the block was lost:\n{content}"
    );
}

// go: internal/proxy/executor/deepseek_web_stream_test.go::TestDeepSeekCollectToClientScrubsDSML
#[tokio::test]
async fn go_deepseek_collect_to_client_scrubs_dsml() {
    let answer = format!("Awal\n{LEAKED_CRONJOB_BLOCK}\nAkhir");
    let body = format!(
        "data: {}\n\ndata: {{\"p\":\"response/status\",\"v\":\"FINISHED\"}}\n\n",
        json!({"v":{"response":{"fragments":[{"type":"RESPONSE","content":answer}]}}})
    );
    let mut accumulator = Accumulator::new("m");
    let out = delivery::collect_to_client(raw_upstream(&body), "m", &mut accumulator)
        .await
        .unwrap_or_else(|failure| panic!("collect: {failure}"));
    let choices = out["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 1);
    let content = choices[0]["message"]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(!content.contains("DSML"), "markup survived:\n{content}");
    assert!(
        content.contains("Awal") && content.contains("Akhir"),
        "prose around the block was lost: {content:?}"
    );
}

// ---- deepseek_web_callid_test.go ---------------------------------------------------------

// go: internal/proxy/executor/deepseek_web_callid_test.go::TestDeepSeekToolCallIDsAreUnique
#[test]
fn go_deepseek_tool_call_ids_are_unique() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..1000 {
        let id = tools::tool_call_id("shell");
        assert!(
            seen.insert(id.clone()),
            "id {id:?} was minted twice within one process"
        );
    }
}

// go: internal/proxy/executor/deepseek_web_callid_test.go::TestDeepSeekToolCallIDNamesTheTool
#[test]
fn go_deepseek_tool_call_id_names_the_tool() {
    let id = tools::tool_call_id("web_search");
    assert!(
        id.contains("web_search"),
        "id = {id:?}, want it to name the tool"
    );
}

// go: internal/proxy/executor/deepseek_web_callid_test.go::TestDeepSeekParallelCallsHaveDistinctIDs
#[test]
fn go_deepseek_parallel_calls_have_distinct_ids() {
    let message = tools::tool_call_message(&two_city_calls(), "");
    let list = message["tool_calls"].as_array().expect("tool_calls");
    assert_eq!(list.len(), 2);
    assert_ne!(
        list[0]["id"], list[1]["id"],
        "a client keyed by id merges the two calls"
    );
}

// ---- deepseek_web_prompt_test.go ---------------------------------------------------------

// go: internal/proxy/executor/deepseek_web_prompt_test.go::TestDeepSeekMaxPromptChars
#[test]
fn go_deepseek_max_prompt_chars() {
    let default = prompt::DEFAULT_MAX_PROMPT_CHARS;
    let conn = |value: Value| value.as_object().cloned().unwrap_or_default();
    for (name, data, want) in [
        ("nil connection data gets the default", Map::new(), default),
        (
            "empty connection data gets the default",
            conn(json!({})),
            default,
        ),
        (
            "explicit bound",
            conn(json!({"maxPromptChars": 1000.0})),
            1000,
        ),
        ("zero disables", conn(json!({"maxPromptChars": 0.0})), 0),
        (
            "negative falls back to the default",
            conn(json!({"maxPromptChars": -5.0})),
            default,
        ),
        (
            "string spelling",
            conn(json!({"maxPromptChars": "2000"})),
            2000,
        ),
        (
            "nonsense falls back to the default",
            conn(json!({"maxPromptChars": "lots"})),
            default,
        ),
    ] {
        assert_eq!(prompt::max_prompt_chars(&data), want, "{name}");
    }
}

// go: internal/proxy/executor/deepseek_web_prompt_test.go::TestDeepSeekClampPrompt
#[test]
fn go_deepseek_clamp_prompt() {
    let short = "User: one\n\nUser: two";
    assert_eq!(
        prompt::clamp_prompt(short, 100),
        short,
        "under the bound is untouched"
    );

    let long = "a".repeat(5000);
    assert_eq!(
        prompt::clamp_prompt(&long, 0),
        long,
        "disabled leaves any prompt alone"
    );

    let paragraphs: Vec<String> = (0..50)
        .map(|i| format!("paragraph {i} {}", "x".repeat(100)))
        .collect();
    let prompt_text = paragraphs.join("\n\n");
    let got = prompt::clamp_prompt(&prompt_text, 1000);
    assert!(
        got.len() <= 1000,
        "clamp kept {} bytes, want at most the bound",
        got.len()
    );
    assert!(
        prompt_text.ends_with(&got),
        "clamp did not keep the prompt's tail"
    );
    assert!(
        got.starts_with("paragraph "),
        "clamp starts mid-line: {:?}...",
        &got[..got.len().min(30)]
    );
}

// ---- deepseek_web_determinism_test.go ----------------------------------------------------

const DETERMINISM_RUNS: usize = 200;

// go: internal/proxy/executor/deepseek_web_determinism_test.go::TestDeepSeekBoundSchemaTextIsByteStable
#[test]
fn go_deepseek_bound_schema_text_is_byte_stable() {
    let raw: Value = serde_json::from_str(r#"{"type":"object","properties":{"alpha":{"type":"string"},"bravo":{"type":"integer"},"charlie":{"type":"boolean"},"delta":{"type":"number"},"echo":{"type":"string"},"foxtrot":{"type":"array","items":{"type":"string"}},"golf":{"type":"object","properties":{"x":{"type":"string"},"y":{"type":"string"}}},"hotel":{"type":"string"}},"required":["alpha","bravo"]}"#).unwrap();
    let first = tools::bound_schema_text(Some(&raw), "nonce-123");
    assert!(
        first.contains(r#""_nonce""#) && first.contains("nonce-123"),
        "did not bind the nonce: {first}"
    );
    for run in 0..DETERMINISM_RUNS {
        assert_eq!(
            tools::bound_schema_text(Some(&raw), "nonce-123"),
            first,
            "call {run}: not byte-stable"
        );
    }
}

// go: internal/proxy/executor/deepseek_web_determinism_test.go::TestDeepSeekWithoutNonceIsByteStable
#[test]
fn go_deepseek_without_nonce_is_byte_stable() {
    let args = json!({
        "alpha": "a", "bravo": 2.0, "charlie": true, "delta": ["x", "y"],
        "echo": {"nested": "value", "other": 1.0},
        "foxtrot": "f", "golf": null, "hotel": 3.5,
        "_nonce": "nonce-123",
    });
    let args = args.as_object().unwrap();
    let first = tools::without_nonce(args);
    assert!(
        !first.contains("_nonce"),
        "did not strip the nonce: {first}"
    );
    assert!(first.contains(r#""alpha""#), "dropped arguments: {first}");
    for run in 0..DETERMINISM_RUNS {
        assert_eq!(
            tools::without_nonce(args),
            first,
            "call {run}: not byte-stable"
        );
    }
}

// ---- deepseek_web_thinking_test.go --------------------------------------------------------

// go: internal/proxy/executor/deepseek_web_thinking_test.go::TestDeepSeekRequestEnvelopeThinkingShapes
#[test]
fn go_deepseek_request_envelope_thinking_shapes() {
    for (name, thinking, want) in [
        ("absent", None, false),
        ("bool true", Some(json!(true)), true),
        ("bool false", Some(json!(false)), false),
        (
            "enabled object",
            Some(json!({"type":"enabled","budget_tokens":10000})),
            true,
        ),
        ("disabled object", Some(json!({"type":"disabled"})), false),
        ("adaptive object", Some(json!({"type":"adaptive"})), true),
    ] {
        let mut body = json!({
            "model":"deepseek-v4-pro",
            "messages":[{"role":"user","content":"halo"}],
            "reasoning_effort":"",
        });
        if let Some(thinking) = thinking {
            body["thinking"] = thinking;
        }
        let envelope = Envelope::parse(&body).expect("parse");
        assert_eq!(envelope.thinking, want, "{name}: thinking");
        let options = prompt::resolve_model_options(&envelope.model, &envelope);
        if want {
            assert!(
                options.thinking,
                "{name}: resolve_model_options thinking = false, want true"
            );
        }
    }
}

// ---- deepseek_web_schema_cache_test.go ----------------------------------------------------

// go: internal/proxy/executor/deepseek_web_schema_cache_test.go::TestDeepSeekSchemaCacheBounded
#[test]
fn go_deepseek_schema_cache_bounded() {
    let cache = SchemaCache::default();
    let extra = 25;
    let schema =
        |i: usize| format!(r#"{{"type":"object","properties":{{"p{i}":{{"type":"string"}}}}}}"#);
    for i in 0..tools::SCHEMA_CACHE_MAX + extra {
        assert!(
            cache.compiled(&schema(i)).is_some(),
            "schema {i} should compile"
        );
    }
    assert_eq!(
        cache.len(),
        tools::SCHEMA_CACHE_MAX,
        "cache must hold exactly the cap"
    );

    // The most recent schema survived eviction and still validates.
    let last = tools::SCHEMA_CACHE_MAX + extra - 1;
    let validator = cache
        .compiled(&schema(last))
        .expect("newest schema should still be cached as compiled");
    assert!(
        validator.is_valid(&json!({ format!("p{last}"): "x" })),
        "cached validator rejects a conforming argument"
    );

    // Compile failures are cached too, and count against the same cap.
    assert!(
        cache.compiled(r#"{"type":"nope"}"#).is_none(),
        "an unreadable schema must report not-ok"
    );
    assert!(
        cache.len() <= tools::SCHEMA_CACHE_MAX,
        "cache grew past the cap after a failed compile"
    );
}

// ---- deepseek_web_channel_test.go ----------------------------------------------------------

// go: internal/proxy/executor/deepseek_web_channel_test.go::TestDeepSeekStreamAccumulator_EmptyFragmentSwitchesChannel
#[test]
fn go_deepseek_stream_accumulator_empty_fragment_switches_channel() {
    let fragments = |kind: &str, content: &str| {
        json!({"p":"response/fragments","v":[{"type":kind,"content":content}]}).to_string()
    };
    let append =
        |text: &str| json!({"p":"response/fragments/-1/content","o":"APPEND","v":text}).to_string();
    // (first fragment, the empty fragment that switches, the appended text,
    //  expected thinking, expected content)
    for (first, second, appended, thinking, content) in [
        (
            ("THINK", "reasoning..."),
            "RESPONSE",
            "final answer",
            "reasoning...",
            "final answer",
        ),
        (
            ("RESPONSE", "prefix"),
            "THINK",
            "inner thought",
            "inner thought",
            "prefix",
        ),
        (("THINK", "step 1"), "ANSWER", "result", "step 1", "result"),
    ] {
        let mut acc = Accumulator::new("deepseek-r1");
        acc.consume(fragments(first.0, first.1).as_bytes());
        acc.consume(fragments(second, "").as_bytes());
        acc.consume(append(appended).as_bytes());
        assert_eq!(
            acc.thinking_text(),
            thinking,
            "{first:?}->{second}: thinking"
        );
        assert_eq!(acc.content_text(), content, "{first:?}->{second}: content");
    }
}

// ---- deepseek_web_tools_test.go --------------------------------------------------------------

/// The tool-call wire shape the live site produced: the answer arrives topicless, then one
/// character at a time through APPEND operations on a negative fragment slot.
fn typed_events(kind_first: &str, text: &str, finish_with_batch: bool) -> String {
    let mut chars = text.chars();
    let first: String = chars.next().into_iter().collect();
    let mut events = vec![
        json!({"v":{"response":{"message_id":2,"thinking_enabled":false,"fragments":[
        {"id":2,"type":kind_first,"content":first,"references":[]}]}}})
        .to_string(),
    ];
    for ch in chars {
        events.push(
            json!({"p":"response/fragments/-1/content","o":"APPEND","v":ch.to_string()})
                .to_string(),
        );
    }
    if finish_with_batch {
        events.push(
            r#"{"p":"response","o":"BATCH","v":[{"p":"quasi_status","v":"FINISHED"}]}"#.to_owned(),
        );
    }
    events.push(r#"{"p":"response/status","o":"SET","v":"FINISHED"}"#.to_owned());
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

fn weather_tool_json() -> Value {
    json!([{"type":"function","function":{"name":"get_weather","description":"Get current weather for a city",
        "parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}}])
}

fn tool_request(fake: &Fake, token: &str, body: Value, stream: bool) -> ExecRequest {
    let mut request = turn(fake, token, "", body);
    request.stream = stream;
    request.model = "deepseek-v4-pro".into();
    request
}

// go: internal/proxy/executor/deepseek_web_tools_test.go::TestDeepSeekWebToolCallIsRecovered
#[tokio::test]
async fn go_deepseek_web_tool_call_is_recovered() {
    let call = r#"{"name":"get_weather","arguments":{"city":"Jakarta"}}"#;
    let fake = Fake::new(&[&typed_events("RESPONSE", call, true)]).await;
    let mut body = chat_body("deepseek-v4-pro", &[user("weather?")]);
    body["tools"] = weather_tool_json();
    let reply = run(tool_request(&fake, "t.fake", body, false)).await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let out: Value = serde_json::from_str(&reply.body).expect("response is JSON");
    let calls = out["choices"][0]["message"]["tool_calls"]
        .as_array()
        .expect("one tool call");
    assert_eq!(calls.len(), 1, "want exactly one tool call, got {out}");
    assert_eq!(calls[0]["function"]["name"], json!("get_weather"));
    assert_eq!(
        calls[0]["function"]["arguments"],
        json!(r#"{"city":"Jakarta"}"#),
        "want the exact JSON the model typed"
    );
    assert_eq!(calls[0]["type"], json!("function"));
    assert!(!calls[0]["id"].as_str().unwrap_or_default().is_empty());
    assert_eq!(out["choices"][0]["finish_reason"], json!("tool_calls"));
}

// go: internal/proxy/executor/deepseek_web_tools_test.go::TestDeepSeekWebToolCallStreamStaysIntact
#[tokio::test]
async fn go_deepseek_web_tool_call_stream_stays_intact() {
    let call = r#"{"name":"get_weather","arguments":{"city":"Jakarta"}}"#;
    let fake = Fake::new(&[&typed_events("RESPONSE", call, true)]).await;
    let mut body = chat_body("deepseek-v4-pro", &[user("weather?")]);
    body["tools"] = weather_tool_json();
    let reply = run(tool_request(&fake, "t.fake", body, true)).await;
    // No client may be left holding partial JSON: the whole call arrives in one piece.
    assert!(
        !reply.body.contains(r#""arguments":{"city""#)
            || reply.body.contains(r#"Jakarta\"}"#)
            || reply.body.contains(r#"Jakarta"}}"#),
        "a truncated tool call reached the client: {}",
        reply.body
    );
    assert!(
        reply.body.contains("Jakarta"),
        "the tool call never reached the client: {}",
        reply.body
    );
}

// go: internal/proxy/executor/deepseek_web_tools_test.go::TestDeepSeekWebNoToolsKeepsStreaming
#[tokio::test]
async fn go_deepseek_web_no_tools_keeps_streaming() {
    let fake = Fake::new(&[&typed_events("RESPONSE", "ok", false)]).await;
    let request = tool_request(
        &fake,
        "t.fake",
        chat_body("deepseek-v4-pro", &[user("say ok")]),
        true,
    );
    let reply = run(request).await;
    assert_eq!(
        reply
            .headers
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
        "text/event-stream",
        "an ordinary request must get an event stream"
    );
    // The answer arrives as several deltas: joining them is what proves the text arrived.
    let joined: String = data_frames(&reply.body)
        .iter()
        .filter_map(|chunk| {
            chunk["choices"][0]["delta"]["content"]
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(joined, "ok");
    assert!(
        reply.body.contains("[DONE]"),
        "ordinary stream did not terminate with [DONE]"
    );
}

// go: internal/proxy/executor/deepseek_web_tools_test.go::TestDeepSeekWebTopiclessAnswerIsRead
#[tokio::test]
async fn go_deepseek_web_topicless_answer_is_read() {
    let fake = Fake::new(&[&typed_events("RESPONSE", "hello world", false)]).await;
    let request = tool_request(
        &fake,
        "t.fake",
        chat_body("deepseek-v4-pro", &[user("hi")]),
        false,
    );
    let reply = run(request).await;
    assert!(
        reply.body.contains("hello world"),
        "body = {:?}, want the full answer",
        reply.body
    );
}
