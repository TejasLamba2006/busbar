#[path = "it/common.rs"]
mod common;

use common::{Env, Reply};
use serde_json::json;

fn response_body() -> serde_json::Value {
    json!({"model":"deepseek/deepseek-chat","stream":true,"tool_choice":"required","tools":[{"type":"function","name":"exec_command","description":"Run command","parameters":{"type":"object","properties":{"cmd":{"type":"string"},"required":["cmd"]}}}],"input":[{"role":"user","content":[{"type":"input_text","text":"run"}]}]})
}

// go: internal/integration/responses_truncated_tool_args_test.go::TestResponsesStreamTruncatedToolArgumentsEndIncomplete
#[tokio::test]
async fn responses_stream_truncated_tool_arguments_end_incomplete() {
    let env = Env::new();
    let frames = concat!(
        "data: {\"id\":\"chatcmpl-trunc\",\"object\":\"chat.completion.chunk\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_trunc\",\"type\":\"function\",\"function\":{\"name\":\"exec_command\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-trunc\",\"object\":\"chat.completion.chunk\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"cmd\\\":\\\"python3 - <<'PY\\\\ntruncated\"}}]},\"finish_reason\":null}]}\n\n"
    );
    let upstream = env.upstream(move |_| Reply::sse(frames)).await;
    env.add_connection(
        "conn-responses",
        "deepseek",
        "Chat",
        &upstream,
        "sk-upstream",
    )
    .await;
    env.add_combo(
        "combo-responses",
        "combo-responses",
        &["deepseek/deepseek-chat"],
    );
    let response = env.post("/v1/responses", &response_body()).await;
    response.assert_status(200);
    assert_eq!(upstream.count(), 1);
    assert!(
        response.text().contains("event: response.incomplete"),
        "{}",
        response.trunc()
    );
    assert!(!response.text().contains("\"type\":\"response.completed\""));
    assert!(response.text().contains("tool_call_arguments_incomplete"));
}

// go: internal/integration/responses_truncated_tool_args_test.go::TestResponsesStreamCompleteToolArgumentsStayCompleted
#[tokio::test]
async fn responses_stream_complete_tool_arguments_stay_completed() {
    let env = Env::new();
    let stream = concat!(
        "data: {\"id\":\"chatcmpl-ok\",\"object\":\"chat.completion.chunk\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_ok\",\"type\":\"function\",\"function\":{\"name\":\"exec_command\",\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-ok\",\"object\":\"chat.completion.chunk\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"cmd\\\":\\\"ls -la\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl-ok\",\"object\":\"chat.completion.chunk\",\"model\":\"upstream-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":4}}\n\n",
        "data: [DONE]\n\n"
    );
    let upstream = env.upstream(move |_| Reply::sse(stream)).await;
    env.add_connection(
        "conn-responses-ok",
        "deepseek",
        "Chat",
        &upstream,
        "sk-upstream",
    )
    .await;
    env.add_combo(
        "combo-responses-ok",
        "combo-responses-ok",
        &["deepseek/deepseek-chat"],
    );
    let response = env.post("/v1/responses", &response_body()).await;
    response.assert_status(200);
    assert!(
        response.text().contains("event: response.completed"),
        "{}",
        response.trunc()
    );
    assert!(!response.text().contains("event: response.incomplete"));
}
