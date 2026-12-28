use std::sync::{Arc, Mutex};

use super::{
    GoogleAiPlanExecutor, PACKED_SIGNATURE_PREFIX, SKIP_THOUGHT_SIGNATURE, gemini_to_interactions,
    is_real_signature, unpack_signature,
};
use crate::{
    ExecBody, Executor, Upstream,
    providers::test_support::{MockReq, MockResp, spawn_mock},
};
use serde_json::{Value, json};

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanGeminiToInteractionsRequest
#[test]
fn gemini_to_interactions_preserves_request_contract() {
    let body = json!({
        "systemInstruction":{"role":"user","parts":[{"text":"be terse"}]},
        "contents":[
            {"role":"user","parts":[{"text":"what is in this image"},{"inlineData":{"mimeType":"image/png","data":"AAA="}},{"fileData":{"mimeType":"application/pdf","fileUri":"https://example.com/a.pdf"}},{"inlineData":{"mimeType":"audio/ogg","data":"BBB="}}]},
            {"role":"model","parts":[{"text":"partial answer"},{"functionCall":{"id":"call_1","name":"lookup","args":{"q":"weather"}},"thoughtSignature":"gaip1:signed-thought-from-history:call-own-sig"}]},
            {"role":"user","parts":[{"functionResponse":{"id":"call_1","name":"lookup","response":{"result":{"result":"sunny"}}}}]}
        ],
        "tools":[{"functionDeclarations":[{"name":"lookup","description":"look it up","parameters":{"type":"object","properties":{"q":{"type":"string"}}}}]}],
        "toolConfig":{"functionCallingConfig":{"mode":"ANY","allowedFunctionNames":["lookup"]}},
        "generationConfig":{"thinkingConfig":{"thinkingLevel":"HIGH","includeThoughts":true},"maxOutputTokens":2048,"temperature":0.5,"topP":0.9,"stopSequences":["END"]}
    });
    let wire = gemini_to_interactions("gemini-4-hydrogen", &body).unwrap();
    assert_eq!(wire["model"], "gemini-4-hydrogen");
    assert_eq!(wire["store"], false);
    assert_eq!(wire["system_instruction"], "be terse");
    assert_eq!(wire["generation_config"]["thinking_level"], "high");
    assert_eq!(wire["generation_config"]["thinking_summaries"], "auto");
    assert_eq!(wire["generation_config"]["max_output_tokens"], 2048);
    assert_eq!(wire["generation_config"]["temperature"], 0.5);
    assert_eq!(wire["generation_config"]["top_p"], 0.9);
    assert_eq!(wire["generation_config"]["stop_sequences"], json!(["END"]));
    assert_eq!(
        wire["generation_config"]["tool_choice"]["allowed_tools"]["mode"],
        "any"
    );
    assert_eq!(
        wire["generation_config"]["tool_choice"]["allowed_tools"]["tools"],
        json!(["lookup"])
    );
    assert_eq!(wire["tools"][0]["type"], "function");
    assert_eq!(wire["tools"][0]["name"], "lookup");
    assert_eq!(wire["tools"][0]["description"], "look it up");
    let input = wire["input"].as_array().unwrap();
    assert_eq!(input.len(), 5);
    assert_eq!(input[0]["type"], "user_input");
    assert_eq!(
        input[0]["content"][0],
        json!({"type":"text","text":"what is in this image"})
    );
    assert_eq!(
        input[0]["content"][1],
        json!({"type":"image","mime_type":"image/png","data":"AAA="})
    );
    assert_eq!(
        input[0]["content"][2],
        json!({"type":"document","mime_type":"application/pdf","uri":"https://example.com/a.pdf"})
    );
    assert_eq!(
        input[0]["content"][3],
        json!({"type":"audio","mime_type":"audio/ogg","data":"BBB="})
    );
    assert_eq!(input[1]["type"], "thought");
    assert_eq!(input[1]["signature"], "signed-thought-from-history");
    assert!(input[1].get("summary").is_none());
    assert_eq!(input[2]["type"], "model_output");
    assert_eq!(input[2]["content"][0]["text"], "partial answer");
    assert_eq!(input[3]["type"], "function_call");
    assert_eq!(input[3]["id"], "call_1");
    assert_eq!(input[3]["name"], "lookup");
    assert_eq!(input[3]["arguments"], json!({"q":"weather"}));
    assert_eq!(input[3]["signature"], "call-own-sig");
    assert_eq!(input[4]["type"], "function_result");
    assert_eq!(input[4]["call_id"], "call_1");
    assert_eq!(input[4]["is_error"], false);
    assert_eq!(input[4]["result"], "sunny");
    assert_eq!(input.last().unwrap()["type"], "function_result");
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanMediaKinds
#[test]
fn google_plan_media_kinds_preserve_known_mime_types() {
    for (mime, expected) in [
        ("image/png", "image"),
        ("audio/ogg", "audio"),
        ("video/mp4", "video"),
        ("application/pdf", "document"),
        ("text/plain", "document"),
        ("", "document"),
    ] {
        let mime_input = if mime.is_empty() {
            "application/octet-stream"
        } else {
            mime
        };
        let body = json!({"contents":[{"role":"user","parts":[{"inlineData":{"mimeType":mime,"data":"AAA="}}]}]});
        let wire = gemini_to_interactions("gemini-4-hydrogen", &body).unwrap();
        assert_eq!(
            wire["input"][0]["content"][0]["type"], expected,
            "MIME {mime:?}"
        );
        assert_eq!(
            wire["input"][0]["content"][0]["mime_type"], mime_input,
            "MIME {mime:?}"
        );
    }
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanPackedSignatures
#[test]
fn packed_signatures_round_trip_and_reject_placeholders() {
    let packed = format!("{PACKED_SIGNATURE_PREFIX}t1,t2:own");
    let (thoughts, own) = unpack_signature(&packed);
    assert_eq!(thoughts, ["t1", "t2"]);
    assert_eq!(own, "own");
    assert_eq!(
        super::unpack_signature(SKIP_THOUGHT_SIGNATURE),
        (Vec::new(), "")
    );
    for signature in [
        SKIP_THOUGHT_SIGNATURE,
        busbar_translator::gemini::DEFAULT_THINKING_SIGNATURE,
        "",
        "gaip1:skip_thought_signature_validator:",
    ] {
        let (thoughts, own) = unpack_signature(signature);
        assert!(thoughts.is_empty() && own.is_empty(), "{signature}");
        assert!(!is_real_signature(signature), "{signature}");
    }
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanErrorClassification
#[tokio::test]
async fn google_plan_classifies_upstream_statuses_and_messages() {
    let cases = [
        (
            429,
            r#"{"error":{"message":"You breached your monthly allowance for third-party apps"}}"#,
            429,
            "reached your monthly Google AI Ultra plan allowance",
        ),
        (
            429,
            r#"{"error":{"message":"Quota exceeded","details":[{"@type":"type.googleapis.com/google.rpc.QuotaFailure","violations":[{"quotaId":"PerDay","quotaValue":"0"}]}]}}"#,
            400,
            "isn't available on the Google AI Ultra plan",
        ),
        (
            429,
            r#"{"error":{"message":"rate limit exceeded"}}"#,
            429,
            "Google is limiting requests right now",
        ),
        (
            403,
            r#"{"error":{"message":"Request had insufficient authentication scopes"}}"#,
            403,
            "access was not granted for this Google account",
        ),
        (
            403,
            r#"{"error":{"message":"Propagation of the new permission may take a few minutes"}}"#,
            503,
            "still enabling the Google AI Ultra plan",
        ),
        (
            403,
            r#"{"error":{"message":"permission denied"}}"#,
            403,
            "doesn't have an eligible Google AI Ultra plan",
        ),
        (
            400,
            r#"{"error":{"message":"gemini-4-neon is not supported for per-user quota"}}"#,
            400,
            "isn't available on the Google AI Ultra plan",
        ),
        (
            400,
            r#"{"error":{"message":"location is not supported"}}"#,
            400,
            "isn't available in your region",
        ),
        (
            401,
            r#"[{"error":{"code":401,"message":"token expired"}}]"#,
            401,
            "token expired",
        ),
        (
            429,
            r#"{"error":{"code":"RESOURCE_EXHAUSTED","message":"out of tokens"}}"#,
            429,
            "out of tokens",
        ),
    ];
    for (status, body, expected_status, expected_message) in cases {
        let base = spawn_mock(move |_| MockResp::json(status, body)).await;
        let response = GoogleAiPlanExecutor
            .execute(plan_request(
                &base,
                json!({"model":"gemini-4-hydrogen","contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
                true,
            ))
            .await
            .unwrap();
        assert_eq!(response.status, expected_status, "body: {body}");
        let ExecBody::Buffered(body) = response.body else {
            panic!("expected classified refusal")
        };
        let parsed: Value = serde_json::from_slice(&body).unwrap();
        assert!(
            parsed["error"]["message"]
                .as_str()
                .unwrap()
                .contains(expected_message),
            "{parsed}"
        );
    }
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanRetriesTheProvisioning403
#[tokio::test]
async fn provisioning_refusal_retries_twice_then_serves() {
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&hits);
    let base = spawn_mock(move |_| {
        if count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 2 {
            MockResp::json(403, r#"{"error":{"message":"Propagation of the new permission may take a few minutes"}}"#)
        } else {
            MockResp::sse("data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"status\":\"completed\"}}\n\n")
        }
    })
    .await;
    let response = GoogleAiPlanExecutor
        .execute(plan_request(
            &base,
            json!({"model":"gemini-4-hydrogen","contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
            true,
        ))
        .await
        .unwrap();
    collect(response.body).await.unwrap();
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 3);
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanDoesNotRetryOther403
#[tokio::test]
async fn ineligible_plan_refusal_is_not_retried() {
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = Arc::clone(&hits);
    let base = spawn_mock(move |_| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        MockResp::json(403, r#"{"error":{"message":"permission denied"}}"#)
    })
    .await;
    let response = GoogleAiPlanExecutor
        .execute(plan_request(
            &base,
            json!({"model":"gemini-4-hydrogen","contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
            true,
        ))
        .await
        .unwrap();
    assert_eq!(response.status, 403);
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
}

fn plan_request(base: &str, body: Value, stream: bool) -> crate::ExecRequest {
    crate::ExecRequest {
        stream_recovery_enabled: false,
        stream_length_continuation_enabled: false,
        provider: "google-ai-plan".into(),
        model: "gemini-4-hydrogen".into(),
        upstream: Upstream {
            url: format!("{base}/v1beta"),
            format: busbar_providers::registry::ProviderFormat::GeminiNative,
            auth_header: None,
            auth_scheme: busbar_providers::registry::AuthScheme::Raw,
            headers: vec![
                ("x-goog-api-key".into(), "smuggled-key".into()),
                ("x-goog-user-project".into(), "smuggled-project".into()),
                ("dpop".into(), "smuggled-proof".into()),
                ("authorization".into(), "Bearer smuggled".into()),
                ("x-operator-tag".into(), "kept".into()),
            ],
        },
        credential: "plan-bearer-token".into(),
        body,
        stream,
        client_format: busbar_core::ClientFormat::Chat,
        connection_id: String::new(),
        auth_type: "oauth".into(),
        api_key_id: String::new(),
        session_id: String::new(),
        conn_data: serde_json::Map::from_iter([(
            "baseUrl".into(),
            json!(format!("{base}/v1beta")),
        )]),
        proxy_url: None,
        started: std::time::Instant::now(),
    }
}

async fn collect(body: ExecBody) -> Result<Vec<u8>, busbar_core::Error> {
    match body {
        ExecBody::Buffered(body) => Ok(body.to_vec()),
        ExecBody::Stream(mut stream) => {
            use futures::StreamExt;
            let mut output = Vec::new();
            while let Some(chunk) = stream.next().await {
                output.extend_from_slice(&chunk?);
            }
            Ok(output)
        }
    }
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanRequestForbiddenHeaders
#[tokio::test]
async fn plan_request_keeps_billing_headers_fenced() {
    let seen = Arc::new(Mutex::new(None::<MockReq>));
    let captured = Arc::clone(&seen);
    let base = spawn_mock(move |request| {
        *captured.lock().unwrap() = Some(request);
        MockResp::sse("data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"status\":\"completed\"}}\n\n")
    })
    .await;
    let response = super::GoogleAiPlanExecutor
        .execute(plan_request(
            &base,
            json!({"model":"gemini-4-hydrogen","contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
            true,
        ))
        .await
        .unwrap();
    collect(response.body).await.unwrap();
    let request = seen.lock().unwrap().take().unwrap();
    assert_eq!(request.path, "/v1beta/interactions:createPerUserQuota");
    assert_eq!(
        request.headers.get("authorization").unwrap(),
        "Bearer plan-bearer-token"
    );
    for name in ["x-goog-api-key", "x-goog-user-project", "dpop"] {
        assert!(
            request.headers.get(name).is_none(),
            "forbidden header {name} sent"
        );
    }
    assert_eq!(request.headers.get("user-agent").unwrap(), "opencode/2.5.1");
    assert_eq!(request.headers.get("x-operator-tag").unwrap(), "kept");
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanStreamFoldsInteractionsToGemini
#[tokio::test]
async fn plan_stream_folds_interaction_text_and_usage() {
    let base = spawn_mock(|_| {
        MockResp::sse(concat!(
            "data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"model_output\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"text\",\"text\":\"hello world\"}}\n\n",
            "data: {\"event_type\":\"step.stop\",\"index\":0}\n\n",
            "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"status\":\"completed\",\"usage\":{\"total_input_tokens\":10,\"total_output_tokens\":5,\"total_tokens\":15}}}\n\n"
        ))
    }).await;
    let response = super::GoogleAiPlanExecutor
        .execute(plan_request(
            &base,
            json!({"model":"gemini-4-hydrogen","contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
            true,
        ))
        .await
        .unwrap();
    let output = String::from_utf8(collect(response.body).await.unwrap()).unwrap();
    assert!(output.contains("hello world"), "{output}");
    assert!(output.contains("\"finishReason\":\"STOP\""), "{output}");
    assert!(output.contains("\"promptTokenCount\":10"), "{output}");
    assert!(output.contains("\"totalTokenCount\":15"), "{output}");
    assert!(output.contains("data: [DONE]"), "{output}");
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanStreamCarriesToolCalls
#[tokio::test]
async fn plan_stream_joins_tool_arguments_and_signature() {
    let base = spawn_mock(|_| {
        MockResp::sse(concat!(
            "data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"function_call\",\"id\":\"call_a\",\"name\":\"lookup\",\"signature\":\"call-sig\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"arguments_delta\",\"arguments\":\"{\\\"q\\\":\\\"weather\\\"}\"}}\n\n",
            "data: {\"event_type\":\"step.stop\",\"index\":0}\n\n",
            "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"status\":\"completed\"}}\n\n"
        ))
    }).await;
    let response = super::GoogleAiPlanExecutor
        .execute(plan_request(
            &base,
            json!({"model":"gemini-4-hydrogen","contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
            true,
        ))
        .await
        .unwrap();
    let output = String::from_utf8(collect(response.body).await.unwrap()).unwrap();
    assert!(output.contains("functionCall"), "{output}");
    assert!(output.contains("lookup"), "{output}");
    assert!(output.contains("weather"), "{output}");
    assert!(output.contains("gaip1::call-sig"), "{output}");
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanUpfrontErrorBecomesHTTPError
#[tokio::test]
async fn plan_stream_surfaces_upfront_error_as_upstream_status() {
    let base = spawn_mock(|_| {
        MockResp::sse("data: {\"event_type\":\"error\",\"error\":{\"code\":\"PERMISSION_DENIED\",\"message\":\"plan denied\"}}\n\n")
    }).await;
    let response = super::GoogleAiPlanExecutor
        .execute(plan_request(
            &base,
            json!({"model":"gemini-4-hydrogen","contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
            true,
        ))
        .await;
    let error = match response {
        Err(error) => error,
        Ok(_) => panic!("upfront error must fail before producing a response"),
    };
    match error {
        busbar_core::Error::Upstream { status: 502, body } => assert!(body.contains("plan denied")),
        error => panic!("expected upstream refusal: {error}"),
    }
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanStreamEndedBeforeCompletion
#[tokio::test]
async fn plan_stream_rejects_truncation_before_completion() {
    let base = spawn_mock(|_| {
        MockResp::sse("data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"text\",\"text\":\"half\"}}\n\n")
    }).await;
    let response = super::GoogleAiPlanExecutor
        .execute(plan_request(
            &base,
            json!({"model":"gemini-4-hydrogen","contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
            true,
        ))
        .await
        .unwrap();
    let error = collect(response.body).await.unwrap_err();
    assert!(
        matches!(error, busbar_core::Error::Upstream { status: 502, .. }),
        "{error}"
    );
}

// go: internal/proxy/executor/google_ai_plan_test.go::TestGoogleAiPlanNonStreamResponse
#[tokio::test]
async fn plan_nonstream_folds_text_into_one_completion() {
    let base = spawn_mock(|_| {
        MockResp::sse(concat!(
            "data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"model_output\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"text\",\"text\":\"hello \"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"text\",\"text\":\"world\"}}\n\n",
            "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"status\":\"completed\"}}\n\n"
        ))
    }).await;
    let response = super::GoogleAiPlanExecutor
        .execute(plan_request(
            &base,
            json!({"model":"gemini-4-hydrogen","contents":[{"role":"user","parts":[{"text":"hi"}]}]}),
            false,
        ))
        .await
        .unwrap();
    let output = String::from_utf8(collect(response.body).await.unwrap()).unwrap();
    assert!(output.contains("hello world"), "{output}");
    assert!(output.contains("\"finish_reason\":\"stop\""), "{output}");
    assert!(
        !output.contains("data:"),
        "non-stream response emitted SSE: {output}"
    );
}
