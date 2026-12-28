#[cfg(test)]
mod tests {
    use super::super::{
        cloudflare_cooldown_until, cloudflare_dimensions, cloudflare_error, cloudflare_payload,
        hf_mapping, is_cloudflare_image_model, is_hf_image_model, normalize_cloudflare,
    };
    use axum::http::StatusCode;
    use chrono::{TimeZone, Utc};
    use serde_json::{Value, json};

    // go: internal/handlers/media/hf_image_test.go::TestIsHFImageModel
    #[test]
    fn hf_image_lane_claims_only_mapped_models_for_huggingface_aliases() {
        for (provider, model, expected) in [
            ("huggingface", "black-forest-labs/FLUX.1-dev", true),
            ("hf", "Qwen/Qwen-Image", true),
            ("hf", "stabilityai/sd-3.5-not-mapped", false),
            ("openai", "black-forest-labs/FLUX.1-dev", false),
        ] {
            assert_eq!(is_hf_image_model(provider, model), expected, "{provider}/{model}");
        }
    }

    #[test]
    fn hf_mapping_includes_router_catalog_models() {
        for model in [
            "black-forest-labs/FLUX.1-Krea-dev",
            "black-forest-labs/FLUX.2-klein-base-9B",
            "black-forest-labs/FLUX.2-klein-base-4B",
            "stabilityai/stable-diffusion-3.5-large-turbo",
            "Qwen/Qwen-Image",
            "Qwen/Qwen-Image-Edit-2511",
            "ideogram-ai/ideogram-4-fp8",
            "tencent/HunyuanImage-3.0",
            "Tongyi-MAI/Z-Image-Turbo",
            "krea/Krea-2-Turbo",
            "HiDream-ai/HiDream-I1-Fast",
            "playgroundai/playground-v2.5-1024px-aesthetic",
        ] {
            assert!(hf_mapping(model).is_some(), "missing {model}");
        }
    }

    // go: internal/handlers/media/cloudflare_ai_test.go::TestIsCloudflareImageModel
    #[test]
    fn cloudflare_model_uses_provider_and_alias() {
        for (provider, model, expected) in [
            ("cloudflare-ai", "@cf/black-forest-labs/flux-1-schnell", true),
            ("cloudflare-ai", "@cf/black-forest-labs/flux-2-dev", true),
            ("cloudflare-ai", "@cf/bytedance/stable-diffusion-xl-lightning", true),
            ("cf", "@cf/black-forest-labs/flux-2-klein-9b", true),
            ("openai", "@cf/black-forest-labs/flux-2-dev", false),
            ("", "", false),
        ] {
            assert_eq!(is_cloudflare_image_model(provider, model), expected, "{provider}/{model}");
        }
    }


    // go: internal/handlers/media/cloudflare_ai_test.go::TestCloudflareDimensions
    #[test]
    fn cloudflare_dimensions_accept_go_numeric_and_string_fields() {
        for (size, width, height, expected) in [
            ("1024x768", json!(null), json!(null), Some((1024, 768))),
            ("", json!(512), json!(512), Some((512, 512))),
            ("", json!("640"), json!("480"), Some((640, 480))),
            ("", json!(null), json!(null), None),
        ] {
            assert_eq!(
                cloudflare_dimensions(size, Some(&width), Some(&height)),
                expected.map(|(width, height)| (width as i64, height as i64)).unwrap_or((0, 0)),
            );
        }
    }


    // go: internal/handlers/media/cloudflare_ai_test.go::TestNormalizeCloudflareImageResponse
    #[test]
    fn cloudflare_response_normalization_preserves_openai_image_shapes() {
        for (input, expected) in [
            (r#"{"result":{"image":"aGVsbG8="},"success":true,"errors":[]}"#, json!({"b64_json":"aGVsbG8="})),
            (r#"{"result":"https://cdn.example/a.png"}"#, json!({"url":"https://cdn.example/a.png"})),
            (r#"{"created":1,"data":[{"url":"https://x/y.png"}]}"#, json!({"url":"https://x/y.png"})),
        ] {
            let normalized: Value = serde_json::from_slice(&normalize_cloudflare(input.as_bytes())).unwrap();
            assert_ne!(normalized["created"], 0);
            assert_eq!(normalized["data"].as_array().unwrap(), &[expected]);
        }
    }

    // go: internal/handlers/media/cloudflare_ai_test.go::TestClassifyCloudflareFailure
    #[test]
    fn cloudflare_failure_classification_matches_status_and_error_codes() {
        for (status, body, retryable, quota, message) in [
            (StatusCode::BAD_REQUEST, r#"{"errors":[{"code":4006,"message":"you have used up your daily free allocation"}],"success":false}"#, true, true, "you have used up your daily free allocation"),
            (StatusCode::BAD_REQUEST, r#"{"errors":[{"code":7003,"message":"Could not route to endpoint"}]}"#, true, false, "Could not route to endpoint"),
            (StatusCode::TOO_MANY_REQUESTS, r#"{"errors":[{"code":10000,"message":"rate limit"}]}"#, true, false, "rate limit"),
            (StatusCode::UNAUTHORIZED, "unauthorized", true, false, "unauthorized"),
            (StatusCode::FORBIDDEN, "forbidden", true, false, "forbidden"),
            (StatusCode::BAD_REQUEST, r#"{"errors":[{"code":5006,"message":"invalid prompt"}]}"#, false, false, "invalid prompt"),
            (StatusCode::NOT_FOUND, "not found", false, false, "not found"),
        ] {
            let got = cloudflare_error(status, body.as_bytes());
            assert_eq!(got, (retryable, quota, message.to_owned()));
        }
    }

    // go: internal/handlers/media/cloudflare_ai_test.go::TestCloudflareCooldownUntil
    #[test]
    fn cloudflare_cooldown_uses_utc_midnight_or_five_minutes() {
        let now = Utc.with_ymd_and_hms(2026, 11, 22, 8, 30, 45).unwrap();
        assert_eq!(cloudflare_cooldown_until(now, true), Utc.with_ymd_and_hms(2026, 11, 23, 0, 0, 0).unwrap());
        assert_eq!(cloudflare_cooldown_until(now, false), Utc.with_ymd_and_hms(2026, 11, 22, 8, 35, 45).unwrap());
    }

    // go: internal/handlers/media/codex_image_plan_test.go::TestCodexPlanTypeFromTokenClaims
    #[test]
    fn codex_plan_prefers_the_token_claim_over_a_stale_stored_value() {
        let claims = json!({"https://api.openai.com/auth":{"chatgpt_plan_type":"free"}});
        let encoded = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            claims.to_string(),
        );
        let token = format!("header.{encoded}.sig");
        // The stored value is stale once the token carries a plan.
        let stored = json!({"chatgptPlanType":"plus"});
        assert_eq!(busbar_providers::codex_plan::seat(&token, Some(&stored)).plan, "free");
    }

    // go: internal/handlers/media/codex_image_plan_test.go::TestCodexPlanTypeFallsBackToStoredValue
    #[test]
    fn codex_plan_uses_stored_value_when_token_has_no_claim() {
        let stored = json!({"chatgptPlanType":"pro"});
        assert_eq!(busbar_providers::codex_plan::seat("sk-not-a-jwt", Some(&stored)).plan, "pro");
    }

    // go: internal/handlers/media/codex_image_plan_test.go::TestCodexPlanTypeUnknownStaysUnknown
    #[test]
    fn codex_plan_stays_unknown_without_token_claim_or_stored_value() {
        assert_eq!(busbar_providers::codex_plan::seat("sk-not-a-jwt", None).plan, "");
        let claims = json!({"https://api.openai.com/auth":{}});
        let encoded = base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            claims.to_string(),
        );
        let token = format!("header.{encoded}.sig");
        assert_eq!(busbar_providers::codex_plan::seat(&token, None).plan, "");
    }

    // go: internal/handlers/media/codex_image_plan_test.go::TestDecodeOpenAIAuthClaimsGarbage
    #[test]
    fn codex_plan_ignores_garbage_auth_claim_tokens() {
        for token in ["", "not-a-jwt", "a.b", "h.####.s"] {
            let seat = busbar_providers::codex_plan::seat(token, None);
            assert!(seat.plan.is_empty(), "{token}: {seat:?}");
            assert!(seat.account_id.is_empty(), "{token}: {seat:?}");
        }
    }

    use crate::{
        ApiState,
        media::test_support::{post as post_request, seed_connection, serve, state},
    };
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, Uri},
    };
    use std::{
        collections::HashMap,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    /// A Cloudflare stand-in: `respond(path, headers, body)` answers every request.
    async fn cloudflare_upstream<F>(respond: F) -> String
    where
        F: Fn(&str, &HeaderMap, &[u8]) -> (StatusCode, String) + Clone + Send + Sync + 'static,
    {
        let app = Router::new().fallback(axum::routing::any(
            move |uri: Uri, headers: HeaderMap, body: Bytes| {
                let respond = respond.clone();
                async move {
                    let (status, text) = respond(uri.path(), &headers, &body);
                    (status, [("content-type", "application/json")], text)
                }
            },
        ));
        format!("http://{}", serve(app).await)
    }

    /// Go `multipartFields`: the named parts of a multipart body.
    fn multipart_fields(content_type: &str, body: &[u8]) -> HashMap<String, String> {
        let boundary = content_type.split("boundary=").nth(1).expect("multipart boundary");
        String::from_utf8_lossy(body)
            .split(&format!("--{boundary}"))
            .filter_map(|part| {
                let (head, value) = part.trim_start_matches("\r\n").split_once("\r\n\r\n")?;
                let name = head.split("name=\"").nth(1)?.split('"').next()?;
                Some((name.to_owned(), value.trim_end_matches("\r\n").to_owned()))
            })
            .collect()
    }

    fn seed_cloudflare(state: &ApiState, id: &str, key: &str, base: &str, priority: i64) {
        seed_connection(
            state,
            id,
            "cloudflare-ai",
            "apikey",
            priority,
            json!({"apiKey":key,"baseUrl":base}),
        );
    }

    fn blocked_until(state: &ApiState, id: &str) -> Option<chrono::DateTime<Utc>> {
        let connection = state.repo.get_provider_connection_by_id(id).unwrap().unwrap();
        busbar_db::repo::connection_blocked_until(&connection.data)
    }

    async fn generate(
        state: &ApiState,
        body: Value,
        headers: &[(&str, &str)],
    ) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
        let (status, response_headers, bytes) = post_request(
            crate::media::images::routes(),
            state,
            "/images/generations",
            "application/json",
            body.to_string().into_bytes(),
            headers,
        )
        .await;
        (status, response_headers, bytes.to_vec())
    }

    fn next_utc_midnight(at: chrono::DateTime<Utc>) -> chrono::DateTime<Utc> {
        (at.date_naive().succ_opt().unwrap()).and_hms_opt(0, 0, 0).unwrap().and_utc()
    }

    // go: internal/handlers/media/cloudflare_ai_test.go::TestHandleImages_CloudflareFluxSchnellRuns
    #[tokio::test]
    async fn cloudflare_flux_schnell_runs() {
        let seen = Arc::new(Mutex::new(Vec::<(String, String, Vec<u8>)>::new()));
        let capture = seen.clone();
        let base = cloudflare_upstream(move |path, headers, body| {
            capture.lock().unwrap().push((
                path.to_owned(),
                headers["content-type"].to_str().unwrap().to_owned(),
                body.to_vec(),
            ));
            (StatusCode::OK, r#"{"result":{"image":"aGVsbG8="},"success":true,"errors":[]}"#.into())
        })
        .await;
        let (_dir, state) = state();
        seed_cloudflare(&state, "conn-cf", "cf-token", &base, 1);
        let (status, _, body) = generate(
            &state,
            json!({"model":"cf/@cf/black-forest-labs/flux-1-schnell","prompt":"a red fox","size":"1024x1024","width":1024,"height":1024,"steps":4}),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let seen = seen.lock().unwrap();
        let (path, content_type, upstream_body) = &seen[0];
        assert_eq!(path, "/ai/run/@cf/black-forest-labs/flux-1-schnell");
        assert!(content_type.starts_with("application/json"), "{content_type}");
        let captured: Value = serde_json::from_slice(upstream_body).unwrap();
        assert!(captured.get("width").is_none(), "width must be stripped for flux-1-schnell");
        assert!(captured.get("height").is_none(), "height must be stripped for flux-1-schnell");
        assert_eq!(captured["prompt"], "a red fox");
        assert_eq!(captured["steps"], 4);
        let out: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(out["data"].as_array().unwrap().len(), 1);
        assert_eq!(out["data"][0]["b64_json"], "aGVsbG8=");
    }

    // go: internal/handlers/media/cloudflare_ai_test.go::TestHandleImages_CloudflareFlux2KleinMultipart
    #[tokio::test]
    async fn cloudflare_flux2_klein_goes_multipart() {
        let seen = Arc::new(Mutex::new(Vec::<(String, String, Vec<u8>)>::new()));
        let capture = seen.clone();
        let base = cloudflare_upstream(move |path, headers, body| {
            capture.lock().unwrap().push((
                path.to_owned(),
                headers["content-type"].to_str().unwrap().to_owned(),
                body.to_vec(),
            ));
            (StatusCode::OK, r#"{"result":{"image":"VGVzdEltYWdl"},"success":true,"errors":[]}"#.into())
        })
        .await;
        let (_dir, state) = state();
        seed_cloudflare(&state, "conn-cf", "cf-token", &base, 1);
        let (status, _, body) = generate(
            &state,
            json!({"model":"cf/@cf/black-forest-labs/flux-2-klein-9b","prompt":"cyberpunk city","size":"1024x1024","width":1024,"height":1024}),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let seen = seen.lock().unwrap();
        let (path, content_type, upstream_body) = &seen[0];
        assert_eq!(path, "/ai/run/@cf/black-forest-labs/flux-2-klein-9b");
        assert!(content_type.starts_with("multipart/form-data"), "{content_type}");
        let parts = multipart_fields(content_type, upstream_body);
        assert_eq!(parts["prompt"], "cyberpunk city");
        assert_eq!(parts["width"], "1024");
        let out: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(out["data"].as_array().unwrap().len(), 1);
        assert_ne!(out["data"][0]["b64_json"], "");
    }

    // go: internal/handlers/media/cloudflare_ai_test.go::TestHandleImages_CloudflareFlux2WithReferenceImage
    #[tokio::test]
    async fn cloudflare_flux2_forwards_a_data_uri_reference_verbatim() {
        let seen = Arc::new(Mutex::new(Vec::<(String, HashMap<String, String>)>::new()));
        let capture = seen.clone();
        let base = cloudflare_upstream(move |path, headers, body| {
            let content_type = headers["content-type"].to_str().unwrap();
            capture.lock().unwrap().push((path.to_owned(), multipart_fields(content_type, body)));
            (StatusCode::OK, r#"{"result":{"image":"REF"},"success":true,"errors":[]}"#.into())
        })
        .await;
        let (_dir, state) = state();
        seed_cloudflare(&state, "conn-cf", "cf-token", &base, 1);
        // Reference image as a base64 data URI: not an HTTP URL, so not fetched.
        let (status, _, body) = generate(
            &state,
            json!({"model":"cf/@cf/black-forest-labs/flux-2-dev","prompt":"colorize","image":"data:image/png;base64,REFIMG"}),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let seen = seen.lock().unwrap();
        assert!(seen[0].0.ends_with("/ai/run/@cf/black-forest-labs/flux-2-dev"), "{}", seen[0].0);
        assert_eq!(seen[0].1["image_b64"], "data:image/png;base64,REFIMG");
    }

    const QUOTA_BODY: &str = r#"{"errors":[{"code":4006,"message":"you have used up your daily free allocation of 10,000 neurons"}],"success":false}"#;

    /// Counts hits per account path and answers `acct-1` with `first`, `acct-2` with a 200 image.
    fn two_account_upstream(
        first: (StatusCode, &'static str),
        hits: (Arc<AtomicUsize>, Arc<AtomicUsize>),
    ) -> impl Fn(&str, &HeaderMap, &[u8]) -> (StatusCode, String) + Clone + Send + Sync + 'static {
        move |path, _, _| {
            if path.starts_with("/accounts/acct-1/") {
                hits.0.fetch_add(1, Ordering::SeqCst);
                (first.0, first.1.to_owned())
            } else if path.starts_with("/accounts/acct-2/") {
                hits.1.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, r#"{"result":{"image":"T0s="},"success":true,"errors":[]}"#.to_owned())
            } else {
                (StatusCode::NOT_FOUND, "not found".to_owned())
            }
        }
    }

    fn counters() -> (Arc<AtomicUsize>, Arc<AtomicUsize>) {
        (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)))
    }

    fn hit_pair(hits: &(Arc<AtomicUsize>, Arc<AtomicUsize>)) -> (usize, usize) {
        (hits.0.load(Ordering::SeqCst), hits.1.load(Ordering::SeqCst))
    }

    async fn seeded_two_accounts(first: (StatusCode, &'static str)) -> (tempfile::TempDir, ApiState, (Arc<AtomicUsize>, Arc<AtomicUsize>)) {
        let hits = counters();
        let base = cloudflare_upstream(two_account_upstream(first, hits.clone())).await;
        let (dir, state) = state();
        seed_cloudflare(&state, "conn-cf-1", "tok-1", &format!("{base}/accounts/acct-1"), 1);
        seed_cloudflare(&state, "conn-cf-2", "tok-2", &format!("{base}/accounts/acct-2"), 2);
        (dir, state, hits)
    }

    // go: internal/handlers/media/cloudflare_ai_test.go::TestHandleImages_CloudflareRotationOnQuota
    #[tokio::test]
    async fn cloudflare_rotation_on_quota() {
        // rotates on 4006 quota and skips the cooled account on the next request
        {
            let acct2_seen = Arc::new(Mutex::new(Vec::<(String, String, String)>::new()));
            let capture = acct2_seen.clone();
            let hits = counters();
            let counted = hits.clone();
            let base = cloudflare_upstream(move |path, headers, body| {
                if path.starts_with("/accounts/acct-1/") {
                    counted.0.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::BAD_REQUEST, QUOTA_BODY.to_owned())
                } else if path.starts_with("/accounts/acct-2/") {
                    counted.1.fetch_add(1, Ordering::SeqCst);
                    let content_type = headers["content-type"].to_str().unwrap();
                    capture.lock().unwrap().push((
                        headers["authorization"].to_str().unwrap().to_owned(),
                        path.to_owned(),
                        multipart_fields(content_type, body)["prompt"].clone(),
                    ));
                    (StatusCode::OK, r#"{"result":{"image":"QUNUMg=="},"success":true,"errors":[]}"#.to_owned())
                } else {
                    (StatusCode::NOT_FOUND, "not found".to_owned())
                }
            })
            .await;
            let (_dir, state) = state();
            seed_cloudflare(&state, "conn-cf-1", "tok-1", &format!("{base}/accounts/acct-1"), 1);
            seed_cloudflare(&state, "conn-cf-2", "tok-2", &format!("{base}/accounts/acct-2"), 2);
            let request = json!({"model":"cf/@cf/black-forest-labs/flux-2-klein-9b","prompt":"neon skyline"});
            let before = Utc::now();
            let (status, _, body) = generate(&state, request.clone(), &[]).await;
            let after = Utc::now();
            assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
            assert_eq!(hit_pair(&hits), (1, 1));
            // The mock handler locks the same mutex: the guard must not outlive this block.
            {
                let seen = acct2_seen.lock().unwrap();
                assert_eq!(seen[0].0, "Bearer tok-2");
                assert_eq!(seen[0].1, "/accounts/acct-2/ai/run/@cf/black-forest-labs/flux-2-klein-9b");
                assert_eq!(seen[0].2, "neon skyline");
            }
            let until = blocked_until(&state, "conn-cf-1").expect("conn-cf-1 persists a cooldown");
            assert!(
                until == next_utc_midnight(before) || until == next_utc_midnight(after),
                "blockedUntil = {until}, want UTC midnight"
            );
            assert!(blocked_until(&state, "conn-cf-2").is_none(), "conn-cf-2 must not be cooled");
            let (status, _, body) = generate(&state, request, &[]).await;
            assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
            assert_eq!(hit_pair(&hits), (1, 2), "the cooled conn-cf-1 is skipped");
        }

        // 429 and 400/7003 rotate with a five-minute cooldown
        for (name, failure) in [
            (
                "429_rate_limit",
                (StatusCode::TOO_MANY_REQUESTS, r#"{"errors":[{"code":10000,"message":"rate limited"}],"success":false}"#),
            ),
            (
                "400_code_7003",
                (StatusCode::BAD_REQUEST, r#"{"errors":[{"code":7003,"message":"Could not route to endpoint"}],"success":false}"#),
            ),
        ] {
            let (_dir, state, hits) = seeded_two_accounts(failure).await;
            let before = Utc::now();
            let (status, _, body) = generate(
                &state,
                json!({"model":"cf/@cf/black-forest-labs/flux-1-schnell","prompt":"clouds"}),
                &[],
            )
            .await;
            let after = Utc::now();
            assert_eq!(status, StatusCode::OK, "{name}: {}", String::from_utf8_lossy(&body));
            assert_eq!(hit_pair(&hits), (1, 1), "{name}");
            let until = blocked_until(&state, "conn-cf-1").unwrap_or_else(|| panic!("{name}: conn-cf-1 should have a 5m cooldown"));
            assert!(
                until > before + chrono::Duration::minutes(4) && until < after + chrono::Duration::minutes(6),
                "{name}: cooldown = {until}, want ~5m from {before}"
            );
        }

        // a non-retryable 400 passes through without rotation or cooldown
        {
            let client_error = r#"{"errors":[{"code":5006,"message":"invalid prompt"}],"success":false}"#;
            let (_dir, state, hits) = seeded_two_accounts((StatusCode::BAD_REQUEST, client_error)).await;
            let (status, _, body) = generate(
                &state,
                json!({"model":"cf/@cf/black-forest-labs/flux-1-schnell","prompt":"bad"}),
                &[],
            )
            .await;
            assert_eq!((status, String::from_utf8_lossy(&body).into_owned()), (StatusCode::BAD_REQUEST, client_error.to_owned()));
            assert_eq!(hit_pair(&hits), (1, 0));
            assert!(blocked_until(&state, "conn-cf-1").is_none(), "a non-retryable 400 must not lock the connection");
        }

        // a pinned connection surfaces 4006 without rotating
        {
            let (_dir, state, hits) = seeded_two_accounts((StatusCode::BAD_REQUEST, QUOTA_BODY)).await;
            let before = Utc::now();
            let (status, _, body) = generate(
                &state,
                json!({"model":"cf/@cf/black-forest-labs/flux-1-schnell","prompt":"pinned"}),
                &[("x-connection-id", "conn-cf-1")],
            )
            .await;
            let after = Utc::now();
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert!(String::from_utf8_lossy(&body).contains("4006"), "{}", String::from_utf8_lossy(&body));
            assert_eq!(hit_pair(&hits), (1, 0), "a pinned connection does not rotate");
            let until = blocked_until(&state, "conn-cf-1").expect("a pinned 4006 still persists the cooldown");
            assert!(until == next_utc_midnight(before) || until == next_utc_midnight(after), "{until}");
        }

        // all accounts exhausted returns the last quota refusal
        {
            let hits = counters();
            let counted = hits.clone();
            let base = cloudflare_upstream(move |path, _, _| {
                if path.starts_with("/accounts/acct-1/") {
                    counted.0.fetch_add(1, Ordering::SeqCst);
                } else if path.starts_with("/accounts/acct-2/") {
                    counted.1.fetch_add(1, Ordering::SeqCst);
                }
                (StatusCode::BAD_REQUEST, QUOTA_BODY.to_owned())
            })
            .await;
            let (_dir, state) = state();
            seed_cloudflare(&state, "conn-cf-1", "tok-1", &format!("{base}/accounts/acct-1"), 1);
            seed_cloudflare(&state, "conn-cf-2", "tok-2", &format!("{base}/accounts/acct-2"), 2);
            let (status, _, body) = generate(
                &state,
                json!({"model":"cf/@cf/black-forest-labs/flux-1-schnell","prompt":"exhausted"}),
                &[],
            )
            .await;
            assert_eq!((status, String::from_utf8_lossy(&body).into_owned()), (StatusCode::BAD_REQUEST, QUOTA_BODY.to_owned()));
            assert_eq!(hit_pair(&hits), (1, 1));
            for id in ["conn-cf-1", "conn-cf-2"] {
                assert!(blocked_until(&state, id).is_some(), "{id} should be cooled when exhausted");
            }
        }

        // a probe never persists a cooldown
        {
            let (_dir, state, _) = seeded_two_accounts((StatusCode::BAD_REQUEST, QUOTA_BODY)).await;
            let request = axum::http::Request::builder()
                .method("POST")
                .uri("/images/generations")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"model":"cf/@cf/black-forest-labs/flux-1-schnell","prompt":"probe"}).to_string(),
                ))
                .unwrap();
            let app = crate::media::images::routes().with_state(state.clone());
            let response = crate::media::PROBE
                .scope(true, tower::ServiceExt::oneshot(app, request))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(blocked_until(&state, "conn-cf-1").is_none(), "a probe must not persist a cooldown");
        }
    }

    #[test]
    fn cloudflare_payload_keeps_openai_dimensions_and_options() {
        let request = json!({"size":"512x256","seed":42,"image":"encoded"});
        let payload = cloudflare_payload("a fox", &request, "@cf/black-forest-labs/flux-2-dev");
        assert_eq!(payload["prompt"], "a fox");
        assert_eq!(payload["width"], 512);
        assert_eq!(payload["height"], 256);
        assert_eq!(payload["seed"], 42);
        assert_eq!(payload["image_b64"], "encoded");
    }
}
