use std::collections::HashMap;

use busbar_chat::combo::strategy::ComboState;

fn models() -> Vec<String> {
    ["a", "b", "c"].map(str::to_owned).to_vec()
}

// go: internal/handlers/chat/combo_test.go::TestApplyComboStrategy_roundRobinTurnAware
#[test]
fn round_robin_does_not_rotate_inside_same_turn() {
    let state = ComboState::default();
    let models = models();
    let weights = HashMap::new();
    assert_eq!(
        state.order("round-robin", &models, "combo", 1, true, "", &weights)[0],
        "a"
    );
    for _ in 0..2 {
        assert_eq!(
            state.order("round-robin", &models, "combo", 1, false, "", &weights)[0],
            "a"
        );
    }
    assert_eq!(
        state.order("round-robin", &models, "combo", 1, true, "", &weights)[0],
        "b"
    );
}

// go: internal/handlers/chat/combo_test.go::TestResetComboState
// go: internal/handlers/chat/combo_test.go::TestResetComboState_all
// go: internal/handlers/chat/combo_test.go::TestExportedWrappers
#[test]
fn resetting_one_or_all_combo_state_restarts_rotation() {
    let state = ComboState::default();
    let models = models();
    let empty_weights = HashMap::new();
    state.order(
        "round-robin",
        &models,
        "combo1",
        1,
        true,
        "",
        &empty_weights,
    );
    state.order(
        "round-robin",
        &models,
        "combo1",
        1,
        true,
        "",
        &empty_weights,
    );
    state.reset(Some("combo1"));
    assert_eq!(
        state.order(
            "round-robin",
            &models,
            "combo1",
            1,
            true,
            "",
            &empty_weights
        ),
        models
    );
    state.order(
        "round-robin",
        &models,
        "combo2",
        1,
        true,
        "",
        &empty_weights,
    );
    state.order(
        "round-robin",
        &models,
        "combo2",
        1,
        true,
        "",
        &empty_weights,
    );
    state.reset(None);
    for combo in ["combo1", "combo2"] {
        assert_eq!(
            state.order("round-robin", &models, combo, 1, true, "", &empty_weights),
            models
        );
    }
}
