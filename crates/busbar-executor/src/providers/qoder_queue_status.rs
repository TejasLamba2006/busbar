use std::time::{Duration, Instant};

use bytes::Bytes;
use futures::{Stream, StreamExt};
use serde_json::{Value, json};
use url::Url;

use super::{
    qoder_cosy::{QoderCosyCreds, build_cosy_headers},
    qoder_credentials::Doer,
    qoder_queue::{self, QueueInfo, QueueStatus},
};

/// Go `qoderEnvelope`: one `data:` frame from Qoder.
#[derive(Clone, Debug, Default)]
pub(crate) struct Envelope {
    /// The raw `body` field; absent when the frame carried none.
    pub body: Option<Value>,
    pub status_code_value: i64,
}

/// Go `qoderEnvelopeFirstFrame`: `None` when the payload is not an object of the envelope shape.
pub(crate) fn parse_envelope(payload: &[u8]) -> Option<Envelope> {
    let Value::Object(object) = serde_json::from_slice(payload).ok()? else {
        return None;
    };
    let status_code_value = match object.get("statusCodeValue") {
        None => 0,
        Some(value) => value.as_i64().or_else(|| {
            value
                .as_f64()
                .filter(|number| number.fract() == 0.0)
                .map(|number| number as i64)
        })?,
    };
    if object
        .get("statusCode")
        .is_some_and(|value| !value.is_string() && !value.is_null())
    {
        return None;
    }
    Some(Envelope {
        body: object.get("body").cloned(),
        status_code_value,
    })
}

/// Go `qoderEnvelopeBody`: the inner payload as text. Qoder sends it as an escaped JSON string;
/// anything else passes through as raw JSON.
pub(crate) fn envelope_body(body: Option<&Value>) -> String {
    match body {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// Go `qoderQueueInfoFromEnvelope`.
pub(crate) fn queue_info_from_envelope(body: Option<&Value>) -> Option<QueueInfo> {
    let inner = envelope_body(body);
    if inner.is_empty() {
        return None;
    }
    qoder_queue::parse_queue_info_str(&inner)
}

/// Go `qoderPeekResult`: the first frame of an inference response, read without losing the
/// ability to hand the same response back when it is a normal completion.
#[derive(Default)]
pub(crate) struct Peek {
    pub envelope: Option<Envelope>,
    /// Every byte read so far; replay it ahead of whatever is left of the stream.
    pub consumed: Vec<u8>,
}

/// Go `qoderPeekFirstFrame`: reads until the first complete SSE `data:` frame and parses it as
/// an envelope. `Err` carries a read failure; the bytes read so far stay in `consumed`.
pub(crate) async fn peek_first_frame<S, E>(stream: &mut S, out: &mut Peek) -> Result<(), String>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    let mut scanned = 0;
    loop {
        while let Some(newline) = out.consumed[scanned..]
            .iter()
            .position(|byte| *byte == b'\n')
        {
            let line = &out.consumed[scanned..scanned + newline + 1];
            scanned += newline + 1;
            let trimmed = String::from_utf8_lossy(line).trim().to_owned();
            if let Some(payload) = trimmed.strip_prefix("data:") {
                let payload = payload.trim();
                if !payload.is_empty() && payload != "[DONE]" {
                    out.envelope = parse_envelope(payload.as_bytes());
                    return Ok(());
                }
            }
        }
        match stream.next().await {
            None => {
                // A final line without its newline still counts, as it does for Go's ReadBytes.
                let trailing = String::from_utf8_lossy(&out.consumed[scanned..])
                    .trim()
                    .to_owned();
                if let Some(payload) = trailing.strip_prefix("data:") {
                    let payload = payload.trim();
                    if !payload.is_empty() && payload != "[DONE]" {
                        out.envelope = parse_envelope(payload.as_bytes());
                    }
                }
                return Ok(());
            }
            Some(Err(error)) => return Err(format!("qoder stream peek: {error}")),
            Some(Ok(chunk)) => out.consumed.extend_from_slice(&chunk),
        }
    }
}

/// Go `qoderQueueStatusQuery`: the correlation ids the status poll needs.
pub(crate) struct StatusQuery<'a> {
    pub model_key: &'a str,
    pub queue_type: &'a str,
    pub request_set_id: &'a str,
    pub request_id: &'a str,
    pub session_id: &'a str,
}

fn origin_of(chat_target_url: &str) -> Option<String> {
    let base = Url::parse(chat_target_url).ok()?;
    let host = base.host_str()?;
    let port = base
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    Some(format!("{}://{host}{port}", base.scheme()))
}

/// Go `qoderFetchQueueStatus`: polls the model-queue status endpoint. `None` when the endpoint
/// is missing, erroring, or answering an unknown shape ("fall back to timed replays").
pub(crate) async fn fetch_queue_status(
    doer: &dyn Doer,
    chat_target_url: &str,
    creds: &QoderCosyCreds,
    query: &StatusQuery<'_>,
) -> Option<QueueStatus> {
    let status_url = qoder_queue::queue_status_url(
        &origin_of(chat_target_url)?,
        query.request_set_id,
        query.model_key,
        query.queue_type,
    );
    let mut headers = build_cosy_headers(&[], &status_url, creds, None).ok()?;
    headers.insert("Accept".into(), "application/json".into());
    headers.insert("Accept-Encoding".into(), "identity".into());
    headers.insert("X-Request-ID".into(), query.request_id.to_owned());
    headers.insert("X-Session-ID".into(), query.session_id.to_owned());
    let (status, body) = doer.send("GET", &status_url, &headers, None).await.ok()?;
    if !(200..300).contains(&status) {
        return None;
    }
    qoder_queue::parse_queue_status(&String::from_utf8_lossy(&body))
}

/// Go `qoderQueueFinish`: releases a held queue lease, best-effort. Upstream's `queueFinish`:
/// POST `/algo/api/v2/service/ask/finish?Encode=1`, signed, body `{payload, encodeVersion:"1"}`.
pub(crate) async fn queue_finish(
    doer: &dyn Doer,
    chat_target_url: &str,
    creds: &QoderCosyCreds,
    request_set_id: &str,
    model_key: &str,
    began: Instant,
) {
    if creds.user_id.is_empty() {
        return;
    }
    let Some(origin) = origin_of(chat_target_url) else {
        return;
    };
    let finish_url = format!("{origin}/algo/api/v2/service/ask/finish?Encode=1");
    let inner = json!({
        "model_key": model_key,
        "request_set_id": request_set_id,
        "user_id": creds.user_id,
        "time_consumed": began.elapsed().as_millis() as u64,
    })
    .to_string();
    let outer = json!({"payload": inner, "encodeVersion": "1"}).to_string();
    let encoded = super::qoder_encoding::encode_body(outer.as_bytes());
    let Ok(mut headers) = build_cosy_headers(&encoded, &finish_url, creds, None) else {
        return;
    };
    headers.insert("Accept".into(), "application/json".into());
    headers.insert("Accept-Encoding".into(), "identity".into());
    headers.insert("Content-Type".into(), "application/json".into());
    let _ = tokio::time::timeout(
        Duration::from_secs(3),
        doer.send("POST", &finish_url, &headers, Some(&encoded)),
    )
    .await;
}
