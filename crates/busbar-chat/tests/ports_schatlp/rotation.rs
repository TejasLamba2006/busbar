//! Go `persistent_rotation_test.go` and `permodel_combo_test.go`.

use busbar_chat::ChatState;
use busbar_db::settings::ProviderStrategy;

use crate::common::{Fixture, Reply, call, chat, conn, fixture, spawn_mock};

fn rotating(strategy: &str, sticky: i64) -> ProviderStrategy {
    ProviderStrategy {
        rotate_strategy: strategy.into(),
        sticky_limit: sticky,
        ..Default::default()
    }
}

fn seed_pool(f: &Fixture, provider: &str, names: &[&str]) {
    for (index, name) in names.iter().enumerate() {
        f.insert_conn(provider, name, index as i64 + 1, r#"{"apiKey":"sk-x"}"#);
    }
}

/// One pick the way a fresh handler makes it: a new state over the same database, the pool read
/// from the rows.
fn pick(f: &Fixture, provider: &str, strategy: &ProviderStrategy) -> String {
    let state = ChatState::new(f.db.clone(), f.repo.clone());
    let mut pool = f.repo.get_provider_connections(provider, true).expect("read pool");
    state.apply_connection_strategy(&mut pool, strategy)[0].id.clone()
}

// go: internal/handlers/chat/persistent_rotation_test.go::TestApplyConnectionStrategy_SurvivesRestart
#[test]
fn rotation_survives_a_restart() {
    let f = fixture();
    seed_pool(&f, "rr-restart", &["conn-a", "conn-b", "conn-c"]);
    let strategy = rotating("round-robin", 1);
    assert_eq!(pick(&f, "rr-restart", &strategy), "conn-a");
    assert_eq!(
        pick(&f, "rr-restart", &strategy),
        "conn-b",
        "rotation must persist in the row"
    );
    assert_eq!(pick(&f, "rr-restart", &strategy), "conn-c");
}

// go: internal/handlers/chat/persistent_rotation_test.go::TestApplyConnectionStrategy_KeepsRotatingPastFirstCycle
#[test]
fn rotation_keeps_going_past_the_first_cycle() {
    let f = fixture();
    seed_pool(&f, "rr-cycle", &["conn-a", "conn-b", "conn-c"]);
    let strategy = rotating("round-robin", 1);
    for (index, want) in ["conn-a", "conn-b", "conn-c", "conn-a", "conn-b", "conn-c"]
        .into_iter()
        .enumerate()
    {
        assert_eq!(pick(&f, "rr-cycle", &strategy), want, "pick {}", index + 1);
    }
}

// go: internal/handlers/chat/persistent_rotation_test.go::TestApplyConnectionStrategy_SkipsDisabledAccount
#[test]
fn a_disabled_account_drops_out_of_the_rotation() {
    let f = fixture();
    seed_pool(&f, "rr-disabled", &["conn-a", "conn-b"]);
    // A sticky window of 5 would normally hold conn-a for five requests.
    let strategy = rotating("sticky", 5);
    let state = ChatState::new(f.db.clone(), f.repo.clone());
    let head = |state: &ChatState| {
        let mut pool = f.repo.get_provider_connections("rr-disabled", true).expect("read pool");
        state.apply_connection_strategy(&mut pool, &strategy)[0].id.clone()
    };
    assert_eq!(head(&state), "conn-a");
    f.repo.set_connection_active("conn-a", false).expect("disable conn-a");
    for round in 1..=3 {
        assert_eq!(head(&state), "conn-b", "pick {round} after disabling conn-a");
    }
}

// go: internal/handlers/chat/persistent_rotation_test.go::TestApplyConnectionStrategy_RotatesWithoutRepo
#[test]
fn rows_that_are_not_persisted_still_advance_their_stamps() {
    let f = fixture();
    let strategy = rotating("round-robin", 1);
    // The same rows are reused across picks, the way the chat path reuses the candidate set it
    // just stamped.
    let mut pool = vec![conn("conn-a"), conn("conn-b"), conn("conn-c")];
    for (index, want) in ["conn-a", "conn-b", "conn-c", "conn-a"].into_iter().enumerate() {
        let rotated = f.state.apply_connection_strategy(&mut pool, &strategy);
        assert_eq!(rotated[0].id, want, "pick {}", index + 1);
        pool = rotated;
    }
}

// go: internal/handlers/chat/permodel_combo_test.go::TestPerModelCapBindsOnComboDispatch
#[tokio::test]
async fn a_per_model_cap_binds_on_the_combo_path() {
    let capped = spawn_mock(|_, _| Reply::ok("from-capped")).await;
    let spare = spawn_mock(|_, _| Reply::ok("from-spare")).await;
    let f = fixture();
    f.upstream_conn("openai-compatible-bench", "conn-capped", 1, &capped.url);
    f.upstream_conn("openai-compatible-spare", "conn-spare", 1, &spare.url);
    f.combo(
        "c-pm",
        &["openai-compatible-bench/hot-model", "openai-compatible-spare/cool-model"],
        "fallback",
    );
    // limit=1 on the hot model: the first combo turn may dial it, the second must fail over.
    f.raw_settings(
        r#"{"perModelRateLimit":{"enabled":true,"limit":1,"windowMs":60000,"overrides":{"openai-compatible-bench/hot-model":{"limit":1}}}}"#,
    );

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("c-pm")).await;
    assert_eq!(status.as_u16(), 200, "first combo turn: {body}");
    assert_eq!(capped.hits(), 1, "first turn capped hits");

    let (status, _, body) = call(&f.app(), "/chat/completions", &chat("c-pm")).await;
    assert_eq!(status.as_u16(), 200, "second combo turn: {body}");
    assert_eq!(capped.hits(), 1, "the second turn dialled the capped model again: the cap must bind on the combo path");
    assert_eq!(spare.hits(), 1, "failover to the next member");
}
