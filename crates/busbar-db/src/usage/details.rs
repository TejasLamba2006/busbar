//! Storing request details under Busbar's observability settings: per-field size cut, row cap and
//! write batching (Busbar `requestDetailsRepo.js`).

use rusqlite::params;
use serde_json::{Map, Value, json};

use crate::{CachedSql, SqlExt};
use crate::repo::Repo;
use super::read::store_request_perf;
use crate::settings::{RequestDetailPolicy, settings_from_raw};

/// One request-detail row waiting to be written.
pub struct DetailRow {
    pub id: String,
    pub timestamp: String,
    pub provider: String,
    pub model: String,
    pub connection_id: String,
    pub api_key_id: String,
    pub status: String,
    pub data: Vec<u8>,
}

/// `[string limit, array items kept]` in order of preference: keep all items first.
const SHRINK_ATTEMPTS: [(usize, usize); 9] = [
    (4000, usize::MAX),
    (1500, usize::MAX),
    (500, usize::MAX),
    (160, usize::MAX),
    (1500, 60),
    (500, 30),
    (500, 16),
    (160, 8),
    (160, 4),
];

/// Trims long strings and, for long lists, keeps the first 2 and the latest `keep` items.
fn shrink(value: &Value, limit: usize, keep: usize) -> Value {
    match value {
        Value::String(text) => match text.char_indices().nth(limit) {
            Some((cut, _)) => Value::String(format!(
                "{}… [+{} chars]",
                &text[..cut],
                text[cut..].chars().count()
            )),
            None => value.clone(),
        },
        Value::Array(items) if items.len() > keep.saturating_add(2) => {
            let mut out: Vec<Value> = items[..2].iter().map(|v| shrink(v, limit, keep)).collect();
            out.push(json!({"_omitted": items.len() - 2 - keep}));
            out.extend(items[items.len() - keep..].iter().map(|v| shrink(v, limit, keep)));
            Value::Array(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(|v| shrink(v, limit, keep)).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, v)| (key.clone(), shrink(v, limit, keep)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn truncate_field(field: &mut Value, max: usize) {
    let text = field.to_string();
    if text.len() <= max {
        return;
    }
    if let Value::Object(_) = field {
        for (limit, keep) in SHRINK_ATTEMPTS {
            let Value::Object(mut shrunk) = shrink(field, limit, keep) else {
                break;
            };
            let size = serde_json::to_vec(&shrunk).map_or(usize::MAX, |bytes| bytes.len());
            if size.saturating_add(100) <= max {
                let mut note = Map::new();
                note.insert("originalSize".into(), text.len().into());
                note.insert("stringLimit".into(), limit.into());
                if keep != usize::MAX {
                    note.insert("arrayKeep".into(), keep.into());
                }
                shrunk.insert("_shrunk".into(), Value::Object(note));
                *field = Value::Object(shrunk);
                return;
            }
        }
    }
    let preview: String = text.chars().take(200).collect();
    *field = json!({"_truncated": true, "_originalSize": text.len(), "_preview": preview});
}

/// Cuts each of the four payload fields to `max` bytes; a row under the cap is left as it is.
fn truncate_payloads(data: Vec<u8>, max: usize) -> Vec<u8> {
    if data.len() <= max {
        return data;
    }
    let Ok(mut row) = serde_json::from_slice::<Value>(&data) else {
        return data;
    };
    for name in ["request", "providerRequest", "providerResponse", "response"] {
        if let Some(field) = row.get_mut(name) {
            truncate_field(field, max);
        }
    }
    serde_json::to_vec(&row).unwrap_or(data)
}

impl Repo {
    pub fn request_detail_policy(&self) -> RequestDetailPolicy {
        let raw = self.get_settings_raw().unwrap_or_default();
        settings_from_raw(raw).request_details()
    }

    /// `observabilityMaxRecords` where it applies, else the caller's own ceiling.
    pub fn request_detail_row_cap(&self, otherwise: usize) -> usize {
        self.request_detail_policy()
            .max_records
            .and_then(|max| usize::try_from(max).ok())
            .unwrap_or(otherwise)
    }

    /// Writes the rows, then drops the oldest ones beyond the policy's cap.
    pub fn write_request_details(
        &self,
        rows: Vec<DetailRow>,
        policy: &RequestDetailPolicy,
    ) -> busbar_core::Result<()> {
        self.db().with(|c| {
            let tx = c.unchecked_transaction().db()?;
            for row in rows {
                let data = match policy.max_json_bytes {
                    Some(max) => truncate_payloads(row.data, max),
                    None => row.data,
                };
                tx.execute_cached(
                    "INSERT INTO requestDetails(id,timestamp,provider,model,connectionId,status,data,apiKeyId) VALUES(?,?,?,?,?,?,CAST(? AS TEXT),?) ON CONFLICT(id) DO NOTHING",
                    params![row.id, row.timestamp, row.provider, row.model, row.connection_id, row.status, data, row.api_key_id],
                )
                .db()?;
                // The next read of the speed views fills what is missing here.
                if let Err(error) = store_request_perf(&tx, &row.id) {
                    tracing::warn!(%error, "request speed numbers not stored");
                }
            }
            if let Some(max) = policy.max_records {
                let stored: i64 = tx.query_row_cached("SELECT COUNT(*) FROM requestDetails", [], |r| r.get(0)).db()?;
                if stored > max {
                    const OLDEST: &str = "(SELECT id FROM requestDetails ORDER BY timestamp ASC LIMIT ?)";
                    for table in ["requestPerf", "requestDetails"] {
                        tx.execute_cached(&format!("DELETE FROM {table} WHERE id IN {OLDEST}"), [stored - max]).db()?;
                    }
                }
            }
            tx.commit().db()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_fields_keep_their_structure_then_fall_back_to_a_preview() {
        let row = json!({"request":{"messages":[{"role":"user","content":"x".repeat(9000)}]},"response":{"content":"ok"},"providerResponse":"y".repeat(9000)});
        let cut: Value = serde_json::from_slice(&truncate_payloads(serde_json::to_vec(&row).unwrap(), 5120)).unwrap();
        assert_eq!(cut["request"]["messages"][0]["role"], "user");
        assert!(cut["request"]["messages"][0]["content"].as_str().unwrap().len() < 4100);
        assert_eq!(cut["request"]["_shrunk"]["stringLimit"], 4000);
        assert_eq!(cut["response"], json!({"content":"ok"}));
        assert_eq!(cut["providerResponse"]["_truncated"], true);
    }
}
