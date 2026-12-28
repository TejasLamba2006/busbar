use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::Serialize;
use serde_json::json;
use sha2::Sha256;

use busbar_policy::audit::Entry;

use crate::ApiState;

type HmacSha256 = Hmac<Sha256>;

#[derive(Serialize)]
struct AuditBreak {
    chain_id: String,
    seq: i64,
    entry_id: String,
    reason: String,
}

pub(super) async fn audit_verify(State(state): State<ApiState>) -> Response {
    let key = match state.repo.audit_chain_key() {
        Ok(Some(key)) => key,
        Ok(None) => return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error":{"message":"audit trail is not enabled on this gateway","type":"server_error","code":"service_unavailable"}}))).into_response(),
        Err(_) => return failure(),
    };
    let chain_ids = match state.repo.audit().chain_ids() {
        Ok(ids) => ids,
        Err(_) => return failure(),
    };
    let mut breaks = Vec::new();
    let mut entries = 0_i64;
    for chain_id in &chain_ids {
        let mut previous: Option<busbar_policy::audit::Entry> = None;
        let mut after = -1_i64;
        loop {
            let rows = match state.repo.audit().chain(chain_id, after, 1000) {
                Ok(rows) => rows,
                Err(_) => return failure(),
            };
            for entry in &rows {
                entries += 1;
                let expected = audit_hash(&key, entry);
                let reason = if expected != entry.hash {
                    Some("hash mismatch: row was modified".to_owned())
                } else if let Some(old) = previous
                    .as_ref()
                    .filter(|old| entry.chain_seq != old.chain_seq + 1)
                {
                    Some(format!(
                        "sequence gap: {} row(s) missing before this one",
                        entry.chain_seq - old.chain_seq - 1
                    ))
                } else if previous
                    .as_ref()
                    .is_some_and(|old| entry.prev_hash != old.hash)
                {
                    Some("previous-hash mismatch: chain was re-linked".into())
                } else {
                    None
                };
                if let Some(reason) = reason {
                    breaks.push(AuditBreak {
                        chain_id: entry.chain_id.clone(),
                        seq: entry.chain_seq,
                        entry_id: entry.id.clone(),
                        reason,
                    });
                    if breaks.len() >= 100 {
                        return Json(json!({"ok":false,"chains":chain_ids.len(),"entries":entries,"breaks":breaks,"verified_at":Utc::now(),"truncated":true})).into_response();
                    }
                }
                previous = Some(entry.clone());
                after = entry.chain_seq;
            }
            if rows.len() < 1000 {
                break;
            }
        }
    }
    let ok = breaks.is_empty();
    Json(json!({"ok":ok,"chains":chain_ids.len(),"entries":entries,"breaks":breaks,"verified_at":Utc::now(),"truncated":false})).into_response()
}

fn failure() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"error":{"message":"audit verification failed","type":"server_error","code":"internal_server_error"}}))).into_response()
}

fn audit_hash(key: &[u8], entry: &Entry) -> String {
    let fields = [
        entry.id.clone(),
        entry.tenant_id.clone(),
        entry.event.actor.clone(),
        entry.event.actor_type.clone(),
        entry.event.action.clone(),
        entry.event.target.clone(),
        entry.event.resource_type.clone(),
        entry.event.outcome.clone(),
        entry.severity.clone(),
        entry.event.client_ip.clone(),
        entry.event.user_agent.clone(),
        entry.event.http_method.clone(),
        entry.event.http_route.clone(),
        entry.event.status_code.to_string(),
        entry.event.request_id.clone(),
        entry.event.trace_id.clone(),
        entry.event.span_id.clone(),
        serde_json::to_string(&entry.event.detail).unwrap_or_else(|_| "null".into()),
        entry.chain_id.clone(),
        entry.chain_seq.to_string(),
        entry.prev_hash.clone(),
        chrono::DateTime::parse_from_rfc3339(&entry.created_at)
            .map(|time| time.timestamp_micros().to_string())
            .unwrap_or_default(),
    ];
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts arbitrary key lengths");
    for field in fields {
        mac.update(field.as_bytes());
        mac.update(&[0x1f]);
    }
    hex::encode(mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_hash_uses_go_detail_json_and_microsecond_timestamp() {
        let entry = Entry {
            id: "a".into(),
            tenant_id: "default".into(),
            event: busbar_policy::audit::Event {
                action: "test".into(),
                detail: json!({"z":1,"a":true}),
                ..Default::default()
            },
            severity: "INFO".into(),
            created_at: "2026-01-02T03:04:05.123456Z".into(),
            chain_id: "writer".into(),
            chain_seq: 2,
            prev_hash: "prev".into(),
            hash: String::new(),
        };
        let got = audit_hash(b"key", &entry);
        let mut mac = HmacSha256::new_from_slice(b"key").expect("HMAC key");
        for field in [
            "a",
            "default",
            "",
            "",
            "test",
            "",
            "",
            "",
            "INFO",
            "",
            "",
            "",
            "",
            "0",
            "",
            "",
            "",
            "{\"a\":true,\"z\":1}",
            "writer",
            "2",
            "prev",
            "1767323045123456",
        ] {
            mac.update(field.as_bytes());
            mac.update(&[0x1f]);
        }
        assert_eq!(got, hex::encode(mac.finalize().into_bytes()));
    }
}
