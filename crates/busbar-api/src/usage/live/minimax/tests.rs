use chrono::TimeZone;
use serde_json::json;

use super::*;

fn now() -> DateTime<FixedOffset> {
    Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
        .unwrap()
        .fixed_offset()
}

// go: internal/handlers/dashboard/usage_minimax_code_test.go::TestSignedMiniMaxCodeRequest_Signature
#[test]
fn signed_request_signature() {
    let site = site_for("minimax-code").unwrap();
    let signed = signed_request(&site, "/v1/api/user/info", "at", "42", None, &[], now());
    assert_eq!(signed.method, Method::GET);
    assert!(signed.payload.is_none());
    assert!(
        signed
            .url
            .starts_with(&format!("{}/v1/api/user/info?", site.agent)),
        "{}",
        signed.url
    );
    assert_eq!(signed.headers["Authorization"], "Bearer at");
    for field in [
        "client",
        "device_platform",
        "browser_name",
        "user_id",
        "app_id",
        "biz_id",
        "version_code",
    ] {
        assert!(
            signed.url.contains(&format!("{field}=")),
            "query is missing {field}: {}",
            signed.url
        );
    }
    assert!(signed.url.contains("user_id=42"));
    let ts = &signed.headers["x-timestamp"];
    assert_eq!(*ts, now().timestamp().to_string());
    assert_eq!(
        signed.headers["x-signature"],
        md5_hex(&format!("{ts}{SIGN_SECRET}"))
    );
    assert_eq!(signed.headers["yy"].len(), 32);
}

// go: internal/handlers/dashboard/usage_minimax_code_test.go::TestSignedMiniMaxCodeRequest_SignsThePOSTBody
#[test]
fn signed_request_signs_the_post_body() {
    let site = site_for("minimax-code-global").unwrap();
    let body = json!({"workspace_id": 7}).as_object().cloned().unwrap();
    let signed = signed_request(
        &site,
        "/matrix/api/v1/commerce/get_membership_info",
        "at",
        "42",
        Some(&body),
        &[],
        now(),
    );
    assert_eq!(signed.method, Method::POST);
    let payload = String::from_utf8(signed.payload.clone().unwrap()).unwrap();
    assert_eq!(payload, r#"{"workspace_id":7}"#);
    let ts = &signed.headers["x-timestamp"];
    assert_eq!(
        signed.headers["x-signature"],
        md5_hex(&format!("{ts}{SIGN_SECRET}{payload}"))
    );
}

// go: internal/handlers/dashboard/usage_minimax_code_test.go::TestMiniMaxCodeSites_AreDistinct
#[test]
fn sites_are_distinct() {
    let (cn, global) = (
        site_for("minimax-code").unwrap(),
        site_for("minimax-code-global").unwrap(),
    );
    assert_ne!(cn.agent, global.agent);
    assert_ne!(cn.platform, global.platform);
    assert!(cn.agent.contains("minimaxi.com"), "{}", cn.agent);
}

// go: internal/handlers/dashboard/usage_minimax_code_test.go::TestParseMiniMaxCodePlanWindows
#[test]
fn parse_plan_windows_cases() {
    let body = json!({
        "base_resp": {"status_code": 0},
        "model_remains": [
            {"model_name": "MiniMax-M3", "current_interval_remaining_percent": 80, "current_interval_status": 1,
             "start_time": 1767322445u64, "end_time": 1767326045u64, "current_weekly_remaining_percent": 0,
             "current_weekly_status": 2, "weekly_start_time": 1767322445u64, "weekly_end_time": 1767927245u64},
            {"model_name": "MiniMax-M2.7", "current_interval_status": 3, "current_weekly_status": 3,
             "current_interval_total_count": 0, "current_weekly_total_count": 0},
        ],
    });
    let windows = parse_plan_windows(body.as_object()).unwrap();
    assert_eq!(windows.len(), 2, "{windows:?}");
    assert_eq!(windows[0].name, "MiniMax-M3 · 1 hours");
    assert_eq!(windows[0].remaining, 80.0);
    assert_eq!(windows[1].name, "MiniMax-M3 · 7 days");
    assert_eq!(windows[1].remaining, 0.0);
}

// go: internal/handlers/dashboard/usage_minimax_code_test.go::TestParseMiniMaxCodePlanWindows_RejectsEmptyAnswer
#[test]
fn parse_plan_windows_rejects_empty_answer() {
    assert!(parse_plan_windows(json!({"base_resp": {"status_code": 0}}).as_object()).is_err());
    let error = parse_plan_windows(
        json!({"base_resp": {"status_code": 1001, "status_msg": "not signed in"}}).as_object(),
    )
    .unwrap_err();
    assert!(error.contains("not signed in"), "{error}");
}

// go: internal/handlers/dashboard/usage_minimax_code_test.go::TestCreditsQuota
#[test]
fn credits_quota_is_a_balance() {
    let q = credits_quota("1234.5");
    assert_eq!(q["isCreditBalance"], true);
    assert_eq!(q["currency"], "credits");
    assert_eq!(q["used"].as_f64(), Some(0.0));
    assert_eq!(q["total"].as_f64(), Some(1234.5));
}

// go: internal/handlers/dashboard/usage_minimax_code_test.go::TestMiniMaxCodeFailure_ReportsRefusedSignIn
#[test]
fn failure_reports_refused_sign_in() {
    let res = failure(&MmError {
        message: "MiniMax Code sign-in refused".into(),
        refused: true,
        unauthorized: false,
        retryable_5xx: false,
    });
    assert!(res.message.contains("sign-in expired"), "{}", res.message);
    assert!(res.quotas.is_empty());
    let other = failure(&MmError::other("account: HTTP 502"));
    assert!(!other.message.contains("sign-in expired"));
    assert_eq!(other.message, "account: HTTP 502");
}

// go: internal/handlers/dashboard/usage_minimax_code_test.go::TestMiniMaxCodePlanLabel
#[test]
fn plan_labels() {
    assert_eq!(plan_label(false, ""), "Free");
    assert_eq!(plan_label(true, ""), "M Plan");
    assert_eq!(plan_label(true, "Pro"), "M Plan Pro");
}

// go: internal/handlers/dashboard/usage_minimax_code_test.go::TestApplyMiniMaxLeaseForUsage
#[tokio::test]
async fn apply_lease_for_usage_cases() {
    let borrow = |_: Obj| async { Some("lease-token".to_owned()) };
    let mut data = json!({});
    assert!(apply_lease_for_usage("minimax-code", "mcode-lease", &mut data, borrow).await);
    assert_eq!(data["accessToken"], "lease-token");

    let mut data = json!({"providerSpecificData": {"authType": "mcode-lease", "mcodeDataDir": "/tmp/fake-install"}});
    assert!(apply_lease_for_usage("minimax-code-global", "", &mut data, borrow).await);
    assert_eq!(data["accessToken"], "lease-token");

    let mut data = json!({});
    assert!(!apply_lease_for_usage("minimax-code", "oauth", &mut data, borrow).await);
    assert!(data.get("accessToken").is_none());

    let mut data = json!({});
    assert!(!apply_lease_for_usage("deepseek", "mcode-lease", &mut data, borrow).await);

    let mut data = json!({});
    assert!(
        !apply_lease_for_usage("minimax-code", "mcode-lease", &mut data, |_: Obj| async {
            None
        })
        .await
    );
    assert!(data.get("accessToken").is_none());
}

// go: internal/handlers/dashboard/minimax_code_reply_test.go::TestMiniMaxCodeHTTPError
#[test]
fn minimax_http_errors_format_and_classify_server_statuses() {
    let with_reply = MmError::http(500, "check-in status", "Something went wrong.; code 1");
    assert_eq!(with_reply.message, "check-in status: HTTP 500: Something went wrong.; code 1");
    let bare = MmError::http(502, "account", "");
    assert_eq!(bare.message, "account: HTTP 502");
    assert!(is_http_5xx(&with_reply));
    assert!(is_http_5xx(&bare));
    assert!(!is_http_5xx(&MmError::http(404, "x", "")));
    assert!(!is_http_5xx(&MmError {
        message: "refused (HTTP 401)".into(),
        refused: true,
        unauthorized: false,
        retryable_5xx: false,
    }));
    assert!(!is_http_5xx(&MmError::other("boom")));
}

// go: internal/handlers/dashboard/minimax_code_reply_test.go::TestMiniMaxCodeReplyExcerpt
#[test]
fn reply_excerpt_masks_tokens_and_prefers_json_words() {
    let cases = [
        (r#"{"base_resp":{"status_code":1406011050,"status_msg":"Something went wrong. Please try again later."}}"#.as_bytes(), "", "Something went wrong. Please try again later.; code 1406011050"),
        (r#"{"error":"internal error","code":50001}"#.as_bytes(), "", "error internal error; code 50001"),
        (r#"{"error":{"message":"boom","code":1000}}"#.as_bytes(), "", "error boom; code 1000"),
        (r#"{"message":"try again later"}"#.as_bytes(), "", "try again later"),
        (b"<html>\n<head><title>500 Internal Server Error</title><style>body{x:1}</style></head>\n<body>\n<center><h1>500   Internal Server Error</h1></center>\n<hr><center>nginx</center>\n</body></html>".as_slice(), "", "500 Internal Server Error 500 Internal Server Error nginx"),
        (b"  \n".as_slice(), "", "an empty reply"),
        (r#"{"message":"token secret-token-value rejected"}"#.as_bytes(), "secret-token-value", "token … rejected"),
        (r#"{"message":"bad Bearer abcdef123456 value"}"#.as_bytes(), "", "bad Bearer … value"),
    ];
    for (body, access, want) in cases {
        assert_eq!(reply_excerpt(body, access), want);
    }
}

// go: internal/handlers/dashboard/minimax_code_reply_test.go::TestMiniMaxCodeReplyExcerpt_LongReplyCut
#[test]
fn reply_excerpt_collapses_and_cuts_long_replies() {
    let body = format!("upstream   failed\n\t{}", "x".repeat(5000));
    let excerpt = reply_excerpt(body.as_bytes(), "");
    assert!(excerpt.starts_with("upstream failed xxx"));
    assert!(excerpt.chars().count() <= 201);
    assert!(excerpt.ends_with('…'));
}


// go: internal/handlers/dashboard/minimax_checkin_test.go::TestMiniMaxCodeRefusalError
#[test]
fn refusal_error_tells_a_401_from_a_403() {
    let unauthorized = MmError::refusal(401, "check-in");
    let forbidden = MmError::refusal(403, "check-in");
    // The quota route's contract: both statuses refuse the sign-in.
    assert!(unauthorized.refused && forbidden.refused);
    // The check-in hook renews only on a 401.
    assert!(unauthorized.unauthorized);
    assert!(!forbidden.unauthorized);
    assert_eq!(forbidden.message, "MiniMax Code sign-in refused (check-in: HTTP 403)");
}

// go: internal/handlers/dashboard/minimax_checkin_test.go::TestSignedMiniMaxCodeRequest_CheckinQuery
#[test]
fn signed_request_with_the_checkin_query_asks_as_the_desktop_client() {
    let site = site_for("minimax-code").unwrap();
    let body = Obj::new();
    let signed = signed_request(&site, "/minimax-cloud/api/v1/signin/claim", "at", "42", Some(&body), &CHECKIN_QUERY, now());
    assert_eq!(signed.method, Method::POST);
    for want in ["device_platform=web", "is_desktop=1", "desktop_version=0.6.12", "user_id=42"] {
        assert!(signed.url.contains(want), "query missing {want}: {}", signed.url);
    }
    assert!(
        !signed.url.contains("device_platform=mcode"),
        "check-in must ask as the desktop client, not mcode: {}",
        signed.url
    );
    let payload = String::from_utf8(signed.payload.clone().unwrap()).unwrap();
    let timestamp = &signed.headers["x-timestamp"];
    assert_eq!(
        signed.headers["x-signature"],
        md5_hex(&format!("{timestamp}{SIGN_SECRET}{payload}"))
    );
    // The default mcode signature must differ from the desktop one.
    let default = signed_request(&site, "/minimax-cloud/api/v1/signin/claim", "at", "42", Some(&body), &[], now());
    assert_ne!(default.headers["yy"], signed.headers["yy"], "the check-in query must change the yy signature");
}
