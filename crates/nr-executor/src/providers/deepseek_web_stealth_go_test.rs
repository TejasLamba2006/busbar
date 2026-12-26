//! 1:1 ports of `deepseek_web_stealth_test.go`: each test pins one of the behaviours that keeps
//! a browser-login account from being muted against what the upstream was sent.

use super::deepseek_web_test::*;
use super::enforce::{self, Kind};
use super::session::{self, SessionClaim, SessionStore};
use super::stealth::{self, COMPLETION_PATH, Gate, HifCache};
use super::*;
use crate::providers::test_support::{MockReq, MockResp, spawn_mock};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

fn pinned() -> SessionClaim {
    SessionClaim {
        pin: true,
        ..SessionClaim::default()
    }
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthReusesSessionAndSendsOnlyTheTail
#[tokio::test]
async fn go_deepseek_stealth_reuses_session_and_sends_only_the_tail() {
    let fake = Fake::new(&[&turn_frames(4242, "the answer")]).await;
    let first = chat_body(
        "deepseek-chat",
        &[user("what is the capital of Indonesia?")],
    );
    let reply = run(turn(&fake, "user-token-1", "conversation-1", first)).await;
    assert_eq!(reply.status, 200, "first turn: {}", reply.body);

    let second = chat_body(
        "deepseek-chat",
        &[
            user("what is the capital of Indonesia?"),
            assistant("Jakarta"),
            user("and its population?"),
        ],
    );
    let reply = run(turn(&fake, "user-token-1", "conversation-1", second)).await;
    assert_eq!(reply.status, 200, "second turn: {}", reply.body);

    assert_eq!(fake.created(), 1, "the conversation must stay pinned");
    assert_eq!(
        fake.count("/api/v0/chat_session/delete"),
        0,
        "no session deletes while the conversation is pinned"
    );
    let payload = fake.body(COMPLETION_PATH);
    let prompt = payload["prompt"].as_str().unwrap();
    assert!(
        !prompt.contains("capital of Indonesia"),
        "the follow-up turn re-sent history the upstream already holds:\n{prompt}"
    );
    assert!(prompt.contains("population"), "tail missing:\n{prompt}");
    assert_eq!(payload["parent_message_id"], json!(4242));
    assert_eq!(payload["chat_session_id"], json!("session-1"));
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthDivergedHistoryStartsAFreshSession
#[tokio::test]
async fn go_deepseek_stealth_diverged_history_starts_a_fresh_session() {
    let fake = Fake::new(&[&turn_frames(7, "ok")]).await;
    let first = chat_body("deepseek-chat", &[user("one")]);
    assert_eq!(
        run(turn(&fake, "user-token-1", "conversation-2", first))
            .await
            .status,
        200
    );

    let diverged = chat_body("deepseek-chat", &[user("something else")]);
    assert_eq!(
        run(turn(&fake, "user-token-1", "conversation-2", diverged))
            .await
            .status,
        200
    );

    assert_eq!(
        fake.created(),
        2,
        "a diverged prompt cannot continue the old session"
    );
    let payload = fake.body(COMPLETION_PATH);
    assert_eq!(payload["parent_message_id"], Value::Null);
    // A pinned conversation renders as a role-tagged transcript, so the whole diverged turn
    // arrives in that form.
    assert_eq!(payload["prompt"], json!("User: something else"));
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthStaleSessionHealsWithAFreshSession
#[tokio::test]
async fn go_deepseek_stealth_stale_session_heals_with_a_fresh_session() {
    let fake = Fake::new(&[&turn_frames(88, "the answer")]).await;
    let token = "user-token-heal";
    let first = chat_body("deepseek-chat", &[user("first question")]);
    assert_eq!(
        run(turn(&fake, token, "conversation-heal", first))
            .await
            .status,
        200
    );

    // The pinned session is now dead upstream: the next completion on it answers HTTP 500.
    fake.fail_next_completions(1, 0);
    let history = [
        user("first question"),
        assistant("first answer"),
        user("second question"),
    ];
    let reply = run(turn(
        &fake,
        token,
        "conversation-heal",
        chat_body("deepseek-chat", &history),
    ))
    .await;
    assert_eq!(reply.status, 200, "healing turn: {}", reply.body);

    assert_eq!(
        fake.created(),
        2,
        "the healing turn must open a fresh session"
    );
    // One completion for the first turn, then the failed attempt plus the healing retry.
    assert_eq!(fake.count(COMPLETION_PATH), 3);

    let payload = fake.body(COMPLETION_PATH);
    assert_eq!(payload["chat_session_id"], json!("session-2"));
    assert_eq!(payload["parent_message_id"], Value::Null);
    let prompt = payload["prompt"].as_str().unwrap();
    assert!(
        prompt.contains("second question") && prompt.contains("first question"),
        "the healing turn must re-send the whole prompt, got:\n{prompt}"
    );

    // The healed session is what the conversation is pinned to now.
    let third = [
        user("first question"),
        assistant("first answer"),
        user("second question"),
        assistant("the answer"),
        user("third question"),
    ];
    let reply = run(turn(
        &fake,
        token,
        "conversation-heal",
        chat_body("deepseek-chat", &third),
    ))
    .await;
    assert_eq!(reply.status, 200, "third turn: {}", reply.body);
    assert_eq!(fake.created(), 2, "the healed session must stay pinned");
    let payload = fake.body(COMPLETION_PATH);
    assert_eq!(payload["chat_session_id"], json!("session-2"));
    assert_eq!(payload["parent_message_id"], json!(88));
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthAuthFailureIsNotHealed
#[tokio::test]
async fn go_deepseek_stealth_auth_failure_is_not_healed() {
    let fake = Fake::new(&[&turn_frames(77, "the answer")]).await;
    let token = "user-token-auth";
    let first = chat_body("deepseek-chat", &[user("first question")]);
    assert_eq!(
        run(turn(&fake, token, "conversation-auth", first))
            .await
            .status,
        200
    );

    fake.fail_next_completions(1, 401);
    let history = [
        user("first question"),
        assistant("first answer"),
        user("second question"),
    ];
    let reply = run(turn(
        &fake,
        token,
        "conversation-auth",
        chat_body("deepseek-chat", &history),
    ))
    .await;
    assert!(
        reply.is_err,
        "a rejected token must surface as an error, not be healed"
    );
    assert_eq!(
        reply.status, 401,
        "an auth failure the cooldown path can park"
    );
    assert_eq!(
        fake.created(),
        1,
        "a dead token must not be given a fresh session"
    );
    assert_eq!(
        fake.count(COMPLETION_PATH),
        2,
        "the refused turn must not be retried"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthConcurrentTurnDoesNotForkTheChain
#[test]
fn go_deepseek_stealth_concurrent_turn_does_not_fork_the_chain() {
    let store = SessionStore::default();
    let key = session::session_key("user-token-1", "conversation-3", "");
    store.commit(&pinned(), &key, "session-pinned", "turn one", Some(11));

    // The first turn takes the session, which marks it busy for as long as the turn runs.
    let held = store.claim(&key, "turn one\n\nturn two");
    assert!(
        held.reuse,
        "the first turn must take the pinned session, got {held:?}"
    );

    // A second turn of the same conversation cannot share it, so it gets its own session.
    let claim = store.claim(&key, "turn one\n\nturn two");
    assert!(
        !claim.reuse,
        "a second concurrent turn must not reuse the session in flight"
    );
    assert_eq!(claim.tail, "turn one\n\nturn two");
    assert_eq!(claim.session_id, "", "this turn creates its own");
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthSessionWithoutMessageIDIsNotPinned
#[test]
fn go_deepseek_stealth_session_without_message_id_is_not_pinned() {
    let store = SessionStore::default();
    let key = session::session_key("user-token-1", "conversation-4", "");
    store.commit(&pinned(), &key, "session-1", "turn one", None);
    assert!(
        !store.claim(&key, "turn one\n\nturn two").reuse,
        "a session with no parent message id must not be continued"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthConcurrentTurnDoesNotOverwriteThePinnedEntry
#[test]
fn go_deepseek_stealth_concurrent_turn_does_not_overwrite_the_pinned_entry() {
    let store = SessionStore::default();
    let key = session::session_key("user-token-1", "conversation-11", "");
    store.commit(&pinned(), &key, "session-pinned", "turn one", Some(11));

    let held = store.claim(&key, "turn one\n\nturn two");
    assert!(
        held.reuse,
        "the first turn must take the pinned session, got {held:?}"
    );

    // The second turn was told it may not pin, and commits anyway.
    let other = store.claim(&key, "turn one\n\nturn two");
    assert!(
        !other.pin,
        "a turn that found the session busy must not be allowed to pin"
    );
    store.commit(
        &other,
        &key,
        "session-other",
        "turn one\n\nturn two",
        Some(99),
    );
    assert!(
        store.holds(&key, "session-pinned"),
        "a non-pinning turn overwrote the chain the in-flight turn is building"
    );

    // And abandoning the second turn must not clear it either.
    store.forget(&key, "session-other");
    assert!(
        store.holds(&key, "session-pinned"),
        "forgetting a concurrent turn's session cleared the pinned entry"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekSessionKeyIgnoresTheTransportMode
#[test]
fn go_deepseek_session_key_ignores_the_transport_mode() {
    assert!(!session::session_key("token", "conversation", "").is_empty());
    assert!(!session::session_key("token", "", "fingerprint-a").is_empty());
    assert!(
        session::session_key("", "conversation", "").is_empty(),
        "no credential: not pinnable"
    );
    assert!(
        session::session_key("token", "", "").is_empty(),
        "no id and no fingerprint: not pinnable"
    );
    assert_ne!(
        session::session_key("token", "conversation", ""),
        session::session_key("token", "other", "")
    );
    assert_ne!(
        session::session_key("token", "", "fp-a"),
        session::session_key("token", "", "fp-b")
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthAnonymousConversationPinsOnTheOpeningMessage
#[test]
fn go_deepseek_stealth_anonymous_conversation_pins_on_the_opening_message() {
    let store = SessionStore::default();
    let key = session::session_key("user-token-1", "", "fp-1");
    store.commit(&pinned(), &key, "session-anon", "turn one", Some(11));
    let claim = store.claim(&key, "turn one\n\nturn two");
    assert!(
        claim.reuse,
        "an anonymous conversation must reuse its pinned session, got {claim:?}"
    );
    assert_eq!(claim.session_id, "session-anon");
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthIdleSessionExpires
#[test]
fn go_deepseek_stealth_idle_session_expires() {
    let store = SessionStore::default();
    let key = session::session_key("user-token-1", "", "fp-1");
    store.commit(&pinned(), &key, "session-old", "turn one", Some(11));
    store.age_for_test(&key, false);
    let claim = store.claim(&key, "turn one\n\nturn two");
    assert!(
        !claim.reuse,
        "an idle conversation must not reuse its stale session"
    );
    assert!(
        claim.pin,
        "an expired entry must be replaced by what this turn establishes"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthBusySessionSurvivesTheIdleTTL
#[test]
fn go_deepseek_stealth_busy_session_survives_the_idle_ttl() {
    let store = SessionStore::default();
    let key = session::session_key("user-token-1", "conversation-ttl", "");
    store.commit(&pinned(), &key, "session-pinned", "turn one", Some(11));
    store.age_for_test(&key, true);

    let claim = store.claim(&key, "turn one\n\nturn two");
    assert!(
        !claim.reuse && !claim.pin,
        "a busy session must be left to its holding turn, got {claim:?}"
    );
    assert!(
        store.holds(&key, "session-pinned"),
        "the busy entry must survive the claim"
    );

    // The holding turn ends and settles: its commit refreshes the entry, and the chain must
    // still be resumable.
    store.commit(
        &pinned(),
        &key,
        "session-pinned",
        "turn one\n\nturn two",
        Some(12),
    );
    let claim = store.claim(&key, "turn one\n\nturn two\n\nturn three");
    assert!(
        claim.reuse,
        "the settled session must still be reusable, got {claim:?}"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekFirstMessageFingerprintSkipsTheSystemPrompt
#[test]
fn go_deepseek_first_message_fingerprint_skips_the_system_prompt() {
    let system = json!({"role": "system", "content": "you are a coding agent"});
    let same_opening = session::first_message_fingerprint(&[system.clone(), user("hi")]);
    let other_opening = session::first_message_fingerprint(&[system.clone(), user("write tests")]);
    assert!(!same_opening.is_empty() && !other_opening.is_empty());
    assert_ne!(
        same_opening, other_opening,
        "conversations differing only after the system prompt must not share a fallback key"
    );
    assert_eq!(
        session::first_message_fingerprint(&[system.clone(), user("hi")]),
        same_opening,
        "identical openings must share the fallback key"
    );
    assert_eq!(
        session::first_message_fingerprint(&[system, assistant("only an assistant turn")]),
        "",
        "a conversation with no user message must not be pinnable"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthMutedAccountReportsTooManyRequests
#[tokio::test]
async fn go_deepseek_stealth_muted_account_reports_too_many_requests() {
    let fake = Fake::new(&[]).await;
    fake.set_mute_body(mute_body());
    let reply = run(turn(
        &fake,
        "user-token-1",
        "conversation-5",
        chat_body("deepseek-chat", &[user("hi")]),
    ))
    .await;
    assert!(
        reply.is_err,
        "a muted account must not be reported as a served turn"
    );
    assert_eq!(reply.status, 429, "{}", reply.body);
    assert!(reply.body.contains("muted"), "body: {}", reply.body);
    assert!(
        reply
            .headers
            .get("retry-after")
            .is_some_and(|value| !value.is_empty()),
        "a mute with an announced end must carry Retry-After"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthRateLimitHintIsTooManyRequests
#[tokio::test]
async fn go_deepseek_stealth_rate_limit_hint_is_too_many_requests() {
    let fake = Fake::new(&[RATE_LIMIT_HINT_FRAME]).await;
    let reply = run(turn(
        &fake,
        "user-token-1",
        "conversation-6",
        chat_body("deepseek-chat", &[user("hi")]),
    ))
    .await;
    assert!(reply.is_err);
    assert_eq!(reply.status, 429, "{}", reply.body);
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthClientRefusalDoesNotCoolDownTheAccount
#[tokio::test]
async fn go_deepseek_stealth_client_refusal_does_not_cool_down_the_account() {
    let fake = Fake::new(&[CLIENT_REJECTED_TOAST_FRAME]).await;
    let reply = run(turn(
        &fake,
        "user-token-1",
        "conversation-7",
        chat_body("deepseek-chat", &[user("hi")]),
    ))
    .await;
    assert!(
        reply.is_err,
        "a refused turn must not be reported as served"
    );
    assert_eq!(
        reply.status, 502,
        "502 rather than a cooldown on the account: {}",
        reply.body
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthStreamedRefusalReachesTheClient
#[tokio::test]
async fn go_deepseek_stealth_streamed_refusal_reaches_the_client() {
    let fake = Fake::new(&[RATE_LIMIT_HINT_FRAME]).await;
    let reply = run(streaming(turn(
        &fake,
        "user-token-1",
        "conversation-8",
        chat_body("deepseek-chat", &[user("hi")]),
    )))
    .await;
    assert!(
        reply.is_err,
        "the turn must still report the refusal to the router"
    );
    assert!(
        reply.body.contains(r#""error""#),
        "refusal missing from the stream; body: {}",
        reply.body
    );
    assert!(
        reply.body.contains("[DONE]"),
        "an in-band refusal must still terminate the stream; body: {}",
        reply.body
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthOffUsesThePlainPath
#[tokio::test]
async fn go_deepseek_stealth_off_uses_the_plain_path() {
    let fake = Fake::new(&[&turn_frames(1, "ok")]).await;
    let request = with_conn(
        turn(
            &fake,
            "user-token-1",
            "conversation-9",
            chat_body("deepseek-chat", &[user("hi")]),
        ),
        "stealth",
        json!(false),
    );
    assert_eq!(run(request).await.status, 200);
    assert_eq!(
        fake.header(COMPLETION_PATH, "x-hif-leim"),
        "",
        "no attestation with stealth off"
    );
    assert_eq!(fake.header(COMPLETION_PATH, "sec-fetch-mode"), "");
    assert_eq!(
        fake.header(COMPLETION_PATH, "x-client-version"),
        stealth::CLIENT_VERSION
    );
    assert_eq!(
        fake.count("/api/v0/chat_session/delete"),
        1,
        "the plain path serves one session per turn"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthOffDoesNotPinSessions
#[tokio::test]
async fn go_deepseek_stealth_off_does_not_pin_sessions() {
    let fake = Fake::new(&[&turn_frames(1, "ok")]).await;
    for _ in 0..2 {
        let request = with_conn(
            turn(
                &fake,
                "user-token-1",
                "conversation-10",
                chat_body("deepseek-chat", &[user("hi")]),
            ),
            "stealth",
            json!(false),
        );
        assert_eq!(run(request).await.status, 200);
    }
    assert_eq!(
        fake.created(),
        2,
        "with stealth off every turn opens its own session"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthGateCapsConcurrencyPerAccount
#[tokio::test]
async fn go_deepseek_stealth_gate_caps_concurrency_per_account() {
    let gate = Gate::default();
    let cancel = CancellationToken::new();
    let none = Duration::ZERO;
    let first = gate
        .acquire(&cancel, "account-a", 2, none)
        .await
        .expect("first slot");
    let second = gate
        .acquire(&cancel, "account-a", 2, none)
        .await
        .expect("second slot");
    assert!(
        gate.acquire(&cancel, "account-a", 2, none).await.is_err(),
        "a third concurrent request must not be admitted past the cap"
    );
    let other = gate
        .acquire(&cancel, "account-b", 2, none)
        .await
        .expect("a second account must not be gated by the first");
    other.release();

    second.release();
    // A second release must not free the slot twice, or the cap would leak capacity.
    second.release();
    let third = gate
        .acquire(&cancel, "account-a", 2, none)
        .await
        .expect("a released slot must be reusable");
    assert!(
        gate.acquire(&cancel, "account-a", 2, none).await.is_err(),
        "a double release must not have opened an extra slot"
    );
    third.release();
    first.release();
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthGateReleasesOnContextCancel
#[tokio::test]
async fn go_deepseek_stealth_gate_releases_on_context_cancel() {
    let gate = Gate::default();
    let held = gate
        .acquire(&CancellationToken::new(), "account-c", 1, Duration::ZERO)
        .await
        .expect("slot");
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        gate.acquire(&cancelled, "account-c", 1, Duration::from_secs(30))
            .await
            .is_err(),
        "a cancelled wait must fail rather than block forever"
    );
    held.release();
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthGateSlotSurvivesAFailedWait
#[tokio::test]
async fn go_deepseek_stealth_gate_slot_survives_a_failed_wait() {
    let gate = Gate::default();
    let held = gate
        .acquire(&CancellationToken::new(), "account-d", 1, Duration::ZERO)
        .await
        .expect("slot");
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        gate.acquire(&cancelled, "account-d", 1, Duration::from_secs(30))
            .await
            .is_err()
    );
    held.release();
    let next = gate
        .acquire(&CancellationToken::new(), "account-d", 1, Duration::ZERO)
        .await
        .expect("the slot must be usable again after the holder releases");
    next.release();
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekAttestationFallsBackToTheCachedValue
#[tokio::test]
async fn go_deepseek_attestation_falls_back_to_the_cached_value() {
    let cache = HifCache::default();
    let dead = spawn_mock(|_: MockReq| MockResp::json(500, "{}")).await;
    // Seeded the way a successful fetch would have, with a TTL that has already lapsed, so this
    // fetch is the refresh path.
    cache.store("leim", "issued-value", Duration::ZERO);
    let client = reqwest::Client::new();
    assert_eq!(
        cache
            .value(&client, "leim", &dead, "https://chat.deepseek.com")
            .await,
        "issued-value",
        "the cached value must stand in when the refresh fails"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekAttestationCachesUntilItsTTLExpires
#[tokio::test]
async fn go_deepseek_attestation_caches_until_its_ttl_expires() {
    let cache = HifCache::default();
    let fetches = Arc::new(AtomicUsize::new(0));
    let counted = fetches.clone();
    let live = spawn_mock(move |_: MockReq| {
        counted.fetch_add(1, Ordering::SeqCst);
        MockResp::json(
            200,
            r#"{"code":0,"data":{"biz_data":{"value":"issued-value"}}}"#,
        )
        .with("x-hif-ttl", "600")
    })
    .await;
    let client = reqwest::Client::new();
    for _ in 0..3 {
        assert_eq!(
            cache
                .value(&client, "leim", &live, "https://chat.deepseek.com")
                .await,
            "issued-value"
        );
    }
    assert_eq!(
        fetches.load(Ordering::SeqCst),
        1,
        "the value must be cached for its announced TTL"
    );
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekAttestationTTL
#[test]
fn go_deepseek_attestation_ttl() {
    for (header, want) in [
        ("600", Duration::from_secs(600)),
        ("30", Duration::from_secs(30)),
        ("", stealth::HIF_DEFAULT_TTL),
        ("soon", stealth::HIF_DEFAULT_TTL),
        ("0", stealth::HIF_DEFAULT_TTL),
    ] {
        assert_eq!(stealth::hif_ttl(header), want, "hif_ttl({header:?})");
    }
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStealthOptions
#[test]
fn go_deepseek_stealth_options() {
    let conn = |value: Value| value.as_object().cloned().unwrap_or_default();
    // (name, connection data, enabled, persist, concurrency, jitter ms, gap ms)
    let cases: Vec<(&str, Value, bool, bool, i64, u128, u128)> = vec![
        (
            "unconfigured defaults to stealth",
            json!({}),
            true,
            true,
            stealth::DEFAULT_CONCURRENCY,
            400,
            stealth::DEFAULT_CALL_GAP_MS as u128,
        ),
        (
            "explicitly off",
            json!({"stealth": false}),
            false,
            false,
            0,
            0,
            0,
        ),
        (
            "concurrency raised",
            json!({"maxConcurrency": 8.0}),
            true,
            true,
            8,
            400,
            4000,
        ),
        (
            "concurrency uncapped",
            json!({"maxConcurrency": 0.0}),
            true,
            true,
            0,
            400,
            4000,
        ),
        (
            "session persistence off",
            json!({"persistSession": false}),
            true,
            false,
            stealth::DEFAULT_CONCURRENCY,
            400,
            4000,
        ),
        (
            "jitter off",
            json!({"jitterMs": 0.0}),
            true,
            true,
            stealth::DEFAULT_CONCURRENCY,
            0,
            4000,
        ),
        (
            "call gap off",
            json!({"callGapMs": 0.0}),
            true,
            true,
            stealth::DEFAULT_CONCURRENCY,
            400,
            0,
        ),
    ];
    for (name, data, enabled, persist, concurrency, jitter, gap) in cases {
        let got = stealth::stealth_for(&conn(data));
        assert_eq!(got.enabled, enabled, "{name}: enabled");
        if !enabled {
            continue;
        }
        assert_eq!(got.persist_session, persist, "{name}: persistSession");
        assert_eq!(got.max_concurrency, concurrency, "{name}: maxConcurrency");
        assert_eq!(got.jitter.as_millis(), jitter, "{name}: jitter");
        assert_eq!(got.call_gap.as_millis(), gap, "{name}: callGap");
    }
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekPromptTail
#[test]
fn go_deepseek_prompt_tail() {
    for (name, sent, full, have_parent, want_tail, want_ok) in [
        (
            "appended turn yields the new part",
            "User: one",
            "User: one\n\nUser: two",
            true,
            "User: two",
            true,
        ),
        (
            "identical prompt is re-sent whole",
            "User: one",
            "User: one",
            true,
            "User: one",
            true,
        ),
        (
            "diverged prompt has no tail",
            "User: one",
            "User: something else",
            true,
            "User: something else",
            false,
        ),
        (
            "no parent means no continuation",
            "User: one",
            "User: one\n\nUser: two",
            false,
            "User: one\n\nUser: two",
            false,
        ),
    ] {
        let (tail, ok) = session::prompt_tail(sent, full, have_parent);
        assert_eq!(ok, want_ok, "{name}: reusable");
        assert_eq!(tail, want_tail, "{name}: tail");
    }
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekMuteEnvelopeShapes
#[test]
fn go_deepseek_mute_envelope_shapes() {
    // (name, body, expected kind and status; None = not an enforcement)
    #[allow(clippy::type_complexity, reason = "fixtures pair scenario text with optional enforcement results")]
    type EnforcementCase = (&'static str, &'static str, Option<(Kind, u16)>);
    let cases: [EnforcementCase; 9] = [
        (
            "biz_code 5",
            r#"{"code":0,"data":{"biz_code":5,"biz_msg":"user is muted"}}"#,
            Some((Kind::Muted, 429)),
        ),
        (
            "is_muted flag alone",
            r#"{"code":0,"data":{"biz_msg":"","biz_data":{"is_muted":1}}}"#,
            Some((Kind::Muted, 429)),
        ),
        (
            "biz_msg names a mute",
            r#"{"code":0,"data":{"biz_msg":"account is muted for 3 days"}}"#,
            Some((Kind::Muted, 429)),
        ),
        (
            "the mute code",
            r#"{"code":50006,"msg":"user is muted"}"#,
            Some((Kind::Muted, 429)),
        ),
        (
            "the ban code",
            r#"{"code":40012,"msg":"user is banned"}"#,
            Some((Kind::Banned, 403)),
        ),
        (
            "the address refusal code",
            r#"{"code":40029,"msg":"ip access restricted"}"#,
            Some((Kind::IpRestricted, 403)),
        ),
        (
            "a missing token is an auth failure, not an enforcement",
            r#"{"code":40002,"msg":"Missing Token"}"#,
            None,
        ),
        (
            "auth failure is not an enforcement",
            r#"{"code":40003,"msg":"Authorization Failed"}"#,
            None,
        ),
        (
            "an ordinary answer is not an enforcement",
            r#"{"code":0,"data":{"biz_data":{"token":"access"}}}"#,
            None,
        ),
    ];
    for (name, body, want) in cases {
        let got = enforce::from_body(body.as_bytes());
        match want {
            None => assert!(got.is_none(), "{name}: enforcement = {got:?}, want none"),
            Some((kind, status)) => {
                let got = got.unwrap_or_else(|| panic!("{name}: no enforcement recognised"));
                assert_eq!(got.kind, kind, "{name}: kind");
                assert_eq!(got.status(), status, "{name}: status");
            }
        }
    }
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekStreamedEnforcementShapes
#[test]
fn go_deepseek_streamed_enforcement_shapes() {
    let cases: [(&str, &str, Option<Kind>); 5] = [
        (
            "rate limit hint",
            r#"{"type":"error","content":"消息发送过于频繁","finish_reason":"rate_limit_reached"}"#,
            Some(Kind::RateLimited),
        ),
        (
            "wrapped in v",
            r#"{"v":{"type":"error","content":"slow down","finish_reason":"rate_limit_reached"}}"#,
            Some(Kind::RateLimited),
        ),
        (
            "client refusal",
            r#"{"type":"error","content":"update to the latest version","finish_reason":"unsupported_client_by_model"}"#,
            Some(Kind::ClientRejected),
        ),
        (
            "other error frame",
            r#"{"type":"error","content":"something broke","finish_reason":"internal"}"#,
            Some(Kind::Enforced),
        ),
        (
            "ordinary fragment is not an error",
            r#"{"v":{"response":{"fragments":[{"type":"RESPONSE","content":"hi"}]}}}"#,
            None,
        ),
    ];
    for (name, payload, want) in cases {
        let got = enforce::from_event(payload.as_bytes());
        match want {
            None => assert!(got.is_none(), "{name}: enforcement = {got:?}, want none"),
            Some(kind) => assert_eq!(
                got.unwrap_or_else(|| panic!("{name}: none")).kind,
                kind,
                "{name}"
            ),
        }
    }
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekTurnGapDrawsFromTheUpperHalf
#[test]
fn go_deepseek_turn_gap_draws_from_the_upper_half() {
    let upper = Duration::from_secs(4);
    for _ in 0..100 {
        let got = stealth::draw_turn_gap(upper);
        assert!(
            got >= upper / 2 && got <= upper,
            "gap = {got:?}, want within [{:?}, {upper:?}]",
            upper / 2
        );
    }
    assert_eq!(stealth::draw_turn_gap(Duration::ZERO), Duration::ZERO);
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekReleaseAfterTurnWithNoGapFreesTheSlot
#[tokio::test]
async fn go_deepseek_release_after_turn_with_no_gap_frees_the_slot() {
    let gate = Gate::default();
    let cancel = CancellationToken::new();
    let release = gate
        .acquire(&cancel, "account-gap", 1, Duration::ZERO)
        .await
        .expect("slot");
    tokio::time::timeout(Duration::from_secs(1), async {
        stealth::release_after_turn(release, Duration::ZERO)
    })
    .await
    .expect("a zero gap must release without waiting on a timer");
    let next = gate
        .acquire(&cancel, "account-gap", 1, Duration::ZERO)
        .await
        .expect("the slot must be free again after the release");
    next.release();
}

// go: internal/proxy/executor/deepseek_web_stealth_test.go::TestDeepSeekRetiredSessionsDrainOnTheFlush
#[tokio::test]
async fn go_deepseek_retired_sessions_drain_on_the_flush() {
    let fake = Fake::new(&[&turn_frames(1, "ok")]).await;
    // Stateless turns (session persistence off) so each session retires when its turn ends.
    for _ in 0..2 {
        let request = with_conn(
            turn(
                &fake,
                "user-token-flush",
                "",
                chat_body("deepseek-chat", &[user("hi")]),
            ),
            "persistSession",
            json!(false),
        );
        assert_eq!(run(request).await.status, 200);
    }
    assert_eq!(
        fake.count("/api/v0/chat_session/delete"),
        0,
        "no deletes before the flush: the delete is the signal"
    );
    client::flush_session_deletes().await;
    assert_eq!(fake.count("/api/v0/chat_session/delete"), 2);
}
