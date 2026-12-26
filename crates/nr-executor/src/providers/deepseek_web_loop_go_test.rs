//! 1:1 ports of `deepseek_web_loop_test.go`: the agent loop through the prompt and the tool turn.

use super::deepseek_web_test::*;
use super::delivery::{self, Rendered, ToolEnvelope};
use super::prompt::{self, Envelope};
use super::stream::Accumulator;
use super::tools;
use serde_json::json;

fn weather() -> Vec<tools::ToolSpec> {
    vec![tool_spec("get_weather", None)]
}

fn envelope_for(model: &str, specs: &[tools::ToolSpec]) -> (String, Vec<tools::ToolSpec>) {
    (model.to_owned(), specs.to_vec())
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekPromptRendersPriorToolCall
#[test]
fn go_deepseek_prompt_renders_prior_tool_call() {
    let body = json!({"model":"deepseek-v4-pro","messages":[
        {"role":"user","content":"weather in Jakarta?"},
        {"role":"assistant","content":null,"tool_calls":[{"id":"call_1","type":"function",
            "function":{"name":"get_weather","arguments":"{\"city\": \"Jakarta\"}"}}]},
        {"role":"tool","tool_call_id":"call_1","name":"get_weather","content":"Sunny, 31C"}
    ]});
    let envelope = Envelope::parse(&body).expect("parse");
    let prompt = prompt::messages_to_prompt(&envelope.messages, 0, false);
    assert!(
        prompt.contains("get_weather"),
        "prompt drops the tool call entirely:\n{prompt}"
    );
    assert!(
        prompt.contains("[called get_weather"),
        "prompt does not record that the call was already made:\n{prompt}"
    );
    // The result must come after the call, or the transcript reads backwards.
    let call = prompt.find("[called get_weather").expect("call");
    let result = prompt.find("Sunny, 31C").expect("result");
    assert!(
        call < result,
        "call at {call} must precede result at {result}:\n{prompt}"
    );
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekToolInstructionsForbidRepeating
#[test]
fn go_deepseek_tool_instructions_forbid_repeating() {
    let mut tool = tool_spec("get_weather", None);
    tool.description = "weather".into();
    let out = tools::render_tools(&[tool], "");
    for want in ["Do not repeat it", "Calling a tool again", "already"] {
        assert!(
            out.contains(want),
            "tool instructions missing {want:?}:\n{out}"
        );
    }
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekToolCallKeepsSurroundingText
#[test]
fn go_deepseek_tool_call_keeps_surrounding_text() {
    let answer = "Let me check that for you.\n{\"name\":\"get_weather\",\"arguments\":{\"city\":\"Jakarta\"}}";
    let calls = tools::extract_tool_calls(answer, &weather(), "");
    assert_eq!(
        calls.len(),
        1,
        "a call with prose around it must still be recognised"
    );
    assert_eq!(
        tools::surrounding_text(answer, &[&calls[0].raw]),
        "Let me check that for you."
    );
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekToolCallWithoutProseHasNoPreamble
#[test]
fn go_deepseek_tool_call_without_prose_has_no_preamble() {
    let answer = r#"{"name":"get_weather","arguments":{"city":"Jakarta"}}"#;
    let calls = tools::extract_tool_calls(answer, &weather(), "");
    assert_eq!(calls.len(), 1, "call not recognised");
    assert_eq!(tools::surrounding_text(answer, &[&calls[0].raw]), "");
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekUndeclaredToolIsRejected
#[test]
fn go_deepseek_undeclared_tool_is_rejected() {
    let mut declared = tool_spec("get_weather", None);
    declared.description = "weather".into();
    let answer = r#"{"name":"delete_everything","arguments":{"path":"/"}}"#;
    assert!(
        tools::extract_tool_calls(answer, &[declared], "").is_empty(),
        "a tool the client never declared must not be returned as a call"
    );
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekToolTurnAbortsWithoutPanic
#[tokio::test]
async fn go_deepseek_tool_turn_aborts_without_panic() {
    let (model, specs) = envelope_for("deepseek-v4-pro", &weather());
    // The upstream opens and sends fragments, then signs off with nothing: a session cut mid-turn.
    let upstream = raw_upstream(
        "{\"v\":{\"response\":{\"fragments\":[{\"type\":\"RESPONSE\",\"content\":\"Let me check\",\"status\":1}]}}}\n\
         {\"p\":\"response/fragments/-1/content\",\"o\":\"APPEND\",\"v\":\"eck that\"}\n",
    );
    let (_, rendered) = delivery::tool_turn(
        upstream,
        ToolEnvelope {
            model: &model,
            tools: &specs,
            stream: true,
        },
        Accumulator::new(&model),
        "",
        None,
    )
    .await;
    // The failure travels as a status (an `Err`), never as SSE bytes for a client expecting one.
    let failure = rendered
        .err()
        .expect("a cut-off tool turn must return an error, not a completion");
    assert!(failure.message.contains("cut off"), "error = {failure}");
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekToolTurnStreamsWhenAsked
#[tokio::test]
async fn go_deepseek_tool_turn_streams_when_asked() {
    for (name, answer, finish) in [
        ("plain answer", "Hi there!", "stop"),
        (
            "tool call",
            r#"{"name":"get_weather","arguments":{"city":"Jakarta"}}"#,
            "tool_calls",
        ),
    ] {
        let (model, specs) = envelope_for("deepseek-v4-pro", &weather());
        let (_, rendered) = delivery::tool_turn(
            signed_off_turn(answer),
            ToolEnvelope {
                model: &model,
                tools: &specs,
                stream: true,
            },
            Accumulator::new(&model),
            "",
            None,
        )
        .await;
        let rendered = rendered.unwrap_or_else(|failure| panic!("{name}: {failure}"));
        assert!(
            rendered.is_sse(),
            "{name}: stream:true client must get SSE frames"
        );
        let body = String::from_utf8(rendered.to_bytes().to_vec()).unwrap();
        assert!(body.contains("data: "), "{name}: no SSE frames:\n{body}");
        assert!(
            body.contains("[DONE]"),
            "{name}: stream is not terminated:\n{body}"
        );
        assert!(
            body.contains(r#""object":"chat.completion.chunk""#),
            "{name}: streaming client got a non-chunk document:\n{body}"
        );
        assert!(
            body.contains(&format!(r#""finish_reason":"{finish}""#)),
            "{name}: finish_reason is not {finish:?}:\n{body}"
        );
    }
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekToolTurnNonStreamingStaysJSON
#[tokio::test]
async fn go_deepseek_tool_turn_non_streaming_stays_json() {
    let (model, specs) = envelope_for("deepseek-v4-pro", &weather());
    let (_, rendered) = delivery::tool_turn(
        signed_off_turn("Hi there!"),
        ToolEnvelope {
            model: &model,
            tools: &specs,
            stream: false,
        },
        Accumulator::new(&model),
        "",
        None,
    )
    .await;
    let rendered = rendered.expect("write");
    assert!(matches!(rendered, Rendered::Json(_)));
    let body = String::from_utf8(rendered.to_bytes().to_vec()).unwrap();
    assert!(
        !body.contains("data: "),
        "a non-streaming request must not get SSE frames:\n{body}"
    );
    assert!(
        body.contains(r#""object":"chat.completion""#),
        "not a chat.completion document:\n{body}"
    );
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekReportStreamAbortNilWriterIsNoop
#[test]
fn go_deepseek_report_stream_abort_nil_writer_is_noop() {
    // A stream abort has no writer to be nil: it is a value the caller yields, so nothing can
    // panic, and the cause still reaches the caller.
    let failure = delivery::abort("upstream session was cut off", false);
    assert_eq!(failure.failure.status, 502);
    assert!(
        failure.failure.message.contains("cut off"),
        "abort must still report the cause to the caller: {}",
        failure.failure.message
    );
}

// go: internal/proxy/executor/deepseek_web_loop_test.go::TestDeepSeekAccumulateReportsTransportError
#[tokio::test]
async fn go_deepseek_accumulate_reports_transport_error() {
    let upstream = futures::stream::iter(vec![
        Ok::<_, String>(bytes::Bytes::from_static(
            b"data: {\"v\":{\"response\":{}}}\n\n",
        )),
        Err("connection reset".to_owned()),
    ]);
    let mut accumulator = Accumulator::new("");
    assert!(delivery::drain(upstream, &mut accumulator).await.is_err());
}
