use busbar_core::ClientFormat;
use busbar_providers::registry::ProviderFormat;
use serde_json::json;

use super::{exec::exec, support::{Reply, mock}};
use crate::{ExecBody, Executor};

#[tokio::test]
async fn openai_stream_to_claude_uses_prompt_estimate_and_pricing() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            concat!(
                "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o-mini\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-1\",\"model\":\"gpt-4o-mini\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"completion_tokens\":2}}\n\n",
                "data: [DONE]\n\n"
            ),
        )
        .header("content-type", "text/event-stream")
    })
    .await;
    let response = crate::OpenAiExecutor
        .execute(exec(
            "openai",
            "gpt-4o-mini",
            &upstream.url,
            ProviderFormat::OpenAi,
            ClientFormat::Claude,
            json!({"model":"gpt-4o-mini","messages":[{"role":"user","content":"hello there"}]}),
            true,
        ))
        .await
        .expect("executor response");
    let ExecBody::Stream(mut stream) = response.body else {
        panic!("expected stream");
    };
    let mut output = Vec::new();
    while let Some(chunk) = futures::StreamExt::next(&mut stream).await {
        output.extend_from_slice(&chunk.expect("stream chunk"));
    }
    let output = String::from_utf8(output).expect("Claude SSE");
    assert!(output.contains("\"input_tokens\":"), "usage event missing: {output}");
    assert!(output.contains("\"input_tokens\":19"), "prompt estimate missing: {output}");
    assert!(output.contains("\"cost\":"), "priced usage missing: {output}");
}

// Go `SanitizeClaudeThinkingBody` runs on a Claude client's own body too.
#[tokio::test]
async fn claude_client_thinking_display_is_clamped_before_the_upstream_sees_it() {
    let upstream = mock(|_, _| {
        Reply::new(
            200,
            r#"{"id":"m","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"hi"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
        )
        .header("content-type", "application/json")
    })
    .await;
    crate::ClaudeExecutor
        .execute(exec(
            "claude",
            "claude-sonnet-4-5",
            &format!("{}/v1/messages", upstream.url),
            ProviderFormat::Claude,
            ClientFormat::Claude,
            json!({"model":"claude-sonnet-4-5","max_tokens":2048,"thinking":{"type":"enabled","budget_tokens":1024,"display":"updates"},"messages":[{"role":"user","content":"hi"}]}),
            false,
        ))
        .await
        .expect("executor response");
    let sent = upstream.requests()[0].json();
    assert_eq!(sent["thinking"]["display"], "summarized", "{sent}");
}

#[tokio::test]
async fn claude_upstream_thinking_is_replayed_on_followup_tool_turn() {
    let upstream = mock(|index, _| {
        let body = if index == 1 {
            r#"{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"thinking","thinking":"plan","signature":"Eabc"},{"type":"tool_use","id":"toolu_1","name":"read","input":{}}],"stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":2}}"#
        } else {
            r#"{"id":"msg_2","type":"message","role":"assistant","model":"claude-sonnet-4-5","content":[{"type":"text","text":"done"}],"stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":1}}"#
        };
        Reply::new(200, body).header("content-type", "application/json")
    })
    .await;
    let mut first = exec(
        "claude", "claude-sonnet-4-5", &format!("{}/v1/messages", upstream.url),
        ProviderFormat::Claude, ClientFormat::Chat,
        json!({"model":"claude-sonnet-4-5","messages":[{"role":"user","content":"run read"}]}), false,
    );
    first.connection_id = "replay-test-connection".into();
    crate::ClaudeExecutor.execute(first).await.expect("first response");

    let mut followup = exec(
        "claude", "claude-sonnet-4-5", &format!("{}/v1/messages", upstream.url),
        ProviderFormat::Claude, ClientFormat::Chat,
        json!({"model":"claude-sonnet-4-5","thinking":{"type":"enabled","budget_tokens":1024},"messages":[
            {"role":"assistant","tool_calls":[{"id":"toolu_1","type":"function","function":{"name":"read","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"toolu_1","content":"result"}
        ]}), false,
    );
    followup.connection_id = "replay-test-connection".into();
    crate::ClaudeExecutor.execute(followup).await.expect("follow-up response");
    let sent = upstream.requests()[1].json();
    let assistant = sent["messages"].as_array().unwrap().iter()
        .find(|message| message["role"] == "assistant").expect("assistant turn");
    assert_eq!(assistant["content"][0]["type"], "thinking");
    assert_eq!(assistant["content"][0]["signature"], "Eabc");
}
