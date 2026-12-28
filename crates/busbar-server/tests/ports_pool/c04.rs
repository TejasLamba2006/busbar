//! Batch of ported Go tests: usage chart, dashboard, request details, export and stats endpoints.

use chrono::{Duration, Utc};
use busbar_db::usage::UsageHistoryWrite;
use serde_json::{Value, json};

use crate::common::Env;

/// An env whose dashboard answers without a login, as the Go handler tests call it directly.
fn open_env() -> Env {
    let env = Env::new();
    env.patch_settings(json!({"requireLogin": false, "requireApiKey": false}));
    env
}

fn exec(env: &Env, sql: &str, params: &[&dyn rusqlite::ToSql]) {
    env.db
        .with(|conn| {
            conn.execute(sql, params)
                .map_err(|error| busbar_core::Error::Db(error.to_string()))?;
            Ok(())
        })
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

/// The form of an API key safe to persist (Go `handlerutil.MaskAPIKey`).
fn mask_api_key(key: &str) -> String {
    let trimmed: Vec<char> = key.trim().chars().collect();
    if trimmed.len() <= 8 {
        return "***".into();
    }
    format!(
        "{}***{}",
        trimmed[..8].iter().collect::<String>(),
        trimmed[trimmed.len() - 4..].iter().collect::<String>()
    )
}

fn history(provider: &str, model: &str, api_key: &str, prompt: i64, completion: i64, cost: f64) -> UsageHistoryWrite {
    UsageHistoryWrite {
        provider: provider.into(),
        model: model.into(),
        connection_id: "conn-1".into(),
        api_key: api_key.into(),
        endpoint: "/v1/chat/completions".into(),
        prompt_tokens: prompt,
        completion_tokens: completion,
        cost,
        status: "success".into(),
        tokens: "{}".into(),
        meta: "{}".into(),
        ..UsageHistoryWrite::default()
    }
}

// ---- usage chart ----

fn chart_env() -> Env {
    let env = open_env();
    let yesterday = (Utc::now() - Duration::days(1)).format("%Y-%m-%d").to_string();
    env.repo
        .upsert_usage_daily(&yesterday, r#"{"promptTokens":1000,"completionTokens":500,"cost":1.5}"#)
        .expect("seed usageDaily");
    let mut row = history("openai", "gpt-5", "sk-1", 100, 50, 1.5);
    row.status = "ok".into();
    env.repo.insert_usage_history(&row).expect("seed usageHistory");
    env
}

async fn chart(env: &Env, period: &str) -> Vec<Value> {
    let res = env.get(&format!("/api/usage/chart?period={period}")).await;
    assert_eq!(res.status, 200, "status = {}, want 200", res.status);
    res.json().as_array().cloned().unwrap_or_else(|| panic!("decode buckets: {}", res.trunc()))
}

// go: internal/handlers/usage_chart_test.go::TestHandleUsageChart
#[tokio::test]
async fn usage_chart_buckets() {
    let env = chart_env();

    // daily window returns buckets with totals and family split
    let buckets = chart(&env, "7d").await;
    assert_eq!(buckets.len(), 7, "len(buckets), want 7");
    let total: i64 = buckets.iter().map(|b| b["tokens"].as_i64().unwrap_or(0)).sum();
    assert!(total >= 1500, "chart total = {total}, want at least the seeded 1500");

    // hourly window returns 24 labeled buckets
    let buckets = chart(&env, "today").await;
    assert_eq!(buckets.len(), 24, "len(buckets), want 24");
    for bucket in &buckets {
        let label = bucket["label"].as_str().unwrap_or_default();
        assert!(label.contains(':'), "hourly label {label:?} must be HH:MM");
    }

    // unknown period falls back to 7d
    let buckets = chart(&env, "bogus").await;
    assert_eq!(buckets.len(), 7, "len(buckets), want 7");
}

// ---- usage dashboard ----

fn dashboard_env() -> Env {
    let env = open_env();
    env.repo
        .upsert_usage_daily(
            &Utc::now().format("%Y-%m-%d").to_string(),
            r#"{"requests":60,"promptTokens":60000,"completionTokens":12000,"cost":3.0}"#,
        )
        .expect("seed usageDaily");
    for _ in 0..60 {
        let mut row = history("deepseek", "deepseek-chat", "sk-1", 1000, 200, 0.05);
        row.meta = r#"{"provider":"deepseek"}"#.into();
        row.tokens = r#"{"prompt_tokens":1000,"completion_tokens":200,"cached_tokens":300}"#.into();
        env.repo.insert_usage_history(&row).expect("seed usageHistory");
    }
    let detail = json!({"latency": {"ttft": 400, "total": 3000}, "tokens": {"completion_tokens": 200}}).to_string();
    for i in 0..60 {
        env.repo
            .insert_request_detail(&format!("req-{i:02}"), "deepseek", "deepseek-chat", "conn-1", "success", &detail)
            .expect("seed requestDetails");
    }
    env
}

// go: internal/handlers/usage_dashboard_test.go::TestHandleUsageDashboard
#[tokio::test]
async fn usage_dashboard_lifetime_nodes_and_models() {
    let env = dashboard_env();
    let res = env.get("/api/usage/dashboard").await;
    assert_eq!(res.status, 200, "status = {}, want 200: {}", res.status, res.trunc());
    let payload = res.json();
    let lifetime = &payload["lifetime"];
    assert_eq!(lifetime["totalRequests"], 60, "lifetime = {lifetime}, want 60 total requests");
    assert_eq!(lifetime["topModel"]["model"], "deepseek-chat", "topModel = {}", lifetime["topModel"]);
    // Every seeded row is 1000 prompt tokens of which 300 are cached, so the window-derived rate is
    // 300/1000 = 30%.
    assert_eq!(lifetime["cacheHitRate"], 30.0, "cacheHitRate = {}, want 30 from the trailing-7-day rows", lifetime["cacheHitRate"]);
    let nodes = payload["nodes"].as_array().expect("nodes");
    assert_eq!(nodes.len(), 1, "len(nodes), want the one provider above 50 requests");
    let node = &nodes[0];
    assert!(node["provider"] == "deepseek" && node["requests"] == 60, "node = {node}");
    assert!(
        !node["score"].is_null() && node["hasPerfData"] == true,
        "node must carry a health score from the requestDetails ring: {node}"
    );
    // success 100% (60/60), latency 3000ms -> 80, speed 200tok/2.6s ~ 77 tok/s -> 80.
    assert_eq!(node["score"], 92, "score");
    assert_eq!(
        payload["models"].as_array().map(Vec::len),
        Some(1),
        "len(models), want the one model above 10 requests"
    );
}

// go: internal/handlers/usage_dashboard_test.go::TestHandleUsageDashboardEmptyDB
#[tokio::test]
async fn usage_dashboard_on_an_empty_ledger() {
    let env = open_env();
    let res = env.get("/api/usage/dashboard").await;
    assert_eq!(res.status, 200, "status = {}, want 200", res.status);
    let lifetime = res.json()["lifetime"].clone();
    assert!(
        lifetime["totalRequests"] == 0 && lifetime["cacheHitRate"].is_null(),
        "empty ledger must report zero lifetime totals and no cache rate: {lifetime}"
    );
}

// ---- request details ----

fn seed_detail_row(env: &Env, id: &str, body: &str) {
    env.repo
        .insert_request_detail(id, "openai", "gpt-5.5", "conn-1", "success", body)
        .expect("seed request detail");
}

async fn details_list(env: &Env, query: &str) -> Value {
    let res = env.get(&format!("/api/usage/request-details{query}")).await;
    assert_eq!(res.status, 200, "status = {}, body: {}", res.status, res.trunc());
    res.json()
}

async fn detail_by_id(env: &Env, id: &str) -> (u16, Value) {
    let res = env.get(&format!("/api/usage/request-details/{id}")).await;
    if res.status != 200 {
        return (res.status, Value::Null);
    }
    (res.status, res.json()["detail"].clone())
}

// The list used to return the whole stored payload per row, request messages and response body
// included, while the table renders only timestamp, provider, model, latency and token counts.
// go: internal/handlers/usage_details_payload_test.go::TestRequestDetails_ListOmitsRequestAndResponseBody
#[tokio::test]
async fn request_details_list_omits_request_and_response_body() {
    let env = open_env();
    let body = format!(
        r#"{{"id":"req-1","provider":"openai","model":"gpt-5.5","status":"success","timestamp":"2026-10-07T06:00:00.000Z","latency":{{"ttft":120,"total":900}},"tokens":{{"prompt_tokens":1000,"completion_tokens":200,"cached_tokens":64,"reasoning_tokens":12}},"request":{{"messages":[{{"role":"user","content":"{}"}}]}},"response":{{"content":"{}"}}}}"#,
        "q".repeat(500),
        "r".repeat(10000)
    );
    seed_detail_row(&env, "req-1", &body);

    let payload = details_list(&env, "?limit=20&offset=0").await;
    let details = payload["details"].as_array().expect("details");
    assert_eq!(details.len(), 1, "details length, want 1");
    let row = details[0].as_object().unwrap_or_else(|| panic!("details[0] is not an object: {}", details[0]));
    assert!(!row.contains_key("request"), "list row carries `request`: the collapsed list must omit the request body");
    assert!(!row.contains_key("response"), "list row carries `response`: the collapsed list must omit the response body");

    // The values the table does render must survive the collapse.
    assert_eq!(row["model"], "gpt-5.5");
    assert_eq!(row["provider"], "openai");
    let latency = row.get("latency").unwrap_or_else(|| panic!("latency missing from list row: {row:?}"));
    assert_eq!(latency["ttft"], 120, "latency.ttft");
    assert_eq!(latency["total"], 900, "latency.total");
    let tokens = row.get("tokens").unwrap_or_else(|| panic!("tokens missing from list row: {row:?}"));
    assert_eq!(tokens["prompt_tokens"], 1000, "tokens.prompt_tokens");
    assert_eq!(
        tokens["cached_tokens"], 64,
        "tokens.cached_tokens: the cached-token normalization the full path applied must still run"
    );
}

// Opening a row has to yield the whole payload again: the collapse is a transport optimisation,
// not a loss of data.
// go: internal/handlers/usage_details_payload_test.go::TestRequestDetailByID_ReturnsFullPayload
#[tokio::test]
async fn request_detail_by_id_returns_the_full_payload() {
    let env = open_env();
    seed_detail_row(
        &env,
        "req-1",
        r#"{"id":"req-1","provider":"openai","model":"gpt-5.5","status":"success","timestamp":"2026-10-07T06:00:00.000Z","latency":{"ttft":120,"total":900},"tokens":{"prompt_tokens":1000,"completion_tokens":200,"cached_tokens":64},"request":{"messages":[{"role":"user","content":"secret-prompt"}]},"response":{"content":"secret-answer"}}"#,
    );
    let (code, detail) = detail_by_id(&env, "req-1").await;
    assert_eq!(code, 200, "status, want 200");
    let request = detail["request"].as_object().unwrap_or_else(|| panic!("by-id response has no `request`: {detail}"));
    let messages = request["messages"].as_array().expect("messages");
    assert_eq!(messages.len(), 1, "messages, want 1");
    assert_eq!(messages[0]["content"], "secret-prompt", "message content");
    assert_eq!(detail["response"]["content"], "secret-answer", "by-id response lost the response body: {}", detail["response"]);
}

// A row that retention has already pruned, or an id that never existed, is a 404. Answering 500
// would tell the dashboard the gateway is broken.
// go: internal/handlers/usage_details_payload_test.go::TestRequestDetailByID_UnknownIDIs404
#[tokio::test]
async fn request_detail_by_id_unknown_id_is_404() {
    let env = open_env();
    let (code, _) = detail_by_id(&env, "does-not-exist").await;
    assert_eq!(code, 404, "status, want 404");
}

// The total in the header and the page of rows are one response, and the total must still
// describe the whole table rather than the page.
// go: internal/handlers/usage_details_payload_test.go::TestRequestDetails_TotalCoversWholeTable
#[tokio::test]
async fn request_details_total_covers_the_whole_table() {
    let env = open_env();
    for i in 0..7 {
        seed_detail_row(
            &env,
            &format!("req-{i}"),
            &format!(r#"{{"id":"req-{i}","model":"gpt-5.5","status":"success","tokens":{{"prompt_tokens":{}}}}}"#, 100 * (i + 1)),
        );
    }
    let first = details_list(&env, "?limit=20&offset=0").await;
    let second = details_list(&env, "?limit=3&offset=3").await;
    assert_eq!(first["total"], 7, "first page total, want 7");
    assert_eq!(second["total"], 7, "second page total, want 7: paging changed the reported total");
    assert_eq!(second["details"].as_array().map(Vec::len), Some(3), "second page rows, want 3");
    assert_eq!(second["offset"], 3, "second page offset, want 3");
}

// The table paginates newest-first, so a page must not repeat or skip a row as pages advance.
// go: internal/handlers/usage_details_payload_test.go::TestRequestDetails_PagesDoNotRepeatRows
#[tokio::test]
async fn request_details_pages_do_not_repeat_rows() {
    let env = open_env();
    const TOTAL: usize = 10;
    for i in 0..TOTAL {
        seed_detail_row(
            &env,
            &format!("req-{i:02}"),
            &format!(r#"{{"id":"req-{i:02}","model":"m{i}","status":"success","tokens":{{"prompt_tokens":10}}}}"#),
        );
    }
    let mut seen = std::collections::BTreeMap::<String, usize>::new();
    for offset in (0..TOTAL).step_by(4) {
        let payload = details_list(&env, &format!("?limit=4&offset={offset}")).await;
        let details = payload["details"].as_array().expect("details");
        assert!(!details.is_empty(), "offset {offset} returned no rows");
        for row in details {
            let id = row["id"].as_str().unwrap_or_default();
            assert!(!id.is_empty(), "row without an id: {row}");
            *seen.entry(id.to_owned()).or_default() += 1;
        }
    }
    for (id, count) in &seen {
        assert_eq!(*count, 1, "row {id} appeared {count} times across pages, want 1");
    }
    assert_eq!(seen.len(), TOTAL, "paged through {} distinct rows, want {TOTAL}", seen.len());
}

// The dashboard asks with encodeURIComponent(id), so a model id containing "/" arrives as "%2F";
// the lookup has to see the unescaped primary key or the payload modal 404s despite the row
// existing (#588).
// go: internal/handlers/usage_details_payload_test.go::TestHandleRequestDetail_SlashedModelID
#[tokio::test]
async fn request_detail_with_a_slashed_model_id() {
    let env = open_env();
    let id = "1792778774449-deepseek/deepseek-v4-1-flash";
    seed_detail_row(
        &env,
        id,
        r#"{"model":"deepseek/deepseek-v4-1-flash","status":"success","tokens":{"prompt_tokens":5,"completion_tokens":7}}"#,
    );
    let res = env
        .get(&format!("/api/usage/request-details/{}", urlencoding::encode(id)))
        .await;
    assert_eq!(res.status, 200, "status, want 200 for slashed request id (body: {})", res.text());
    let detail = res.json()["detail"].clone();
    assert!(!detail.is_null(), "slashed request id {id:?} not found (raw {})", res.text());
    assert_eq!(detail["model"], "deepseek/deepseek-v4-1-flash", "detail model, want the slashed model id");
}

// ---- export ----

/// A handful of request-details rows spanning two days, so a windowed export can be told apart from
/// an unbounded one.
fn export_env() -> Env {
    let env = open_env();
    let now = Utc::now();
    let rows = [
        ("req-recent-1", -Duration::hours(1), "success", r#"{"latency":{"ttft":120,"total":900},"tokens":{"prompt_tokens":100,"completion_tokens":50},"cost":0.0042,"account":"acct-a","combo":"","protocol":"openai"}"#),
        ("req-recent-2", -Duration::hours(2), "error", r#"{"latency":{"ttft":0,"total":50},"tokens":{"prompt_tokens":10,"completion_tokens":0},"cost":0.0,"account":"acct-b","combo":"my-combo","protocol":"claude"}"#),
        ("req-old-1", -Duration::hours(72), "success", r#"{"latency":{"ttft":80,"total":400},"tokens":{"prompt_tokens":999,"completion_tokens":999},"cost":9.9,"account":"acct-a","combo":"","protocol":"openai"}"#),
    ];
    for (id, age, status, payload) in rows {
        let stamp = (now + age).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        env.repo
            .insert_request_detail(id, "openai", "gpt-4o", "conn-1", status, payload)
            .expect("insert request detail");
        // insert_request_detail stamps "now", so the age is applied by hand.
        exec(&env, "UPDATE requestDetails SET timestamp = ? WHERE id = ?", &[&stamp, &id]);
    }
    env
}

/// Parses RFC 4180 CSV: quoted fields with doubled quotes, one record per line break.
fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let (mut records, mut record, mut field) = (Vec::new(), Vec::new(), String::new());
    let (mut quoted, mut chars) = (false, text.chars().peekable());
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (true, '"') if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            (true, '"') => quoted = false,
            (false, '"') => quoted = true,
            (false, ',') => record.push(std::mem::take(&mut field)),
            (false, '\n') => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
            }
            (_, c) => field.push(c),
        }
    }
    if !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    records
}

// go: internal/handlers/usage_export_test.go::TestHandleUsageExport_CSV
#[tokio::test]
async fn usage_export_csv() {
    let env = export_env();
    let res = env.get("/api/usage/export?format=csv").await;
    assert_eq!(res.status, 200, "status = {}, want 200: {}", res.status, res.trunc());
    assert_eq!(res.header("content-type"), "text/csv; charset=utf-8", "Content-Type");
    let disposition = res.header("content-disposition");
    assert!(
        disposition.contains("attachment") && disposition.contains(".csv"),
        "Content-Disposition = {disposition:?}, want a .csv attachment"
    );
    let records = parse_csv(&res.text());
    // Header plus the three seeded rows.
    assert_eq!(records.len(), 4, "got {} CSV records, want 4 (header + 3 rows)", records.len());
    assert_eq!(records[0][0], "timestamp", "first header");
    // The recent row's cost must survive as a decimal, and its token counts must come out of the
    // stored JSON rather than as zeroes.
    let mut found = false;
    for record in &records[1..] {
        if record[0].is_empty() {
            continue;
        }
        if record[4] == "success" && record[9] == "0.004200" {
            found = true;
            assert!(record[7] == "100" && record[8] == "50", "tokens = {}/{}, want 100/50", record[7], record[8]);
        }
    }
    assert!(found, "the recent successful row with its cost was not exported");
}

// go: internal/handlers/usage_export_test.go::TestHandleUsageExport_JSON
#[tokio::test]
async fn usage_export_json() {
    let env = export_env();
    let res = env.get("/api/usage/export?format=json").await;
    assert_eq!(res.status, 200, "status = {}, want 200", res.status);
    assert_eq!(res.header("content-type"), "application/json", "Content-Type");
    let value = res.json();
    let rows = value.as_array().unwrap_or_else(|| panic!("parse JSON: {}", res.trunc()));
    assert_eq!(rows.len(), 3, "got {} rows, want 3", rows.len());
    for row in rows {
        for key in ["timestamp", "provider", "model", "status", "cost_usd"] {
            assert!(row.get(key).is_some(), "row missing {key:?}: {row}");
        }
    }
}

// ?period is honoured: a 24h window must exclude the row seeded three days ago.
// go: internal/handlers/usage_export_test.go::TestHandleUsageExport_WindowNarrows
#[tokio::test]
async fn usage_export_window_narrows() {
    let env = export_env();
    let res = env.get("/api/usage/export?format=json&period=24h").await;
    let value = res.json();
    let rows = value.as_array().expect("parse JSON");
    assert_eq!(rows.len(), 2, "got {} rows in a 24h window, want 2 (the 72h-old row excluded)", rows.len());
}

// An unknown format is a client error rather than a silent fallback to CSV.
// go: internal/handlers/usage_export_test.go::TestHandleUsageExport_RejectsBadFormat
#[tokio::test]
async fn usage_export_rejects_a_bad_format() {
    let env = export_env();
    let res = env.get("/api/usage/export?format=xml").await;
    assert_eq!(res.status, 400, "status = {}, want 400", res.status);
}

// A fresh install exports a well-formed empty file rather than an error: a CSV with only its
// header, a JSON with an empty array.
// go: internal/handlers/usage_export_test.go::TestHandleUsageExport_EmptyLedger
#[tokio::test]
async fn usage_export_on_an_empty_ledger() {
    let env = open_env();
    let csv = env.get("/api/usage/export?format=csv").await;
    assert_eq!(csv.status, 200, "CSV status = {}, want 200", csv.status);
    let records = parse_csv(&csv.text());
    assert_eq!(records.len(), 1, "got {} CSV records, want 1 (header only)", records.len());

    let json = env.get("/api/usage/export?format=json").await;
    assert_eq!(json.status, 200, "JSON status = {}, want 200", json.status);
    let value = json.json();
    let rows = value.as_array().expect("parse JSON");
    assert_eq!(rows.len(), 0, "got {} rows, want 0", rows.len());
}

// ---- stats ----

async fn stats(env: &Env, period: &str) -> Value {
    let res = env.get(&format!("/api/usage/stats?period={period}")).await;
    assert_eq!(res.status, 200, "period={period}: status = {}, body {}", res.status, res.trunc());
    res.json()
}

// The API-key breakdown was declared but never filled, so the dashboard's per-key table was
// permanently empty. Two keys minted by one instance share the same `sk-{machineId}` head, so the
// buckets have to stay distinct and be named after their configured key.
// go: internal/handlers/usage_stats_apikey_test.go::TestUsageStats_ByApiKey
#[tokio::test]
async fn usage_stats_by_api_key() {
    let env = open_env();
    // Same machine-id head, different tails: the collision this guards against.
    let (key_a, key_b) = ("sk-8b71f86e0a1f2fb5-nhz496-cfa1c800", "sk-8b71f86e0a1f2fb5-s59ir7-9362e34f");
    for (id, key, name) in [("id-a", key_a, "Laptop"), ("id-b", key_b, "Desktop")] {
        env.repo
            .create_api_key(busbar_db::repo::CreateApiKeyParams {
                id: id.into(),
                key: key.into(),
                name: Some(name.into()),
                machine_id: Some("machine-1".into()),
                key_display: None,
                token_quota: 0,
                context_limit: 0,
            })
            .expect("create api key");
    }
    let (mask_a, mask_b) = (mask_api_key(key_a), mask_api_key(key_b));
    assert_ne!(mask_a, mask_b, "test premise broken: both keys mask to {mask_a:?}");

    for (key, prompt, completion) in [(mask_a.as_str(), 10, 5), (mask_a.as_str(), 20, 6), (mask_b.as_str(), 30, 7), ("", 40, 8)] {
        // a local call with no key is the last row
        env.repo
            .insert_usage_history(&history("openai", "gpt-5.5", key, prompt, completion, 0.5))
            .expect("insert usage history");
    }

    let resp = stats(&env, "24h").await;
    let by_key = resp["byApiKey"].as_object().expect("byApiKey");
    assert_eq!(by_key.len(), 3, "expected 3 buckets (keyA, keyB, no-key), got {}: {by_key:?}", by_key.len());
    let by_name: std::collections::BTreeMap<&str, &Value> =
        by_key.values().map(|item| (item["keyName"].as_str().unwrap_or_default(), item)).collect();

    for (key_name, want_masked, want_requests, want_prompt) in [
        ("Laptop", mask_a.as_str(), 2, 30),
        ("Desktop", mask_b.as_str(), 1, 30),
        ("Local (No Key)", "local-no-key", 1, 40),
    ] {
        let got = by_name.get(key_name).unwrap_or_else(|| panic!("no bucket named {key_name:?} (have {by_name:?})"));
        assert_eq!(got["apiKeyMasked"], want_masked, "{key_name}: ApiKeyMasked");
        assert_eq!(got["apiKeyKey"], want_masked, "{key_name}: ApiKeyKey");
        assert_eq!(got["requests"], want_requests, "{key_name}: Requests");
        assert_eq!(got["promptTokens"], want_prompt, "{key_name}: PromptTokens");
        assert!(
            got["rawModel"] == "gpt-5.5" && got["provider"] == "openai",
            "{key_name}: model/provider = {}/{}, want gpt-5.5/openai",
            got["rawModel"],
            got["provider"]
        );
    }
}

// go: internal/handlers/usage_stats_endpoint_test.go::TestHandleUsageStats_PopulatesByEndpoint
#[tokio::test]
async fn usage_stats_populates_by_endpoint() {
    let env = open_env();
    let daily = r#"{
        "byProvider": {"openai": {"requests": 5, "promptTokens": 100, "completionTokens": 50, "cost": 0.002}},
        "byEndpoint": {
            "/v1/chat/completions|gpt-4o|openai": {
                "endpoint": "/v1/chat/completions", "rawModel": "gpt-4o", "provider": "openai",
                "requests": 5, "promptTokens": 100, "completionTokens": 50, "cost": 0.002
            }
        }
    }"#;
    exec(&env, "INSERT INTO usageDaily (dateKey, data) VALUES ('2026-10-14', ?)", &[&daily]);

    let resp = stats(&env, "7d").await;
    let by_endpoint = resp["byEndpoint"].as_object().expect("byEndpoint");
    assert!(!by_endpoint.is_empty(), "expected byEndpoint to be populated, got empty map");
    let key = "/v1/chat/completions|gpt-4o|openai";
    let item = by_endpoint.get(key).unwrap_or_else(|| panic!("expected key {key:?} in byEndpoint: {by_endpoint:?}"));
    assert_eq!(item["endpoint"], "/v1/chat/completions", "Endpoint");
    assert_eq!(item["requests"], 5, "Requests");
    assert_eq!(item["promptTokens"], 100, "PromptTokens");
}

// A reader failure must be a 500: the handler used to read its sources behind `if err == nil`,
// so a dropped table produced a 200 of zeroed aggregates the dashboard rendered as "no traffic".
async fn assert_stats_rejected(env: &Env, period: &str) {
    let res = env.get(&format!("/api/usage/stats?period={period}")).await;
    assert_eq!(res.status, 500, "period={period}: status = {}, want 500. body: {}", res.status, res.trunc());
    let payload = res.json();
    assert!(
        payload["error"]["message"].as_str().is_some_and(|message| !message.is_empty()),
        "period={period}: 500 body carries no error message: {}",
        res.trunc()
    );
}

// go: internal/handlers/usage_stats_failure_test.go::TestUsageStats_BrokenDailyReadIs500NotZeroedTotals
#[tokio::test]
async fn usage_stats_broken_daily_read_is_500_not_zeroed_totals() {
    let env = open_env();
    // Seed a real row first, so the zeroed response cannot be explained by an empty database.
    env.repo
        .upsert_usage_daily("2026-03-03", r#"{"byProvider":{"openai":{"requests":7}}}"#)
        .expect("seed usageDaily");
    exec(&env, "DROP TABLE usageDaily", &[]);
    // "7d" is a daily window, so it reads usageDaily.
    assert_stats_rejected(&env, "7d").await;
}

// The sub-day branch reads usageHistory instead of the daily rollup.
// go: internal/handlers/usage_stats_failure_test.go::TestUsageStats_RawHistoryWindowFailureIs500
#[tokio::test]
async fn usage_stats_raw_history_window_failure_is_500() {
    let env = open_env();
    env.repo.insert_usage_history(&history("openai", "gpt-5.5", "sk-1", 10, 5, 0.5)).expect("seed usageHistory");
    exec(&env, "DROP TABLE usageHistory", &[]);
    assert_stats_rejected(&env, "24h").await;
}

// The recent-requests read runs independently of the window branch.
// go: internal/handlers/usage_stats_failure_test.go::TestUsageStats_RecentHistoryFailureIs500
#[tokio::test]
async fn usage_stats_recent_history_failure_is_500() {
    let env = open_env();
    env.repo.insert_usage_history(&history("openai", "gpt-5.5", "sk-1", 10, 5, 0.5)).expect("seed usageHistory");
    exec(&env, "DROP TABLE usageHistory", &[]);
    // "all" is a daily window, so it reaches the recent-requests read while the daily rollup still
    // resolves.
    assert_stats_rejected(&env, "all").await;
}

// The new error branches must not turn a normal dashboard load into a failure.
// go: internal/handlers/usage_stats_failure_test.go::TestUsageStats_HealthyReadStillAggregates
#[tokio::test]
async fn usage_stats_healthy_read_still_aggregates() {
    let env = open_env();
    env.repo
        .upsert_usage_daily("2026-03-03", r#"{"byProvider":{"openai":{"requests":4,"promptTokens":100,"cost":1.5}}}"#)
        .expect("seed usageDaily");
    env.repo.insert_usage_history(&history("openai", "gpt-5.5", "sk-1", 10, 5, 0.5)).expect("seed usageHistory");
    let resp = stats(&env, "24h").await;
    assert_ne!(resp["totalRequests"], 0, "TotalRequests = 0 on a healthy read; the seeded row was not aggregated: {resp}");
    assert!(
        resp["recentRequests"].as_array().is_some_and(|recent| !recent.is_empty()),
        "RecentRequests is empty on a healthy read; the seeded row was dropped"
    );
}
