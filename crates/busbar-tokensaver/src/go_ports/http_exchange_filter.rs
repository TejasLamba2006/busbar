use super::fixtures::{CURL_EXCHANGE_FIXTURE, CURL_JSONEXCHANGE_FIXTURE, CURL_METER_FIXTURE};
use super::*;

// go: internal/tokensaver/http_exchange_filter_test.go::TestCurlExchangeFilterKeepsStatusAndBodyHead
#[test]
fn keeps_status_and_body_head() {
    let got = tool_result("curl -i https://example.com", CURL_EXCHANGE_FIXTURE);
    assert!(got.contains("HTTP/2 200"), "{got}");
    assert!(got.contains("<!doctype html>"), "{got}");
    for noise in ["cf-ray:", "alt-svc:", "cf-cache-status:", "accept-ranges:"] {
        assert!(!got.contains(noise), "noise {noise:?}\n{got}");
    }
    assert!(body_line_count(&got) < body_line_count(CURL_EXCHANGE_FIXTURE));
}

// go: internal/tokensaver/http_exchange_filter_test.go::TestCurlExchangeFilterNeverManglesJSONBody
#[test]
fn never_mangles_json_body() {
    let got = tool_result("curl -i https://httpbin.org/get", CURL_JSONEXCHANGE_FIXTURE);
    for want in [
        "\"args\": {},",
        "\"Accept\": \"application/json\",",
        "\"origin\": \"103.151.172.96\",",
        "\"url\": \"https://httpbin.org/get\"",
        "}",
    ] {
        assert!(got.contains(want), "want {want:?}\n{got}");
    }
    let sep = got
        .find("\n\n")
        .unwrap_or_else(|| panic!("the header/body separator is gone:\n{got}"));
    assert!(
        serde_json::from_str::<Value>(&got[sep + 2..]).is_ok(),
        "{got}"
    );
}

// go: internal/tokensaver/http_exchange_filter_test.go::TestCurlExchangeFilterDropsProgressMeter
#[test]
fn drops_progress_meter() {
    let got = tool_result(
        "curl -i -o /dev/null --limit-rate 20k https://example.com",
        CURL_METER_FIXTURE,
    );
    assert!(got.contains("HTTP/2 200"), "{got}");
    assert!(!got.contains("% Total") && !got.contains("Dload"), "{got}");
    assert!(body_line_count(&got) < body_line_count(CURL_METER_FIXTURE));
}
