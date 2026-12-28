use super::{
    CONSENT_VERSION, Ctx, PENDING_CAP, PENDING_TTL, PollStatus, pending, pending_known,
    pending_store, poll_token, routes_at,
};
use crate::test_support::{assert_sealed, call, json_request, serve, test_state, with_vault};
use axum::{Router, http::{StatusCode, Uri}};
use busbar_api::ApiState;
use serde_json::Value;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

/// The pending table is process-global (as in Go), so the tests that read or reset it run one
/// at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A stand-in for api.freepi.ai's auth surface. It records every path it was called with,
/// which is how the consent gate is proven: a declined login must not touch the server at all.
struct Fake {
    paths: Mutex<Vec<String>>,
    /// How many polls answer "pending" before granting.
    token_polls: usize,
    polls: AtomicUsize,
    /// When set, POST /auth/token answers 403 with this code.
    consent_code: Option<&'static str>,
}

impl Fake {
    fn called(&self, path: &str) -> bool {
        self.paths.lock().unwrap().iter().any(|p| p == path)
    }
    fn called_paths(&self) -> Vec<String> {
        self.paths.lock().unwrap().clone()
    }
}

fn reply(status: u16, body: &str) -> (StatusCode, [(&'static str, &'static str); 1], String) {
    (
        StatusCode::from_u16(status).unwrap(),
        [("content-type", "application/json")],
        body.to_owned(),
    )
}

async fn fake(token_polls: usize, consent_code: Option<&'static str>, session: &str) -> (Arc<Fake>, String) {
    let fake = Arc::new(Fake {
        paths: Mutex::new(Vec::new()),
        token_polls,
        polls: AtomicUsize::new(0),
        consent_code,
    });
    let handler = fake.clone();
    let session = session.to_owned();
    let base = serve(Router::new().fallback(move |uri: Uri| {
        let (fake, session) = (handler.clone(), session.clone());
        async move {
            fake.paths.lock().unwrap().push(uri.path().to_owned());
            match uri.path() {
                "/auth/github/device" => reply(200, &format!(r#"{{"session_id":"{session}","user_code":"ABCD-1234","verification_uri":"https://github.com/login/device","interval":5,"expires_in":900}}"#)),
                "/auth/consent" => reply(200, "{}"),
                "/auth/token" => {
                    let polls = fake.polls.fetch_add(1, Ordering::SeqCst) + 1;
                    if let Some(code) = fake.consent_code {
                        return reply(403, &format!(r#"{{"code":"{code}"}}"#));
                    }
                    if polls <= fake.token_polls {
                        return reply(200, r#"{"retry_after":7}"#);
                    }
                    reply(200, r#"{"token":"jwt-from-device-flow"}"#)
                }
                "/session/reset" => reply(200, r#"{"released":true}"#),
                "/client-version" => reply(200, r#"{"min":"0.6.2","latest":"0.7","model":"deepseek/deepseek-v4-flash","models":[{"id":"deepseek/deepseek-v4-flash","name":"Flash"},{"id":"deepseek/deepseek-v4-pro","name":"Pro"}]}"#),
                _ => reply(404, r#"{"error":"not found"}"#),
            }
        }
    }))
    .await;
    (fake, base)
}

fn app(state: &ApiState, base: &str) -> Router {
    routes_at(state.clone(), base.to_owned())
}

fn accepted() -> String {
    format!(r#"{{"consentAccepted":true,"consentVersion":"{CONSENT_VERSION}"}}"#)
}

// go: internal/handlers/oauth/free_pi_test.go::TestFreePiInitiate_DeclinedConsentMakesNoServerCall
#[tokio::test]
async fn declined_consent_makes_no_server_call() {
    let _serial = SERIAL.lock().await;
    let (state, _dir) = test_state();
    let (fake, base) = fake(0, None, "sess-declined").await;
    for (name, body) in [
        ("field absent", "{}"),
        ("explicitly false", r#"{"consentAccepted":false}"#),
        ("malformed body", "not json"),
    ] {
        let (status, _) = call(
            app(&state, &base),
            json_request("POST", "/api/oauth/free-pi/initiate", body),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}");
        assert!(
            fake.called_paths().is_empty(),
            "{name}: declining still called upstream: {:?}",
            fake.called_paths()
        );
    }
}

// go: internal/handlers/oauth/free_pi_test.go::TestFreePiInitiate_StaleConsentVersionIsRejected
#[tokio::test]
async fn stale_consent_version_is_rejected_without_a_server_call() {
    let _serial = SERIAL.lock().await;
    let (state, _dir) = test_state();
    let (fake, base) = fake(0, None, "sess-stale").await;
    let (status, _) = call(
        app(&state, &base),
        json_request(
            "POST",
            "/api/oauth/free-pi/initiate",
            r#"{"consentAccepted":true,"consentVersion":"3"}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(fake.called_paths().is_empty(), "{:?}", fake.called_paths());
}

// go: internal/handlers/oauth/free_pi_test.go::TestFreePiInitiate_AcceptedConsentStartsAndRecordsConsent
#[tokio::test]
async fn accepted_consent_starts_the_flow_and_records_consent() {
    let _serial = SERIAL.lock().await;
    let (state, _dir) = test_state();
    let (fake, base) = fake(0, None, "sess-accepted").await;
    let (status, got) = call(
        app(&state, &base),
        json_request("POST", "/api/oauth/free-pi/initiate", &accepted()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got["sessionId"], "sess-accepted");
    assert_eq!(got["userCode"], "ABCD-1234");
    assert_eq!(got["interval"], 5);
    assert!(fake.called("/auth/github/device"), "device code was never requested");
    assert!(
        fake.called("/auth/consent"),
        "consent was never recorded; the token poll would then 403"
    );
}

// go: internal/handlers/oauth/free_pi_test.go::TestFreePiPoll_PendingThenConnectedPersistsConnection
#[tokio::test]
async fn poll_pending_then_connected_persists_the_connection() {
    let _serial = SERIAL.lock().await;
    let (state, _dir) = test_state();
    let (fake, base) = fake(1, None, "sess-connect").await;

    // A poll for an unknown session is refused: forwarding arbitrary ids upstream would make
    // this a proxy for logins it never opened. 410 tells the dashboard the attempt is dead.
    let (status, _) = call(
        app(&state, &base),
        json_request("POST", "/api/oauth/free-pi/poll", r#"{"sessionId":"nope"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
    assert!(!fake.called("/auth/token"), "an unknown session id was forwarded upstream");

    call(
        app(&state, &base),
        json_request("POST", "/api/oauth/free-pi/initiate", &accepted()),
    )
    .await;
    let poll = || json_request("POST", "/api/oauth/free-pi/poll", r#"{"sessionId":"sess-connect"}"#);

    let (_, pending_body) = call(app(&state, &base), poll()).await;
    assert_eq!(pending_body["status"], "pending");
    assert_eq!(pending_body["retryAfter"], 7, "the server's retry hint");

    let (_, done) = call(app(&state, &base), poll()).await;
    assert_eq!(done["status"], "connected", "{done}");
    assert!(done["connectionId"].as_str().unwrap().starts_with("fp-"));
    // models[].id is the value a request has to send, so the catalogue must be consulted.
    assert!(fake.called("/client-version"), "model catalogue never fetched");
    // A completed login is forgotten, so a replay cannot mint a second connection.
    assert!(!pending_known("sess-connect"));
}

// go: internal/handlers/oauth/free_pi_test.go::TestFreePiPoll_ConsentRequiredIsTerminal
#[tokio::test]
async fn consent_required_is_terminal() {
    let _serial = SERIAL.lock().await;
    let (state, _dir) = test_state();
    let (_fake, base) = fake(0, Some("consent_required"), "sess-consent").await;
    call(
        app(&state, &base),
        json_request("POST", "/api/oauth/free-pi/initiate", &accepted()),
    )
    .await;
    let (_, body) = call(
        app(&state, &base),
        json_request("POST", "/api/oauth/free-pi/poll", r#"{"sessionId":"sess-consent"}"#),
    )
    .await;
    assert_eq!(body["status"], "consent_required");
    assert!(!body["message"].as_str().unwrap_or_default().is_empty(), "no explanation for the user");
    assert!(!pending_known("sess-consent"), "a consent-required session should be dropped");
}

// go: internal/handlers/oauth/free_pi_test.go::TestFreePiConsent_IsServedVerbatim
#[tokio::test]
async fn consent_text_keeps_its_disclosures() {
    let (state, _dir) = test_state();
    let (status, body) = call(
        app(&state, "http://127.0.0.1:1"),
        json_request("GET", "/api/oauth/free-pi/consent", ""),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["version"], CONSENT_VERSION);
    let text = body["text"].as_str().unwrap();
    for want in [
        "used to train models",
        "receives excerpts of your recent conversation",
        "no opt-out",
    ] {
        assert!(text.contains(want), "consent text lost the {want:?} disclosure");
    }
}

// go: internal/handlers/oauth/free_pi_test.go::TestFreePiPendingTableIsBounded
#[tokio::test]
async fn pending_table_is_bounded() {
    let _serial = SERIAL.lock().await;
    pending().clear();
    for i in 0..PENDING_CAP * 3 {
        pending_store(&format!("bounded-{i}"), 300);
    }
    let size = pending().len();
    assert!(size <= PENDING_CAP, "pending table grew to {size} entries, cap is {PENDING_CAP}");
}

// go: internal/handlers/oauth/free_pi_test.go::TestFreePiSessionReset_RequiresConnection
#[tokio::test]
async fn session_reset_requires_a_connection_id() {
    let (state, _dir) = test_state();
    let (_fake, base) = fake(0, None, "sess-reset").await;
    let (status, _) = call(
        app(&state, &base),
        json_request("POST", "/api/oauth/free-pi/session/reset", "{}"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// go: internal/handlers/oauth/free_pi_poll_test.go::TestFreePiPollToken_RealShapes
#[tokio::test]
async fn poll_token_classifies_the_real_reply_shapes() {
    struct Case {
        name: &'static str,
        status: u16,
        body: &'static str,
        want: Option<(PollStatus, &'static str, i64)>,
    }
    let cases = [
        Case { name: "not authorised yet", status: 200, body: r#"{"status":"pending"}"#, want: Some((PollStatus::Pending, "", 0)) },
        Case { name: "authorised", status: 200, body: r#"{"status":"authorized","token":"jwt-abc"}"#, want: Some((PollStatus::Granted, "jwt-abc", 0)) },
        Case { name: "authorised with a bare token and no status", status: 200, body: r#"{"token":"jwt-bare"}"#, want: Some((PollStatus::Granted, "jwt-bare", 0)) },
        Case { name: "consent not recorded", status: 403, body: r#"{"code":"consent_required","message":"consent required before sign-in"}"#, want: Some((PollStatus::ConsentRequired, "", 0)) },
        Case { name: "slow down with a retry hint", status: 200, body: r#"{"retry_after":9}"#, want: Some((PollStatus::Pending, "", 9)) },
        // An unparseable body must not be read as "pending": that is how a stalled sign-in
        // becomes an infinite spinner with no diagnostic.
        Case { name: "unparseable body is an error", status: 200, body: "<html>gateway error</html>", want: None },
        Case { name: "upstream server error is an error", status: 502, body: r#"{"error":"upstream down"}"#, want: None },
    ];
    let (state, _dir) = test_state();
    for case in cases {
        let (status, body) = (case.status, case.body);
        let base = serve(Router::new().fallback(move || async move {
            (
                StatusCode::from_u16(status).unwrap(),
                [("content-type", "application/json")],
                body,
            )
        }))
        .await;
        let ctx = Ctx { state: state.clone(), base };
        let got = poll_token(&ctx, "sess-1", None).await;
        match case.want {
            None => assert!(got.is_err(), "{}: expected an error, got {got:?}", case.name),
            Some((status, token, retry_after)) => {
                let got = got.unwrap_or_else(|error| panic!("{}: {error}", case.name));
                assert_eq!(got.status, status, "{}", case.name);
                assert_eq!(got.token, token, "{}", case.name);
                assert_eq!(got.retry_after, retry_after, "{}", case.name);
            }
        }
    }
}

// go: internal/handlers/oauth/free_pi_poll_test.go::TestFreePiPoll_ExpiredLoginIsGoneNotPending
#[tokio::test]
async fn expired_login_is_gone_not_pending() {
    let _serial = SERIAL.lock().await;
    let (state, _dir) = test_state();
    let (_fake, base) = fake(0, None, "sess-expired").await;
    // A session this gateway never started (or one whose deadline passed).
    let (status, _) = call(
        app(&state, &base),
        json_request("POST", "/api/oauth/free-pi/poll", r#"{"sessionId":"never-started"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::GONE);
}

// go: internal/handlers/oauth/free_pi_poll_test.go::TestFreePiPendingTTLOutlivesTheDeviceCode
#[tokio::test]
async fn pending_ttl_outlives_the_device_code() {
    let _serial = SERIAL.lock().await;
    assert!(PENDING_TTL > Duration::from_secs(899), "must exceed the device code's ~899s lifetime");

    // The entry honours the server's own deadline when reported, with a minute of slack so a
    // poll landing just after it still gets upstream's answer.
    pending().clear();
    pending_store("sess-lifetime", 120);
    assert!(pending_known("sess-lifetime"), "a freshly stored login should be known");
    let (created, expires) = {
        let table = pending();
        let entry = &table["sess-lifetime"];
        (entry.created, entry.expires)
    };
    let want = created + Duration::from_secs(120 + 60);
    let drift = if expires > want { expires - want } else { want - expires };
    assert!(drift <= Duration::from_secs(1), "expiry drifted {drift:?} from ~1m past the 120s deadline");
}

// go: internal/handlers/oauth/remaining_seal_test.go::TestSaveFreePiConnection_SealsCredentialsAcrossUpdate
#[tokio::test]
async fn saved_connection_is_sealed_and_reactivated_on_reconnect() {
    let _serial = SERIAL.lock().await;
    let (state, _dir) = test_state();
    with_vault(&state);
    let token = "fp-vault-secret";
    let base = serve(Router::new().fallback(|| async {
        reply(200, r#"{"latest":"0.6.28","models":[]}"#)
    }))
    .await;
    let ctx = Ctx { state: state.clone(), base };

    let response = super::save_connection(&ctx, token).await;
    assert_eq!(response.status(), StatusCode::OK);
    let id = format!("fp-{}", crate::flows::pkce_core::short_hash(token));
    assert_sealed(&state, &id, &[token]);

    state.repo.set_connection_active(&id, false).unwrap();
    let response = super::save_connection(&ctx, token).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_sealed(&state, &id, &[token]);
    let row = state.repo.get_provider_connection_by_id(&id).unwrap().unwrap();
    assert_eq!(row.is_active, 1, "free-pi row reactivated on reconnect");
    let data: Value = serde_json::from_str(&row.data).unwrap();
    assert_eq!(data["providerSpecificData"]["freePiConsentVersion"], CONSENT_VERSION);
    assert_eq!(data["providerSpecificData"]["authMethod"], "device_flow");
}

/// free-pi-cli's browser sign-in: the start reply's secret is echoed on the connect poll, and a
/// denial ends the attempt instead of spinning.
#[tokio::test]
async fn connect_sign_in_echoes_the_poll_secret_and_ends_on_denial() {
    let _serial = SERIAL.lock().await;
    let (state, _dir) = test_state();
    let polled = Arc::new(Mutex::new(Vec::<String>::new()));
    let log = polled.clone();
    let base = serve(Router::new().fallback(move |uri: Uri, body: String| {
        let log = log.clone();
        async move {
            match uri.path() {
                "/auth/connect/start" => reply(200, r#"{"session_id":"conn-1","poll_secret":"ps-1","connect_url":"https://freepi.example/c/1","confirm_code":"WXYZ"}"#),
                "/auth/connect/poll" => {
                    log.lock().unwrap().push(body);
                    reply(403, r#"{"code":"denied","message":"cancelled in the browser"}"#)
                }
                _ => reply(404, "{}"),
            }
        }
    }))
    .await;
    let (status, got) = call(
        app(&state, &base),
        json_request("POST", "/api/oauth/free-pi/initiate", &accepted()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!((got["connect"].as_bool(), got["userCode"].as_str()), (Some(true), Some("WXYZ")));
    assert_eq!(got["verificationUri"], "https://freepi.example/c/1");
    let (_, end) = call(
        app(&state, &base),
        json_request("POST", "/api/oauth/free-pi/poll", r#"{"sessionId":"conn-1"}"#),
    )
    .await;
    assert_eq!(end["status"], "failed", "{end}");
    assert!(polled.lock().unwrap()[0].contains("\"poll_secret\":\"ps-1\""));
    assert!(!pending_known("conn-1"));
}
