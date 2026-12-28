//! Port of Go `internal/webhook/webhook_test.go`: wire contract, masking, dedupe, event set and
//! the config cache of the outbound webhook emitter. The emitter is process-wide state, so every
//! test takes `TURN` and resets it.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{Router, body::Body, http::Request};
use busbar_auth::webhook::{self, SIGNATURE_HEADER};
use busbar_db::settings::{SettingsData, WebhookEventsConfig};
use serde_json::{Value, json};
use tokio::sync::mpsc::Receiver;

static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// One POST the receiver saw.
struct Delivered {
    body: Vec<u8>,
    signature: String,
}

async fn receiver() -> (String, Receiver<Delivered>) {
    let (tx, rx) = tokio::sync::mpsc::channel::<Delivered>(16);
    let app = Router::new().fallback(move |request: Request<Body>| {
        let tx = tx.clone();
        async move {
            let signature = request
                .headers()
                .get(SIGNATURE_HEADER)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            let body = axum::body::to_bytes(request.into_body(), 1 << 20).await.unwrap_or_default();
            let _ = tx.send(Delivered { body: body.to_vec(), signature }).await;
            axum::http::StatusCode::OK
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let url = format!("http://{}", listener.local_addr().expect("address"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("receiver") });
    (url, rx)
}

async fn wait_one(rx: &mut Receiver<Delivered>) -> Delivered {
    tokio::time::timeout(Duration::from_secs(3), rx.recv())
        .await
        .expect("no webhook delivery within 3s")
        .expect("receiver closed")
}

async fn assert_none(rx: &mut Receiver<Delivered>) {
    if let Ok(Some(delivered)) = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
        panic!("unexpected delivery: {}", String::from_utf8_lossy(&delivered.body));
    }
}

fn source_for(settings: SettingsData) {
    webhook::set_source(Arc::new(move || Some(settings.clone())));
}

fn settings(url: &str, events: WebhookEventsConfig) -> SettingsData {
    SettingsData {
        webhook_enabled: true,
        webhook_url: url.to_owned(),
        webhook_events: events,
        ..SettingsData::default()
    }
}

fn usage_only() -> WebhookEventsConfig {
    WebhookEventsConfig { usage: true, ..WebhookEventsConfig::default() }
}

fn json_body(delivered: &Delivered) -> Value {
    serde_json::from_slice(&delivered.body).expect("body is JSON")
}

// go: internal/webhook/webhook_test.go::TestNotifySignsAndDelivers
#[tokio::test]
async fn notify_signs_and_delivers() {
    let _turn = TURN.lock().await;
    webhook::reset_for_test();
    let (url, mut rx) = receiver().await;
    source_for(SettingsData {
        webhook_secret: "s3cret".into(),
        ..settings(&url, usage_only())
    });
    webhook::notify("usage", json!({"event": "usage", "model": "m"}));
    let delivered = wait_one(&mut rx).await;
    json_body(&delivered);
    assert_eq!(delivered.signature, webhook::signature("s3cret", &delivered.body));
    assert!(delivered.signature.starts_with("sha256="));
    webhook::reset_for_test();
}

// go: internal/webhook/webhook_test.go::TestNotifySkipsWhenDisabled
#[tokio::test]
async fn notify_skips_when_disabled() {
    let _turn = TURN.lock().await;
    let (url, mut rx) = receiver().await;
    let cases = [
        ("not enabled", SettingsData { webhook_enabled: false, ..settings(&url, usage_only()) }),
        ("no url", settings("", usage_only())),
        ("flag off", settings(&url, WebhookEventsConfig::default())),
    ];
    for (name, case) in cases {
        webhook::reset_for_test();
        source_for(case);
        webhook::notify("usage", json!({"event": "usage"}));
        assert_none(&mut rx).await;
        eprintln!("{name}: silent");
    }
    webhook::reset_for_test();
}

// go: internal/webhook/webhook_test.go::TestNotifyMasksCredentialFieldsByDefault
#[tokio::test]
async fn notify_masks_credential_fields_by_default() {
    let _turn = TURN.lock().await;
    webhook::reset_for_test();
    let (url, mut rx) = receiver().await;
    source_for(settings(&url, usage_only()));
    webhook::notify("usage", json!({"event": "usage", "apiKey": "sk-live-credential", "model": "m"}));
    let delivered = wait_one(&mut rx).await;
    let payload = json_body(&delivered);
    assert_eq!(payload["apiKey"], "[masked]");
    assert_eq!(payload["model"], "m");
    assert!(!String::from_utf8_lossy(&delivered.body).contains("sk-live-credential"));
    webhook::reset_for_test();
}

// go: internal/webhook/webhook_test.go::TestNotifyMaskOffKeepsCallerForm
#[tokio::test]
async fn notify_mask_off_keeps_the_caller_form() {
    let _turn = TURN.lock().await;
    webhook::reset_for_test();
    let (url, mut rx) = receiver().await;
    source_for(settings(
        &url,
        WebhookEventsConfig { usage: true, mask_credentials: Some(false), ..WebhookEventsConfig::default() },
    ));
    webhook::notify("usage", json!({"event": "usage", "apiKey": "sk-***abcd"}));
    let payload = json_body(&wait_one(&mut rx).await);
    assert_eq!(payload["apiKey"], "sk-***abcd");
    webhook::reset_for_test();
}

// go: internal/webhook/webhook_test.go::TestQuotaDedupeOneDeliveryPerScopeAndEvent
#[tokio::test]
async fn quota_dedupe_delivers_once_per_scope_and_event() {
    let _turn = TURN.lock().await;
    webhook::reset_for_test();
    let (url, mut rx) = receiver().await;
    source_for(settings(&url, WebhookEventsConfig { quota: true, ..WebhookEventsConfig::default() }));
    let first = json!({"event": "quota", "name": "budget_exhausted", "apiKeyId": "k1"});
    webhook::notify("quota", first.clone());
    wait_one(&mut rx).await;
    // Same scope and event inside the window: suppressed.
    webhook::notify("quota", first);
    webhook::notify("quota", json!({"event": "quota", "name": "budget_exhausted", "apiKeyId": "k2"}));
    webhook::notify("quota", json!({"event": "quota", "name": "budget_approaching", "apiKeyId": "k1"}));
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..2 {
        let payload = json_body(&wait_one(&mut rx).await);
        seen.insert(format!("{}|{}", payload["apiKeyId"].as_str().unwrap(), payload["name"].as_str().unwrap()));
    }
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        ["k1|budget_approaching", "k2|budget_exhausted"],
        "the dedupe window must deliver exactly k2|budget_exhausted and k1|budget_approaching"
    );
    assert_none(&mut rx).await;
    webhook::reset_for_test();
}

// go: internal/webhook/webhook_test.go::TestUnknownEventNotDelivered
#[tokio::test]
async fn unknown_event_is_not_delivered() {
    let _turn = TURN.lock().await;
    webhook::reset_for_test();
    let (url, mut rx) = receiver().await;
    source_for(settings(&url, usage_only()));
    webhook::notify("nonsense", json!({"event": "nonsense"}));
    assert_none(&mut rx).await;
    webhook::notify("usage", json!({"event": "usage"}));
    wait_one(&mut rx).await;
    webhook::reset_for_test();
}

// go: internal/webhook/webhook_test.go::TestConfigCachedAcrossEvents
#[tokio::test]
async fn config_is_cached_across_events() {
    let _turn = TURN.lock().await;
    webhook::reset_for_test();
    let (url, mut rx) = receiver().await;
    let reads = Arc::new(AtomicUsize::new(0));
    let counter = reads.clone();
    webhook::set_source(Arc::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
        Some(settings(&url, usage_only()))
    }));
    for n in 0..3 {
        webhook::notify("usage", json!({"event": "usage", "n": n}));
        wait_one(&mut rx).await;
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1, "settings read more than once for 3 events (config cache)");
    webhook::reset_for_test();
}

// go: internal/webhook/webhook_test.go::TestNoSourceConfiguredIsNoop
#[tokio::test]
async fn no_source_configured_is_a_noop() {
    let _turn = TURN.lock().await;
    webhook::reset_for_test();
    webhook::notify("usage", json!({"event": "usage"}));
    tokio::time::sleep(Duration::from_millis(50)).await;
    webhook::reset_for_test();
}
