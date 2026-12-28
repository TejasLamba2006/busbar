use super::protobuf::{
    ChatMessage, Tool, decode_agent_value, encode_agent_run_frame, pb_decode, pb_first_raw,
    pb_first_str, pb_first_varint, pb_len_field, pb_str_field, pb_varint_field, wrap_frame,
};

const SERVER_INTERACTION: u64 = 1;
const SERVER_EXEC: u64 = 2;
const SERVER_KV: u64 = 4;
const INTERACTION_TEXT: u64 = 1;
const INTERACTION_THINKING: u64 = 4;
const INTERACTION_FINISH: u64 = 14;
const EXEC_ID: u64 = 1;
const EXEC_CONTEXT: u64 = 10;
const EXEC_MCP_CALL: u64 = 11;
const EXEC_READ_FILE: u64 = 2;
const EXEC_LIST_DIR: u64 = 3;
const EXEC_SEMANTIC_SEARCH: u64 = 4;
const EXEC_GREP: u64 = 5;
const EXEC_EDIT_FILE: u64 = 7;
const EXEC_READ_RANGE: u64 = 8;
const EXEC_DIAGNOSTICS: u64 = 9;
const EXEC_RUN_TERMINAL: u64 = 16;
const EXEC_FETCH_RULES: u64 = 20;
const EXEC_SEARCH_SYMBOLS: u64 = 23;
const EXEC_UNIQUE_ID: u64 = 15;
const KV_ID: u64 = 1;
const KV_GET: u64 = 2;
const KV_SET: u64 = 3;
const KV_METADATA: u64 = 4;

#[derive(Debug, Default, PartialEq)]
pub(super) struct AgentEvent {
    pub text: String,
    pub thinking: String,
    pub tool: Option<ToolCall>,
    pub finished: bool,
}

#[derive(Debug, PartialEq)]
pub(super) struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, PartialEq)]
pub(super) struct DecodedAgentFrame {
    pub event: AgentEvent,
    pub acknowledgements: Vec<Vec<u8>>,
}

/// A session this long that streams nothing retries once with a tail-only frame (Go
/// `cursorTailOnlyThreshold` / `cursorEmptyTurnMaxRetries`).
pub(super) const TAIL_ONLY_THRESHOLD: usize = 80;
pub(super) const EMPTY_TURN_MAX_RETRIES: usize = 1;

/// Drops a wedged long session to its tail, keeping the system messages that are not the gateway's
/// own note (Go `cursorTailOnlyMessages`).
pub(super) fn tail_only_messages(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut system = Vec::new();
    let mut chat = Vec::new();
    for message in messages {
        if message.role == "system" {
            let text = super::protobuf::content_text(&message.content);
            // A history trimmed by a 9Router build carries the note under the old name.
            if !text.contains("[busbar]") && !text.contains("[9router]") {
                system.push(message.clone());
            }
        } else {
            chat.push(message.clone());
        }
    }
    let anchor = chat
        .iter()
        .rposition(|message| message.role == "user" || message.role == "tool")
        .unwrap_or_else(|| chat.len().saturating_sub(1));
    let tail_start = if anchor > 0 && chat[anchor - 1].role == "assistant" {
        anchor - 1
    } else {
        anchor
    };
    let note = format!(
        "[busbar] Long session: {} messages trimmed to the latest turn. Answer the current request; re-read files if needed.",
        messages.len()
    );
    let mut out = vec![ChatMessage {
        role: "system".into(),
        content: serde_json::Value::String(note),
        ..Default::default()
    }];
    out.extend(system);
    out.extend(chat.into_iter().skip(tail_start));
    out
}

pub(super) fn build_run_frame(
    messages: &[ChatMessage],
    model: &str,
    tools: &[Tool],
    reasoning_effort: &str,
    uuid: &mut impl FnMut() -> String,
) -> Vec<u8> {
    encode_agent_run_frame(messages, model, tools, reasoning_effort, uuid)
}

pub(super) fn decode_frame(payload: &[u8]) -> DecodedAgentFrame {
    let fields = pb_decode(payload);
    if let Some(interaction) = pb_first_raw(&fields, SERVER_INTERACTION) {
        let update = pb_decode(interaction);
        let mut event = AgentEvent::default();
        if let Some(text) = pb_first_raw(&update, INTERACTION_TEXT) {
            event.text = pb_first_str(&pb_decode(text), 1);
        }
        if let Some(thinking) = pb_first_raw(&update, INTERACTION_THINKING) {
            event.thinking = pb_first_str(&pb_decode(thinking), 1);
        }
        event.finished = pb_first_raw(&update, INTERACTION_FINISH).is_some();
        return DecodedAgentFrame {
            event,
            acknowledgements: Vec::new(),
        };
    }
    if let Some(kv_payload) = pb_first_raw(&fields, SERVER_KV) {
        let kv = pb_decode(kv_payload);
        let id = pb_first_varint(&kv, KV_ID);
        let metadata = pb_first_raw(&kv, KV_METADATA).unwrap_or_default();
        let mut ack = Vec::new();
        if pb_first_raw(&kv, KV_GET).is_some() {
            ack.extend(pb_varint_field(KV_ID, id));
            ack.extend(pb_len_field(KV_GET, &pb_len_field(1, &[])));
            if !metadata.is_empty() {
                ack.extend(pb_len_field(KV_METADATA, metadata));
            }
            return DecodedAgentFrame {
                event: AgentEvent::default(),
                acknowledgements: vec![wrap_frame(&pb_len_field(SERVER_KV, &ack))],
            };
        }
        if pb_first_raw(&kv, KV_SET).is_some() {
            ack.extend(pb_varint_field(KV_ID, id));
            ack.extend(pb_len_field(KV_SET, &[]));
            if !metadata.is_empty() {
                ack.extend(pb_len_field(KV_METADATA, metadata));
            }
            return DecodedAgentFrame {
                event: AgentEvent::default(),
                acknowledgements: vec![wrap_frame(&pb_len_field(SERVER_KV, &ack))],
            };
        }
    }
    if let Some(exec_payload) = pb_first_raw(&fields, SERVER_EXEC) {
        let exec = pb_decode(exec_payload);
        if pb_first_raw(&exec, EXEC_CONTEXT).is_some() {
            let id = pb_first_varint(&exec, EXEC_ID);
            let exec_id = pb_first_str(&exec, EXEC_UNIQUE_ID);
            let mut answer = Vec::new();
            if id != 0 {
                answer.extend(pb_varint_field(EXEC_ID, id));
            }
            answer.extend(pb_str_field(EXEC_UNIQUE_ID, &exec_id));
            answer.extend(pb_len_field(EXEC_CONTEXT, &pb_len_field(EXEC_CONTEXT, &[])));
            return DecodedAgentFrame {
                event: AgentEvent::default(),
                acknowledgements: vec![wrap_frame(&pb_len_field(SERVER_EXEC, &answer))],
            };
        }
        if let Some(mcp) = pb_first_raw(&exec, EXEC_MCP_CALL) {
            let call = pb_decode(mcp);
            // Go `cursorDecodeMCPArgs`: the call needs field 1; the nested tool name (field 5) wins.
            let call_name = pb_first_str(&call, 1);
            if !call_name.is_empty() {
                let tool_name = pb_first_str(&call, 5);
                let name = if tool_name.is_empty() { call_name } else { tool_name };
                let mut id = pb_first_str(&call, 3);
                if id.is_empty() {
                    id = format!("call_{}", super::uuid());
                }
                let mut args = serde_json::Map::new();
                for entry in call.iter().filter(|field| field.number == 2) {
                    let entry = pb_decode(entry.value);
                    let key = pb_first_str(&entry, 1);
                    if !key.is_empty() {
                        let value = pb_first_raw(&entry, 2)
                            .map(decode_agent_value)
                            .unwrap_or(serde_json::Value::Null);
                        args.insert(key, value);
                    }
                }
                return DecodedAgentFrame {
                    event: AgentEvent {
                        tool: Some(ToolCall {
                            id,
                            name,
                            arguments: serde_json::to_string(&args).unwrap_or_else(|_| "{}".into()),
                        }),
                        finished: true,
                        ..AgentEvent::default()
                    },
                    acknowledgements: Vec::new(),
                };
            }
        }
        if let Some(variant) = exec
            .iter()
            .find(|field| field.number != EXEC_ID && field.number != EXEC_UNIQUE_ID)
        {
            let result_field = match variant.number {
                EXEC_READ_FILE | EXEC_LIST_DIR | EXEC_SEMANTIC_SEARCH | EXEC_GREP
                | EXEC_EDIT_FILE | EXEC_READ_RANGE | EXEC_DIAGNOSTICS | EXEC_RUN_TERMINAL
                | EXEC_FETCH_RULES | EXEC_SEARCH_SYMBOLS => Some(variant.number),
                _ => None,
            };
            if let Some(result_field) = result_field {
                let id = pb_first_varint(&exec, EXEC_ID);
                let exec_id = pb_first_str(&exec, EXEC_UNIQUE_ID);
                let mut answer = Vec::new();
                if id != 0 {
                    answer.extend(pb_varint_field(EXEC_ID, id));
                }
                answer.extend(pb_str_field(EXEC_UNIQUE_ID, &exec_id));
                if result_field == EXEC_DIAGNOSTICS {
                    answer.extend(pb_len_field(result_field, &[]));
                } else {
                    let message = pb_str_field(
                        2,
                        "Tool not available in this environment. Use the MCP tools provided instead.",
                    );
                    answer.extend(pb_len_field(result_field, &pb_len_field(2, &message)));
                }
                return DecodedAgentFrame {
                    event: AgentEvent::default(),
                    acknowledgements: vec![wrap_frame(&pb_len_field(SERVER_EXEC, &answer))],
                };
            }
        }
        return DecodedAgentFrame {
            event: AgentEvent {
                finished: true,
                ..AgentEvent::default()
            },
            acknowledgements: Vec::new(),
        };
    }
    DecodedAgentFrame {
        event: AgentEvent::default(),
        acknowledgements: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::super::protobuf::AgentToolCall;
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!("fixtures.json")).expect("Cursor fixture JSON")
    }

    fn unwrap_frame(frame: &[u8]) -> &[u8] {
        assert_eq!(frame[0], 0);
        let len = u32::from_be_bytes(frame[1..5].try_into().expect("frame header")) as usize;
        assert_eq!(frame.len(), len + 5);
        &frame[5..]
    }

    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorAgentRunFrameParity
    #[test]
    fn cursor_agent_run_frame_matches_go_fixture() {
        let encoded = STANDARD
            .decode(fixture()["agentFrame"].as_str().expect("agent frame"))
            .expect("base64 fixture");
        let messages = vec![
            ChatMessage {
                role: "system".into(),
                content: serde_json::json!("You are an agent."),
                ..Default::default()
            },
            ChatMessage {
                role: "user".into(),
                content: serde_json::json!("Read main.go"),
                ..Default::default()
            },
            ChatMessage {
                role: "assistant".into(),
                tool_calls: vec![AgentToolCall {
                    id: "call-1".into(),
                    name: "Read".into(),
                    arguments: r#"{"path":"main.go"}"#.into(),
                }],
                ..Default::default()
            },
            ChatMessage {
                role: "tool".into(),
                tool_call_id: "call-1".into(),
                content: serde_json::json!("package main"),
                ..Default::default()
            },
            ChatMessage {
                role: "user".into(),
                content: serde_json::json!("Now run tests"),
                ..Default::default()
            },
        ];
        let tools = vec![Tool {
            name: "get_weather".into(),
            description: "Get weather".into(),
            parameters: serde_json::json!({"type":"object","properties":{"city":{"type":"string"}}}),
        }];
        let mut uuid = || "11111111-1111-4111-8111-111111111111".to_owned();
        let frame = build_run_frame(&messages, "grok-4.6", &tools, "high", &mut uuid);
        assert_eq!(frame, encoded);
    }

    #[test]
    fn cursor_agent_ignores_unknown_server_message_variant() {
        let decoded = decode_frame(&pb_len_field(99, b"unknown"));
        assert_eq!(decoded.event, AgentEvent::default());
        assert!(decoded.acknowledgements.is_empty());
    }

    #[test]
    fn cursor_agent_acknowledges_kv_and_exec_requests() {
        let mut kv_get_payload = pb_varint_field(KV_ID, 7);
        kv_get_payload.extend(pb_len_field(KV_GET, &[]));
        let kv_get = pb_len_field(SERVER_KV, &kv_get_payload);
        let decoded = decode_frame(&kv_get);
        assert_eq!(decoded.acknowledgements.len(), 1);
        let ack = pb_decode(unwrap_frame(&decoded.acknowledgements[0]));
        let kv = pb_decode(pb_first_raw(&ack, SERVER_KV).expect("KV acknowledgement"));
        assert_eq!(pb_first_varint(&kv, KV_ID), 7);
        assert!(pb_first_raw(&kv, KV_GET).is_some());

        let mut request = pb_varint_field(EXEC_ID, 9);
        request.extend(pb_str_field(EXEC_UNIQUE_ID, "exec-id"));
        request.extend(pb_len_field(EXEC_CONTEXT, &[]));
        let decoded = decode_frame(&pb_len_field(SERVER_EXEC, &request));
        assert_eq!(decoded.acknowledgements.len(), 1);
        let ack = pb_decode(unwrap_frame(&decoded.acknowledgements[0]));
        let exec = pb_decode(pb_first_raw(&ack, SERVER_EXEC).expect("exec acknowledgement"));
        assert_eq!(pb_first_varint(&exec, EXEC_ID), 9);
        assert_eq!(pb_first_str(&exec, EXEC_UNIQUE_ID), "exec-id");
        assert!(pb_first_raw(&exec, EXEC_CONTEXT).is_some());
    }

    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorTailOnlyMessages
    #[test]
    fn cursor_tail_only_keeps_system_note_and_the_final_turn() {
        let mut messages = (0..90)
            .map(|index| ChatMessage {
                role: if index % 2 == 1 { "assistant" } else { "user" }.into(),
                content: serde_json::json!("msg"),
                ..Default::default()
            })
            .collect::<Vec<_>>();
        messages.push(ChatMessage {
            role: "system".into(),
            content: serde_json::json!("keep me"),
            ..Default::default()
        });
        let out = tail_only_messages(&messages);
        assert!(out.len() < messages.len(), "tail = {} messages, want fewer than {}", out.len(), messages.len());
        let text = |message: &ChatMessage| message.content.as_str().unwrap_or_default().to_owned();
        let found_system = out.iter().any(|m| m.role == "system" && text(m) == "keep me");
        let found_note = out.iter().any(|m| m.role == "system" && text(m).contains("[busbar]"));
        assert!(found_system && found_note, "kept system = {found_system}, note = {found_note}");
        assert!(out.len() >= 3, "tail too short: {}", out.len());
        // The tail keeps the final turn: the anchor is the last user/tool turn, pulled back one assistant turn.
        let last_chat_role = &messages.iter().rfind(|m| m.role != "system").unwrap().role;
        assert_eq!(&out.last().unwrap().role, last_chat_role);
        // note + kept system + the anchor's assistant turn + anchor + final turn.
        assert!(out.len() <= 5, "tail = {} messages, want at most note+system+3 turns", out.len());
    }

    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorAgentValueRoundTrip
    #[test]
    fn cursor_agent_value_round_trips_nested_json_and_fixed64_numbers() {
        let input = serde_json::json!({"path":"main.go","limit":3.0,"deep":true,"nested":{"list":["a","b"],"null":null}});
        let encoded = super::super::protobuf::agent_json_value(&input);
        assert_eq!(decode_agent_value(&encoded), input);
    }

    #[test]
    fn cursor_agent_decodes_text_thinking_and_mcp_tool_call() {
        let text = pb_str_field(1, "hello");
        let mut interaction = pb_len_field(INTERACTION_TEXT, &text);
        interaction.extend(pb_len_field(
            INTERACTION_THINKING,
            &pb_str_field(1, "reason"),
        ));
        let decoded = decode_frame(&pb_len_field(SERVER_INTERACTION, &interaction));
        assert_eq!(decoded.event.text, "hello");
        assert_eq!(decoded.event.thinking, "reason");

        let mut argument = pb_str_field(1, "city");
        argument.extend(pb_len_field(
            2,
            &super::super::protobuf::agent_json_value(&serde_json::json!("SF")),
        ));
        let mut call = pb_str_field(1, "get_weather");
        call.extend(pb_len_field(2, &argument));
        call.extend(pb_str_field(3, "call-1"));
        call.extend(pb_str_field(5, "get_weather"));
        let decoded = decode_frame(&pb_len_field(
            SERVER_EXEC,
            &pb_len_field(EXEC_MCP_CALL, &call),
        ));
        assert_eq!(
            decoded.event.tool,
            Some(ToolCall {
                id: "call-1".into(),
                name: "get_weather".into(),
                arguments: r#"{"city":"SF"}"#.into()
            })
        );
        assert!(decoded.event.finished);
    }
}
