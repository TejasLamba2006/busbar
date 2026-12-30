//! 1:1 ports of the Go combo ordering tests (`combo_weighted`,
//! `combo_order_strategies`, `combo_roundrobin_initial_space`, `combo_cascade`).

use super::*;
use busbar_db::{Db, SqlExt, repo::Repo};
use std::collections::BTreeMap;

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn weights(pairs: &[(&str, i64)]) -> HashMap<String, i64> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
}

/// Go `ApplyComboStrategy`: every call is a new turn.
fn apply(
    state: &ComboState,
    strategy: &str,
    models: &[String],
    combo: &str,
    sticky: i64,
    w: &HashMap<String, i64>,
) -> Vec<String> {
    state.order(strategy, models, combo, sticky, true, "", w)
}

fn tally_first(
    state: &ComboState,
    models: &[String],
    combo: &str,
    sticky: i64,
    calls: usize,
    w: &HashMap<String, i64>,
) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for _ in 0..calls {
        let head = apply(state, "round-robin", models, combo, sticky, w).remove(0);
        *counts.entry(head).or_default() += 1;
    }
    counts
}

fn counts(pairs: &[(&str, usize)]) -> BTreeMap<String, usize> {
    pairs.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
}

fn heads(
    state: &ComboState,
    strategy: &str,
    models: &[String],
    combo: &str,
    n: usize,
) -> Vec<String> {
    (0..n)
        .map(|_| apply(state, strategy, models, combo, 1, &HashMap::new()).remove(0))
        .collect()
}

fn sorted(mut items: Vec<String>) -> Vec<String> {
    items.sort();
    items
}

fn temp_repo() -> (tempfile::NamedTempFile, Repo) {
    let file = tempfile::NamedTempFile::new().expect("temp db");
    let db = Db::open(file.path()).expect("open db");
    busbar_db::schema::ensure_core_schema(&db).expect("schema");
    (file, Repo::new(db))
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_DefaultEqualDistribution
#[test]
fn combo_weighted_default_equal_distribution() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b", "p/c"]);
    let expected = counts(&[("p/a", 3), ("p/b", 3), ("p/c", 3)]);
    assert_eq!(
        tally_first(&state, &models, "unweighted-nil", 1, 9, &HashMap::new()),
        expected
    );
    let ones = weights(&[("p/a", 1), ("p/b", 1), ("p/c", 1)]);
    assert_eq!(
        tally_first(&state, &models, "unweighted-ones", 1, 9, &ones),
        expected
    );

    let none = HashMap::new();
    assert_eq!(
        apply(&state, "round-robin", &models, "legacy", 1, &none),
        ["p/a", "p/b", "p/c"]
    );
    assert_eq!(
        apply(&state, "round-robin", &models, "legacy", 1, &none),
        ["p/b", "p/c", "p/a"]
    );
    assert_eq!(
        apply(&state, "round-robin", &models, "legacy", 1, &none),
        ["p/c", "p/a", "p/b"]
    );
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_ProportionalDistribution
#[test]
fn combo_weighted_proportional_distribution() {
    let state = ComboState::default();
    let pair = strings(&["modelA", "modelB"]);
    let w = weights(&[("modelA", 3), ("modelB", 1)]);
    assert_eq!(
        tally_first(&state, &pair, "pair", 1, 4, &w),
        counts(&[("modelA", 3), ("modelB", 1)])
    );
    assert_eq!(
        tally_first(&state, &pair, "pair12", 1, 12, &w),
        counts(&[("modelA", 9), ("modelB", 3)])
    );
    let triplet = strings(&["p/a", "p/b", "p/c"]);
    let w = weights(&[("p/a", 5), ("p/b", 3), ("p/c", 1)]);
    assert_eq!(
        tally_first(&state, &triplet, "triplet", 1, 9, &w),
        counts(&[("p/a", 5), ("p/b", 3), ("p/c", 1)])
    );
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_ReturnsEveryModelOnce
#[test]
fn combo_weighted_returns_every_model_once() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b", "p/c"]);
    let w = weights(&[("p/a", 5), ("p/b", 3), ("p/c", 1)]);
    for call in 0..9 {
        let rotated = apply(&state, "round-robin", &models, "once-test", 1, &w);
        assert_eq!(sorted(rotated.clone()), models, "call {call}: {rotated:?}");
    }
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_ZeroWeightSafeHandling
#[test]
fn combo_weighted_zero_weight_safe_handling() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b", "p/c"]);
    let w = weights(&[("p/a", 4), ("p/b", 0), ("p/c", 1)]);
    for call in 0..10 {
        let rotated = apply(&state, "round-robin", &models, "zero-test", 1, &w);
        assert_ne!(rotated[0], "p/b", "call {call}: {rotated:?}");
        assert_eq!(
            rotated[rotated.len() - 1],
            "p/b",
            "call {call}: {rotated:?}"
        );
    }
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_AllZeroFallback
#[test]
fn combo_weighted_all_zero_fallback() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b", "p/c"]);
    let w = weights(&[("p/a", 0), ("p/b", 0), ("p/c", 0)]);
    assert_eq!(
        apply(&state, "round-robin", &models, "all-zero", 1, &w),
        models
    );
    assert_eq!(
        apply(&state, "round-robin", &models, "all-zero", 1, &w),
        ["p/b", "p/c", "p/a"]
    );
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_StickyLimit
#[test]
fn combo_weighted_sticky_limit() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b"]);
    let w = weights(&[("p/a", 2), ("p/b", 1)]);
    let heads: Vec<_> = (0..6)
        .map(|_| apply(&state, "round-robin", &models, "sticky-weighted", 2, &w).remove(0))
        .collect();
    assert_eq!(heads, ["p/a", "p/a", "p/b", "p/b", "p/a", "p/a"]);
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_MidTurnReuse
#[test]
fn combo_weighted_mid_turn_reuse() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b"]);
    let w = weights(&[("p/a", 3), ("p/b", 1)]);
    let turn = state.order("round-robin", &models, "turn-test", 1, true, "", &w);
    let mid = state.order("round-robin", &models, "turn-test", 1, false, "", &w);
    assert_eq!(turn, mid);
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_Reset
#[test]
fn combo_weighted_reset() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b"]);
    let w = weights(&[("p/a", 3), ("p/b", 1)]);
    apply(&state, "round-robin", &models, "reset-c", 1, &w);
    apply(&state, "round-robin", &models, "reset-c", 1, &w);
    state.reset(Some("reset-c"));
    assert_eq!(
        apply(&state, "round-robin", &models, "reset-c", 1, &w)[0],
        "p/a"
    );
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_JunkAndClampedValues
#[test]
fn combo_weighted_junk_and_clamped_values() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b", "p/c"]);
    let raw = weights(&[("p/a", -10), ("p/b", 99999), ("p/c", 1)]);
    let norm = normalize_weights(&models, &raw);
    assert_eq!(norm.len(), 3);
    assert_eq!(norm["p/a"], 0);
    assert_eq!(norm["p/b"], 1000);
    assert_eq!(norm["p/c"], 1);
    assert_eq!(
        apply(&state, "round-robin", &models, "junk-test", 1, &raw).len(),
        3
    );
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_CapacityAdapterPrepended
#[test]
fn combo_weighted_capacity_adapter_prepended() {
    let state = ComboState::default();
    let combo_models = strings(&["p/a", "p/b", "p/c"]);
    let w = weights(&[("p/a", 5), ("p/b", 3), ("p/c", 2)]);
    let with_adapter = strings(&["adapter/vision", "p/a", "p/b", "p/c"]);
    let mut tally = BTreeMap::new();
    for i in 0..20 {
        let (list, own) = if i % 2 == 1 {
            (&with_adapter, combo_models.as_slice())
        } else {
            (&combo_models, &[][..])
        };
        let head = state
            .order_with_seats("round-robin", list, "adapted", 1, true, "", own, &w)
            .remove(0);
        *tally.entry(head).or_default() += 1;
    }
    assert_eq!(tally, counts(&[("p/a", 10), ("p/b", 6), ("p/c", 4)]));
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_FromDatabaseComboModels
#[test]
fn combo_weighted_from_database_combo_models() {
    let (_file, repo) = temp_repo();
    let json = r#"[{"model":"fast/modelA","weight":3},{"model":"slow/modelB","weight":1}]"#;
    repo.create_combo(
        "c-weighted",
        "my-weighted-combo",
        Some("chat"),
        json,
        "",
        "round-robin",
    )
    .expect("create combo");
    let w = resolve_combo_weights(&repo, "my-weighted-combo");
    assert_eq!((w["fast/modelA"], w["slow/modelB"]), (3, 1));
    let models = strings(&["fast/modelA", "slow/modelB"]);
    let state = ComboState::default();
    assert_eq!(
        tally_first(&state, &models, "my-weighted-combo", 1, 4, &w),
        counts(&[("fast/modelA", 3), ("slow/modelB", 1)])
    );
}

// go: internal/handlers/chat/combo_weighted_test.go::TestComboWeighted_FromSettings
#[test]
fn combo_weighted_from_settings() {
    let (_file, repo) = temp_repo();
    repo.create_combo(
        "c-settings",
        "settings-combo",
        Some("chat"),
        r#"["modelX", "modelY"]"#,
        "",
        "round-robin",
    )
    .expect("create combo");
    let settings = r#"{"comboStrategies":{"settings-combo":{"strategy":"round-robin","weights":{"modelX":3,"modelY":1}}}}"#;
    repo.db()
        .with(|c| {
            c.execute(
                "INSERT OR REPLACE INTO settings (id, data) VALUES (1, ?)",
                [settings],
            )
            .db()?;
            Ok(())
        })
        .expect("save settings");
    let w = resolve_combo_weights(&repo, "settings-combo");
    let models = strings(&["modelX", "modelY"]);
    let state = ComboState::default();
    assert_eq!(
        tally_first(&state, &models, "settings-combo", 1, 4, &w),
        counts(&[("modelX", 3), ("modelY", 1)])
    );
}

// go: internal/handlers/chat/combo_roundrobin_initial_space_test.go::TestApplyComboStrategy_RoundRobinInitialSpace
#[test]
fn apply_combo_strategy_round_robin_initial_space() {
    let state = ComboState::default();
    let all = strings(&["p/a", "p/b", "p/c"]);
    let none = HashMap::new();
    let mut heads = Vec::new();
    for turn in 0..6 {
        // Capability filter drops p/b for the first turn.
        let models = if turn == 0 {
            strings(&["p/a", "p/c"])
        } else {
            all.clone()
        };
        heads.push(
            state
                .order_with_seats(
                    "round-robin",
                    &models,
                    "rr-initial-space",
                    1,
                    true,
                    "",
                    &all,
                    &none,
                )
                .remove(0),
        );
    }
    assert_eq!(heads, ["p/a", "p/b", "p/c", "p/a", "p/b", "p/c"]);
}

fn filtered_every_turn(combo: &str) -> BTreeMap<String, usize> {
    let state = ComboState::default();
    let all = strings(&["p/a", "p/b", "p/c"]);
    let filtered = strings(&["p/a", "p/c"]);
    let mut tally = BTreeMap::new();
    for _ in 0..6 {
        let head = state
            .order_with_seats(
                "round-robin",
                &filtered,
                combo,
                1,
                true,
                "",
                &all,
                &HashMap::new(),
            )
            .remove(0);
        *tally.entry(head).or_default() += 1;
    }
    tally
}

// go: internal/handlers/chat/combo_roundrobin_initial_space_test.go::TestApplyComboStrategy_RoundRobinInitialSpaceFilteredEveryTurn
#[test]
fn apply_combo_strategy_round_robin_initial_space_filtered_every_turn() {
    assert_eq!(
        filtered_every_turn("rr-initial-space-filtered"),
        counts(&[("p/a", 2), ("p/c", 4)])
    );
}

// go: internal/handlers/chat/combo_roundrobin_initial_space_test.go::TestApplyComboStrategy_RoundRobinInitialSpacePinnedWithoutFix
#[test]
fn apply_combo_strategy_round_robin_initial_space_pinned_without_fix() {
    assert!(filtered_every_turn("rr-initial-space-pinned").contains_key("p/c"));
}

// go: internal/handlers/chat/combo_order_strategies_test.go::TestComboOrderStrategies_LkgpKeepsLastHeadFirst
#[test]
fn combo_order_strategies_lkgp_keeps_last_head_first() {
    let state = ComboState::default();
    let none = HashMap::new();
    let models = strings(&["p/a", "p/b", "p/c"]);
    assert_eq!(
        apply(&state, "lkgp", &models, "lkgp-combo", 1, &none),
        models
    );
    let reordered = strings(&["p/b", "p/c", "p/a"]);
    assert_eq!(
        apply(&state, "lkgp", &reordered, "lkgp-combo", 1, &none),
        ["p/a", "p/b", "p/c"]
    );
    let swapped = strings(&["p/x", "p/y"]);
    assert_eq!(
        apply(&state, "lkgp", &swapped, "lkgp-combo", 1, &none)[0],
        "p/x"
    );
    let other = strings(&["p/c", "p/b", "p/a"]);
    assert_eq!(
        apply(&state, "lkgp", &other, "lkgp-combo-2", 1, &none)[0],
        "p/c"
    );
}

// go: internal/handlers/chat/combo_order_strategies_test.go::TestComboOrderStrategies_LeastUsedSpreadsTheChain
#[test]
fn combo_order_strategies_least_used_spreads_the_chain() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b", "p/c"]);
    assert_eq!(
        heads(&state, "least-used", &models, "lu-combo", 9),
        [
            "p/a", "p/b", "p/c", "p/a", "p/b", "p/c", "p/a", "p/b", "p/c"
        ]
    );
    let two = strings(&["p/a", "p/b"]);
    assert_eq!(
        heads(&state, "least-used", &two, "lu-two", 4),
        ["p/a", "p/b", "p/a", "p/b"]
    );
}

// go: internal/handlers/chat/combo_order_strategies_test.go::TestComboOrderStrategies_RandomPermutesTheChain
#[test]
fn combo_order_strategies_random_permutes_the_chain() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b", "p/c", "p/d"]);
    let one = apply(&state, "random", &models, "rand-combo", 1, &HashMap::new());
    assert_eq!(sorted(one), models);
    let seen: std::collections::HashSet<_> = heads(&state, "random", &models, "rand-combo", 200)
        .into_iter()
        .collect();
    assert_eq!(seen.len(), models.len());
}

// go: internal/handlers/chat/combo_order_strategies_test.go::TestComboOrderStrategies_StrictRandomLeadsEveryMemberOncePerDeck
#[test]
fn combo_order_strategies_strict_random_leads_every_member_once_per_deck() {
    let state = ComboState::default();
    let models = strings(&["p/a", "p/b", "p/c"]);
    assert_eq!(
        sorted(heads(&state, "strict-random", &models, "sr-combo", 3)),
        models
    );
    assert_eq!(
        sorted(heads(&state, "strict-random", &models, "sr-combo", 3)),
        models
    );
    let two = strings(&["p/a", "p/b"]);
    assert_eq!(
        sorted(heads(&state, "strict-random", &two, "sr-combo", 2)),
        two
    );
}

// go: internal/handlers/chat/combo_order_strategies_test.go::TestComboOrderStrategies_SingleMemberCombosUntouched
#[test]
fn combo_order_strategies_single_member_combos_untouched() {
    let state = ComboState::default();
    for strategy in ["lkgp", "least-used", "random", "strict-random"] {
        let got = apply(
            &state,
            strategy,
            &strings(&["p/only"]),
            &format!("single-{strategy}"),
            1,
            &HashMap::new(),
        );
        assert_eq!(got, ["p/only"], "{strategy}");
    }
}

// go: internal/handlers/chat/combo_order_strategies_test.go::TestComboOrderStrategies_PruneDropsIdleState
#[test]
fn combo_order_strategies_prune_drops_idle_state() {
    let mut states: HashMap<String, OrderState> = HashMap::new();
    for i in 0..MAX_ORDER + 4 {
        states.insert(format!("c-{i}"), OrderState::default());
    }
    states.insert(
        "idle".into(),
        OrderState {
            last_used: Instant::now()
                .checked_sub(ORDER_TTL + Duration::from_secs(60))
                .expect("monotonic clock far enough from boot"),
            ..OrderState::default()
        },
    );
    order_state(&mut states, "fresh-key");
    assert!(
        !states.contains_key("idle"),
        "prune kept an entry idle past ORDER_TTL"
    );
    assert!(
        !states.is_empty(),
        "prune evicted everything, including live entries"
    );
}

// go: internal/handlers/chat/combo_order_strategies_test.go::TestComboOrderStrategies_UsageBasedRanksByMeasuredConsumption
#[test]
fn combo_order_strategies_usage_based_ranks_by_measured_consumption() {
    use busbar_db::usage::UsageHistoryWrite;
    let (_file, repo) = temp_repo();
    let seed = |provider: &str, model: &str, prompt: i64, completion: i64, cost: f64| {
        repo.insert_usage_history(&UsageHistoryWrite {
            provider: provider.into(),
            model: model.into(),
            endpoint: "/v1/chat/completions".into(),
            prompt_tokens: prompt,
            completion_tokens: completion,
            cost,
            status: "success".into(),
            tokens: "{}".into(),
            meta: "{}".into(),
            ..UsageHistoryWrite::default()
        })
        .expect("seed usage row");
    };
    let rank = |models: &[String], combo: &str| {
        let since = (chrono::Utc::now() - chrono::Duration::hours(1)).to_rfc3339();
        let usage = crate::combo::dispatch::member_usage(&repo, models, &since);
        ComboState::default().order_with_usage(
            "usage-based",
            models,
            combo,
            1,
            true,
            "",
            &HashMap::new(),
            &usage,
        )
    };
    seed("p", "b", 400, 100, 0.9);
    seed("p", "a", 80, 20, 0.1);
    let models = strings(&["p/a", "p/b", "p/c"]);
    assert_eq!(rank(&models, "ub-combo"), ["p/c", "p/a", "p/b"]);

    seed("p", "x", 100, 0, 0.50);
    seed("p", "y", 100, 0, 0.01);
    assert_eq!(rank(&strings(&["p/x", "p/y"]), "ub-tie"), ["p/y", "p/x"]);

    let mut node = serde_json::Map::new();
    node.insert("prefix".into(), "mine".into());
    repo.create_provider_node("custom-1", None, None, &node)
        .expect("node");
    seed("custom-1", "m", 900, 0, 0.0);
    seed("claude", "c", 800, 0, 0.0);
    assert_eq!(
        rank(&strings(&["mine/m", "cc/c", "p/a"]), "ub-prefix"),
        ["p/a", "cc/c", "mine/m"]
    );

    let bare = ComboState::default().order_with_usage(
        "usage-based",
        &models,
        "ub-bare",
        1,
        true,
        "",
        &HashMap::new(),
        &HashMap::new(),
    );
    assert_eq!(bare, models);
}

// go: internal/handlers/chat/combo_cascade_test.go::TestOrderModelsByCascadeCheapestFirst
#[test]
fn order_models_by_cascade_cheapest_first() {
    use crate::combo::cascade::order_models_by_catalog as cascade;
    let cases: [(&[&str], &[&str]); 5] = [
        (
            &["openai/gpt-4o", "deepseek/deepseek-chat"],
            &["deepseek/deepseek-chat", "openai/gpt-4o"],
        ),
        (
            &["deepseek/deepseek-chat", "openai/gpt-4o"],
            &["deepseek/deepseek-chat", "openai/gpt-4o"],
        ),
        (
            &[
                "google/gemini-2.5-pro",
                "openai/gpt-4o-mini",
                "deepseek/deepseek-chat",
            ],
            &[
                "deepseek/deepseek-chat",
                "openai/gpt-4o-mini",
                "google/gemini-2.5-pro",
            ],
        ),
        (
            &[
                "mynode/some-new-model",
                "deepseek/deepseek-chat",
                "openai/gpt-4o",
            ],
            &[
                "deepseek/deepseek-chat",
                "openai/gpt-4o",
                "mynode/some-new-model",
            ],
        ),
        (
            &["openai/gpt-4o-mini", "openai/gpt-4o-mini"],
            &["openai/gpt-4o-mini", "openai/gpt-4o-mini"],
        ),
    ];
    for (input, want) in cases {
        assert_eq!(cascade(&strings(input)), want, "{input:?}");
    }
}

// go: internal/handlers/chat/combo_cascade_test.go::TestOrderModelsByCascadeSingleMember
#[test]
fn order_models_by_cascade_single_member() {
    let one = strings(&["openai/gpt-4o"]);
    assert_eq!(crate::combo::cascade::order_models_by_catalog(&one), one);
}

// go: internal/handlers/chat/combo_cascade_test.go::TestOrderModelsByCascadeDoesNotMutateInput
#[test]
fn order_models_by_cascade_does_not_mutate_input() {
    let input = strings(&["openai/gpt-4o", "deepseek/deepseek-chat"]);
    let before = input.clone();
    let _ = crate::combo::cascade::order_models_by_catalog(&input);
    assert_eq!(input, before);
}

// go: internal/handlers/chat/combo_cascade_test.go::TestApplyComboStrategyCascade
#[test]
fn apply_combo_strategy_cascade() {
    let state = ComboState::default();
    let input = strings(&["openai/gpt-4o", "deepseek/deepseek-chat"]);
    assert_eq!(
        apply(&state, "cascade", &input, "c", 1, &HashMap::new()),
        ["deepseek/deepseek-chat", "openai/gpt-4o"]
    );
}

/// Per-combo `(budgetCalls, budgetWindowMs)` as the settings row would carry it.
struct Budgets(HashMap<&'static str, (i64, i64)>);

impl Budgets {
    fn config(&self, combo: &str) -> Option<(i64, Duration)> {
        let (calls, window_ms) = *self.0.get(combo)?;
        let window_ms = if window_ms > 0 { window_ms } else { 3_600_000 };
        (calls > 0).then_some((calls, Duration::from_millis(window_ms as u64)))
    }

    fn exhausted(&self, state: &ComboState, combo: &str) -> bool {
        self.config(combo).is_some_and(|(calls, window)| {
            state.budget_exhausted(combo, Instant::now(), calls, window)
        })
    }

    fn record(&self, state: &ComboState, combo: &str) {
        if let Some((calls, window)) = self.config(combo) {
            state.record_budget_call(combo, Instant::now(), calls, window);
        }
    }
}

fn backdate(state: &ComboState, combo: &str, by: Duration) {
    let mut inner = state.inner.lock();
    let entry = inner.budgets.get_mut(combo).expect("budget entry");
    entry.start = entry.start.checked_sub(by).expect("monotonic clock");
}

// go: internal/handlers/chat/combo_budget_test.go::TestComboBudgetGateAdmitsUntilCeiling
#[test]
fn combo_budget_gate_admits_until_ceiling() {
    let state = ComboState::default();
    let budgets = Budgets(HashMap::from([("cheap", (3, 0))]));
    for i in 1..=3 {
        assert!(
            !budgets.exhausted(&state, "cheap"),
            "request {i} must be admitted"
        );
        budgets.record(&state, "cheap");
    }
    assert!(
        budgets.exhausted(&state, "cheap"),
        "request 4 must be withheld"
    );
    budgets.record(&state, "cheap");
    assert!(
        budgets.exhausted(&state, "cheap"),
        "withheld request must stay charged"
    );
}

// go: internal/handlers/chat/combo_budget_test.go::TestComboBudgetZeroMeansUnlimited
#[test]
fn combo_budget_zero_means_unlimited() {
    let state = ComboState::default();
    let budgets = Budgets(HashMap::from([("plain", (0, 0))]));
    for _ in 0..50 {
        assert!(!budgets.exhausted(&state, "plain"));
        budgets.record(&state, "plain");
    }
}

// go: internal/handlers/chat/combo_budget_test.go::TestComboBudgetUnknownComboDoesNotGate
#[test]
fn combo_budget_unknown_combo_does_not_gate() {
    let state = ComboState::default();
    let budgets = Budgets(HashMap::from([("cheap", (1, 0))]));
    for _ in 0..5 {
        assert!(!budgets.exhausted(&state, "never-configured"));
    }
}

// go: internal/handlers/chat/combo_budget_test.go::TestComboBudgetPerComboIsolation
#[test]
fn combo_budget_per_combo_isolation() {
    let state = ComboState::default();
    let budgets = Budgets(HashMap::from([("a", (2, 0)), ("b", (2, 0))]));
    budgets.record(&state, "a");
    budgets.record(&state, "a");
    assert!(budgets.exhausted(&state, "a"));
    assert!(!budgets.exhausted(&state, "b"));
}

// go: internal/handlers/chat/combo_budget_test.go::TestComboBudgetPruneUsesEachEntryOwnWindow
#[test]
fn combo_budget_prune_uses_each_entry_own_window() {
    let state = ComboState::default();
    let budgets = Budgets(HashMap::from([
        ("slow", (2, 3_600_000)),
        ("fast", (2, 5_000)),
    ]));
    budgets.record(&state, "slow");
    budgets.record(&state, "slow");
    assert!(
        budgets.exhausted(&state, "slow"),
        "slow must be at its ceiling"
    );
    // 10s old: expired inside fast's 5s window, still live in slow's hour.
    backdate(&state, "slow", Duration::from_secs(10));
    assert!(
        budgets.exhausted(&state, "slow"),
        "slow must still be capped"
    );
    budgets.record(&state, "fast");
    assert!(
        budgets.exhausted(&state, "slow"),
        "fast's prune must not drop slow's spend"
    );
}

// go: internal/handlers/chat/combo_budget_test.go::TestComboBudgetPruneStillCollectsExpiredEntries
#[test]
fn combo_budget_prune_still_collects_expired_entries() {
    let state = ComboState::default();
    let budgets = Budgets(HashMap::from([("short", (2, 1)), ("long", (2, 3_600_000))]));
    budgets.record(&state, "long");
    budgets.record(&state, "long");
    assert!(budgets.exhausted(&state, "long"));
    budgets.record(&state, "short");
    backdate(&state, "short", Duration::from_secs(2));
    budgets.record(&state, "long");
    assert!(
        !state.inner.lock().budgets.contains_key("short"),
        "short must be pruned: it is past its own window"
    );
    assert!(budgets.exhausted(&state, "long"));
}

// go: internal/handlers/chat/combo_budget_test.go::TestComboBudgetWindowRecycles
#[test]
fn combo_budget_window_recycles() {
    let state = ComboState::default();
    let budgets = Budgets(HashMap::from([("cheap", (1, 3_600_000))]));
    budgets.record(&state, "cheap");
    assert!(budgets.exhausted(&state, "cheap"));
    backdate(&state, "cheap", Duration::from_secs(2 * 3600));
    assert!(
        !budgets.exhausted(&state, "cheap"),
        "expired window must admit the combo again"
    );
}
