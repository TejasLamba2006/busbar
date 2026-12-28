//! Batch of ported Go tests.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use serde_json::{Map, Value, json};

use crate::common::*;

fn object(value: Value) -> Map<String, Value> {
    value.as_object().expect("json object").clone()
}

/// The streamGenerateContent shape the Gemini executor expects.
const GEMINI_SSE: &str = concat!(
    "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"ok\"}]},",
    "\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":10,",
    "\"candidatesTokenCount\":2,\"totalTokenCount\":12}}\n\n"
);

/// An OAuth-shaped antigravity connection pointed at `up` (Go `addAntigravityConnection`).
fn add_antigravity_connection(env: &Env, up: &Upstream) {
    let expires = (chrono::Utc::now() + chrono::Duration::hours(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let data = object(json!({
        "accessToken": "ya29.e2e",
        "refreshToken": "r-e2e",
        "expiresAt": expires,
        "projectId": "e2e-project",
        "baseUrl": up.url,
    }));
    env.repo
        .create_provider_connection("conn-ag", "antigravity", "oauth", "Antigravity E2E", Some(1), &data)
        .expect("create antigravity connection");
    let stored = env
        .repo
        .get_provider_connection_by_id("conn-ag")
        .expect("read back connection")
        .expect("antigravity connection not stored");
    assert!(
        stored.data.contains(&up.url),
        "connection data {:?} does not carry the fake upstream {:?}",
        stored.data,
        up.url
    );
}

fn gemini_ok() -> Reply {
    Reply::new(200, "text/event-stream", GEMINI_SSE)
}

// go: internal/integration/autoclaw_live_test.go::TestAutoclawEndToEnd
#[tokio::test]
async fn go_autoclaw_end_to_end() {
    let env = Env::new();
    let refresh_count = Arc::new(AtomicUsize::new(0));
    let rotated = Arc::new(Mutex::new("rt-live-0".to_owned()));
    let counter = refresh_count.clone();
    let latest = rotated.clone();
    let up = env
        .upstream(move |req| {
            if req.path.starts_with("/userapi/v1/") {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                let new_rt = format!("rt-live-{n}");
                *latest.lock().expect("rotated token") = new_rt.clone();
                return Reply::json(
                    200,
                    &format!(
                        r#"{{"code":0,"data":{{"access_token":"at-live","refresh_token":"{new_rt}"}}}}"#
                    ),
                );
            }
            let frames = [
                r#"{"id":"x","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"live"},"finish_reason":null}]}"#,
                r#"{"id":"x","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":" ok"},"finish_reason":"stop"}]}"#,
            ];
            let mut body = String::new();
            for frame in frames {
                body.push_str(&format!("data: {frame}\n\n"));
            }
            body.push_str("data: [DONE]\n\n");
            Reply::new(200, "text/event-stream", body)
        })
        .await;

    // AutoClaw computes paths itself; store the bare upstream base.
    env.add_connection_data(
        "conn-autoclaw",
        "autoclaw",
        "Autoclaw Live",
        json!({"apiKey": "rt-live-0|did-live|app-key-live", "baseUrl": up.url}),
    );

    let res = env
        .post(
            "/v1/chat/completions",
            &json!({
                "model": "autoclaw/zai_auto",
                "messages": [{"role": "user", "content": "hi"}],
                "stream": false,
            }),
        )
        .await;
    res.assert_status(200);
    assert_eq!(
        res.json()["choices"][0]["message"]["content"], "live ok",
        "content = {}",
        res.trunc()
    );
    assert!(refresh_count.load(Ordering::SeqCst) >= 1, "refresh was never called");
    assert_ne!(
        *rotated.lock().expect("rotated token"),
        "rt-live-0",
        "upstream rotated the refresh token but the executor reused the old one"
    );
    let mut chats = 0;
    for req in up.requests() {
        if !req.path.starts_with("/userapi/v1/") {
            // The signature must be the operator's app key, and the model must ride in the
            // header even though the chat dispatcher leaves the model name unset.
            assert_eq!(req.header("x-request-model"), "zai_auto", "X-Request-Model (from body)");
            assert_eq!(req.header("x-auth-appid"), "100003", "X-Auth-Appid");
            assert_eq!(req.header("x-version"), "2.6.1", "X-Version");
            chats += 1;
            continue;
        }
        let body = req.json();
        assert!(
            body["source_id"] == "autoclaw" && body["device_id"] == "did-live",
            "refresh body = {body}, want source_id=autoclaw device_id=did-live"
        );
    }
    assert!(chats >= 1, "no chat request reached the upstream");
}

// go: internal/integration/batch_52_56_test.go::TestGeminiToolSchemaDropsTupleKeywords
#[tokio::test]
async fn go_gemini_tool_schema_drops_tuple_keywords() {
    let env = Env::new();
    let up = env.upstream(|_| gemini_ok()).await;
    add_antigravity_connection(&env, &up);

    let body = json!({
        "model": "antigravity/gemini-3.8-flash",
        "messages": [{"role": "user", "content": "write rows"}],
        "tools": [{
            "type": "function",
            "function": {
                "name": "write_rows",
                "description": "append rows",
                "parameters": {
                    "type": "object",
                    "additionalItems": {"type": "string"},
                    "prefixItems": [{"type": "object"}],
                    "additionalProperties": false,
                    "properties": {
                        "rows": {
                            "type": "array",
                            "items": {"type": "string"},
                            "additionalItems": {"type": "string"},
                        },
                    },
                },
            },
        }],
    });
    let res = env.post("/v1/chat/completions", &body).await;
    assert_eq!(res.status, 200, "POST /v1/chat/completions (body: {})", res.trunc());

    let sent = up.last().text();
    for banned in ["additionalItems", "prefixItems"] {
        assert!(
            !sent.contains(banned),
            "upstream received {banned:?}; Gemini rejects it with 400\nbody: {sent}"
        );
    }
    // The strip must not take the schema with it.
    assert!(sent.contains("write_rows"), "tool name lost during sanitizing\nbody: {sent}");
    assert!(sent.contains("\"rows\""), "tool property lost during sanitizing\nbody: {sent}");
}

// go: internal/integration/batch_52_56_test.go::TestGeminiKeepsToolResultImage
#[tokio::test]
async fn go_gemini_keeps_tool_result_image() {
    let env = Env::new();
    let up = env.upstream(|_| gemini_ok()).await;
    add_antigravity_connection(&env, &up);

    let body = json!({
        "model": "antigravity/gemini-3.8-flash",
        "messages": [
            {"role": "user", "content": "screenshot the page"},
            {"role": "assistant", "content": "taking it", "tool_calls": [
                {"id": "call_1", "type": "function",
                 "function": {"name": "browser_screenshot", "arguments": "{}"}},
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": [
                {"type": "text", "text": "captured"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}},
            ]},
        ],
    });
    let res = env.post("/v1/chat/completions", &body).await;
    assert_eq!(res.status, 200, "POST /v1/chat/completions (body: {})", res.trunc());

    let sent = up.last().text();
    assert!(sent.contains("inlineData"), "tool-result image never reached Gemini as inlineData\nbody: {sent}");
    assert!(sent.contains("image/png"), "inlineData lost its mimeType\nbody: {sent}");
    assert!(sent.contains("QUJD"), "inlineData lost its base64 payload\nbody: {sent}");
}

// go: internal/integration/batch_52_56_test.go::TestComboExhaustedPublishesResetTiming
#[tokio::test]
async fn go_combo_exhausted_publishes_reset_timing() {
    let env = Env::new();
    let reset = (chrono::Utc::now() + chrono::Duration::minutes(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let up = env
        .upstream(move |_| {
            Reply::json(
                429,
                &format!(
                    r#"{{"error":{{"message":"quota exceeded","type":"rate_limit_error","code":429,"reset_at":"{reset}"}}}}"#
                ),
            )
            .header("Retry-After", "120")
        })
        .await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek E2E", &up, "sk-upstream")
        .await;
    env.add_combo("combo-quota", "Quota Combo", &["deepseek/deepseek-chat"]);

    let res = env.post("/v1/chat/completions", &chat_body("Quota Combo", false)).await;
    assert_ne!(res.status, 200, "exhausted combo answered 200, want the quota failure to reach the client");
    assert!(
        !res.header("retry-after").is_empty(),
        "Retry-After header missing on an exhausted combo; body: {}",
        res.trunc()
    );
    let envelope = res.json();
    let reset_at = envelope["error"]["reset_at"].as_str().unwrap_or_default();
    assert!(!reset_at.is_empty(), "error.reset_at missing: {}", res.trunc());
    assert!(!envelope["error"]["retry_after"].is_null(), "error.retry_after missing: {}", res.trunc());
    let parsed = chrono::DateTime::parse_from_rfc3339(reset_at)
        .unwrap_or_else(|error| panic!("error.reset_at = {reset_at:?}, want RFC3339: {error}"));
    assert!(
        parsed > chrono::Utc::now() - chrono::Duration::minutes(1),
        "error.reset_at = {reset_at:?}, want a future instant"
    );
}

/// Removes the pending fragment a changelog probe wrote into the repository root.
struct FragmentGuard(std::path::PathBuf);

impl Drop for FragmentGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// go: internal/integration/changelog_fragments_test.go::TestChangelogShowsPendingFragments
#[tokio::test]
async fn go_changelog_shows_pending_fragments() {
    let env = Env::new();

    // The handler resolves `.changes/` from the working directory, which cargo sets to the
    // package; the repository root is two levels up.
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let changes = root.join(".changes");
    std::fs::create_dir_all(&changes).expect("mkdir .changes");
    let fragment = changes.join("99900-integration-probe.md");
    std::fs::write(&fragment, "### 🐛 INTEGRATION PROBE ENTRY\n\n- detail\n").expect("write fragment");
    let _cleanup = FragmentGuard(fragment);

    let res = env.get("/api/changelog").await;
    assert_eq!(res.status, 200, "GET /api/changelog");

    let body = res.text();
    let head = &body[..body.char_indices().nth(1500).map_or(body.len(), |(at, _)| at)];
    assert!(
        body.contains("INTEGRATION PROBE ENTRY"),
        "a pending .changes/ fragment did not reach the dashboard, so merged-but-unreleased work is invisible:\n{head}"
    );
    // Spliced in above the released history rather than in place of it. Matched on the section
    // shape, not on a specific version, so this does not need editing at every release.
    assert!(
        body.contains("\n## [v"),
        "released sections were dropped when fragments were spliced in:\n{head}"
    );
    assert!(body.starts_with("# Changelog"), "changelog lost its title:\n{head}");
    // The contributor instructions sit in the same directory as the entries.
    assert!(
        !body.contains("How to write one"),
        ".changes/README.md was rendered as a changelog entry:\n{head}"
    );
}

fn connection_rows(rows: &Value) -> &Vec<Value> {
    rows.as_array().expect("GET /api/connections is a list")
}

// go: internal/integration/commandcode_go_oauth_test.go::TestCommandCodeGoOAuthLifecycle
#[tokio::test]
async fn go_command_code_go_oauth_lifecycle() {
    let env = Env::new();

    // authorize returns the studio URL with the CSRF state
    let res = env
        .get("/api/oauth/commandcode-go/authorize?state=st_it")
        .await;
    assert_eq!(res.status, 200, "GET authorize (body: {})", res.trunc());
    let out = res.json();
    assert_eq!(out["state"], "st_it", "state = the supplied state");
    assert_eq!(out["provider"], "commandcode-go");
    assert_eq!(out["url"], out["authUrl"], "url != authUrl");
    let auth_url = out["url"].as_str().unwrap_or_default();
    assert!(
        auth_url.starts_with("https://commandcode.ai/studio/auth/cli?"),
        "auth url = {auth_url:?}, want the commandcode studio CLI auth page"
    );
    let parsed = url::Url::parse(auth_url).expect("parse auth url");
    let query: std::collections::HashMap<String, String> = parsed
        .query_pairs()
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    assert!(
        query.get("state").map(String::as_str) == Some("st_it")
            && query.get("mode").map(String::as_str) == Some("redirect"),
        "auth query = {query:?}, want state=st_it and mode=redirect"
    );
    assert!(
        query.get("callback").is_some_and(|callback| callback.ends_with("/callback")),
        "callback = {:?}, want the dashboard callback URL",
        query.get("callback")
    );

    // exchange rejects a mismatched state without writing a connection
    let res = env
        .post(
            "/api/oauth/commandcode-go/exchange",
            &json!({
                "code": "http://localhost:20130/callback?apiKey=user_it_key&state=st_it&userName=Ada",
                "state": "st_other",
            }),
        )
        .await;
    assert_eq!(res.status, 400, "POST exchange (body: {})", res.trunc());
    assert!(
        res.text().contains("state mismatch"),
        "body {:?} does not report a state mismatch",
        res.trunc()
    );
    let listed = env.get("/api/connections").await;
    listed.assert_status(200);
    assert!(
        connection_rows(&listed.json()).is_empty(),
        "a rejected exchange wrote a connection"
    );

    // exchange rejects the authorization link pasted as the callback
    let res = env
        .post(
            "/api/oauth/commandcode-go/exchange",
            &json!({
                "code": "https://commandcode.ai/studio/auth/cli?callback=http%3A%2F%2Flocalhost%3A20130%2Fcallback&state=st_it&mode=redirect",
            }),
        )
        .await;
    assert_eq!(res.status, 400, "POST exchange (body: {})", res.trunc());
    assert!(
        res.text().contains("authorization link"),
        "body {:?} does not name the authorization-link mistake",
        res.trunc()
    );

    // a valid callback stores the connection
    let res = env
        .post(
            "/api/oauth/commandcode-go/exchange",
            &json!({
                "code": "apiKey=user_it_key&state=st_it&userId=u1&userName=Ada&keyName=laptop",
                "state": "st_it",
            }),
        )
        .await;
    assert_eq!(res.status, 200, "POST exchange (body: {})", res.trunc());
    let out = res.json();
    let connection_id = out["connectionId"].as_str().unwrap_or_default().to_owned();
    assert!(
        out["status"] == "authorized" && out["provider"] == "commandcode-go" && !connection_id.is_empty(),
        "exchange response = {}, want an authorized commandcode-go connection",
        res.trunc()
    );
    let listed = env.get("/api/connections").await;
    listed.assert_status(200);
    let rows = listed.json();
    let row = connection_rows(&rows)
        .iter()
        .find(|row| row["id"] == connection_id.as_str())
        .unwrap_or_else(|| panic!("connection {connection_id} is not in the list {rows}"));
    assert!(
        row["provider"] == "commandcode-go" && row["authType"] == "oauth" && row["name"] == "Ada",
        "listed connection = {row}, want provider commandcode-go, authType oauth, name Ada"
    );
    assert!(
        !listed.text().contains("user_it_key"),
        "GET /api/connections leaked the issued API key: {}",
        listed.trunc()
    );
}

// go: internal/integration/commandcode_goat_empty_user_test.go::TestCommandcodeGoatDropsEmptyUserTurn
#[tokio::test]
async fn go_commandcode_goat_drops_empty_user_turn() {
    let env = Env::new();
    let up = env
        .upstream(|req| {
            let body = req.json();
            for message in body["messages"].as_array().into_iter().flatten() {
                let content = &message["content"];
                if message["role"] == "user"
                    && (content.is_null() || content.as_str() == Some(""))
                {
                    return Reply::json(
                        400,
                        r#"{"error":{"message":"{\"error\":{\"message\":\"user message must have content\",\"type\":\"invalid_request_error\",\"code\":\"invalid_request_error\"}}","type":"invalid_request_error"}}"#,
                    );
                }
            }
            Reply::json(
                200,
                r#"{"id":"chatcmpl-1","object":"chat.completion","model":"deepseek/deepseek-v4.1-flash","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}"#,
            )
        })
        .await;
    env.add_connection("conn-cmc-goat", "commandcode-goat", "CommandCode Goat", &up, "test-key")
        .await;

    let res = env
        .post(
            "/v1/messages",
            &json!({
                "model": "cmc-goat/deepseek/deepseek-v4.1-flash",
                "max_tokens": 16,
                "stream": false,
                "messages": [
                    {"role": "user", "content": [{"type": "text", "text": ""}]},
                    {"role": "assistant", "content": "noted"},
                    {"role": "user", "content": "actual prompt"},
                ],
            }),
        )
        .await;
    assert_eq!(res.status, 200, "POST /v1/messages (body: {})", res.trunc());
    assert_eq!(up.count(), 1, "upstream calls");
}

// go: internal/integration/commandcode_goat_empty_user_test.go::TestCommandcodeGoatResponsesBridgeParity
#[tokio::test]
async fn go_commandcode_goat_responses_bridge_parity() {
    let env = Env::new();
    let up = env
        .upstream(|_| {
            Reply::json(
                200,
                r#"{"id":"resp_cmc_1","object":"response","status":"completed","output":[{"type":"message","id":"msg_1","role":"assistant","status":"completed","content":[{"type":"output_text","text":"pong"}]}],"usage":{"input_tokens":5,"output_tokens":1,"total_tokens":6}}"#,
            )
        })
        .await;
    env.add_connection("conn-cmc-goat-resp", "commandcode-goat", "CommandCode Goat", &up, "test-key")
        .await;

    let res = env
        .post(
            "/v1/responses",
            &json!({"model": "cmc-goat/deepseek/deepseek-v4.1-flash", "input": "ping", "stream": false}),
        )
        .await;
    assert_eq!(res.status, 200, "POST /v1/responses (body: {})", res.trunc());
    assert_eq!(up.last().path, "/responses", "upstream path");
    assert_eq!(res.json()["object"], "response", "response object");
}

// go: internal/integration/commandcode_usage_test.go::TestCommandcodeUsageAccountingRecordsRealTokens
#[tokio::test]
async fn go_commandcode_usage_accounting_records_real_tokens() {
    let env = Env::new();
    let up = env
        .upstream(|req| {
            // CLI v1.96.1 (upstream decolua/9router@de47e14a, v0.6.3); the fake upstream gates on
            // the same value the executor sends.
            if req.header("x-command-code-version") != "1.96.1" {
                return Reply::json(
                    403,
                    r#"{"success":false,"error":{"code":"FORBIDDEN","status":403,"message":"bad identity headers"}}"#,
                );
            }
            Reply::new(
                200,
                "application/x-ndjson",
                concat!(
                    r#"{"type":"text-delta","text":"cc hello"}"#,
                    "\n",
                    r#"{"type":"finish","finishReason":"stop","totalUsage":{"inputTokens":100,"outputTokens":5,"totalTokens":105,"cachedInputTokens":64,"reasoningTokens":2}}"#,
                    "\n"
                ),
            )
        })
        .await;
    env.add_connection("conn-cmc", "commandcode", "CommandCode Integration", &up, "user_test")
        .await;

    let res = env
        .post(
            "/v1/chat/completions",
            &chat_body("commandcode/deepseek/deepseek-v4.1-flash", false),
        )
        .await;
    assert_eq!(res.status, 200, "POST /v1/chat/completions (body: {})", res.trunc());
    assert!(
        res.text().contains(r#""cached_tokens":64"#),
        "client chunk missing cached_tokens=64, body: {}",
        res.trunc()
    );

    let rows = env.usage_rows().await;
    assert_eq!(rows.len(), 1, "usageHistory rows");
    let row = &rows[0];
    assert!(
        row.provider == "commandcode" && row.connection_id == "conn-cmc",
        "row billed provider {:?} / conn {:?}, want commandcode / conn-cmc",
        row.provider,
        row.connection_id
    );
    assert!(
        row.prompt_tokens == 100 && row.completion_tokens == 5,
        "row tokens prompt={} completion={}, want upstream 100/5",
        row.prompt_tokens,
        row.completion_tokens
    );
    assert!(
        row.tokens.contains(r#""cached_tokens":64"#),
        "row tokens {:?} missing cached_tokens=64",
        row.tokens
    );
    assert!(
        row.tokens.contains(r#""reasoning_tokens":2"#),
        "row tokens {:?} missing reasoning_tokens=2",
        row.tokens
    );
}

// go: internal/integration/custom_model_extra_body_test.go::TestCustomModelExtraBodyReachesOpenRouterOnly
#[tokio::test]
async fn go_custom_model_extra_body_reaches_open_router_only() {
    let env = Env::new();
    let openrouter = env.upstream(|_| chat_completion()).await;
    let sibling = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-openrouter", "openrouter", "OpenRouter", &openrouter, "sk-or")
        .await;
    env.add_connection("conn-openai", "openai", "OpenAI", &sibling, "sk-oa")
        .await;

    let model = "vendor/model-x:free";
    let extra_body = json!({"temperature": 0.9, "reasoning": {"max_tokens": 64}});
    let save = env
        .post(
            "/api/models/custom",
            &json!({
                "key": format!("openrouter|{model}|llm"),
                "value": {"providerAlias": "openrouter", "id": model, "type": "llm", "extraBody": extra_body},
            }),
        )
        .await;
    assert_eq!(save.status, 200, "save openrouter custom model: {}", save.trunc());
    // The dashboard refuses extraBody for any other provider, so the sibling row is seeded the
    // way an imported backup would carry it.
    let sibling_row = json!({"providerAlias": "openai", "id": model, "type": "llm", "extraBody": extra_body});
    env.repo
        .set_kv("customModels", &format!("openai|{model}|llm"), &sibling_row.to_string())
        .expect("seed sibling row");
    env.add_combo("combo-extra", "extra-combo", &[format!("openrouter/{model}").as_str()]);

    // Each case sends exactly one upstream request, so request i belongs to case i: the combo
    // case cannot pass on the direct case's capture.
    for (i, requested) in [format!("openrouter/{model}"), "extra-combo".to_owned()]
        .iter()
        .enumerate()
    {
        let mut body = chat_body(requested, false);
        body["temperature"] = json!(0.2);
        let res = env.post("/v1/chat/completions", &body).await;
        assert_eq!(res.status, 200, "{requested}: status: {}", res.trunc());
        let reqs = openrouter.requests();
        assert_eq!(reqs.len(), i + 1, "{requested}: openrouter upstream requests");
        let got = reqs[i].json();
        assert_eq!(got["model"], model, "{requested}: upstream model");
        assert_eq!(
            got["temperature"].as_f64(),
            Some(0.9),
            "{requested}: temperature = {}, want operator 0.9 over client 0.2",
            got["temperature"]
        );
        assert_eq!(
            got["reasoning"]["max_tokens"].as_f64(),
            Some(64.0),
            "{requested}: reasoning = {}, want the operator's",
            got["reasoning"]
        );
    }

    let res = env
        .post("/v1/chat/completions", &chat_body(&format!("openai/{model}"), false))
        .await;
    assert_eq!(res.status, 200, "sibling status: {}", res.trunc());
    assert_eq!(sibling.count(), 1, "sibling upstream requests");
    let got = sibling.last().json();
    assert!(
        got["temperature"].is_null() && got["reasoning"].is_null(),
        "sibling provider received extraBody: {got}"
    );
    assert_eq!(openrouter.count(), 2, "openrouter upstream requests after sibling call");
}

// go: internal/integration/custom_model_limits_test.go::TestCustomModelDeclaredLimitsReachEveryDiscoverySurface
#[tokio::test]
async fn go_custom_model_declared_limits_reach_every_discovery_surface() {
    let env = Env::new();
    env.add_node(
        "node-nara",
        "openai-compatible",
        "Nara AI",
        json!({"prefix": "nara", "apiType": "openai-compatible"}),
    );
    env.add_connection_data(
        "conn-nara",
        "node-nara",
        "Nara",
        json!({"apiKey": "sk-nara", "providerSpecificData": {"prefix": "nara"}}),
    );
    let declared = r#"{"providerAlias":"node-nara","id":"my-custom-model","type":"llm","name":"my-custom-model","contextWindow":1000000,"maxOutput":32000}"#;
    env.repo
        .set_kv("customModels", "node-nara|my-custom-model|llm", declared)
        .expect("save declared custom model");
    let plain = r#"{"providerAlias":"node-nara","id":"plain-model","type":"llm","name":"plain-model"}"#;
    env.repo
        .set_kv("customModels", "node-nara|plain-model|llm", plain)
        .expect("save plain custom model");

    let listed = env.get("/v1/models").await;
    assert_eq!(listed.status, 200, "/v1/models status: {}", listed.trunc());
    let catalog = listed.json();
    let entries = catalog["data"].as_array().expect("catalog data");
    let by_id = |id: &str| {
        entries
            .iter()
            .find(|entry| entry["id"] == id)
            .unwrap_or_else(|| panic!("{id} absent from /v1/models; got {} entries", entries.len()))
    };
    let declared_entry = by_id("nara/my-custom-model");
    assert!(
        declared_entry["context_length"] == 1_000_000 && declared_entry["max_completion_tokens"] == 32_000,
        "/v1/models = ({}, {}), want the declared (1000000, 32000)",
        declared_entry["context_length"],
        declared_entry["max_completion_tokens"]
    );
    // A row saved before these fields existed keeps the table's answer.
    let plain_entry = by_id("nara/plain-model");
    assert!(
        plain_entry["context_length"] == 128_000 && plain_entry["max_completion_tokens"] == 4096,
        "undeclared model = ({}, {}), want the table fallback (128000, 4096)",
        plain_entry["context_length"],
        plain_entry["max_completion_tokens"]
    );

    let info = env.get("/v1/models/info?id=nara/my-custom-model").await;
    assert_eq!(info.status, 200, "/v1/models/info status: {}", info.trunc());
    let info = info.json();
    assert!(
        info["context_length"] == 1_000_000 && info["max_output_tokens"] == 32_000,
        "/v1/models/info = ({}, {}), want (1000000, 32000)",
        info["context_length"],
        info["max_output_tokens"]
    );

    let caps = env
        .req(axum::http::Method::GET, "/api/models/caps?provider=nara")
        .header("x-9r-cli-token", &env.state.auth.cli_token)
        .send()
        .await;
    assert_eq!(caps.status, 200, "/api/models/caps status: {}", caps.trunc());
    let caps = caps.json();
    let entry = caps["caps"]
        .get("my-custom-model")
        .unwrap_or_else(|| panic!("my-custom-model absent from /api/models/caps; got {}", caps["caps"]));
    assert!(
        entry["contextWindow"] == 1_000_000 && entry["maxOutput"] == 32_000,
        "/api/models/caps = ({}, {}), want (1000000, 32000)",
        entry["contextWindow"],
        entry["maxOutput"]
    );
}

// go: internal/integration/deepseek_responses_reasoning_test.go::TestDeepSeekResponsesToolHistoryReasoning
#[tokio::test]
async fn go_deep_seek_responses_tool_history_reasoning() {
    let (env, up) = Env::provider().await;
    let body: Value = serde_json::from_str(
        r#"{
        "model":"deepseek/deepseek-flash",
        "input":[
            {"role":"user","content":"Check the weather."},
            {"type":"function_call","call_id":"c1","name":"weather","arguments":"{}"},
            {"type":"function_call_output","call_id":"c1","output":"sunny"},
            {"type":"reasoning","content":[{"type":"reasoning_text","text":"Check the forecast too."}]},
            {"type":"function_call","call_id":"c2","name":"weather","arguments":"{}"},
            {"type":"function_call_output","call_id":"c2","output":"rain"},
            {"role":"assistant","content":"Rain tomorrow."},
            {"role":"user","content":"What about Friday?"}
        ],
        "tools":[{"type":"function","name":"weather","parameters":{"type":"object","properties":{}}}]
    }"#,
    )
    .expect("responses body");
    let res = env.post("/v1/responses", &body).await;
    assert_eq!(res.status, 200, "Responses status: {}", res.trunc());
    let sent = up.last().json();
    let reasoning: Vec<String> = sent["messages"]
        .as_array()
        .expect("upstream messages")
        .iter()
        .filter(|message| message["role"] == "assistant")
        .map(|message| message["reasoning_content"].as_str().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        reasoning,
        [" ", "Check the forecast too.", " "],
        "upstream assistant reasoning; want placeholder, original text, placeholder"
    );
}

// go: internal/integration/deepseek_thinking_tool_choice_test.go::TestDeepSeekThinkingRelaxesForcedToolChoice
#[tokio::test]
async fn go_deep_seek_thinking_relaxes_forced_tool_choice() {
    struct Case {
        name: &'static str,
        tool_choice: Value,
        thinking: Option<Value>,
        no_tools: bool,
        want_forward: Value,
    }
    let cases = [
        Case {
            name: "forced required becomes auto",
            tool_choice: json!("required"),
            thinking: None,
            no_tools: false,
            want_forward: json!("auto"),
        },
        Case {
            name: "named object becomes auto",
            tool_choice: json!({"type": "function", "function": {"name": "probe"}}),
            thinking: None,
            no_tools: false,
            want_forward: json!("auto"),
        },
        Case {
            name: "explicit disabled thinking keeps forced choice",
            tool_choice: json!("required"),
            thinking: Some(json!({"type": "disabled"})),
            no_tools: false,
            want_forward: json!("required"),
        },
        Case {
            name: "none passes through",
            tool_choice: json!("none"),
            thinking: None,
            no_tools: false,
            want_forward: json!("none"),
        },
        Case {
            name: "auto passes through",
            tool_choice: json!("auto"),
            thinking: None,
            no_tools: false,
            want_forward: json!("auto"),
        },
        Case {
            name: "no tools keeps forced choice",
            tool_choice: json!("required"),
            thinking: None,
            no_tools: true,
            want_forward: json!("required"),
        },
    ];
    for case in cases {
        let env = Env::new();
        let up = env.upstream(|_| chat_completion()).await;
        env.add_connection("conn-deepseek", "deepseek", "DeepSeek Integration", &up, "sk-upstream")
            .await;
        let mut body = json!({
            "model": "deepseek/deepseek-v4-flash",
            "messages": [{"role": "user", "content": "hi"}],
            "tool_choice": case.tool_choice,
        });
        if !case.no_tools {
            body["tools"] = json!([{
                "type": "function",
                "function": {"name": "probe", "parameters": {"type": "object"}},
            }]);
        }
        if let Some(thinking) = case.thinking {
            body["thinking"] = thinking;
        }
        let res = env.post("/v1/chat/completions", &body).await;
        assert_eq!(res.status, 200, "{}: POST /v1/chat/completions (body: {})", case.name, res.trunc());
        let sent = up.last();
        assert_eq!(
            sent.json()["tool_choice"], case.want_forward,
            "{}: tool_choice on the wire (body: {})",
            case.name,
            sent.text()
        );
    }
}

// go: internal/integration/deepseek_thinking_tool_choice_test.go::TestDeepSeekComboRelaxesForcedToolChoice
#[tokio::test]
async fn go_deep_seek_combo_relaxes_forced_tool_choice() {
    let env = Env::new();
    let up = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Integration", &up, "sk-upstream")
        .await;
    env.add_combo("combo-deepseek", "smart-combo", &["deepseek/deepseek-v4-flash"]);

    let body = json!({
        "model": "smart-combo",
        "messages": [{"role": "user", "content": "hi"}],
        "tools": [{
            "type": "function",
            "function": {"name": "probe", "parameters": {"type": "object"}},
        }],
        "tool_choice": "required",
    });
    let res = env.post("/v1/chat/completions", &body).await;
    assert_eq!(res.status, 200, "POST /v1/chat/completions via combo (body: {})", res.trunc());
    let sent = up.last();
    assert_eq!(
        sent.json()["tool_choice"], "auto",
        "tool_choice on the wire through the combo (body: {})",
        sent.text()
    );
}

// go: internal/integration/force_fallback_test.go::TestForceFallbackUsesAccountThatFreesUpFirst
#[tokio::test]
async fn go_force_fallback_uses_account_that_frees_up_first() {
    // toggle off keeps failing with the real throttle
    {
        let env = Env::new();
        let throttled = env
            .upstream(|_| {
                Reply::json(429, r#"{"error":{"message":"quota exhausted","type":"rate_limit_error"}}"#)
            })
            .await;
        env.add_connection("conn-1", "deepseek", "Only Account", &throttled, "sk-one")
            .await;
        // Park the only account so the next request finds nothing selectable.
        env.park_until("conn-1", 5, 1, "quota exhausted");
        let res = env
            .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
            .await;
        assert_ne!(
            res.status, 200,
            "expected the request to fail with force fallback off, got 200: {}",
            res.trunc()
        );
        assert_eq!(throttled.count(), 0, "parked upstream received requests");
    }
    // toggle on serves the soonest to reset
    {
        let env = Env::new();
        let later = env.upstream(|_| chat_completion()).await;
        let sooner = env.upstream(|_| chat_completion()).await;
        env.add_connection_priority("conn-later", "deepseek", "Long Cooldown", &later, "sk-later", 1)
            .await;
        env.add_connection_priority("conn-sooner", "deepseek", "Short Cooldown", &sooner, "sk-sooner", 2)
            .await;
        // Priority order puts the LONGER cooldown first, so serving the second account proves the
        // choice is by remaining cooldown, not list order.
        env.park_until("conn-later", 10, 1, "quota exhausted");
        env.park_until("conn-sooner", 2, 1, "quota exhausted");
        env.repo
            .update_settings_raw(&object(json!({"forceFallback": true})))
            .expect("enable force fallback");
        let res = env
            .post("/v1/chat/completions", &chat_body("deepseek/deepseek-chat", false))
            .await;
        assert_eq!(
            res.status, 200,
            "POST /v1/chat/completions, want 200 with force fallback on (body: {})",
            res.trunc()
        );
        assert_eq!(sooner.count(), 1, "soonest-to-reset upstream requests");
        assert_eq!(later.count(), 0, "longer-cooldown upstream requests");
    }
}

/// A Vertex-Anthropic stand-in: rejects a Gemini body whose `functionCall` lacks an id, with
/// the exact 400 the issue reports (`messages.1.content.0.tool_use.id: Field required`).
fn vertex_claude_reply(req: &UpReq) -> Reply {
    let probe = req.json();
    for (i, content) in probe["request"]["contents"].as_array().into_iter().flatten().enumerate() {
        for (j, part) in content["parts"].as_array().into_iter().flatten().enumerate() {
            let call = &part["functionCall"];
            if call.is_object() && call["id"].as_str().unwrap_or_default().is_empty() {
                let message = format!("messages.{i}.content.{j}.tool_use.id: Field required");
                return Reply::json(
                    400,
                    &json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}})
                        .to_string(),
                );
            }
        }
    }
    gemini_ok()
}

// go: internal/integration/gemini_tool_id_178_test.go::TestAntigravityClaudeToolHistoryCarriesIDs
#[tokio::test]
async fn go_antigravity_claude_tool_history_carries_ids() {
    let env = Env::new();
    let up = env.upstream(vertex_claude_reply).await;
    add_antigravity_connection(&env, &up);

    let body = json!({
        "model": "antigravity/claude-opus-4-6-thinking",
        "messages": [
            {"role": "user", "content": "List files."},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "call_abc123", "type": "function",
                 "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}},
            ]},
            {"role": "tool", "tool_call_id": "call_abc123", "content": "file1.txt"},
            {"role": "user", "content": "How many files?"},
        ],
    });
    let res = env.post("/v1/chat/completions", &body).await;
    assert_eq!(res.status, 200, "POST /v1/chat/completions (body: {})", res.trunc());

    let sent = up.last().text();
    assert!(!sent.contains("tool_use.id"), "upstream rejected the tool history: {sent}");
    // The response must answer the call by the same id, or Vertex cannot pair the two blocks
    // even though both now carry one.
    let appearances = sent.matches("\"call_abc123\"").count();
    assert_eq!(
        appearances, 2,
        "id appears {appearances} times in the upstream body, want 2 (one per call/response pair):\n{sent}"
    );
    assert!(!sent.contains("__ts__"), "thought-signature transport suffix leaked to the wire:\n{sent}");
}

// go: internal/integration/gemini_tool_id_178_test.go::TestAntigravityComboDoesNotFallThroughOnToolHistory
#[tokio::test]
async fn go_antigravity_combo_does_not_fall_through_on_tool_history() {
    let env = Env::new();
    let up = env.upstream(vertex_claude_reply).await;
    add_antigravity_connection(&env, &up);
    env.add_combo("combo-178", "Claude Tooling", &["antigravity/claude-opus-4-6-thinking"]);

    let body = json!({
        "model": "Claude Tooling",
        "messages": [
            {"role": "user", "content": "List files."},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "call_abc123", "type": "function",
                 "function": {"name": "bash", "arguments": "{\"command\":\"ls\"}"}},
            ]},
            {"role": "tool", "tool_call_id": "call_abc123", "content": "file1.txt"},
        ],
    });
    let res = env.post("/v1/chat/completions", &body).await;
    assert_eq!(res.status, 200, "combo POST (body: {})", res.trunc());
    assert_eq!(
        up.count(),
        1,
        "upstream saw {} requests, want exactly 1: a fall-through would mean the combo skipped Claude",
        up.count()
    );
}

/// A custom provider node whose prefix pins a request to one of its two accounts: the account at
/// priority 1 answers first, the priority-2 account is the rest of the node's rotation.
fn seed_pinned_node(env: &Env, prefix: &str, pinned_url: &str, healthy_url: &str) -> String {
    let node_id = format!("openai-compatible-chat-{prefix}");
    env.add_node(
        &node_id,
        "openai-compatible",
        &format!("Pinned {prefix}"),
        json!({"prefix": prefix, "apiType": "chat"}),
    );
    for (id, name, key, url, priority) in [
        (format!("conn-pinned-{prefix}"), "Pinned Account", "sk-pinned", pinned_url, 1),
        (format!("conn-healthy-{prefix}"), "Healthy Account", "sk-healthy", healthy_url, 2),
    ] {
        env.repo
            .create_provider_connection(
                &id,
                &node_id,
                "apikey",
                name,
                Some(priority),
                &object(json!({"apiKey": key, "baseUrl": format!("{url}/chat/completions")})),
            )
            .expect("create connection");
    }
    node_id
}

// go: internal/integration/pinned_failover_test.go::TestProviderNodePrefixFailureWalksRotation
#[tokio::test]
async fn go_provider_node_prefix_failure_walks_rotation() {
    for (name, status) in [("429 rate limit", 429u16), ("500 upstream fault", 500)] {
        let env = Env::new();
        let pinned = env
            .upstream(move |_| {
                Reply::json(status, r#"{"error":{"message":"upstream refused","type":"upstream_error"}}"#)
            })
            .await;
        let healthy = env.upstream(|_| chat_completion()).await;
        let node_id = seed_pinned_node(&env, "pin", &pinned.url, &healthy.url);

        let res = env
            .post("/v1/chat/completions", &chat_body("pin/deepseek-chat", false))
            .await;
        assert_eq!(
            res.status, 200,
            "{name}: POST through {node_id}, want 200 after rotating to the node's next account (body: {})",
            res.trunc()
        );
        assert_eq!(pinned.count(), 1, "{name}: pinned upstream requests");
        assert_eq!(
            healthy.count(),
            1,
            "{name}: healthy upstream requests: the pin must not end the turn"
        );
        // The node prefix routes the request; the upstream only knows the bare model id.
        assert_eq!(healthy.last().model(), "deepseek-chat", "{name}: upstream model behind the node prefix");
    }
}

// go: internal/integration/pinned_failover_test.go::TestProviderNodePrefixTransportFailureWalksRotation
#[tokio::test]
async fn go_provider_node_prefix_transport_failure_walks_rotation() {
    let env = Env::new();
    let healthy = env.upstream(|_| chat_completion()).await;
    // A bound-then-closed loopback port refuses the dial deterministically: no upstream response
    // is behind the failure and nothing could have recorded a request.
    let dead_url = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind dead port");
        format!("http://{}", listener.local_addr().expect("dead port address"))
    };
    assert!(
        std::net::TcpStream::connect(dead_url.trim_start_matches("http://")).is_err(),
        "the pinned account's port must refuse the dial"
    );
    let node_id = seed_pinned_node(&env, "pindead", &dead_url, &healthy.url);

    let res = env
        .post("/v1/chat/completions", &chat_body("pindead/deepseek-chat", false))
        .await;
    assert_eq!(
        res.status, 200,
        "POST through {node_id} after the refused dial (body: {})",
        res.trunc()
    );
    assert_eq!(
        healthy.count(),
        1,
        "healthy upstream requests: a transport failure must not end the turn"
    );
}

/// A chat request whose current turn carries an image, which arms the capacity adapter pool.
fn image_body(model: &str) -> Value {
    json!({
        "model": model,
        "stream": false,
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "what is in this picture?"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}},
            ],
        }],
    })
}

fn provider_prefs_body(model: &str, prefs: Value) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": "Summarize the Go memory model."}],
        "stream": false,
        "provider": prefs,
    })
}

// go: internal/integration/provider_prefs_round3_test.go::TestProviderPreferencesCoverTheCapacityAdapter
#[tokio::test]
async fn go_provider_preferences_cover_the_capacity_adapter() {
    let env = Env::new();
    let own = env.upstream(|_| chat_completion()).await;
    let pool = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "Text Only Account", &own, "sk-own")
        .await;
    env.add_connection("conn-pool", "openai", "Pool Vision Account", &pool, "sk-pool")
        .await;
    env.add_combo(
        "combo-1",
        "text-only-duo",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );
    // Arm the vision pool (the default entry enables the pool with an empty list, which injects
    // nothing) with a vision-capable model on a provider outside the combo.
    env.repo
        .update_settings_raw(&object(json!({
            "capacityAdapter": {"vision": {"enabled": true, "models": ["openai/gpt-4o"]}},
        })))
        .expect("arm capacity adapter pool");

    // Steer the pool's provider away and send a request only the pool can serve. The adapter
    // still injects it, and the filter must drop it.
    let mut steered = image_body("text-only-duo");
    steered["provider"] = json!({"ignore": ["openai"]});
    let res = env.post("/v1/chat/completions", &steered).await;
    assert_eq!(
        res.status, 200,
        "POST with the pool provider excluded, want 200 from the combo's own members (body: {})",
        res.trunc()
    );
    assert_eq!(
        pool.count(),
        0,
        "excluded pool upstream received requests: the adapter injection bypassed the steer"
    );
    assert_eq!(own.count(), 1, "combo member upstream requests");

    // The same request with no steer still uses the pool: the filter is the steer's, not the
    // feature's, so an unsteered request is unchanged.
    let res = env.post("/v1/chat/completions", &image_body("text-only-duo")).await;
    assert_eq!(res.status, 200, "unsteered image POST (body: {})", res.trunc());
    assert_eq!(pool.count(), 1, "unsteered request did not use the capacity pool");
}

// go: internal/integration/provider_prefs_round3_test.go::TestProviderPreferencesOrderBeatsTheComboStrategy
#[tokio::test]
async fn go_provider_preferences_order_beats_the_combo_strategy() {
    let env = Env::new();
    let deepseek = env.upstream(|_| chat_completion()).await;
    let groq = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Account", &deepseek, "sk-deepseek")
        .await;
    env.add_connection("conn-groq", "groq", "Groq Account", &groq, "sk-groq")
        .await;
    // Round-robin directly (add_combo hardcodes fallback): the strategy's own ranking is applied
    // before the steer's reorder.
    let encoded = serde_json::to_string(&["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"])
        .expect("encode combo models");
    env.repo
        .create_combo("combo-1", "rotating", Some("llm"), &encoded, "", "round-robin")
        .expect("create round-robin combo");

    for i in 0..3 {
        let res = env
            .post(
                "/v1/chat/completions",
                &provider_prefs_body("rotating", json!({"order": ["groq"]})),
            )
            .await;
        assert_eq!(res.status, 200, "POST {i} (body: {})", res.trunc());
    }
    assert_eq!(
        groq.count(),
        3,
        "ordered provider requests over 3 turns: the strategy's rotation overrode the request order"
    );
    assert_eq!(
        deepseek.count(),
        0,
        "non-listed provider requests while the ordered provider was healthy"
    );
}

// go: internal/integration/provider_prefs_round3_test.go::TestProviderPreferencesOnTheResponsesLane
#[tokio::test]
async fn go_provider_preferences_on_the_responses_lane() {
    let env = Env::new();
    let excluded = env.upstream(|_| chat_completion()).await;
    let kept = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "DeepSeek Account", &excluded, "sk-deepseek")
        .await;
    env.add_connection("conn-groq", "groq", "Groq Account", &kept, "sk-groq")
        .await;
    env.add_combo(
        "combo-1",
        "resilient",
        &["deepseek/deepseek-chat", "groq/llama-3.3-70b-versatile"],
    );

    let res = env
        .post(
            "/v1/responses",
            &json!({
                "model": "resilient",
                "stream": false,
                "input": "Summarize the Go memory model.",
                "provider": {"ignore": ["deepseek"]},
            }),
        )
        .await;
    assert_eq!(res.status, 200, "POST /v1/responses with a steer (body: {})", res.trunc());
    assert_eq!(excluded.count(), 0, "excluded upstream requests on the responses lane");
    assert_eq!(kept.count(), 1, "kept upstream requests");
    let sent = kept.last().text();
    assert!(
        !sent.contains("provider"),
        "forwarded body carries the client-only provider field: {sent}"
    );

    // And the fail-closed half on this lane: a steer that excludes the only provider is a 400,
    // never a silent route to the excluded one.
    let res = env
        .post(
            "/v1/responses",
            &json!({
                "model": "deepseek/deepseek-chat",
                "stream": false,
                "input": "hi",
                "provider": {"only": ["groq"]},
            }),
        )
        .await;
    assert_eq!(
        res.status, 400,
        "responses POST with an excluded single provider (body: {})",
        res.trunc()
    );
}

// go: internal/integration/provider_prefs_round3_test.go::TestProviderPreferencesCoverFallbackCombos
#[tokio::test]
async fn go_provider_preferences_cover_fallback_combos() {
    let env = Env::new();
    let primary = env
        .upstream(|_| Reply::json(503, r#"{"error":{"message":"primary down","type":"server_error"}}"#))
        .await;
    let fallback = env.upstream(|_| chat_completion()).await;
    env.add_connection("conn-deepseek", "deepseek", "Primary Account", &primary, "sk-deepseek")
        .await;
    env.add_connection("conn-openai", "openai", "Fallback Account", &fallback, "sk-openai")
        .await;
    env.add_combo("combo-p", "primary-combo", &["deepseek/deepseek-chat"]);
    env.add_combo("combo-f", "fallback-combo", &["openai/gpt-4o"]);
    busbar_db::settings::set_combo_strategy(
        &env.db,
        "primary-combo",
        &busbar_db::settings::ComboStrategy {
            strategy: "fallback".into(),
            fallback_combos: vec!["fallback-combo".into()],
            ..Default::default()
        },
    )
    .expect("set combo strategy");

    // Control: unsteered, the primary fails and the fallback serves.
    let res = env
        .post("/v1/chat/completions", &chat_body("primary-combo", false))
        .await;
    assert_eq!(
        res.status, 200,
        "unsteered request, want 200 from the fallback combo (body: {})",
        res.trunc()
    );
    assert_eq!(fallback.count(), 1, "fallback upstream requests");

    // Steered: the fallback's only provider is excluded, so the fallback combo is skipped and the
    // request ends in the primary's failure, never served by the excluded provider. The terminal
    // status is the combo's failure mapping; the invariant is that it is a failure.
    let res = env
        .post(
            "/v1/chat/completions",
            &provider_prefs_body("primary-combo", json!({"ignore": ["openai"]})),
        )
        .await;
    assert_ne!(
        res.status, 200,
        "steered request was served (200): the fallback combo bypassed the steer (body: {})",
        res.trunc()
    );
    assert_eq!(
        fallback.count(),
        1,
        "excluded fallback upstream requests in total: the fallback combo bypassed the steer"
    );
}

// go: internal/integration/qoder_checkin_test.go::TestQoderCheckinsEndpoint
#[tokio::test]
async fn go_qoder_checkins_endpoint() {
    let env = Env::new();
    let res = env.get("/api/qoder/checkins").await;
    assert_eq!(res.status, 200, "body = {}", res.trunc());
    let body = res.json();
    assert!(
        body["checkins"].as_array().is_none_or(Vec::is_empty),
        "expected no stored check-ins on a fresh gateway, got {}",
        body["checkins"]
    );
}

// go: internal/integration/relay_deploy_test.go::TestRelayDeployRoutesAcceptDashboardSession
#[tokio::test]
async fn go_relay_deploy_routes_accept_dashboard_session() {
    let env = Env::new();
    env.repo
        .update_settings_raw(&object(json!({"requireLogin": true})))
        .expect("set requireLogin");
    let session = busbar_auth::sign_session(
        &env.state.auth.jwt_secret,
        std::time::SystemTime::now(),
        busbar_auth::TOKEN_TTL,
        0,
        "",
    )
    .expect("sign session token");
    let cookie = format!("{}={session}", busbar_auth::COOKIE_NAME);

    // `want` is the handler's own message for an empty payload, proving the request got past the
    // auth guard and into the handler.
    let cases = [
        // Deno's handler checks the org domain before the token, same order as upstream.
        ("deno", "/api/proxy-pools/deno-deploy", "Organization domain is required"),
        ("vercel", "/api/proxy-pools/vercel-deploy", "Vercel API token is required"),
        (
            "cloudflare",
            "/api/proxy-pools/cloudflare-deploy",
            "Cloudflare Account ID and API Token are required",
        ),
        // Netlify has a single credential.
        ("netlify", "/api/proxy-pools/netlify-deploy", "Netlify API token is required"),
    ];
    for (name, path, want_missing_field) in cases {
        let res = env
            .req(axum::http::Method::POST, path)
            .json(&json!({}))
            .api_key("")
            .header("Cookie", &cookie)
            .send()
            .await;
        assert_eq!(
            res.status, 400,
            "{name} with a dashboard session cookie: POST {path}, want 400 from the handler's own validation (body: {})",
            res.trunc()
        );
        assert_eq!(res.error_message(), want_missing_field, "{name}: POST {path} message");

        let res = env
            .req(axum::http::Method::POST, path)
            .json(&json!({}))
            .no_auth()
            .send()
            .await;
        assert_eq!(
            res.status, 401,
            "{name} rejects an anonymous caller: POST {path} without credentials (body: {})",
            res.trunc()
        );
    }
}

// go: internal/integration/relay_deploy_test.go::TestRelayDeployRoutesRejectEngineKeyOnEmptyToken
#[tokio::test]
async fn go_relay_deploy_routes_reject_engine_key_on_empty_token() {
    let env = Env::new();
    env.repo
        .update_settings_raw(&object(json!({"requireLogin": true})))
        .expect("set requireLogin");
    let res = env.post("/api/proxy-pools/deno-deploy", &json!({})).await;
    assert_eq!(
        res.status, 400,
        "POST /api/proxy-pools/deno-deploy with the client api key (body: {})",
        res.trunc()
    );
    assert_eq!(
        res.error_message(),
        "Organization domain is required",
        "want the handler's own validation"
    );
}

/// The newest stored request-detail payload.
async fn latest_request_detail(env: &Env) -> String {
    env.flush_usage().await;
    env.db
        .with(|connection| {
            connection
                .query_row(
                    "SELECT CAST(data AS TEXT) FROM requestDetails ORDER BY rowid DESC LIMIT 1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .map_err(|error| busbar_db::Error::Db(error.to_string()))
        })
        .expect("read the stored request detail")
}

// go: internal/integration/request_detail_secrets_test.go::TestRequestDetailsMaskPastedCredentials
#[tokio::test]
async fn go_request_details_mask_pasted_credentials() {
    let (env, _up) = Env::provider().await;
    env.keep_request_details();
    // Assembled from two literals so the file never carries a whole credential shape: push
    // protection reads a test fixture exactly as a live key.
    let key = format!("sk-{}", "proj1234567890abcdefghijklmnop");
    let body = json!({
        "model": "deepseek/deepseek-chat",
        "stream": false,
        "messages": [{"role": "user", "content": format!("Deploy with this key: {key} and nothing else.")}],
    });
    let res = env.post("/v1/chat/completions", &body).await;
    assert_eq!(res.status, 200, "POST /v1/chat/completions (body: {})", res.trunc());

    let data = latest_request_detail(&env).await;
    assert!(
        !data.contains(&key),
        "requestDetails stored the pasted credential in the clear: {data}"
    );
    assert!(
        data.contains("[REDACTED]"),
        "requestDetails carries no mask where the credential was: {data}"
    );
    // The row is still a diagnostics row: everything that is not a credential survives the mask.
    for want in ["deepseek-chat", "Deploy with this key:", "conn-deepseek", "DeepSeek Integration"] {
        assert!(data.contains(want), "requestDetails lost {want:?}: {data}");
    }
}

// go: internal/integration/request_detail_secrets_test.go::TestFailedRequestDetailsMaskPastedCredentials
#[tokio::test]
async fn go_failed_request_details_mask_pasted_credentials() {
    let env = Env::new();
    env.keep_request_details();
    let failing = env
        .upstream(|_| Reply::json(500, r#"{"error":{"message":"upstream exploded","type":"server_error"}}"#))
        .await;
    env.add_connection("conn-fail", "deepseek", "DeepSeek Account", &failing, "sk-upstream")
        .await;
    let key = format!("sk-{}", "ant-api03-1234567890abcdefghijklmnop");
    let body = json!({
        "model": "deepseek/deepseek-chat",
        "stream": false,
        "messages": [{"role": "user", "content": format!("Authorization: Bearer {key}")}],
    });
    let res = env.post("/v1/chat/completions", &body).await;
    assert_eq!(res.status, 500, "POST /v1/chat/completions (body: {})", res.trunc());

    let data = latest_request_detail(&env).await;
    assert!(
        !data.contains(&key),
        "failure requestDetails stored the pasted credential in the clear: {data}"
    );
}

/// One compression run, written the way the live pipeline does.
fn seed_compression_run(env: &Env, provider: &str, mode: &str, tokens_saved: i64, original: i64) {
    let record = busbar_db::usage::CompressionAnalyticsRecord {
        timestamp: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        provider: provider.into(),
        model: "deepseek-chat".into(),
        mode: mode.into(),
        original_tokens: original,
        compressed_tokens: original - tokens_saved,
        tokens_saved,
        duration_ms: 12,
        request_id: format!("req-{provider}-{mode}"),
        actual_prompt_tokens: original - tokens_saved,
        actual_completion_tokens: 5,
        actual_total_tokens: original - tokens_saved + 5,
        ..Default::default()
    };
    env.repo
        .insert_compression_analytics(&record, &|_, _| None)
        .unwrap_or_else(|error| panic!("seed compression run {provider}/{mode}: {error}"));
}

// go: internal/integration/usage_sections_test.go::TestUsageSectionsServeTheirOwnAnalytics
#[tokio::test]
async fn go_usage_sections_serve_their_own_analytics() {
    let (env, _up) = Env::provider().await;
    seed_compression_run(&env, "deepseek", "rtk", 400, 1000);

    // cache section loads the stats the view renders
    let res = env.get("/api/cache?trendHours=24").await;
    assert_eq!(res.status, 200, "GET /api/cache (body: {})", res.trunc());
    let cache = res.json();
    // A null promptCache leaves every Cache section card reading 0, which is indistinguishable
    // from "no caching happened".
    assert!(
        !cache["promptCache"].is_null(),
        "promptCache is null, so the Cache section has nothing to render"
    );
    assert!(
        !cache["promptCache"]["byProvider"].is_null(),
        "promptCache.byProvider is null, so the provider breakdown table cannot render"
    );

    // cache section honours the trend window it is asked for: 12h/24h/48h/72h are each served
    for hours in ["12", "24", "48", "72"] {
        let res = env.get(&format!("/api/cache?trendHours={hours}")).await;
        assert_eq!(res.status, 200, "GET /api/cache?trendHours={hours} (body: {})", res.trunc());
    }

    // cache entries endpoint paginates
    let res = env
        .get("/api/cache/entries?page=1&limit=10&sortBy=created_at&sortOrder=desc")
        .await;
    assert_eq!(res.status, 200, "GET /api/cache/entries (body: {})", res.trunc());
    let page = res.json();
    assert!(
        page["pagination"]["page"] == 1 && page["pagination"]["limit"] == 10,
        "pagination = {}, want page 1 and limit 10",
        page["pagination"]
    );
    assert!(
        !page["entries"].is_null(),
        "entries is null, so the cached-entries table cannot render"
    );

    // compression section reports the seeded run
    let res = env.get("/api/analytics/compression?since=24h").await;
    assert_eq!(res.status, 200, "GET /api/analytics/compression (body: {})", res.trunc());
    let summary = res.json();
    assert_eq!(summary["totalRequests"], 1, "totalRequests, want the 1 seeded run");
    assert_eq!(
        summary["byMode"]["rtk"]["count"], 1,
        "byMode[rtk].count (byMode = {})",
        summary["byMode"]
    );
    assert_eq!(
        summary["byProvider"]["deepseek"]["count"], 1,
        "byProvider[deepseek].count (byProvider = {})",
        summary["byProvider"]
    );

    // compression serves every window its dropdown offers: an unknown window answers with the 24h
    // default, so the only way to catch a dropped option is to require the seeded run back.
    for since in ["24h", "7d", "30d", "all"] {
        let res = env.get(&format!("/api/analytics/compression?since={since}")).await;
        assert_eq!(
            res.status, 200,
            "GET /api/analytics/compression?since={since} (body: {})",
            res.trunc()
        );
        assert_eq!(
            res.json()["totalRequests"], 1,
            "since={since} reported the wrong run count, want the 1 seeded run"
        );
    }

    // usage sections have their own browser paths. requireLogin is switched off so the request is
    // answered with the shell itself: with login on, every /dashboard path answers 302 to /login
    // whether or not a route exists, and the check would pass vacuously.
    env.repo
        .update_settings_raw(&object(json!({"requireLogin": false})))
        .expect("disable requireLogin");
    for path in ["/dashboard/usage", "/dashboard/usage/cache", "/dashboard/usage/compression"] {
        let res = env.req(axum::http::Method::GET, path).no_auth().send().await;
        assert_eq!(res.status, 200, "GET {path}, want 200 (the SPA shell) (body: {})", res.trunc());
        let content_type = res.header("content-type");
        assert!(
            content_type.contains("text/html"),
            "GET {path} Content-Type = {content_type:?}, want the SPA shell"
        );
    }

    // paths from before the move still serve the shell: a tab left open across the upgrade must
    // not 404.
    for path in ["/dashboard/cache", "/dashboard/analytics/compression"] {
        let res = env.req(axum::http::Method::GET, path).no_auth().send().await;
        assert_eq!(res.status, 200, "GET {path}, want 200 (the SPA shell) (body: {})", res.trunc());
    }

    // overview stats endpoint still backs the Usage page
    for period in ["today", "24h", "7d", "all", "14d", "12h"] {
        let res = env.get(&format!("/api/usage/stats?period={period}")).await;
        assert_eq!(
            res.status, 200,
            "GET /api/usage/stats?period={period} (body: {})",
            res.trunc()
        );
    }
    let stats = env.get("/api/usage/stats?period=all").await.json();
    assert!(
        stats.get("byProvider").is_some(),
        "usage stats payload has no byProvider bucket (keys: {stats})"
    );
}
