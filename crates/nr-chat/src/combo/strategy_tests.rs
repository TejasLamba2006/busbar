use super::{ComboState, normalize_weights};
use std::collections::HashMap;
use std::time::{Duration, Instant};

fn models() -> Vec<String> {
    ["a", "b", "c"].into_iter().map(str::to_owned).collect()
}

// go: internal/handlers/chat/combo_test.go::TestApplyComboStrategy_roundRobin
// go: internal/handlers/chat/combo_test.go::TestApplyComboStrategy_roundRobinPerCombo
// go: internal/handlers/chat/combo_test.go::TestResetComboState
// go: internal/handlers/chat/combo_test.go::TestResetComboState_all
#[test]
fn round_robin_and_reset_are_isolated_by_combo() {
    let state = ComboState::default();
    let models = models();
    let a = state.order("round-robin", &models, "a", 1, true, "", &HashMap::new());
    let b = state.order("round-robin", &models, "b", 1, true, "", &HashMap::new());
    let a_next = state.order("round-robin", &models, "a", 1, true, "", &HashMap::new());
    assert_eq!(a, models);
    assert_eq!(b, models);
    assert_eq!(a_next, ["b", "c", "a"]);
    state.reset(Some("a"));
    assert_eq!(
        state.order("round-robin", &models, "a", 1, true, "", &HashMap::new()),
        models
    );
}

// go: internal/handlers/chat/combo_test.go::TestApplyComboStrategy_roundRobinTurnAware
#[test]
fn sticky_limit_midturn_and_conversation_affinity_hold() {
    let state = ComboState::default();
    let models = models();
    let first = state.order(
        "sticky",
        &models,
        "pinned",
        2,
        true,
        "conversation",
        &HashMap::new(),
    );
    assert_eq!(
        state.order(
            "sticky",
            &models,
            "pinned",
            2,
            false,
            "conversation",
            &HashMap::new()
        )[0],
        first[0]
    );
    assert_eq!(
        state.order(
            "sticky",
            &models,
            "pinned",
            2,
            true,
            "conversation",
            &HashMap::new()
        )[0],
        first[0]
    );
    assert_eq!(
        state.order(
            "sticky",
            &models,
            "pinned",
            2,
            true,
            "conversation",
            &HashMap::new()
        )[0],
        "b"
    );
    let other = state.order(
        "sticky",
        &models,
        "pinned",
        1,
        true,
        "other",
        &HashMap::new(),
    );
    assert_eq!(other[0], "a");
}

#[test]
fn weighted_round_robin_preserves_all_seats_and_zero_weight_tail() {
    let state = ComboState::default();
    let models = models();
    let weights = HashMap::from([("a".into(), 4), ("b".into(), 0), ("c".into(), 1)]);
    for _ in 0..5 {
        let ordered = state.order("round-robin", &models, "weighted", 1, true, "", &weights);
        assert_eq!(ordered.last().map(String::as_str), Some("b"));
        assert_eq!(
            ordered
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            models.len()
        );
    }
    let normalized = normalize_weights(
        &models,
        &HashMap::from([("a".into(), -5), ("c".into(), 2000)]),
    );
    assert_eq!(normalized["a"], 0);
    assert_eq!(normalized["c"], 1000);
}

#[test]
fn least_used_last_good_and_strict_random_match_order_contracts() {
    let state = ComboState::default();
    let models = models();
    let leads = (0..6)
        .map(|_| {
            state.order("least-used", &models, "least", 1, true, "", &HashMap::new())[0].clone()
        })
        .collect::<Vec<_>>();
    assert_eq!(&leads[..3], ["a", "b", "c"]);
    state.record_success("good", "", "b");
    assert_eq!(
        state.order(
            "lkgp",
            &["a".into(), "b".into(), "c".into()],
            "good",
            1,
            true,
            "",
            &HashMap::new()
        )[0],
        "b"
    );
    let deck = (0..3)
        .map(|_| {
            state.order(
                "strict-random",
                &models,
                "deck",
                1,
                true,
                "",
                &HashMap::new(),
            )[0]
            .clone()
        })
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(deck.len(), 3);
    let changed = ["x".into(), "y".into()];
    assert!(changed.contains(
        &state.order(
            "strict-random",
            &changed,
            "deck",
            1,
            true,
            "",
            &HashMap::new()
        )[0]
    ));
}

#[test]
fn budget_and_timeout_bench_are_scoped_and_recycled() {
    let state = ComboState::default();
    let now = Instant::now();
    let window = Duration::from_secs(10);
    assert!(!state.budget_exhausted("a", now, 1, window));
    state.record_budget_call("a", now, 1, window);
    assert!(state.budget_exhausted("a", now, 1, window));
    assert!(!state.budget_exhausted("b", now, 1, window));
    assert!(!state.budget_exhausted("a", now + window, 1, window));
    state.bench_timeout("a", "slow", Duration::from_secs(10));
    assert_eq!(
        state.without_benched("a", &["slow".into(), "fast".into()], window),
        ["fast"]
    );
    assert_eq!(
        state.without_benched("b", &["slow".into()], window),
        ["slow"]
    );
    assert_eq!(
        state.without_benched("a", &["slow".into()], window),
        ["slow"]
    );
}
