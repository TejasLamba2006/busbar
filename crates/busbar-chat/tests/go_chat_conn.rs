use std::sync::Mutex;

use busbar_chat::conn_data::*;
use busbar_db::repo::ProviderConnection;
use serde_json::json;

// The decode memo and its counter are process-wide: these tests take turns.
static MEMO_LOCK: Mutex<()> = Mutex::new(());

const PROBE_CONN_DATA: &str = r#"{"apiKey":"sk-mock-key","baseUrl":"","priority":3,"providerSpecificData":{"baseUrl":"http://127.0.0.1:20199","proxyPoolId":"pool-1"},"rateLimitedUntil":"2026-12-04T00:00:00Z","oauthFailureCount":2}"#;

// go: internal/handlers/chat/conn_data_memo_test.go::TestParseConnectionDataDecodesTheBlobOnce
#[test]
fn parse_connection_data_decodes_the_blob_once() {
    let _turn = MEMO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_connection_data_memo();
    assert!(
        parse_connection_data(PROBE_CONN_DATA).is_some(),
        "a valid blob did not parse"
    );
    let before = connection_data_decodes();
    for _ in 0..200 {
        assert!(
            parse_connection_data(PROBE_CONN_DATA).is_some(),
            "the cached parse lost the blob"
        );
    }
    assert_eq!(
        connection_data_decodes(),
        before,
        "the blob is still decoded per call"
    );
}

// go: internal/handlers/chat/conn_data_memo_test.go::TestParseConnectionDataIsKeyedOnContent
#[test]
fn parse_connection_data_is_keyed_on_content() {
    let _turn = MEMO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_connection_data_memo();
    let (first, second) = (r#"{"apiKey":"sk-one"}"#, r#"{"apiKey":"sk-two"}"#);
    assert_eq!(
        parse_connection_data(first).expect("first").api_key,
        "sk-one"
    );
    assert_eq!(
        parse_connection_data(second).expect("second").api_key,
        "sk-two"
    );
    assert_eq!(
        parse_connection_data(first).expect("first again").api_key,
        "sk-one"
    );
}

// go: internal/handlers/chat/conn_data_memo_test.go::TestParseConnectionDataHandsBackACopy
#[test]
fn parse_connection_data_hands_back_a_copy() {
    let _turn = MEMO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_connection_data_memo();
    let mut one = parse_connection_data(PROBE_CONN_DATA).expect("parse");
    one.auth_type = "oauth".into();
    one.proxy_pool_id = "mutated".into();
    one.base_url = "http://elsewhere".into();
    let two = parse_connection_data(PROBE_CONN_DATA).expect("parse again");
    assert!(
        two.auth_type != "oauth"
            && two.proxy_pool_id != "mutated"
            && two.base_url != "http://elsewhere",
        "a caller's hydration leaked into the memo: {two:?}"
    );
    assert_eq!(two.api_key, "sk-mock-key");
    assert!(
        two.provider_specific_data["baseUrl"].is_string(),
        "{:?}",
        two.provider_specific_data
    );
}

// go: internal/handlers/chat/conn_data_memo_test.go::TestParseConnectionDataRejectsBadBlobs
#[test]
fn parse_connection_data_rejects_bad_blobs() {
    let _turn = MEMO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_connection_data_memo();
    assert!(
        parse_connection_data("").is_some(),
        "an empty blob is an empty connection"
    );
    assert!(
        parse_connection_data("{not json").is_none(),
        "a malformed blob parsed"
    );
}

fn row(name: Option<&str>) -> ProviderConnection {
    let mut conn: ProviderConnection = serde_json::from_value(json!({
        "id": "noauth", "provider": "x", "authType": "", "isActive": 1,
        "createdAt": "", "updatedAt": ""
    }))
    .expect("row");
    conn.name = name.map(str::to_owned);
    conn
}

// go: internal/handlers/chat/conn_identity_test.go::TestConnObjAccessorsAreNilSafe
#[test]
fn conn_obj_accessors_are_nil_safe() {
    assert_eq!(conn_obj_name(None), "");
    assert_eq!(conn_obj_email(None), "");
    assert_eq!(conn_obj_name(Some(&row(None))), "");
    assert_eq!(conn_obj_name(Some(&row(Some("Public")))), "Public");
}
