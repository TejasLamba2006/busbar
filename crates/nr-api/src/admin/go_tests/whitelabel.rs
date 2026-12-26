use serde_json::{Map, Value, json};

use super::super::normalization::{
    apply_whitelabel_update, normalize_logo_url, normalize_nav, normalize_text, sanitize_whitelabel,
};
use super::super::test_support::{call, test_state};

fn blank(runes: usize) -> Value {
    Value::String("\0".repeat(runes))
}

fn text_cases(max: usize, cases: &[(&str, Value, Option<&str>)]) {
    for (name, input, want) in cases {
        assert_eq!(normalize_text(input, max).as_deref(), *want, "case: {name}");
    }
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestNormalizeAppName
#[test]
fn normalize_app_name() {
    text_cases(
        60,
        &[
            ("plain", json!("Acme Gateway"), Some("Acme Gateway")),
            ("trim", json!("  Acme Gateway  "), Some("Acme Gateway")),
            ("empty clears", json!("   "), Some("")),
            ("number", json!(42), None),
            ("list", json!(["a"]), None),
        ],
    );
    assert_eq!(
        normalize_text(&blank(70), 60).unwrap().chars().count(),
        60,
        "over the rune cap is truncated"
    );
}

fn logo_cases(max: usize) {
    let long = Value::String(format!("https://example.com/{}", "\0".repeat(max)));
    for (name, input, want) in [
        (
            "https",
            json!("https://example.com/logo.png"),
            Some("https://example.com/logo.png"),
        ),
        ("local path", json!("/logo.png"), Some("/logo.png")),
        ("empty clears", json!("  "), Some("")),
        ("protocol-relative", json!("//example.com/logo.png"), None),
        ("http", json!("http://example.com/logo.png"), None),
        ("javascript", json!("javascript:alert(1)"), None),
        ("data url", json!("data:image/svg+xml;base64,AAAA"), None),
        ("over cap", long, None),
        ("number", json!(7), None),
    ] {
        assert_eq!(
            normalize_logo_url(&input, max).as_deref(),
            want,
            "case: {name}"
        );
    }
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestNormalizeAppLogoUrl
#[test]
fn normalize_app_logo_url() {
    logo_cases(500);
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestNormalizeAppDescription
#[test]
fn normalize_app_description() {
    text_cases(
        200,
        &[
            (
                "plain",
                json!("A short description"),
                Some("A short description"),
            ),
            ("trim", json!("  description  "), Some("description")),
            ("empty", json!("  "), Some("")),
            ("number", json!(42), None),
            ("list", json!(["a"]), None),
        ],
    );
    assert_eq!(
        normalize_text(&blank(210), 200).unwrap().chars().count(),
        200
    );
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestNormalizeAppTagline
#[test]
fn normalize_app_tagline() {
    text_cases(
        80,
        &[
            (
                "plain",
                json!("Your gateway, your rules"),
                Some("Your gateway, your rules"),
            ),
            ("trim", json!("  tagline  "), Some("tagline")),
            ("empty", json!("  "), Some("")),
            ("number", json!(42), None),
        ],
    );
    assert_eq!(normalize_text(&blank(90), 80).unwrap().chars().count(), 80);
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestNormalizeLoginLogoUrl
#[test]
fn normalize_login_logo_url() {
    logo_cases(500);
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestNormalizeTrayAppName
#[test]
fn normalize_tray_app_name() {
    text_cases(
        60,
        &[
            ("plain", json!("9router-go"), Some("9router-go")),
            ("trim", json!("  My Tray  "), Some("My Tray")),
            ("empty", json!("  "), Some("")),
            ("number", json!(42), None),
        ],
    );
    assert_eq!(normalize_text(&blank(70), 60).unwrap().chars().count(), 60);
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestNormalizeTrayIconUrl
#[test]
fn normalize_tray_icon_url() {
    logo_cases(500);
}

fn map(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestApplyWhitelabelUpdateClearsOnBadPayload
#[test]
fn apply_whitelabel_update_clears_on_bad_payload() {
    let mut updates = map(json!({
        "appName": 42,
        "appLogoUrl": "http://insecure.example/logo.png",
        "appDescription": 42,
        "appTagline": 42,
        "loginLogo": "http://insecure.example/login.png",
        "trayAppName": 42,
        "trayIcon": "http://insecure.example/tray.ico",
    }));
    apply_whitelabel_update(&mut updates);
    for (key, value) in &updates {
        assert!(value.is_null(), "{key} = {value}, want null");
    }
    assert_eq!(updates.len(), 7);
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestApplyWhitelabelUpdateKeepsGoodPayload
#[test]
fn apply_whitelabel_update_keeps_good_payload() {
    let mut updates = map(json!({
        "appName": "  Acme Gateway  ",
        "appLogoUrl": "https://example.com/logo.png",
        "appDescription": "  A gateway.  ",
        "appTagline": "  Your rules  ",
        "loginLogo": "https://example.com/login.png",
        "trayAppName": "  Acme Tray  ",
        "trayIcon": "https://example.com/tray.ico",
    }));
    apply_whitelabel_update(&mut updates);
    assert_eq!(
        Value::Object(updates),
        json!({
            "appName": "Acme Gateway",
            "appLogoUrl": "https://example.com/logo.png",
            "appDescription": "A gateway.",
            "appTagline": "Your rules",
            "loginLogo": "https://example.com/login.png",
            "trayAppName": "Acme Tray",
            "trayIcon": "https://example.com/tray.ico",
        })
    );
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestSanitizeWhitelabelDropsUnusableStoredValues
#[test]
fn sanitize_whitelabel_drops_unusable_stored_values() {
    let mut settings = map(json!({
        "appName": "   ",
        "appLogoUrl": "//evil.example/logo.png",
        "appDescription": "   ",
        "appTagline": "   ",
        "loginLogo": "//evil.example/login.png",
        "trayAppName": "   ",
        "trayIcon": "//evil.example/tray.ico",
        "unrelated": "kept",
    }));
    sanitize_whitelabel(&mut settings);
    assert_eq!(Value::Object(settings), json!({"unrelated": "kept"}));
}

// go: internal/handlers/dashboard/whitelabel_test.go::TestSanitizeWhitelabelKeepsUsableStoredValues
#[test]
fn sanitize_whitelabel_keeps_usable_stored_values() {
    let mut settings = map(json!({
        "appName": "  Acme Gateway  ",
        "appLogoUrl": "/logo.png",
        "appDescription": "  A gateway.  ",
        "appTagline": "  Your rules  ",
        "loginLogo": "/login.png",
        "trayAppName": "  Acme Tray  ",
        "trayIcon": "/tray.png",
    }));
    sanitize_whitelabel(&mut settings);
    assert_eq!(
        Value::Object(settings),
        json!({
            "appName": "Acme Gateway",
            "appLogoUrl": "/logo.png",
            "appDescription": "A gateway.",
            "appTagline": "Your rules",
            "loginLogo": "/login.png",
            "trayAppName": "Acme Tray",
            "trayIcon": "/tray.png",
        })
    );
}

// go: internal/handlers/dashboard/navvisibility_test.go::TestNormalizeNavVisibility
#[test]
fn normalize_nav_visibility() {
    let tabs =
        |count: usize| -> Vec<Value> { (0..count).map(|i| json!(format!("tab-{i:02}"))).collect() };
    let hidden_of = |value: &Value| -> Vec<String> {
        value["hidden"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    };
    for (name, input) in [
        ("nil", Value::Null),
        ("scalar", json!("quota")),
        ("no hidden list", json!({"visible": ["quota"]})),
        ("scalar hidden", json!({"hidden": "quota"})),
        (
            "scalar order",
            json!({"hidden": ["quota"], "order": "plans"}),
        ),
    ] {
        assert!(normalize_nav(&input).is_none(), "case: {name}");
    }
    assert_eq!(
        normalize_nav(&json!({"hidden": []})).unwrap(),
        json!({"hidden": []})
    );
    let got = normalize_nav(
        &json!({"hidden": ["Quota", " quota ", "media-tts", "MEDIA-TTS", "settings"]}),
    )
    .unwrap();
    assert_eq!(hidden_of(&got), ["quota", "media-tts"]);
    let got = normalize_nav(&json!({"hidden": ["bad id", "../etc", "", "quota"]})).unwrap();
    assert_eq!(hidden_of(&got), ["quota"]);
    let got = normalize_nav(&json!({"hidden": tabs(40)})).unwrap();
    let hidden = hidden_of(&got);
    assert_eq!(hidden.len(), 32);
    assert_eq!(&hidden[..2], ["tab-00", "tab-01"]);
    let got = normalize_nav(&json!({"hidden": ["quota"]})).unwrap();
    assert!(got.get("order").is_none());
    let got =
        normalize_nav(&json!({"hidden": [], "order": ["plans", "settings", "quota"]})).unwrap();
    assert_eq!(got["order"], json!(["plans", "settings", "quota"]));
    let got =
        normalize_nav(&json!({"hidden": [], "order": ["Plans", " plans ", " quota ", "bad id"]}))
            .unwrap();
    assert_eq!(got["order"], json!(["plans", "quota"]));
    let got = normalize_nav(&json!({"hidden": [], "order": tabs(70)})).unwrap();
    assert_eq!(got["order"].as_array().unwrap().len(), 64);
    assert_eq!(got["order"][0], "tab-00");
}

// go: internal/handlers/dashboard/navvisibility_test.go::TestHandleUpdateSettingsNavVisibility
#[tokio::test]
async fn handle_update_settings_nav_visibility() {
    let (_file, state) = test_state();
    let put = |body: &'static str| {
        let state = state.clone();
        async move {
            let (status, _) = call(&state, "PUT", "/api/settings", Some(body)).await;
            assert_eq!(status, axum::http::StatusCode::OK);
        }
    };
    put(r#"{"navVisibility":{"hidden":["quota","SETTINGS","odd id","quota","media-tts"]}}"#).await;
    let (_, body) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(
        body["navVisibility"]["hidden"],
        json!(["quota", "media-tts"])
    );
    put(r#"{"navVisibility":{"hidden":[]}}"#).await;
    let (_, body) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(body["navVisibility"]["hidden"], json!([]));
    put(r#"{"navVisibility":{"hidden":["quota"],"order":["plans","settings","quota"]}}"#).await;
    let (_, body) = call(&state, "GET", "/api/settings", None).await;
    assert_eq!(
        body["navVisibility"]["order"],
        json!(["plans", "settings", "quota"])
    );
    assert_eq!(body["navVisibility"]["hidden"], json!(["quota"]));
    put(r#"{"navVisibility":{"hidden":["quota"]}}"#).await;
    put(r#"{"navVisibility":{"hidden":"quota"}}"#).await;
    let (_, body) = call(&state, "GET", "/api/settings", None).await;
    assert!(
        body.get("navVisibility").is_none(),
        "unparsable payload must clear: {body}"
    );
}
