use std::io::Read;

use flate2::read::{DeflateDecoder, GzDecoder, ZlibDecoder};
use serde_json::Value;

const LEN: u64 = 2;
const VARINT: u64 = 0;
const FIXED64: u64 = 1;

pub(super) fn pb_varint_field(field: u64, value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    tag(field, VARINT, &mut out);
    varint(value, &mut out);
    out
}

pub(super) fn pb_len_field(field: u64, value: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    bytes_field(field, value, &mut out);
    out
}

pub(super) fn pb_str_field(field: u64, value: &str) -> Vec<u8> {
    pb_len_field(field, value.as_bytes())
}

pub(super) fn wrap_frame(payload: &[u8]) -> Vec<u8> {
    frame(payload)
}

#[derive(Debug)]
pub(super) struct PbField<'a> {
    pub number: u64,
    pub wire: u8,
    pub value: &'a [u8],
}

pub(super) fn pb_decode(data: &[u8]) -> Vec<PbField<'_>> {
    let mut output = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let Some(key) = read_varint(data, &mut pos) else {
            break;
        };
        let number = key >> 3;
        let wire = (key & 7) as u8;
        let start = pos;
        match wire {
            0 => {
                if read_varint(data, &mut pos).is_none() {
                    break;
                }
            }
            1 => {
                if data.len().saturating_sub(pos) < 8 {
                    break;
                }
                pos += 8;
            }
            2 => {
                let Some(len) =
                    read_varint(data, &mut pos).and_then(|len| usize::try_from(len).ok())
                else {
                    break;
                };
                if data.len().saturating_sub(pos) < len {
                    break;
                }
                output.push(PbField {
                    number,
                    wire,
                    value: &data[pos..pos + len],
                });
                pos += len;
                continue;
            }
            _ => break,
        }
        output.push(PbField {
            number,
            wire,
            value: &data[start..pos],
        });
    }
    output
}

pub(super) fn pb_first_raw<'a>(fields: &[PbField<'a>], number: u64) -> Option<&'a [u8]> {
    fields
        .iter()
        .find(|field| field.number == number && field.wire == 2)
        .map(|field| field.value)
}

pub(super) fn pb_first_str(fields: &[PbField<'_>], number: u64) -> String {
    pb_first_raw(fields, number)
        .map(String::from_utf8_lossy)
        .map(|value| value.into_owned())
        .unwrap_or_default()
}

pub(super) fn pb_first_varint(fields: &[PbField<'_>], number: u64) -> u64 {
    fields
        .iter()
        .find(|field| field.number == number && field.wire == 0)
        .and_then(|field| {
            let mut pos = 0;
            read_varint(field.value, &mut pos)
        })
        .unwrap_or_default()
}

pub(super) fn decode_agent_value(data: &[u8]) -> Value {
    let fields = pb_decode(data);
    if fields
        .iter()
        .any(|field| field.number == 1 && field.wire == 0)
    {
        return Value::Null;
    }
    if let Some(value) = fields
        .iter()
        .find(|field| field.number == 4 && field.wire == 0)
    {
        let mut pos = 0;
        return Value::Bool(read_varint(value.value, &mut pos).unwrap_or_default() != 0);
    }
    if let Some(number) = fields
        .iter()
        .find(|field| field.number == 2 && u64::from(field.wire) == FIXED64)
        && let Ok(bytes) = <[u8; 8]>::try_from(number.value)
    {
        return serde_json::Number::from_f64(f64::from_bits(u64::from_le_bytes(bytes)))
            .map(Value::Number)
            .unwrap_or(Value::Null);
    }
    if let Some(value) = pb_first_raw(&fields, 3) {
        return Value::String(String::from_utf8_lossy(value).into_owned());
    }
    if let Some(value) = pb_first_raw(&fields, 5) {
        let mut object = serde_json::Map::new();
        for field in pb_decode(value).iter().filter(|field| field.number == 1) {
            let pair = pb_decode(field.value);
            if let Some(key) = pb_first_raw(&pair, 1) {
                let decoded = pb_first_raw(&pair, 2)
                    .map(decode_agent_value)
                    .unwrap_or(Value::Null);
                object.insert(String::from_utf8_lossy(key).into_owned(), decoded);
            }
        }
        return Value::Object(object);
    }
    if let Some(value) = pb_first_raw(&fields, 6) {
        return Value::Array(
            pb_decode(value)
                .iter()
                .filter(|field| field.number == 1)
                .map(|field| decode_agent_value(field.value))
                .collect(),
        );
    }
    Value::Null
}

#[derive(Clone, Debug, Default)]
pub(super) struct ChatMessage {
    pub role: String,
    pub content: Value,
    pub tool_calls: Vec<AgentToolCall>,
    pub tool_call_id: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct AgentToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Tool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Clone, Debug, Default)]
struct ToolResult {
    call_id: String,
    name: String,
    raw_args: String,
    content: String,
    index: u64,
}

pub(super) fn agent_json_value(value: &Value) -> Vec<u8> {
    match value {
        Value::Null => pb_varint_field(1, 0),
        Value::Bool(value) => pb_varint_field(4, u64::from(*value)),
        Value::Number(value) => {
            let number = value.as_f64().unwrap_or_default();
            let mut out = Vec::new();
            tag(2, FIXED64, &mut out);
            out.extend_from_slice(&number.to_bits().to_le_bytes());
            out
        }
        Value::String(value) => pb_str_field(3, value),
        Value::Array(items) => {
            let mut inner = Vec::new();
            for item in items {
                bytes_field(1, &agent_json_value(item), &mut inner);
            }
            pb_len_field(6, &inner)
        }
        Value::Object(items) => {
            let mut keys = items.keys().collect::<Vec<_>>();
            keys.sort_by_key(|key| match key.as_str() {
                "type" => 0,
                "properties" => 1,
                "required" => 2,
                "description" => 3,
                "enum" => 4,
                "items" => 5,
                "additionalProperties" => 6,
                _ => 7,
            });
            let mut inner = Vec::new();
            for key in keys {
                let mut pair = pb_str_field(1, key);
                pair.extend(pb_len_field(2, &agent_json_value(&items[key])));
                bytes_field(1, &pair, &mut inner);
            }
            pb_len_field(5, &inner)
        }
    }
}

fn agent_history_text(message: &ChatMessage) -> String {
    let mut parts = Vec::new();
    let content = content_text(&message.content);
    if !content.is_empty() {
        parts.push(content);
    }
    if message.role == "assistant" {
        for call in &message.tool_calls {
            parts.push(format!(
                "[tool_call id={} name={} args={}]",
                call.id,
                call.name,
                if call.arguments.is_empty() {
                    "{}"
                } else {
                    &call.arguments
                }
            ));
        }
    }
    if message.role == "tool" {
        parts.push(format!("[tool_result id={}]", message.tool_call_id));
    }
    parts.join("\n")
}

fn agent_history_message(message: &ChatMessage) -> Vec<u8> {
    let text = pb_str_field(1, &agent_history_text(message));
    let content = pb_len_field(1, &text);
    let nested = pb_len_field(1, &content);
    pb_len_field(if message.role == "assistant" { 2 } else { 1 }, &nested)
}

pub(super) fn encode_agent_run_frame(
    messages: &[ChatMessage],
    model: &str,
    tools: &[Tool],
    reasoning_effort: &str,
    uuid: &mut impl FnMut() -> String,
) -> Vec<u8> {
    let system: Vec<_> = messages
        .iter()
        .filter(|message| message.role == "system")
        .filter_map(|message| {
            let value = content_text(&message.content);
            (!value.is_empty()).then_some(value)
        })
        .collect();
    let chat: Vec<_> = messages
        .iter()
        .filter(|message| message.role != "system")
        .collect();
    let current_index = chat.iter().rposition(|message| message.role == "user");
    let current = current_index
        .and_then(|index| chat.get(index).copied())
        .or_else(|| chat.last().copied());
    let history = current_index
        .map(|index| &chat[..index])
        .unwrap_or_default();
    let raw_user = current
        .map(|message| content_text(&message.content))
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "Continue.".into());
    let user_text = if system.is_empty() {
        raw_user
    } else {
        format!("{}\n\n{}", system.join("\n\n"), raw_user)
    };
    let mut user = pb_str_field(1, &user_text);
    user.extend(pb_str_field(2, &uuid()));
    user.extend(pb_len_field(3, &[]));
    user.extend(pb_varint_field(4, 1));
    let mut action = pb_len_field(1, &user);
    if !history.is_empty() {
        let mut history_blob = Vec::new();
        for message in history {
            history_blob.extend(pb_len_field(1, &agent_history_message(message)));
        }
        action.extend(pb_len_field(7, &history_blob));
    }
    let conversation_action = pb_len_field(1, &action);
    let mut requested = pb_str_field(1, model);
    requested.extend(pb_varint_field(7, 1));
    let normalized_effort = reasoning_effort.trim().to_ascii_lowercase();
    let effort = match normalized_effort.as_str() {
        "ultra" => "max",
        "minimal" => "low",
        other => other,
    };
    if !effort.is_empty() && effort != "none" {
        let key = if model.to_ascii_lowercase().contains("gpt-") {
            "reasoning"
        } else {
            "effort"
        };
        let mut param = pb_str_field(1, key);
        param.extend(pb_str_field(2, effort));
        requested.extend(pb_len_field(3, &param));
    }
    let mut model_details = pb_str_field(1, model);
    model_details.extend(pb_str_field(3, model));
    model_details.extend(pb_str_field(4, model));
    let mut run = pb_len_field(1, &[]);
    run.extend(pb_len_field(2, &conversation_action));
    run.extend(pb_len_field(3, &model_details));
    for tool in tools {
        let mut definition = pb_str_field(1, &tool.name);
        if !tool.description.is_empty() {
            definition.extend(pb_str_field(2, &tool.description));
        }
        if !tool.parameters.is_null() {
            definition.extend(pb_len_field(3, &agent_json_value(&tool.parameters)));
        }
        definition.extend(pb_str_field(4, "9router"));
        definition.extend(pb_str_field(5, &tool.name));
        run.extend(pb_len_field(4, &pb_len_field(1, &definition)));
    }
    run.extend(pb_len_field(9, &requested));
    wrap_frame(&pb_len_field(1, &run))
}

fn varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn tag(field: u64, wire: u64, out: &mut Vec<u8>) {
    varint(field << 3 | wire, out);
}

fn bytes_field(field: u64, value: &[u8], out: &mut Vec<u8>) {
    tag(field, LEN, out);
    varint(value.len() as u64, out);
    out.extend_from_slice(value);
}

fn string_field(field: u64, value: &str, out: &mut Vec<u8>) {
    bytes_field(field, value.as_bytes(), out);
}

fn int_field(field: u64, value: u64, out: &mut Vec<u8>) {
    tag(field, VARINT, out);
    varint(value, out);
}

fn frame(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 5);
    out.push(0);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn object_string<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub(super) fn content_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| {
                if part
                    .get("type")
                    .and_then(Value::as_str)
                    .is_some_and(|kind| !kind.is_empty() && kind != "text")
                {
                    None
                } else {
                    part.get("text")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .or_else(|| {
                            part.as_str()
                                .filter(|text| !text.is_empty())
                                .map(str::to_owned)
                        })
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn encode_model(model: &str) -> Vec<u8> {
    let mut out = Vec::new();
    string_field(1, model, &mut out);
    bytes_field(4, &[], &mut out);
    out
}

fn encode_setting() -> Vec<u8> {
    let mut nested = Vec::new();
    bytes_field(1, &[], &mut nested);
    bytes_field(2, &[], &mut nested);
    let mut out = Vec::new();
    string_field(1, "cursor\\aisettings", &mut out);
    bytes_field(3, &[], &mut out);
    bytes_field(6, &nested, &mut out);
    int_field(8, 1, &mut out);
    int_field(9, 1, &mut out);
    out
}

fn encode_metadata(now_ms: i64) -> Vec<u8> {
    let secs = now_ms.div_euclid(1000);
    let millis = now_ms.rem_euclid(1000);
    let time = format!("{}.{millis:03}Z", time_string(secs));
    let mut out = Vec::new();
    string_field(1, std::env::consts::OS, &mut out);
    string_field(
        2,
        match std::env::consts::ARCH {
            "x86_64" => "x64",
            "aarch64" => "aarch64",
            arch => arch,
        },
        &mut out,
    );
    string_field(3, "v20.0.0", &mut out);
    string_field(4, "/", &mut out);
    string_field(5, &time, &mut out);
    out
}

fn time_string(secs: i64) -> String {
    let (year, month, day, hour, minute, second) = unix_components(secs);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}")
}

fn unix_components(timestamp: i64) -> (i64, i64, i64, i64, i64, i64) {
    let days = timestamp.div_euclid(86_400);
    let day_seconds = timestamp.rem_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (
        year,
        month,
        day,
        day_seconds / 3600,
        day_seconds % 3600 / 60,
        day_seconds % 60,
    )
}

fn tool_result_message(result: &ToolResult) -> Vec<u8> {
    let raw_name = if result.name.is_empty() {
        "tool"
    } else {
        &result.name
    };
    let formatted = format_tool_name(raw_name);
    let (server, selected) = parse_tool_name(&formatted);
    let raw_args = if result.raw_args.is_empty() {
        "{}"
    } else {
        &result.raw_args
    };
    let call_id = result
        .call_id
        .split_once("\nmc_")
        .map_or(result.call_id.as_str(), |(call, _)| call);
    let model_id = result
        .call_id
        .split_once("\nmc_")
        .map_or("", |(_, model)| model);
    let index = result.index.max(1);
    let mut mcp_result = pb_str_field(1, selected);
    mcp_result.extend(pb_str_field(2, &result.content));
    let mut client_result = pb_varint_field(1, 19);
    client_result.extend(pb_len_field(28, &mcp_result));
    client_result.extend(pb_str_field(35, call_id));
    if !model_id.is_empty() {
        client_result.extend(pb_str_field(48, model_id));
    }
    client_result.extend(pb_varint_field(49, index));
    let mut params = pb_str_field(1, selected);
    params.extend(pb_str_field(3, raw_args));
    params.extend(pb_str_field(4, server));
    let mcp_params = pb_len_field(1, &params);
    let mut client_call = pb_varint_field(1, 19);
    client_call.extend(pb_len_field(27, &mcp_params));
    client_call.extend(pb_str_field(3, call_id));
    client_call.extend(pb_str_field(9, &formatted));
    client_call.extend(pb_str_field(10, raw_args));
    client_call.extend(pb_varint_field(48, index));
    if !model_id.is_empty() {
        client_call.extend(pb_str_field(49, model_id));
    }
    let mut out = pb_str_field(1, call_id);
    out.extend(pb_str_field(2, &formatted));
    out.extend(pb_varint_field(3, index));
    if !model_id.is_empty() {
        out.extend(pb_str_field(12, model_id));
    }
    out.extend(pb_str_field(5, raw_args));
    out.extend(pb_len_field(8, &client_result));
    out.extend(pb_len_field(11, &client_call));
    out
}

fn format_tool_name(name: &str) -> String {
    let name = if name.is_empty() { "tool" } else { name };
    if let Some(rest) = name.strip_prefix("mcp__") {
        if let Some((server, tool)) = rest.split_once("__") {
            return format!(
                "mcp_{}_{}",
                if server.is_empty() { "custom" } else { server },
                if tool.is_empty() { "tool" } else { tool }
            );
        }
        return format!("mcp_custom_{rest}");
    }
    if name.starts_with("mcp_") {
        return name.to_owned();
    }
    format!("mcp_custom_{name}")
}

fn parse_tool_name(name: &str) -> (&str, &str) {
    let Some(rest) = name.strip_prefix("mcp_") else {
        return ("custom", name);
    };
    let Some((server, tool)) = rest.split_once('_') else {
        return ("custom", rest);
    };
    (
        if server.is_empty() { "custom" } else { server },
        if tool.is_empty() { "tool" } else { tool },
    )
}

fn message_tool_results(message: &Value) -> Vec<ToolResult> {
    message
        .get("tool_results")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|result| ToolResult {
            call_id: object_string(result, "tool_call_id").to_owned(),
            name: result
                .get("tool_name")
                .or_else(|| result.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            raw_args: object_string(result, "raw_args").to_owned(),
            content: result
                .get("result_content")
                .or_else(|| result.get("result"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            index: result
                .get("tool_index")
                .or_else(|| result.get("index"))
                .and_then(Value::as_u64)
                .unwrap_or_default(),
        })
        .collect()
}

fn encode_message(message: &Value, id: &str, last: bool, has_tools: bool) -> Vec<u8> {
    let mut out = Vec::new();
    string_field(1, &content_text(&message["content"]), &mut out);
    int_field(
        2,
        if object_string(message, "role") == "user" {
            1
        } else {
            2
        },
        &mut out,
    );
    string_field(13, id, &mut out);
    for result in message_tool_results(message) {
        bytes_field(18, &tool_result_message(&result), &mut out);
    }
    int_field(29, u64::from(has_tools), &mut out);
    int_field(47, if has_tools { 2 } else { 1 }, &mut out);
    if last && has_tools {
        bytes_field(51, &[1], &mut out);
    }
    out
}

fn schema_json(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys = map.keys().collect::<Vec<_>>();
            keys.sort_by_key(|key| match key.as_str() {
                "type" => 0,
                "properties" => 1,
                "required" => 2,
                "description" => 3,
                "enum" => 4,
                "items" => 5,
                "additionalProperties" => 6,
                _ => 7,
            });
            let fields = keys
                .into_iter()
                .map(|key| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap_or_default(),
                        schema_json(&map[key])
                    )
                })
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{fields}}}")
        }
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(schema_json).collect::<Vec<_>>().join(",")
        ),
        _ => serde_json::to_string(value).unwrap_or_default(),
    }
}

fn encode_tool(tool: &Value, out: &mut Vec<u8>) {
    let function = &tool["function"];
    let name = object_string(function, "name");
    let mut encoded = Vec::new();
    if !name.is_empty() {
        string_field(1, name, &mut encoded);
    }
    let desc = object_string(function, "description");
    if !desc.is_empty() {
        string_field(2, desc, &mut encoded);
    }
    let params = function.get("parameters").filter(|value| !value.is_null());
    if let Some(params) = params {
        let json = schema_json(params);
        if !json.is_empty() && json != "null" {
            string_field(3, &json, &mut encoded);
        }
    }
    string_field(4, "custom", &mut encoded);
    bytes_field(34, &encoded, out);
}

pub(super) fn normalize_messages(messages: &[Value]) -> Vec<Value> {
    let mut output: Vec<Value> = Vec::with_capacity(messages.len());
    for message in messages {
        if object_string(message, "role") == "tool" {
            let mut result = serde_json::Map::new();
            result.insert(
                "tool_call_id".into(),
                message.get("tool_call_id").cloned().unwrap_or(Value::Null),
            );
            result.insert(
                "tool_name".into(),
                message.get("name").cloned().unwrap_or(Value::Null),
            );
            result.insert(
                "result_content".into(),
                Value::String(content_text(&message["content"])),
            );
            let result = Value::Object(result);
            if let Some(previous) = output.last_mut().filter(|previous| {
                object_string(previous, "role") == "assistant" && previous.get("content").is_none()
            }) {
                if let Some(results) = previous["tool_results"].as_array_mut() {
                    results.push(result.clone())
                }
                if previous
                    .get("tool_results")
                    .and_then(Value::as_array)
                    .is_none()
                {
                    previous["tool_results"] = Value::Array(vec![result]);
                }
            } else {
                output.push(serde_json::json!({"role":"assistant","tool_results":[result]}));
            }
        } else if object_string(message, "role") == "assistant"
            && message
                .get("tool_calls")
                .and_then(Value::as_array)
                .is_some_and(|calls| !calls.is_empty())
            && message
                .get("tool_results")
                .and_then(Value::as_array)
                .is_some_and(|results| !results.is_empty())
        {
            let mut calls = message.clone();
            if let Some(object) = calls.as_object_mut() {
                object.remove("tool_results");
            }
            output.push(calls);
            output.push(serde_json::json!({"role":"assistant","tool_results":message["tool_results"].clone()}));
        } else {
            output.push(message.clone());
        }
    }
    output
}

pub(super) fn encode_chat_body(
    body: &Value,
    uuid: &mut impl FnMut() -> String,
    now_ms: i64,
) -> Vec<u8> {
    let messages = body
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let normalized = normalize_messages(messages);
    let messages = normalized.as_slice();
    let tools = body
        .get("tools")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    let has_tools = !tools.is_empty();
    let is_agentic = has_tools
        || messages
            .iter()
            .any(|message| !message_tool_results(message).is_empty());
    let mut request = Vec::new();
    let mut ids = Vec::with_capacity(messages.len());
    for (index, message) in messages.iter().enumerate() {
        let id = uuid();
        bytes_field(
            1,
            &encode_message(message, &id, index + 1 == messages.len(), has_tools),
            &mut request,
        );
        ids.push((
            id,
            if object_string(message, "role") == "user" {
                1
            } else {
                2
            },
        ));
    }
    int_field(2, 1, &mut request);
    bytes_field(3, &[], &mut request);
    int_field(4, 1, &mut request);
    bytes_field(5, &encode_model(object_string(body, "model")), &mut request);
    bytes_field(8, &[], &mut request);
    int_field(13, 1, &mut request);
    bytes_field(15, &encode_setting(), &mut request);
    int_field(19, 1, &mut request);
    string_field(23, &uuid(), &mut request);
    bytes_field(26, &encode_metadata(now_ms), &mut request);
    int_field(27, u64::from(is_agentic), &mut request);
    if is_agentic {
        bytes_field(29, &[1], &mut request);
    }
    for (id, role) in ids {
        let mut entry = Vec::new();
        string_field(1, &id, &mut entry);
        int_field(3, role, &mut entry);
        bytes_field(30, &entry, &mut request);
    }
    for tool in tools {
        encode_tool(tool, &mut request);
    }
    int_field(35, 0, &mut request);
    int_field(38, 0, &mut request);
    int_field(46, if is_agentic { 2 } else { 1 }, &mut request);
    bytes_field(47, &[], &mut request);
    int_field(48, u64::from(!is_agentic), &mut request);
    let effort = object_string(body, "reasoning_effort");
    int_field(
        49,
        match effort {
            "medium" => 1,
            "high" => 2,
            _ => 0,
        },
        &mut request,
    );
    int_field(51, 0, &mut request);
    int_field(53, 1, &mut request);
    string_field(54, if is_agentic { "Agent" } else { "Ask" }, &mut request);
    let mut envelope = Vec::new();
    bytes_field(1, &request, &mut envelope);
    frame(&envelope)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Frame {
    pub flags: u8,
    pub payload: Vec<u8>,
}

pub(super) fn cursor_estimate_usage(body_len: usize, content_len: usize) -> Value {
    let prompt_tokens = (body_len.saturating_add(3) / 4 + 2000) as u64;
    let completion_tokens = (content_len / 4).max(1) as u64 + 2000;
    serde_json::json!({
        "prompt_tokens": prompt_tokens,
        "completion_tokens": completion_tokens,
        "total_tokens": prompt_tokens.saturating_add(completion_tokens),
        "estimated": true
    })
}

pub(super) fn decode_frames(input: &[u8]) -> (Vec<Frame>, &[u8]) {
    let mut pos = 0;
    let mut frames = Vec::new();
    while input.len().saturating_sub(pos) >= 5 {
        let flags = input[pos];
        let len = u32::from_be_bytes([
            input[pos + 1],
            input[pos + 2],
            input[pos + 3],
            input[pos + 4],
        ]) as usize;
        if input.len() - pos - 5 < len {
            break;
        }
        let raw = &input[pos + 5..pos + 5 + len];
        // Go `cursorDecompressPayload`: GZIP- and TRAILER-flagged payloads try gzip, zlib, then raw deflate.
        let payload = if flags & 3 != 0 {
            decompress(raw).unwrap_or_else(|| raw.to_vec())
        } else {
            raw.to_vec()
        };
        frames.push(Frame { flags, payload });
        pos += 5 + len;
    }
    (frames, &input[pos..])
}

fn decompress(payload: &[u8]) -> Option<Vec<u8>> {
    for decoder in [0, 1, 2] {
        let mut out = Vec::new();
        let result = match decoder {
            0 => GzDecoder::new(payload).read_to_end(&mut out),
            1 => ZlibDecoder::new(payload).read_to_end(&mut out),
            _ => DeflateDecoder::new(payload).read_to_end(&mut out),
        };
        if result.is_ok() {
            return Some(out);
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub last: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Event {
    pub text: String,
    pub thinking: String,
    pub tool: Option<ToolCall>,
}

#[derive(Debug)]
struct Field<'a> {
    number: u64,
    wire: u8,
    value: &'a [u8],
}

fn read_varint(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in [0, 7, 14, 21, 28, 35, 42, 49, 56, 63] {
        let byte = *data.get(*pos)?;
        *pos += 1;
        if shift == 63 && byte & 0x7e != 0 {
            return None;
        }
        value |= u64::from(byte & 0x7f).checked_shl(shift)?;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn fields(data: &[u8]) -> Vec<Field<'_>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < data.len() {
        let Some(key) = read_varint(data, &mut pos) else {
            break;
        };
        let (number, wire) = (key >> 3, (key & 7) as u8);
        let value = match wire {
            0 => {
                let start = pos;
                if read_varint(data, &mut pos).is_none() {
                    break;
                }
                &data[start..pos]
            }
            1 => {
                if data.len() - pos < 8 {
                    break;
                }
                let start = pos;
                pos += 8;
                &data[start..pos]
            }
            2 => {
                let Some(len) = read_varint(data, &mut pos).map(|n| n as usize) else {
                    break;
                };
                if data.len() - pos < len {
                    break;
                }
                let start = pos;
                pos += len;
                &data[start..pos]
            }
            _ => break,
        };
        out.push(Field {
            number,
            wire,
            value,
        });
    }
    out
}

fn first<'a>(items: &'a [Field<'a>], number: u64) -> Option<&'a Field<'a>> {
    items.iter().find(|item| item.number == number)
}
fn text(items: &[Field<'_>], number: u64) -> String {
    first(items, number)
        .filter(|f| f.wire == 2)
        .map(|f| String::from_utf8_lossy(f.value).into_owned())
        .unwrap_or_default()
}
fn number(items: &[Field<'_>], number: u64) -> u64 {
    first(items, number)
        .filter(|f| f.wire == 0)
        .and_then(|f| {
            let mut p = 0;
            read_varint(f.value, &mut p)
        })
        .unwrap_or_default()
}

pub(super) fn extract(payload: &[u8]) -> Event {
    let top = fields(payload);
    if let Some(tool) = first(&top, 1) {
        let data = fields(tool.value);
        let id = text(&data, 3)
            .split('\n')
            .next()
            .unwrap_or_default()
            .to_owned();
        let mut name = text(&data, 9);
        let mut arguments = text(&data, 10);
        if let Some(mcp) = first(&data, 27) {
            let mcp_fields = fields(mcp.value);
            if let Some(nested) = first(&mcp_fields, 1) {
                let definition = fields(nested.value);
                let parsed_name = text(&definition, 1);
                if !parsed_name.is_empty() {
                    name = parsed_name;
                }
                let parsed_args = text(&definition, 3);
                if !parsed_args.is_empty() {
                    arguments = parsed_args;
                }
            }
        }
        if !id.is_empty() && !name.is_empty() {
            if arguments.is_empty() {
                arguments = "{}".into();
            }
            return Event {
                tool: Some(ToolCall {
                    id,
                    name,
                    arguments,
                    last: number(&data, 11) != 0,
                }),
                ..Event::default()
            };
        }
    }
    if let Some(response) = first(&top, 2) {
        let body = fields(response.value);
        let thinking = first(&body, 25)
            .map(|field| {
                let nested = fields(field.value);
                text(&nested, 1)
            })
            .unwrap_or_default();
        return Event {
            text: text(&body, 1),
            thinking,
            tool: None,
        };
    }
    Event::default()
}

pub(super) fn is_error(payload: &[u8]) -> Option<(String, bool)> {
    let value: Value = serde_json::from_slice(payload).ok()?;
    let error = value.get("error")?;
    let code = error
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let message = error
        .pointer("/details/0/debug/details/title")
        .and_then(Value::as_str)
        .or_else(|| {
            error
                .pointer("/details/0/debug/details/detail")
                .and_then(Value::as_str)
        })
        .or_else(|| error.get("message").and_then(Value::as_str))?;
    Some((message.to_owned(), code == "resource_exhausted"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Fixtures {
        #[serde(rename = "nowMs")]
        now_ms: i64,
        #[serde(rename = "chatBody")]
        chat_body: String,
        #[serde(rename = "toolResultBody")]
        tool_result_body: String,
        frames: FixtureFrames,
    }
    #[derive(Deserialize)]
    struct FixtureFrames {
        text: String,
        thinking: String,
        #[serde(rename = "toolCall")]
        tool_call: String,
        #[serde(rename = "textGzip")]
        text_gzip: String,
    }

    fn fixture() -> Fixtures {
        serde_json::from_str(include_str!("fixtures.json")).expect("fixture JSON")
    }
    fn uuids() -> impl FnMut() -> String {
        let values = [
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
            "33333333-3333-4333-8333-333333333333",
            "44444444-4444-4444-8444-444444444444",
            "55555555-5555-4555-8555-555555555555",
            "66666666-6666-4666-8666-666666666666",
            "77777777-7777-4777-8777-777777777777",
            "88888888-8888-4888-8888-888888888888",
        ];
        let mut n = 0;
        move || {
            let value = values[n % values.len()].to_owned();
            n += 1;
            value
        }
    }

    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorChatBodyParity
    #[cfg(unix)] // the fixture names a Linux client
    #[test]
    fn chat_request_matches_go_fixture() {
        let f = fixture();
        let body = serde_json::json!({"model":"gpt-5.2","reasoning_effort":"high","tools":[{"type":"function","function":{"name":"get_weather","description":"Get weather","parameters":{"type":"object","properties":{"city":{"type":"string"}}}}}],"messages":[{"role":"system","content":"You are helpful."},{"role":"user","content":"Hello there"},{"role":"assistant","content":"Hi! How can I help?"},{"role":"user","content":"Tell me more"}]});
        let got = encode_chat_body(&body, &mut uuids(), f.now_ms);
        assert_eq!(got, STANDARD.decode(f.chat_body).expect("fixture bytes"));
    }

    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorExtractFrameAgainstUpstreamFixtures
    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorNormalizeToolMessages
    #[test]
    fn decodes_upstream_response_fixtures() {
        let f = fixture();
        for (encoded, want) in [
            (f.frames.text, "Hello world"),
            (f.frames.text_gzip, "Hello world"),
        ] {
            let raw = STANDARD.decode(encoded).unwrap();
            let (frames, rest) = decode_frames(&raw);
            assert!(rest.is_empty());
            assert_eq!(extract(&frames[0].payload).text, want);
        }
        let raw = STANDARD.decode(f.frames.thinking).unwrap();
        let (frames, _) = decode_frames(&raw);
        assert_eq!(
            extract(&frames[0].payload).thinking,
            "let me thinkvisible answer"
        );
        let raw = STANDARD.decode(f.frames.tool_call).unwrap();
        let (frames, _) = decode_frames(&raw);
        assert_eq!(
            extract(&frames[0].payload).tool,
            Some(ToolCall {
                id: "tool_abc".into(),
                name: "get_weather".into(),
                arguments: r#"{"city":"SF"}"#.into(),
                last: true
            })
        );
    }

    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorToolResultBodyParity
    #[cfg(unix)] // the fixture names a Linux client
    #[test]
    fn cursor_tool_result_body_matches_go_fixture() {
        let fixture = fixture();
        let encoded = STANDARD
            .decode(fixture.tool_result_body.as_str())
            .expect("base64 fixture");
        let body = serde_json::json!({
            "model":"claude-4.5-sonnet",
            "messages":[
                {"role":"user","content":"Weather in SF?"},
                {"role":"assistant","content":""},
                {"role":"assistant","tool_results":[{"tool_call_id":"call-1\nmc_model9","tool_name":"get_weather","raw_args":"{\"city\":\"SF\"}","result_content":"sunny","tool_index":1}]},
                {"role":"user","content":"Thanks"}
            ]
        });
        let mut uuid = uuids();
        let got = encode_chat_body(&body, &mut uuid, fixture.now_ms);
        assert_eq!(got, encoded);
    }

    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorFrameCodecRoundTrip
    #[test]
    fn cursor_frames_support_gzip_and_keep_incomplete_tail() {
        let plain = wrap_frame(b"hello world");
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut encoder, b"hello world").unwrap();
        let compressed = encoder.finish().unwrap();
        let mut gzip_frame = vec![1];
        gzip_frame.extend_from_slice(&(compressed.len() as u32).to_be_bytes());
        gzip_frame.extend_from_slice(&compressed);
        let mut trailer_frame = vec![2];
        trailer_frame.extend_from_slice(&12_u32.to_be_bytes());
        trailer_frame.extend_from_slice(b"{\"error\":{}}");
        let mut stream = plain.clone();
        stream.extend_from_slice(&gzip_frame);
        stream.extend_from_slice(&trailer_frame);
        let (frames, rest) = decode_frames(&stream);
        assert!(rest.is_empty());
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].payload, b"hello world");
        assert_eq!(frames[1].payload, b"hello world");
        assert_eq!(frames[1].flags, 1);
        assert_eq!(frames[2].flags, 2);
        assert_eq!(frames[2].payload, b"{\"error\":{}}");
        let truncated = &plain[..plain.len() - 2];
        let (frames, tail) = decode_frames(truncated);
        assert!(frames.is_empty());
        assert_eq!(tail, truncated);
    }

    // go: internal/proxy/executor/cursor_protobuf_test.go::TestCursorDecompressFallbacks
    #[test]
    fn decompress_fallbacks_cover_gzip_zlib_deflate_and_plain() {
        use flate2::{Compression, write::{DeflateEncoder, GzEncoder, ZlibEncoder}};
        use std::io::Write;

        let payload = b"the quick brown fox";
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(payload).unwrap();
        let mut zlib = ZlibEncoder::new(Vec::new(), Compression::default());
        zlib.write_all(payload).unwrap();
        let mut deflate = DeflateEncoder::new(Vec::new(), Compression::default());
        deflate.write_all(payload).unwrap();
        let wrap = |flags: u8, body: &[u8]| {
            let mut out = vec![flags];
            out.extend_from_slice(&(body.len() as u32).to_be_bytes());
            out.extend_from_slice(body);
            out
        };
        for (flags, body) in [
            (1, gz.finish().unwrap()),
            (1, zlib.finish().unwrap()),
            (2, deflate.finish().unwrap()),
            (0, payload.to_vec()),
            (2, payload.to_vec()),
        ] {
            let stream = wrap(flags, &body);
            let (frames, rest) = decode_frames(&stream);
            assert!(rest.is_empty());
            assert_eq!(frames[0].payload, payload, "flags {flags}");
        }
    }

    #[test]
    fn leaves_partial_frame_pending() {
        let mut raw = frame(b"hello");
        let tail = raw.split_off(raw.len() - 2);
        let (frames, rest) = decode_frames(&raw);
        assert!(frames.is_empty());
        assert_eq!(rest.len(), raw.len());
        raw.extend_from_slice(&tail);
        assert_eq!(decode_frames(&raw).0[0].payload, b"hello");
    }
}
