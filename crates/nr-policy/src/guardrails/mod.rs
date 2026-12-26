//! Scans request and response content for sensitive data and prompt-injection
//! attempts before the text reaches, or leaves, an upstream provider. Regex-only
//! and entirely offline: no moderation service, no network call of any kind.

mod context;
mod detectors;
mod engine;
mod hooks;
mod masking;
mod middleware;
mod outbound;
mod pii_redact;
mod resolver;
mod rx;
mod schema;
mod secret_gate;
mod sse;
mod types;

pub use context::{Blocked, Policy, RequestTaps};
pub use detectors::{REDACT_MASK, mask_findings};
pub use engine::Engine;
pub use hooks::{
    DEFAULT_HOOK_TIMEOUT_MS, HookCaller, HookConfig, HookRejection, HookReply, HookStage,
    MAX_HOOK_TIMEOUT_MS,
};
pub use masking::{
    MaskRecord, Masker, MaskingUnavailable, PLACEHOLDER_PREFIX, PLACEHOLDER_SUFFIX, RestoreWriter,
    hold_partial_placeholder, mask_json, unmask_json,
};
pub use middleware::{
    INBOUND_BLOCKED_MESSAGE, Inbound, MASKING_UNAVAILABLE_BODY, MAX_SCAN_BODY, Masking,
    extract_content, inbound, masking,
};
pub use outbound::{
    BLOCKED_MESSAGE, Outbound, ResponseSink, SCAN_WINDOW_CHARS, StreamFormat, scan_response_body,
};
pub use pii_redact::{
    ENV_PII_MODE, ENV_PII_REDACTION, PiiMode, parse_enabled, parse_mode, redact_stored_pii,
    redact_stored_pii_with, stored_pii_mode, stored_pii_redaction_enabled,
};
pub use resolver::{
    PolicyRow, PolicyStore, PolicyStoreError, ResolveError, ResolveMemo, ScopeKey, resolve,
    resolve_for_request,
};
pub use schema::ResponseSchema;
pub use secret_gate::has_secret_shape;
pub use sse::remap as remap_frames;
pub use types::*;

/// Kept for callers that wrote the flat mask by name.
pub const MASK: &str = REDACT_MASK;
