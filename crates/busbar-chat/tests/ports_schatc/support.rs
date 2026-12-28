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
    let bytes = axum::body::to_bytes(body, 1 << 24).await.unwrap_or_default();
    (parts.status, parts.headers, String::from_utf8_lossy(&bytes).into_owned())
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
            .with(move |c| match c.query_row(sql, [], |row| row.get::<_, Option<String>>(0)) {
                Ok(value) => Ok(value),
                Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
                Err(error) => Err(error).db(),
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
}
