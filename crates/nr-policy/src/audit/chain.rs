use super::Entry;
use chrono::{DateTime, SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

/// Derive the chain's HMAC key from the master key, so the chain key is not the
/// master key itself.
pub fn derive_key(master_key: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(master_key)
        .unwrap_or_else(|_| unreachable!("HMAC takes any key length"));
    mac.update(b"9router/audit-chain/v1");
    mac.finalize().into_bytes().to_vec()
}

/// The detail column exactly as Go's `json.Marshal` of a string map writes it:
/// compact, keys sorted, `<`, `>`, `&` and U+2028/9 escaped. The chain hashes
/// this text, so a row written by either implementation must re-encode to the
/// same bytes.
pub fn detail_text(detail: &Value) -> String {
    match detail {
        Value::Null => "{}".to_owned(),
        Value::Object(m) if m.is_empty() => "{}".to_owned(),
        v => {
            let raw = serde_json::to_string(v).unwrap_or_else(|_| "{}".to_owned());
            let mut out = String::with_capacity(raw.len());
            for c in raw.chars() {
                match c {
                    '<' => out.push_str("\\u003c"),
                    '>' => out.push_str("\\u003e"),
                    '&' => out.push_str("\\u0026"),
                    '\u{2028}' => out.push_str("\\u2028"),
                    '\u{2029}' => out.push_str("\\u2029"),
                    c => out.push(c),
                }
            }
            out
        }
    }
}

/// `UnixMicro` of a stored row's timestamp; an unparseable one hashes as zero.
pub(crate) fn created_micros(created_at: &str) -> i64 {
    DateTime::parse_from_rfc3339(created_at)
        .map(|t| t.timestamp_micros())
        .unwrap_or_default()
}

/// Hash of a row's fields. With a key it is an HMAC, so someone with write access
/// to the table but not the key cannot recompute a valid chain; without one a
/// plain SHA-256 still catches accidental edits.
pub fn entry_hash(key: &[u8], e: &Entry) -> String {
    let fields = [
        e.id.as_str(),
        &e.tenant_id,
        &e.event.actor,
        &e.event.actor_type,
        &e.event.action,
        &e.event.target,
        &e.event.resource_type,
        &e.event.outcome,
        &e.severity,
        &e.event.client_ip,
        &e.event.user_agent,
        &e.event.http_method,
        &e.event.http_route,
        &e.event.status_code.to_string(),
        &e.event.request_id,
        &e.event.trace_id,
        &e.event.span_id,
        &detail_text(&e.event.detail),
        &e.chain_id,
        &e.chain_seq.to_string(),
        &e.prev_hash,
        &created_micros(&e.created_at).to_string(),
    ];
    if key.is_empty() {
        let mut h = Sha256::new();
        for f in fields {
            h.update(f.as_bytes());
            h.update([0x1f]);
        }
        return hex::encode(h.finalize());
    }
    let mut h = HmacSha256::new_from_slice(key)
        .unwrap_or_else(|_| unreachable!("HMAC takes any key length"));
    for f in fields {
        h.update(f.as_bytes());
        h.update(&[0x1f]);
    }
    hex::encode(h.finalize().into_bytes())
}

/// Read side of the audit table, enough to walk every chain.
pub trait ChainReader {
    fn chain_ids(&self) -> Result<Vec<String>, String>;
    /// Rows of one chain with `chain_seq > after_seq`, ascending, at most `limit`.
    fn chain(&self, chain_id: &str, after_seq: i64, limit: usize) -> Result<Vec<Entry>, String>;
}

/// One place a chain fails to verify.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Break {
    pub chain_id: String,
    pub seq: i64,
    pub entry_id: String,
    pub reason: String,
}

/// Outcome of walking every chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    pub ok: bool,
    pub chains: usize,
    pub entries: usize,
    pub breaks: Vec<Break>,
    pub verified_at: String,
    /// Set when the walk stopped at the break cap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

const MAX_BREAKS: usize = 100;
const PAGE: usize = 1000;

impl VerifyReport {
    fn add_break(&mut self, e: &Entry, reason: String) {
        self.ok = false;
        self.breaks.push(Break {
            chain_id: e.chain_id.clone(),
            seq: e.chain_seq,
            entry_id: e.id.clone(),
            reason,
        });
    }
}

/// Recompute every stored chain and report where it breaks: an edited row
/// (hash mismatch), a deleted one (sequence gap) or a re-linked chain
/// (previous-hash mismatch). Stops after [`MAX_BREAKS`] so a destroyed table
/// does not produce an unbounded report.
pub fn verify(repo: &dyn ChainReader, key: &[u8]) -> Result<VerifyReport, String> {
    let mut rep = VerifyReport {
        ok: true,
        chains: 0,
        entries: 0,
        breaks: Vec::new(),
        verified_at: String::new(),
        truncated: false,
    };
    let stamp = || Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let ids = repo.chain_ids()?;
    rep.chains = ids.len();
    for id in ids {
        let mut prev: Option<Entry> = None;
        let mut after = -1_i64;
        loop {
            let rows = repo.chain(&id, after, PAGE)?;
            for e in &rows {
                rep.entries += 1;
                if entry_hash(key, e) != e.hash {
                    rep.add_break(e, "hash mismatch: row was modified".to_owned());
                } else if let Some(p) = prev.as_ref().filter(|p| e.chain_seq != p.chain_seq + 1) {
                    let missing = e.chain_seq - p.chain_seq - 1;
                    rep.add_break(
                        e,
                        format!("sequence gap: {missing} row(s) missing before this one"),
                    );
                } else if prev.as_ref().is_some_and(|p| e.prev_hash != p.hash) {
                    rep.add_break(e, "previous-hash mismatch: chain was re-linked".to_owned());
                }
                if rep.breaks.len() >= MAX_BREAKS {
                    rep.truncated = true;
                    rep.verified_at = stamp();
                    return Ok(rep);
                }
                prev = Some(e.clone());
            }
            match rows.last() {
                Some(last) if rows.len() >= PAGE => after = last.chain_seq,
                _ => break,
            }
        }
    }
    rep.verified_at = stamp();
    Ok(rep)
}
