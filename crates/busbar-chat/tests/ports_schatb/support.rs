// Shared by several test targets; each target uses a different subset of these helpers.
#![allow(dead_code)]

use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use busbar_db::SqlExt;
use serde_json::Value;
use tower::ServiceExt;

use crate::common::Fixture;

/// Posts JSON with extra request headers and returns status, headers and body text.
pub async fn post(
    app: &Router,
    path: &str,
    body: &Value,
    headers: &[(&str, &str)],
) -> (StatusCode, HeaderMap, String) {
    let mut request = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(body.to_string())).expect("request"))
        .await
        .expect("route");
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 24)
        .await
        .unwrap_or_default();
    (
        parts.status,
        parts.headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

impl Fixture {
    /// Waits until the usage writer has drained, so history rows can be read.
    pub fn flush(&self) {
        assert!(
            self.state.usage_writer.flush(Duration::from_secs(5)),
            "usage writer did not drain"
        );
    }

    /// First column of the first row of `sql` as text (`None` when no row).
    pub fn scalar_text(&self, sql: &'static str) -> Option<String> {
        self.flush();
        self.db
            .with(move |c| {
                match c.query_row(sql, [], |row| row.get::<_, Option<String>>(0)) {
                    Ok(value) => Ok(value),
                    Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                    Err(error) => Err(error).db(),
                }
            })
            .expect(sql)
    }

    pub fn scalar_int(&self, sql: &'static str) -> i64 {
        self.flush();
        self.db
            .with(move |c| c.query_row(sql, [], |row| row.get(0)).db())
            .expect(sql)
    }

    /// Latest `requestDetails.data` as JSON.
    pub fn last_detail(&self) -> Value {
        let raw = self
            .scalar_text("SELECT CAST(data AS TEXT) FROM requestDetails ORDER BY rowid DESC LIMIT 1")
            .expect("a request detail row");
        serde_json::from_str(&raw).expect("detail JSON")
    }

    pub fn conn_priority(&self, id: &str, priority: i64) {
        self.exec(
            "UPDATE providerConnections SET priority = ? WHERE id = ?",
            vec![priority.to_string(), id.to_owned()],
        );
    }
}

/// CRC-32/IEEE, as AWS EventStream frames carry it.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// One AWS EventStream frame with string headers (Go `buildEventStreamFrame`).
pub fn eventstream_frame(headers: &[(&str, &str)], payload: &[u8]) -> Vec<u8> {
    let mut header_bytes = Vec::new();
    for (name, value) in headers {
        header_bytes.push(name.len() as u8);
        header_bytes.extend_from_slice(name.as_bytes());
        header_bytes.push(7);
        header_bytes.extend_from_slice(&(value.len() as u16).to_be_bytes());
        header_bytes.extend_from_slice(value.as_bytes());
    }
    let total = 12 + header_bytes.len() + payload.len() + 4;
    let mut frame = Vec::with_capacity(total);
    frame.extend_from_slice(&(total as u32).to_be_bytes());
    frame.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
    let prelude = crc32(&frame[..8]);
    frame.extend_from_slice(&prelude.to_be_bytes());
    frame.extend_from_slice(&header_bytes);
    frame.extend_from_slice(payload);
    let message = crc32(&frame);
    frame.extend_from_slice(&message.to_be_bytes());
    frame
}
