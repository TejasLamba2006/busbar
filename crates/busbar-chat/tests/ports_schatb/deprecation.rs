//! Model deprecation badges: clearing after a served request and cooldown filing.

use chrono::{Duration, SecondsFormat, Utc};
use busbar_chat::lanes::deprecation::ModelFilings;
use busbar_db::repo::ModelDeprecation;

use crate::common::{Reply, call, chat, fixture, spawn_mock};

fn retired(provider: &str, model: &str) -> ModelDeprecation {
    ModelDeprecation {
        provider: provider.into(),
        model: model.into(),
        status: "retired".into(),
        ..ModelDeprecation::default()
    }
}

/// A cooldown badge whose window is still open, the only shape the clear path leaves alone.
fn live_cooldown(provider: &str, model: &str) -> ModelDeprecation {
    ModelDeprecation {
        provider: provider.into(),
        model: model.into(),
        status: "cooldown".into(),
        cooldown_until: (Utc::now() + Duration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true),
        ..ModelDeprecation::default()
    }
}

// go: internal/handlers/chat/deprecation_clear_test.go::TestClearModelDeprecationKeepsEveryVerdict
#[test]
fn clear_model_deprecation_keeps_every_verdict() {
    let f = fixture();
    let repo = &f.repo;

    // No record: clears nothing and is not an error.
    repo.clear_model_deprecation("no-such-provider", "no-such-model")
        .expect("clearing a model with no badge");
    assert!(
        repo.get_model_deprecation("no-such-provider", "no-such-model")
            .expect("read")
            .is_none(),
        "a model that never had a badge now has one"
    );

    // A live badge is dropped.
    repo.record_model_deprecation(retired("probe-clear", "probe-model"))
        .expect("record");
    repo.clear_model_deprecation("probe-clear", "probe-model")
        .expect("clear");
    assert!(
        repo.get_model_deprecation("probe-clear", "probe-model")
            .expect("read")
            .is_none(),
        "the badge survived the clear"
    );

    // A cooldown badge is left alone: a model that answered while its cooldown runs has not
    // recovered from the outage.
    repo.record_model_deprecation(live_cooldown("probe-cooldown", "probe-model"))
        .expect("record");
    repo.clear_model_deprecation("probe-cooldown", "probe-model")
        .expect("clear");
    assert!(
        repo.get_model_deprecation("probe-cooldown", "probe-model")
            .expect("read")
            .is_some(),
        "the cooldown badge was dropped, want it kept"
    );
}

// go: internal/handlers/chat/deprecation_clear_test.go::TestClearModelDeprecationFilingMatchesTheReadingPath
#[test]
fn clear_model_deprecation_filing_matches_the_reading_path() {
    let f = fixture();
    let repo = &f.repo;
    let live = retired("probe-filing", "live");
    let cooling = live_cooldown("probe-filing", "cooling");
    for dep in [&live, &cooling] {
        repo.record_model_deprecation(dep.clone()).expect("record");
    }

    // None is what a read that found nothing yields, and it must clear nothing.
    repo.clear_model_deprecation_filing("probe-filing", "live", None)
        .expect("none record");
    assert!(
        repo.get_model_deprecation("probe-filing", "live")
            .expect("read")
            .is_some(),
        "a None record dropped a live badge"
    );

    repo.clear_model_deprecation_filing(&live.provider, &live.model, Some(&live))
        .expect("filing the live badge");
    assert!(
        repo.get_model_deprecation(&live.provider, &live.model)
            .expect("read")
            .is_none(),
        "the live badge survived filing"
    );
    repo.clear_model_deprecation_filing(&cooling.provider, &cooling.model, Some(&cooling))
        .expect("filing the cooldown badge");
    assert!(
        repo.get_model_deprecation(&cooling.provider, &cooling.model)
            .expect("read")
            .is_some(),
        "the cooldown badge was filed, want it kept"
    );
}

// go: internal/handlers/chat/deprecation_clear_test.go::TestClearModelDeprecationHandlerLogsWhatItCleared
#[test]
fn clear_model_deprecation_handler_clears_the_badge_it_read() {
    let f = fixture();
    // No badge: nothing is deleted and nothing is created.
    ModelFilings::default().served(&f.repo, "probe-handler", "none");
    assert!(
        f.repo
            .get_model_deprecation("probe-handler", "none")
            .expect("read")
            .is_none(),
        "clearing a model with no badge created one"
    );

    // A live badge: the handler reads it once, files it, and the badge goes. (A fresh
    // `ModelFilings` per scenario: it caches the set of stored keys after its first read.)
    f.repo
        .record_model_deprecation(retired("probe-handler", "live"))
        .expect("record");
    ModelFilings::default().served(&f.repo, "probe-handler", "live");
    assert!(
        f.repo
            .get_model_deprecation("probe-handler", "live")
            .expect("read")
            .is_none(),
        "the handler did not clear the badge it had read"
    );
}

// go: internal/handlers/chat/deprecation_local_test.go::TestRecordModelCooldownSkipsLocalRefusals
#[tokio::test]
async fn gateway_fault_locks_the_connection_model() {
    let upstream = spawn_mock(|_, _| Reply::json(504, "{}")).await;
    let f = fixture();
    f.upstream_conn("deepseek", "conn-1", 0, &upstream.url);
    let (status, _, _) = call(&f.app(), "/chat/completions", &chat("deepseek/deepseek-chat")).await;
    assert_eq!(status, 504);
    assert!(
        f.repo
            .is_connection_model_locked("conn-1", "deepseek-chat")
            .expect("lock check"),
        "a gateway fault from the upstream must lock the connection"
    );
    assert!(
        f.repo
            .get_model_deprecation("deepseek", "deepseek-chat")
            .expect("read")
            .is_some_and(|dep| dep.status == "cooldown"),
        "the dashboard badge records the cooldown"
    );
}
