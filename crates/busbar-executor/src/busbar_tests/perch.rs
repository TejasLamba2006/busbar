//! Perch (`perch.js`, `tests/unit/perch-provider.test.js`): turn ticket, `model-call` envelope, event stream.
use busbar_core::ClientFormat;
use serde_json::{Value, json};

use super::*;
use crate::go_tests::support::{Reply, mock};

fn events(events: &[Value]) -> Reply {
    let body: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
    Reply::new(200, body).header("content-type", "text/event-stream")
}

fn ticket(id: &str) -> Reply {
    let expires = (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
    Reply::new(200, json!({"ok": true, "ticket": format!("T-{id}"), "ticketId": id, "runId": format!("run-{id}"), "expiresAt": expires}).to_string())
        .header("content-type", "application/json")
}

fn perch(client: ClientFormat, stream: bool, token: &str, model: &str, base: &str) -> ExecRequest {
    let mut request = request("perch", model, client, stream, base);
    request.credential = token.into();
    request.auth_type = "oauth".into();
    request
}

fn text_turn() -> Reply {
    events(&[
        json!({"type": "reasoning_delta", "text": "think"}),
        json!({"type": "answer_delta", "text": "Hel"}),
        json!({"type": "answer_delta", "text": "lo"}),
        json!({"type": "done", "ok": true, "usage": {"inputTokens": 10, "outputTokens": 4}}),
    ])
}

#[tokio::test]
async fn a_call_takes_a_ticket_and_wraps_the_body() {
    for (n, stream) in [false, true].into_iter().enumerate() {
        let upstream = mock(|_, seen| if seen.path.ends_with("/turn-ticket") { ticket("a") } else { text_turn() }).await;
        let token = format!("tok-wrap-{n}");
        let mut request = perch(ClientFormat::Chat, stream, &token, "claude-opus-5.5", &upstream.url);
        request.body = json!({"model": "claude-opus-5.5", "stream": stream, "max_tokens": 50, "temperature": 0.2, "tool_choice": "auto",
            "messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": "f"}}]});
        let (status, answer) = outcome(crate::registry::executor_for("perch").execute(request).await).await;
        assert_eq!(status, 200, "{answer}");
        let seen = upstream.requests();
        assert_eq!(seen.len(), 2, "one ticket, one call");
        let (minted, call) = (&seen[0], &seen[1]);
        assert_eq!(minted.path, "/api/perch-terminal/turn-ticket");
        assert_eq!(minted.json(), json!({"surface": "cli", "profile": "standard", "ticketClient": 2}));
        for sent in [minted, call] {
            assert_eq!(sent.header("authorization"), format!("Bearer {token}"));
            assert!(sent.header("user-agent").starts_with("perchai-cli/"));
            assert_eq!(sent.header("x-perch-locale"), "en");
        }
        assert_eq!(call.path, "/api/perch-terminal/model-call");
        assert_eq!(call.header("x-perch-turn-ticket"), "T-a");
        assert_eq!(call.header("accept"), "text/event-stream");
        let body = call.json();
        assert_eq!(body["runId"], "run-a");
        assert_eq!(body["lane"], "chat");
        assert_eq!(body["clientSurface"], "cli");
        assert_eq!(body["strictManual"], true);
        assert_eq!(body["manualModelOptionId"], "anthropic-claude-opus-5-5", "the server option id, not the picker key");
        assert_eq!(body["request"], json!({"messages": [{"role": "user", "content": "hi"}], "tools": [{"type": "function", "function": {"name": "f"}}], "maxOutputTokens": 50, "temperature": 0.2, "toolChoice": "auto"}));
        assert!(answer.contains("Hello") || (answer.contains("Hel") && answer.contains("lo")), "{answer}");
        if !stream {
            let document: Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(document["choices"][0]["message"]["content"], "Hello");
            assert_eq!(document["usage"]["prompt_tokens"], 10);
        }
    }
}

#[tokio::test]
async fn auto_sends_no_option_and_a_live_ticket_is_reused() {
    let upstream = mock(|_, seen| if seen.path.ends_with("/turn-ticket") { ticket("b") } else { text_turn() }).await;
    for _ in 0..2 {
        let request = perch(ClientFormat::Chat, true, "tok-reuse", "auto", &upstream.url);
        let (status, answer) = outcome(crate::registry::executor_for("perch").execute(request).await).await;
        assert_eq!(status, 200, "{answer}");
    }
    let seen = upstream.requests();
    assert_eq!(seen.iter().filter(|r| r.path.ends_with("/turn-ticket")).count(), 1, "second call reuses the ticket");
    let body = seen.last().unwrap().json();
    assert_eq!(body["strictManual"], false);
    assert!(body.get("manualModelOptionId").is_none());
}

#[tokio::test]
async fn tool_snapshots_become_argument_deltas_and_reach_a_messages_client() {
    let upstream = mock(|_, seen| {
        if seen.path.ends_with("/turn-ticket") {
            return ticket("c");
        }
        events(&[
            json!({"type": "tool_call_delta", "toolCalls": [{"id": "t1", "name": "lookup", "arguments": "{\"pa"}]}),
            json!({"type": "tool_call_delta", "toolCalls": [{"id": "t1", "name": "lookup", "arguments": "{\"path\":\"a\"}"}]}),
            json!({"type": "done", "ok": true, "toolCalls": [{"id": "t1", "name": "lookup", "arguments": "{\"path\":\"a\"}"}], "usage": {"inputTokens": 3, "outputTokens": 2}}),
        ])
    })
    .await;
    let request = perch(ClientFormat::Chat, true, "tok-tools", "gpt-6.1-sol", &upstream.url);
    let (status, answer) = outcome(crate::registry::executor_for("perch").execute(request).await).await;
    assert_eq!(status, 200, "{answer}");
    let arguments: String = answer
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line.strip_prefix("data: ")?).ok())
        .flat_map(|chunk| chunk["choices"][0]["delta"]["tool_calls"].as_array().cloned().unwrap_or_default())
        .filter_map(|call| call["function"]["arguments"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(arguments, "{\"path\":\"a\"}");
    assert!(answer.contains("\"finish_reason\":\"tool_calls\""), "{answer}");

    let request = perch(ClientFormat::Claude, false, "tok-tools", "gpt-6.1-sol", &upstream.url);
    let (status, answer) = outcome(crate::registry::executor_for("perch").execute(request).await).await;
    assert_eq!(status, 200, "{answer}");
    let document: Value = serde_json::from_str(&answer).unwrap();
    assert_eq!(document["content"][0]["type"], "tool_use");
    assert_eq!(document["content"][0]["input"], json!({"path": "a"}));
}

#[tokio::test]
async fn a_spent_promo_is_never_billed_silently() {
    let upstream = mock(|_, seen| {
        if seen.path.ends_with("/turn-ticket") {
            return ticket("d");
        }
        events(&[json!({"type": "done", "ok": false, "errorCode": "promo_overflow_decision", "error": "x"})])
    })
    .await;
    let request = perch(ClientFormat::Chat, true, "tok-promo", "promo-model", &upstream.url);
    let (_, answer) = outcome(crate::registry::executor_for("perch").execute(request).await).await;
    assert!(answer.contains("free promo limit reached"), "{answer}");
    assert_eq!(upstream.requests().last().unwrap().json().get("promoOverflowAccepted"), None);
}

#[tokio::test]
async fn upstream_errors_reach_the_client() {
    // The model call refuses.
    let upstream = mock(|_, seen| if seen.path.ends_with("/turn-ticket") { ticket("e") } else { Reply::new(402, r#"{"error":"plan_model_blocked"}"#).header("content-type", "application/json") }).await;
    let request = perch(ClientFormat::Chat, false, "tok-err", "kimi-3", &upstream.url);
    let (status, body) = outcome(crate::registry::executor_for("perch").execute(request).await).await;
    assert_eq!(status, 402);
    assert!(body.contains("[perch] plan_model_blocked"), "{body}");

    // The turn limit is the ticket's answer.
    let upstream = mock(|_, _| Reply::new(429, r#"{"error":"slow down","errorCode":"turn_rate_limited"}"#).header("content-type", "application/json")).await;
    let request = perch(ClientFormat::Chat, false, "tok-limit", "kimi-3", &upstream.url);
    let (status, body) = outcome(crate::registry::executor_for("perch").execute(request).await).await;
    assert_eq!(status, 429);
    assert!(body.contains("slow down") && body.contains("turn_rate_limited"), "{body}");

    // A session that expired.
    let upstream = mock(|_, _| Reply::new(401, "{}").header("content-type", "application/json")).await;
    let request = perch(ClientFormat::Chat, false, "tok-expired", "kimi-3", &upstream.url);
    let (status, body) = outcome(crate::registry::executor_for("perch").execute(request).await).await;
    assert_eq!(status, 401);
    assert!(body.contains("Sign in again"), "{body}");
}

#[tokio::test]
async fn a_rejected_ticket_is_replaced_once() {
    let upstream = mock(|n, seen| {
        if seen.path.ends_with("/turn-ticket") {
            return ticket(if n == 1 { "old" } else { "new" });
        }
        if seen.header("x-perch-turn-ticket") == "T-old" {
            return Reply::new(403, r#"{"error":"revoked"}"#).header("content-type", "application/json");
        }
        text_turn()
    })
    .await;
    let request = perch(ClientFormat::Chat, true, "tok-revoked", "kimi-3", &upstream.url);
    let (status, answer) = outcome(crate::registry::executor_for("perch").execute(request).await).await;
    assert_eq!(status, 200, "{answer}");
    let seen = upstream.requests();
    assert_eq!(seen.last().unwrap().header("x-perch-turn-ticket"), "T-new");
    assert_eq!(seen.last().unwrap().json()["runId"], "run-new");
}
