//! Go `media_input_cap_test.go`, `media_cap_review_test.go`, `media_cap_verify_gaps_test.go`.
//!
//! The Go tests lower the package-level caps; the Rust caps are constants, so every
//! case here uses the shipped limits (8 items, 25 MiB per non-audio/video item).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Router,
    http::{HeaderMap, StatusCode},
    routing::any,
};
use serde_json::json;

use crate::{
    ApiState,
    media::{
        media_caps::{MAX_ITEM_BYTES, MAX_ITEMS, measure, measure_json},
        test_support::{call, post as post_to, seed_connection, serve, state},
    },
};

const BOUNDARY: &str = "busbarTestBoundary";

fn content_type() -> String {
    format!("multipart/form-data; boundary={BOUNDARY}")
}

/// `(field, filename, part content type, payload)`.
type Part<'a> = (&'a str, Option<&'a str>, Option<&'a str>, &'a [u8]);

fn multipart_body(model: &str, parts: &[Part]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    for (field, filename, part_type, data) in parts {
        body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        match filename {
            Some(filename) => body.extend_from_slice(
                format!(
                    "Content-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\n"
                )
                .as_bytes(),
            ),
            None => body.extend_from_slice(
                format!("Content-Disposition: form-data; name=\"{field}\"\r\n").as_bytes(),
            ),
        }
        if let Some(part_type) = part_type {
            body.extend_from_slice(format!("Content-Type: {part_type}\r\n").as_bytes());
        } else if filename.is_some() {
            body.extend_from_slice(b"Content-Type: application/octet-stream\r\n");
        }
        body.extend_from_slice(b"\r\n");
        body.extend_from_slice(data);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    body
}

/// One file part per entry, preserving order (`sttMultipart` / `imageMultipart`).
fn files_body(model: &str, field: &str, stem: &str, ext: &str, files: &[&[u8]]) -> Vec<u8> {
    let names: Vec<String> = (0..files.len())
        .map(|index| format!("{stem}{}{ext}", (b'a' + index as u8) as char))
        .collect();
    let parts: Vec<Part> = files
        .iter()
        .zip(&names)
        .map(|(data, name)| (field, Some(name.as_str()), None, *data))
        .collect();
    multipart_body(model, &parts)
}

fn stt_body(files: &[&[u8]]) -> Vec<u8> {
    files_body("whisper-1", "file", "clip", ".mp3", files)
}

fn image_body(files: &[&[u8]]) -> Vec<u8> {
    files_body("dall-e-3", "image", "frame", ".png", files)
}

fn counting_upstream() -> (Router, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let router = Router::new().fallback(any(move |upload: axum::body::Body| {
        let seen = seen.clone();
        async move {
            // Read the upload first: answering early resets the connection on Windows.
            let _ = axum::body::to_bytes(upload, usize::MAX).await;
            seen.fetch_add(1, Ordering::SeqCst);
            ([("content-type", "application/json")], r#"{"text":"ok"}"#)
        }
    }));
    (router, hits)
}

async fn run_stt(
    content_type: &str,
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, Vec<u8>, Arc<AtomicUsize>) {
    let (router, hits) = counting_upstream();
    let address = serve(router).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-1",
        "openai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": format!("http://{address}")}),
    );
    let (status, headers, body) = post_to(
        crate::media::audio::routes(),
        &state,
        "/audio/transcriptions",
        content_type,
        body,
        &[],
    )
    .await;
    (status, headers, body, hits)
}

fn text(body: &[u8]) -> String {
    String::from_utf8_lossy(body).into_owned()
}

fn big(len: u64) -> Vec<u8> {
    vec![b'a'; len as usize]
}

/// A body whose file part is well-formed and is followed by a part whose header
/// block cannot be parsed.
fn malformed_tail(payload: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nwhisper-1\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"frame.png\"\r\nContent-Type: image/png\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(payload);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(
        format!("--{BOUNDARY}\r\nthis header line has no colon\r\n\r\n--{BOUNDARY}--\r\n")
            .as_bytes(),
    );
    body
}

fn b64(raw: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(raw)
}

// go: internal/handlers/media/media_input_cap_test.go::TestMediaInputCap_RefusesTooManyItems
#[tokio::test]
async fn refuses_too_many_items() {
    let tiny: Vec<&[u8]> = vec![b"tiny"; MAX_ITEMS + 1];
    let (status, _, body, hits) = run_stt(&content_type(), stt_body(&tiny)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{}", text(&body));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "cap must be enforced before any upstream call"
    );
    assert!(text(&body).contains("too large"), "{}", text(&body));
}

// go: internal/handlers/media/media_input_cap_test.go::TestMediaInputCap_RefusesOversizedSingleItem
#[tokio::test]
async fn refuses_oversized_single_item() {
    let payload = big(MAX_ITEM_BYTES + 1);
    let (status, _, body, hits) = run_stt(&content_type(), image_body(&[&payload])).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{}", text(&body));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

// go: internal/handlers/media/media_input_cap_test.go::TestMediaUsage_ReportsItemsAndBytes
#[tokio::test]
async fn usage_reports_items_and_bytes() {
    let payload = vec![b'b'; 1024];
    let (status, headers, body, _) = run_stt(&content_type(), stt_body(&[&payload])).await;
    assert_eq!(status, StatusCode::OK, "{}", text(&body));
    assert_eq!(headers.get("x-media-items").unwrap(), "1");
    assert_eq!(headers.get("x-media-bytes").unwrap(), "1024");
}

// go: internal/handlers/media/media_input_cap_test.go::TestMediaUsage_EnvelopeIsNotCorrupted
#[tokio::test]
async fn usage_envelope_is_not_corrupted() {
    let (_, _, body, _) = run_stt(&content_type(), stt_body(&[b"abc"])).await;
    let value: serde_json::Value = serde_json::from_slice(&body).expect("still JSON");
    assert_eq!(value["text"], "ok", "{}", text(&body));
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaInputCap_MalformedMultipartIsRefused
#[tokio::test]
async fn malformed_multipart_is_refused() {
    let (status, _, body, hits) = run_stt(&content_type(), malformed_tail(&[b'a'; 4096])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{}", text(&body));
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "an unmeasurable body must fail closed"
    );
    assert!(text(&body).contains("malformed"), "{}", text(&body));
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaInputCap_MalformedMultipartStillNamesAnExceededCap
#[tokio::test]
async fn malformed_multipart_still_names_an_exceeded_cap() {
    let (status, _, body, hits) =
        run_stt(&content_type(), malformed_tail(&big(MAX_ITEM_BYTES + 1))).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{}", text(&body));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaInputCap_CapitalizedContentTypeIsMultipart
#[tokio::test]
async fn capitalized_content_type_is_multipart() {
    let tiny: Vec<&[u8]> = vec![b"a"; MAX_ITEMS + 1];
    let capitalized = content_type().replacen("multipart/form-data", "Multipart/Form-Data", 1);
    assert_ne!(capitalized, content_type());
    let (status, _, body, hits) = run_stt(&capitalized, stt_body(&tiny)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{}", text(&body));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaInputCap_CountsURLSafeAndWrappedBase64
#[test]
fn counts_url_safe_and_wrapped_base64() {
    use base64::Engine;
    let raw: Vec<u8> = [0xfb_u8, 0xef, 0xbe].repeat(1400);
    let url_safe = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&raw);
    assert!(
        url_safe.contains(['-', '_']),
        "fixture is not URL-safe base64"
    );
    let standard = b64(&raw);
    let mut wrapped = String::new();
    for chunk in standard.as_bytes().chunks(76) {
        wrapped.push_str(std::str::from_utf8(chunk).unwrap());
        wrapped.push_str("\\n");
    }
    for (name, payload) in [("url-safe", url_safe), ("line-wrapped", wrapped)] {
        let body = format!(r#"{{"image":"{payload}"}}"#);
        let usage = measure(body.as_bytes(), "application/json").unwrap();
        assert_eq!(usage.items, 1, "{name} base64 in \"image\"");
        assert!(
            usage.bytes >= raw.len() as u64 / 2,
            "{name}: measured {} bytes",
            usage.bytes
        );
    }
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaInputCap_AudioAndVideoAreExemptFromItemCap
#[tokio::test]
async fn audio_and_video_are_exempt_from_item_cap() {
    for ext in [".mp3", ".mp4"] {
        let payload = big(MAX_ITEM_BYTES + (1 << 20));
        let body = files_body("whisper-1", "file", "media", ext, &[&payload]);
        let (status, _, response, _) = run_stt(&content_type(), body).await;
        assert_eq!(status, StatusCode::OK, "{ext}: {}", text(&response));
    }
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaInputCap_ImageAndMultipartAgreeOnDecodedBytes
#[test]
fn image_and_multipart_agree_on_decoded_bytes() {
    const DECODED: usize = 900 << 10;
    let raw = vec![b'a'; DECODED];
    let body = format!(r#"{{"image":"data:image/png;base64,{}"}}"#, b64(&raw));
    let json_use = measure(body.as_bytes(), "application/json").unwrap();
    assert_eq!(
        json_use.bytes, DECODED as u64,
        "data URI must measure what it decodes to"
    );
    let multipart = files_body("dall-e-3", "image", "frame", ".png", &[&raw]);
    let multipart_use = measure(&multipart, &content_type()).unwrap();
    assert_eq!(multipart_use.bytes, json_use.bytes);
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaInputCap_IgnoresADataColonPrompt
#[test]
fn ignores_a_data_colon_prompt() {
    let usage = measure(
        br#"{"prompt":"data: the rows below are stale, please re-check them"}"#,
        "application/json",
    )
    .unwrap();
    assert_eq!(usage.items, 0);
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaInputCap_NoSumCap
#[test]
fn no_sum_cap() {
    let payload = b64(&[b'a'; 16 << 20]);
    let body = format!(r#"{{"model":"x","images":["{payload}","{payload}"]}}"#);
    let usage = measure(body.as_bytes(), "application/json").unwrap();
    assert_eq!(usage.items, 2);
    assert_eq!(usage.bytes, (32 << 20) as u64);
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaInputCap_SizeIsReportedBeforeCount
#[test]
fn size_is_reported_before_count() {
    let oversized = big(MAX_ITEM_BYTES + 1);
    let mut files: Vec<&[u8]> = vec![&oversized];
    files.extend(vec![b"x".as_slice(); MAX_ITEMS]);
    let response = measure(&image_body(&files), &content_type()).unwrap_err();
    let message =
        futures::executor::block_on(axum::body::to_bytes(response.into_body(), usize::MAX))
            .unwrap();
    assert!(
        text(&message).contains("one item is"),
        "a request over both caps named {}; the per-item size is the actionable one",
        text(&message)
    );
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaCaps_ShippedValues
#[test]
fn shipped_values() {
    assert_eq!(MAX_ITEMS, 8);
    assert_eq!(MAX_ITEM_BYTES, 25 << 20);
    assert_eq!(
        busbar_auth::middleware::max_body::MEDIA_MAX_BODY_SIZE,
        128 << 20
    );
}

// go: internal/handlers/media/media_cap_review_test.go::TestMediaInputCap_AccessIsCheckedBeforeTheCap
#[tokio::test]
async fn access_is_checked_before_the_cap() {
    let (router, hits) = counting_upstream();
    let address = serve(router).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-1",
        "openai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": format!("http://{address}")}),
    );
    state
        .repo
        .set_allowed_models("key-restricted", &["openai/some-other-model".to_owned()])
        .unwrap();
    let tiny: Vec<&[u8]> = vec![b"a"; MAX_ITEMS + 1];
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri("/audio/transcriptions")
        .header("content-type", content_type())
        .body(axum::body::Body::from(stt_body(&tiny)))
        .unwrap();
    request
        .extensions_mut()
        .insert(busbar_auth::AuthenticatedApiKey(restricted_key()));
    let (status, _, body) = call(crate::media::audio::routes(), &state, request).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{}", text(&body));
    assert!(
        !text(&body).contains("too large"),
        "403 leaked the cap: {}",
        text(&body)
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

fn restricted_key() -> busbar_db::repo::ApiKey {
    busbar_db::repo::ApiKey {
        id: "key-restricted".into(),
        key: "sk-restricted".into(),
        name: None,
        machine_id: None,
        is_active: 1,
        created_at: "2026-07-18T00:00:00Z".into(),
        key_hash: None,
        lookup_hash: None,
        key_display: None,
        extra: Default::default(),
    }
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaInputCap_CountsMediaPartWithoutFilename
#[tokio::test]
async fn counts_media_part_without_filename() {
    let parts: Vec<Part> = (0..=MAX_ITEMS)
        .map(|_| ("file", None, None, b"tiny".as_slice()))
        .collect();
    let (status, _, body, hits) =
        run_stt(&content_type(), multipart_body("whisper-1", &parts)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{}", text(&body));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaInputCap_RefusesOversizedFilenamelessPart
#[tokio::test]
async fn refuses_oversized_filenameless_part() {
    let payload = big(MAX_ITEM_BYTES + 1);
    let body = multipart_body("dall-e-3", &[("file", None, Some("image/png"), &payload)]);
    let (status, _, response, hits) = run_stt(&content_type(), body).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{}", text(&response));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaInputCap_CountsBareBase64ImageFields
#[test]
fn counts_bare_base64_image_fields() {
    let payload = b64(&[b'a'; 8 << 10]);
    assert!(payload.len() >= 1024);
    let usage = measure(
        format!(r#"{{"model":"x","image":"{payload}"}}"#).as_bytes(),
        "application/json",
    )
    .unwrap();
    assert_eq!(
        (usage.items, usage.bytes),
        (1, 8 << 10),
        "decoded size, not encoded text"
    );
    let usage = measure(
        format!(r#"{{"images":["{payload}","{payload}"]}}"#).as_bytes(),
        "application/json",
    )
    .unwrap();
    assert_eq!(usage.items, 2);
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaInputCap_IgnoresProseInImageField
#[test]
fn ignores_prose_in_image_field() {
    let prose = "please make the sky a softer blue, ".repeat(60);
    let usage = measure(
        format!(r#"{{"image":"{prose}"}}"#).as_bytes(),
        "application/json",
    )
    .unwrap();
    assert_eq!(usage.items, 0);
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaInputCap_CountsEscapedBase64ImageFields
#[test]
fn counts_escaped_base64_image_fields() {
    let payload = b64(&[b'a'; 8 << 10]);
    assert!(payload.len() >= 1024);
    for (name, escaped) in [
        ("unicode escape", format!("\\u0041{}", &payload[1..])),
        ("escaped solidus", format!("\\/{}", &payload[1..])),
    ] {
        let usage =
            measure_json(format!(r#"{{"model":"x","image":"{escaped}"}}"#).as_bytes()).unwrap();
        assert_eq!((usage.items, usage.bytes), (1, 8 << 10), "{name}");
    }
    let items: Vec<String> = (0..=MAX_ITEMS)
        .map(|_| format!("\"A{}\"", &payload[1..]))
        .collect();
    let usage = measure_json(format!(r#"{{"images":[{}]}}"#, items.join(",")).as_bytes()).unwrap();
    assert_eq!(
        usage.items,
        MAX_ITEMS + 1,
        "an escaped payload must still count"
    );
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaInputCap_NoSumCap
#[test]
fn no_sum_cap_for_audio_files() {
    const PART: usize = 40 << 20;
    let first = vec![b'a'; PART];
    let body = files_body("whisper-1", "file", "clip", ".mp3", &[&first, &first]);
    let usage =
        measure(&body, &content_type()).expect("two 40MB audio items must not hit a sum cap");
    assert_eq!((usage.items, usage.bytes), (2, 2 * PART as u64));
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaInputCap_BoundaryIsExact
#[tokio::test]
async fn boundary_is_exact() {
    let one = b"a";
    let at_cap = big(MAX_ITEM_BYTES);
    let over_cap = big(MAX_ITEM_BYTES + 1);
    let items_ok: Vec<&[u8]> = vec![one; MAX_ITEMS];
    let items_over: Vec<&[u8]> = vec![one; MAX_ITEMS + 1];
    let cases: Vec<(&str, Vec<u8>, StatusCode)> = vec![
        ("items exactly at cap", stt_body(&items_ok), StatusCode::OK),
        (
            "items one over cap",
            stt_body(&items_over),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        (
            "item exactly at cap",
            image_body(&[&at_cap]),
            StatusCode::OK,
        ),
        (
            "item one byte over cap",
            image_body(&[&over_cap]),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ];
    for (name, body, want) in cases {
        let (status, _, response, hits) = run_stt(&content_type(), body).await;
        assert_eq!(status, want, "{name}: {}", text(&response));
        if want != StatusCode::OK {
            assert_eq!(
                hits.load(Ordering::SeqCst),
                0,
                "{name}: refused request reached upstream"
            );
        }
    }
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaUsage_UpstreamCannotOverwriteUsageHeaders
#[tokio::test]
async fn upstream_cannot_overwrite_usage_headers() {
    let router = Router::new().fallback(any(|| async {
        (
            [
                ("content-type", "application/json"),
                ("x-media-items", "999"),
                ("x-media-bytes", "999999"),
                ("x-upstream-trace", "trace-1"),
            ],
            r#"{"text":"ok"}"#,
        )
    }));
    let address = serve(router).await;
    let (_dir, state) = state();
    seed_connection(
        &state,
        "conn-1",
        "openai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": format!("http://{address}")}),
    );
    let (status, headers, body) = post_to(
        crate::media::audio::routes(),
        &state,
        "/audio/transcriptions",
        &content_type(),
        stt_body(&[b"abc"]),
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", text(&body));
    assert_eq!(
        headers.get("x-media-items").unwrap(),
        "1",
        "the upstream overwrote it"
    );
    assert_eq!(
        headers.get("x-media-bytes").unwrap(),
        "3",
        "the upstream overwrote it"
    );
    assert_eq!(
        headers.get("x-upstream-trace").unwrap(),
        "trace-1",
        "unrelated header dropped"
    );
}

// go: internal/handlers/media/media_cap_verify_gaps_test.go::TestMediaUsage_SystemoneAndMiMoCarryUsage
#[tokio::test]
async fn systemone_and_mimo_carry_usage() {
    let router = Router::new().fallback(any(|| async {
        (
            [("content-type", "application/json")],
            r#"{"choices":[{"message":{"audio":{"data":"AAAA","format":"wav"}}}]}"#,
        )
    }));
    let address = serve(router).await;

    let (_dir, state): (_, ApiState) = state();
    seed_connection(
        &state,
        "conn-1",
        "openai",
        "apikey",
        1,
        json!({"apiKey": "sk-test", "baseUrl": format!("http://{address}")}),
    );
    let (status, headers, body) = post_to(
        crate::media::engine_routes(),
        &state,
        "/systemone",
        "application/json",
        br#"{"model":"openai/gpt-4o","state":"s","questions":{"q":"a"}}"#.to_vec(),
        &[],
    )
    .await;
    assert!(
        status.as_u16() < 500,
        "systemone lane failed: {status} {}",
        text(&body)
    );
    assert!(
        headers.contains_key("x-media-items"),
        "the systemone lane bypasses the funnel"
    );

    let (_dir, state) = crate::media::test_support::state();
    seed_connection(
        &state,
        "conn-mimo",
        "xiaomi-mimo",
        "apikey",
        1,
        json!({"apiKey": "sk-mimo", "baseUrl": format!("http://{address}")}),
    );
    let (status, headers, body) = post_to(
        crate::media::engine_routes(),
        &state,
        "/audio/speech",
        "application/json",
        br#"{"model":"xiaomi-mimo/tts","input":"hello"}"#.to_vec(),
        &[],
    )
    .await;
    assert!(
        status.as_u16() < 500,
        "MiMo speech lane failed: {status} {}",
        text(&body)
    );
    assert!(
        headers.contains_key("x-media-items"),
        "the MiMo speech lane bypasses the funnel"
    );
}
