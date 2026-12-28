//! Guardrails on the chat path: inbound blocking and masking, outbound filtering of buffered and
//! streamed replies, operator hooks, the response-schema check and the audit trail. The policy
//! machinery lives in `busbar_policy::guardrails`; this module resolves it per request and applies it
//! where Go does.

mod audit;
mod hooks;
mod inbound;
mod policies;
mod request;
mod stored;
mod stream;

use std::sync::Arc;

use http::{HeaderMap, HeaderValue};
use busbar_executor::{ExecBody, ExecMetrics, ExecResponse};

pub use inbound::{inbound_layer, scan_inbound};
pub use policies::PolicyCache;
pub use request::{Refusal, RequestGuardrails};
pub(crate) use stored::redact_secrets;
pub(crate) use stored::{
    collapse_oversized_data_url_for_log, redact_detail_row, redact_failure_payload,
};

/// Marks a failure as a policy verdict (a guardrail block or an operator hook's answer). Such an
/// answer is final for the whole turn: it parks no account and is replayed on no other account
/// or combo member. It never reaches the client (`client_header` drops it).
const TERMINAL_HEADER: &str = "x-internal-policy-refusal";

pub fn is_terminal(headers: &HeaderMap) -> bool {
    headers.contains_key(TERMINAL_HEADER)
}

/// Go `guardrailBlockedError`: 451, which no upstream answer is mistaken for.
fn blocked_body() -> String {
    serde_json::json!({"error": {
        "message": format!("{}.", busbar_policy::guardrails::BLOCKED_MESSAGE),
        "type": "guardrail_error",
        "code": 451,
    }})
    .to_string()
}

fn refusal_response(status: u16, body: Vec<u8>) -> ExecResponse {
    let mut headers = HeaderMap::new();
    headers.insert(TERMINAL_HEADER, HeaderValue::from_static("1"));
    headers.insert(
        http::header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    ExecResponse {
        status,
        headers,
        body: ExecBody::Buffered(body.into()),
        metrics: Arc::new(ExecMetrics::default()),
    }
}
