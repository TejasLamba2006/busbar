use parking_lot::Mutex;
use rand::seq::SliceRandom;
use std::collections::HashMap;
use std::time::{Duration, Instant};

const STICKY_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const ORDER_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_STICKY: usize = 8192;
const MAX_ORDER: usize = 512;

#[derive(Default)]
pub struct ComboState {
    inner: Mutex<Inner>,
    /// The latency/throughput fold a `provider.sort` request ranks with.
    pub sort_snapshots: crate::provider_sort::SortSnapshotCache,
}
#[derive(Default)]
struct Inner {
    rotations: HashMap<String, Rotation>,
    ordering: HashMap<String, OrderState>,
    budgets: HashMap<String, Budget>,
    timeout_bench: HashMap<String, Instant>,
}
struct Rotation {
    index: usize,
    consecutive: usize,
    serving_index: usize,
    models: Vec<String>,
    space: Vec<String>,
    weights_signature: Vec<(String, i64)>,
    current_weights: HashMap<String, i64>,
    last_seat: String,
    serving_order: Vec<String>,
    last_used: Instant,
}
impl Default for Rotation {
    fn default() -> Self {
        Self {
            index: 0,
            consecutive: 0,
            serving_index: 0,
            models: Vec::new(),
            space: Vec::new(),
            weights_signature: Vec::new(),
            current_weights: HashMap::new(),
            last_seat: String::new(),
            serving_order: Vec::new(),
            last_used: Instant::now(),
        }
    }
}
struct OrderState {
    last_good: String,
    uses: HashMap<String, u64>,
    deck: Vec<String>,
    deck_signature: Vec<String>,
    last_used: Instant,
}
impl Default for OrderState {
    fn default() -> Self {
        Self {
            last_good: String::new(),
            uses: HashMap::new(),
            deck: Vec::new(),
            deck_signature: Vec::new(),
            last_used: Instant::now(),
        }
    }
}
struct Budget {
    start: Instant,
    window: Duration,
    calls: i64,
}

impl ComboState {
    pub fn reset(&self, combo: Option<&str>) {
        let mut state = self.inner.lock();
        if let Some(combo) = combo {
            let prefix = format!("{combo}\0");
            state
                .rotations
                .retain(|key, _| key != combo && !key.starts_with(&prefix));
            state
                .ordering
                .retain(|key, _| key != combo && !key.starts_with(&prefix));
            state.budgets.remove(combo);
            state
                .timeout_bench
                .retain(|key, _| !key.starts_with(&prefix));
        } else {
            state.rotations.clear();
            state.ordering.clear();
            state.budgets.clear();
            state.timeout_bench.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn order(
        &self,
        strategy: &str,
        models: &[String],
        combo: &str,
        sticky_limit: i64,
        new_turn: bool,
        conversation: &str,
        weights: &HashMap<String, i64>,
    ) -> Vec<String> {
        self.order_with_seats(
            strategy,
            models,
            combo,
            sticky_limit,
            new_turn,
            conversation,
            &[],
            weights,
        )
    }

    /// `own_models` are the combo's configured seats when `models` was widened
    /// (capacity adapters) or narrowed (capability filter) for this turn; the
    /// rotation pointer and the weighted seat pool live in that fixed space.
    #[allow(clippy::too_many_arguments)]
    pub fn order_with_seats(
        &self,
        strategy: &str,
        models: &[String],
        combo: &str,
        sticky_limit: i64,
        new_turn: bool,
        conversation: &str,
        own_models: &[String],
        weights: &HashMap<String, i64>,
    ) -> Vec<String> {
        if models.len() <= 1 {
            return models.to_vec();
        }
        let key = state_key(combo, conversation);
        match strategy {
            "round-robin" | "roundrobin" | "sticky" => self.rotate(
                models,
                &key,
                sticky_limit,
                new_turn,
                own_models,
                &normalize_weights(models, weights),
                !conversation.is_empty() && crate::combo::conversation::binds_conversation(models),
            ),
            "cascade" => crate::combo::cascade::order_models_by_catalog(models),
            "lkgp" => self.last_good(models, &key),
            "least-used" => self.least_used(models, &key),
            "random" => shuffled(models),
            "strict-random" => self.strict_random(models, &key),
            _ => models.to_vec(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn order_with_usage(
        &self,
        strategy: &str,
        models: &[String],
        combo: &str,
        sticky_limit: i64,
        new_turn: bool,
        conversation: &str,
        weights: &HashMap<String, i64>,
        usage: &HashMap<String, busbar_db::usage::UsageRank>,
    ) -> Vec<String> {
        if strategy != "usage-based" {
            return self.order(
                strategy,
                models,
                combo,
                sticky_limit,
                new_turn,
                conversation,
                weights,
            );
        }
        let mut ranked = models.to_vec();
        ranked.sort_by(|a, b| {
            let rank = |entry: &str| {
                entry
                    .split_once('/')
                    .map(|(provider, model)| format!("{provider}\0{model}"))
                    .unwrap_or_else(|| format!("\0{entry}"))
            };
            let ar = usage.get(&rank(a)).copied().unwrap_or_default();
            let br = usage.get(&rank(b)).copied().unwrap_or_default();
            ar.tokens
                .cmp(&br.tokens)
                .then_with(|| ar.cost.total_cmp(&br.cost))
        });
        ranked
    }

    pub fn record_success(&self, combo: &str, conversation: &str, model: &str) {
        let key = state_key(combo, conversation);
        let mut inner = self.inner.lock();
        if let Some(rotation) = inner.rotations.get_mut(&key)
            && let Some(index) = rotation.models.iter().position(|item| item == model)
        {
            rotation.serving_index = index;
            rotation.serving_order = rotate_from(&rotation.models, index);
        }
        order_state(&mut inner.ordering, &key).last_good = model.to_owned();
    }

    pub fn bench_timeout(&self, combo: &str, model: &str, grace: Duration) {
        if grace.is_zero() {
            return;
        }
        let mut inner = self.inner.lock();
        let now = Instant::now();
        inner.timeout_bench.retain(|_, until| *until > now);
        if inner.timeout_bench.len() >= MAX_ORDER
            && let Some(oldest) = inner
                .timeout_bench
                .iter()
                .min_by_key(|(_, until)| **until)
                .map(|(key, _)| key.clone())
        {
            inner.timeout_bench.remove(&oldest);
        }
        inner
            .timeout_bench
            .insert(format!("{combo}\0{model}"), now + grace);
    }
    #[cfg(test)]
    pub(crate) fn expire_bench_for_test(&self, combo: &str, model: &str) {
        if let Some(until) = self
            .inner
            .lock()
            .timeout_bench
            .get_mut(&format!("{combo}\0{model}"))
        {
            *until = Instant::now() - Duration::from_secs(1);
        }
    }

    pub fn without_benched(&self, combo: &str, models: &[String], grace: Duration) -> Vec<String> {
        if grace.is_zero() {
            return models.to_vec();
        }
        let now = Instant::now();
        let mut inner = self.inner.lock();
        inner.timeout_bench.retain(|_, until| *until > now);
        let filtered = models
            .iter()
            .filter(|model| {
                !inner
                    .timeout_bench
                    .contains_key(&format!("{combo}\0{model}"))
            })
            .cloned()
            .collect::<Vec<_>>();
        if filtered.is_empty() {
            models.to_vec()
        } else {
            filtered
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn rotate(
        &self,
        models: &[String],
        key: &str,
        sticky_limit: i64,
        new_turn: bool,
        own_models: &[String],
        weights: &HashMap<String, i64>,
        pin_conversation: bool,
    ) -> Vec<String> {
        let mut inner = self.inner.lock();
        if !inner.rotations.contains_key(key) {
            prune_rotations(&mut inner.rotations);
            inner.rotations.insert(key.to_owned(), Rotation::default());
        }
        let Some(state) = inner.rotations.get_mut(key) else {
            return models.to_vec();
        };
        state.last_used = Instant::now();
        if pin_conversation && state.models == models && state.serving_index < models.len() {
            return rotate_from(models, state.serving_index);
        }
        let limit = sticky_limit.max(1) as usize;
        if !weights.is_empty() {
            return advance_weighted(state, models, weights, limit, new_turn, own_models);
        }
        if !state.weights_signature.is_empty() {
            state.weights_signature.clear();
            state.current_weights.clear();
            state.last_seat.clear();
            state.serving_order.clear();
        }
        if state.space.is_empty() {
            state.space = if own_models.is_empty() {
                models.to_vec()
            } else {
                own_models.to_vec()
            };
        }
        if !new_turn && state.models == models && state.serving_index < models.len() {
            return rotate_from(models, state.serving_index);
        }
        state.models = models.to_vec();
        if new_turn {
            state.consecutive += 1;
            if state.consecutive > limit {
                state.index = (state.index + 1) % state.space.len().max(1);
                state.consecutive = 1;
            }
        }
        let scheduled = state.index % state.space.len().max(1);
        let serving = (0..state.space.len())
            .map(|offset| (scheduled + offset) % state.space.len())
            .find_map(|at| models.iter().position(|model| model == &state.space[at]))
            .unwrap_or(0);
        state.serving_index = serving;
        rotate_from(models, serving)
    }
    fn last_good(&self, models: &[String], key: &str) -> Vec<String> {
        let mut inner = self.inner.lock();
        let state = order_state(&mut inner.ordering, key);
        let mut output = Vec::with_capacity(models.len());
        if !state.last_good.is_empty() && models.contains(&state.last_good) {
            output.push(state.last_good.clone());
        }
        output.extend(
            models
                .iter()
                .filter(|model| **model != state.last_good)
                .cloned(),
        );
        // Go parity: the member that led this order is the next last-known-good.
        state.last_good = output[0].clone();
        output
    }
    fn least_used(&self, models: &[String], key: &str) -> Vec<String> {
        let mut inner = self.inner.lock();
        let state = order_state(&mut inner.ordering, key);
        let mut output = models.to_vec();
        output.sort_by_key(|model| state.uses.get(model).copied().unwrap_or_default());
        if let Some(first) = output.first() {
            *state.uses.entry(first.clone()).or_default() += 1;
        }
        output
    }
    fn strict_random(&self, models: &[String], key: &str) -> Vec<String> {
        let mut inner = self.inner.lock();
        let state = order_state(&mut inner.ordering, key);
        if state.deck_signature != models || state.deck.is_empty() {
            state.deck = shuffled(models);
            state.deck_signature = models.to_vec();
        }
        let head = state.deck.remove(0);
        let mut output = Vec::with_capacity(models.len());
        output.push(head.clone());
        output.extend(models.iter().filter(|model| **model != head).cloned());
        output
    }
    pub fn budget_exhausted(
        &self,
        combo: &str,
        now: Instant,
        ceiling: i64,
        window: Duration,
    ) -> bool {
        if ceiling <= 0 {
            return false;
        }
        let mut inner = self.inner.lock();
        match inner.budgets.get(combo) {
            Some(entry) if now.saturating_duration_since(entry.start) < entry.window => {
                entry.calls >= ceiling
            }
            _ => {
                inner.budgets.insert(
                    combo.to_owned(),
                    Budget {
                        start: now,
                        window,
                        calls: 0,
                    },
                );
                false
            }
        }
    }
    pub fn record_budget_call(&self, combo: &str, now: Instant, ceiling: i64, window: Duration) {
        if ceiling <= 0 {
            return;
        }
        let mut inner = self.inner.lock();
        let entry = inner.budgets.entry(combo.to_owned()).or_insert(Budget {
            start: now,
            window,
            calls: 0,
        });
        if now.saturating_duration_since(entry.start) >= entry.window {
            *entry = Budget {
                start: now,
                window,
                calls: 0,
            };
        }
        entry.calls += 1;
        inner
            .budgets
            .retain(|_, budget| now.saturating_duration_since(budget.start) < budget.window);
    }
}

/// Weights for a combo (Go `resolveComboWeights`): settings
/// `comboStrategies[name].weights` first, else the per-model `weight` stored in
/// the combo row's `models` JSON (a bare string counts as 1, an object defaults
/// to 1 and clamps to 0..=1000).
pub fn resolve_combo_weights(repo: &busbar_db::repo::Repo, combo: &str) -> HashMap<String, i64> {
    if combo.is_empty() {
        return HashMap::new();
    }
    if let Some(strategy) = busbar_db::settings::get_settings(repo.db())
        .ok()
        .and_then(|settings| settings.combo_strategies.get(combo).cloned())
        && !strategy.weights.is_empty()
    {
        return strategy.weights.into_iter().collect();
    }
    combo_row_weights(repo, combo)
}

/// The per-model weights stored in the combo row itself: the answer when the settings carry none.
pub fn combo_row_weights(repo: &busbar_db::repo::Repo, combo: &str) -> HashMap<String, i64> {
    let Ok(Some(row)) = repo.get_combo_by_name(combo) else {
        return HashMap::new();
    };
    // Go `Combo.ModelWeights`: the one parser of the stored `models` column.
    busbar_policy::models::Combo { models: row.models, ..Default::default() }
        .parsed_models()
        .into_iter()
        .filter(|entry| !entry.model.is_empty())
        .map(|entry| (entry.model, i64::from(entry.weight)))
        .collect()
}

/// Smooth weighted round-robin with sticky seats (Go `advanceWeightedRotation`).
/// `weights` is already normalized over `models`.
fn advance_weighted(
    state: &mut Rotation,
    models: &[String],
    weights: &HashMap<String, i64>,
    limit: usize,
    new_turn: bool,
    own_models: &[String],
) -> Vec<String> {
    let weight_of = |model: &str| weights.get(model).copied().unwrap_or(0);
    let pool = if own_models.is_empty() {
        models
    } else {
        own_models
    };
    let seats = pool
        .iter()
        .filter(|model| weight_of(model) > 0)
        .cloned()
        .collect::<Vec<_>>();
    if seats.is_empty() {
        return models.to_vec();
    }
    let signature = seats
        .iter()
        .map(|seat| (seat.clone(), weight_of(seat)))
        .collect::<Vec<_>>();
    if signature != state.weights_signature {
        state.weights_signature = signature;
        state.current_weights = HashMap::new();
        state.last_seat.clear();
        state.consecutive = 0;
        state.serving_order.clear();
    }
    let total = seats.iter().map(|seat| weight_of(seat)).sum::<i64>();
    let last_is_seat = !state.last_seat.is_empty() && seats.contains(&state.last_seat);
    let head = if !new_turn && last_is_seat {
        if !state.serving_order.is_empty() {
            return state.serving_order.clone();
        }
        state.last_seat.clone()
    } else if last_is_seat && state.consecutive < limit {
        state.consecutive += 1;
        state.last_seat.clone()
    } else {
        for seat in &seats {
            *state.current_weights.entry(seat.clone()).or_default() += weight_of(seat);
        }
        let current = |seat: &String| state.current_weights.get(seat).copied().unwrap_or(0);
        let mut head = &seats[0];
        for seat in &seats {
            if current(seat) > current(head) {
                head = seat;
            }
        }
        let head = head.clone();
        *state.current_weights.entry(head.clone()).or_default() -= total;
        state.last_seat = head.clone();
        state.consecutive = 1;
        head
    };
    let score =
        |model: &String| state.current_weights.get(model).copied().unwrap_or(0) + weight_of(model);
    let (mut ranked, excluded): (Vec<String>, Vec<String>) = models
        .iter()
        .cloned()
        .partition(|model| weight_of(model) > 0);
    ranked.sort_by(|a, b| {
        (b == &head)
            .cmp(&(a == &head))
            .then_with(|| score(b).cmp(&score(a)))
            .then_with(|| {
                models
                    .iter()
                    .position(|m| m == a)
                    .cmp(&models.iter().position(|m| m == b))
            })
    });
    ranked.extend(excluded);
    state.serving_order = ranked.clone();
    ranked
}

pub fn normalize_weights(models: &[String], raw: &HashMap<String, i64>) -> HashMap<String, i64> {
    if models.is_empty() || raw.is_empty() {
        return HashMap::new();
    }
    let result = models
        .iter()
        .map(|model| {
            (
                model.clone(),
                raw.get(model).copied().unwrap_or(1).clamp(0, 1000),
            )
        })
        .collect::<HashMap<_, _>>();
    if result.values().all(|weight| *weight == 1) || result.values().all(|weight| *weight == 0) {
        HashMap::new()
    } else {
        result
    }
}
fn state_key(combo: &str, conversation: &str) -> String {
    let combo = if combo.is_empty() {
        "__default__"
    } else {
        combo
    };
    if conversation.is_empty() {
        combo.to_owned()
    } else {
        format!("{combo}\0{conversation}")
    }
}
fn order_state<'a>(states: &'a mut HashMap<String, OrderState>, key: &str) -> &'a mut OrderState {
    if !states.contains_key(key) {
        if states.len() >= MAX_ORDER {
            states.retain(|_, state| state.last_used.elapsed() < ORDER_TTL);
        }
        if states.len() >= MAX_ORDER
            && let Some(oldest) = states
                .iter()
                .min_by_key(|(_, state)| state.last_used)
                .map(|(key, _)| key.clone())
        {
            states.remove(&oldest);
        }
        states.insert(key.to_owned(), OrderState::default());
    }
    let state = states
        .get_mut(key)
        .unwrap_or_else(|| unreachable!("order state inserted above"));
    state.last_used = Instant::now();
    state
}
fn prune_rotations(states: &mut HashMap<String, Rotation>) {
    if states.len() < MAX_STICKY {
        return;
    }
    states.retain(|_, state| state.last_used.elapsed() < STICKY_TTL);
    if states.len() >= MAX_STICKY {
        let mut oldest = states
            .iter()
            .map(|(key, state)| (key.clone(), state.last_used))
            .collect::<Vec<_>>();
        oldest.sort_by_key(|(_, at)| *at);
        for (key, _) in oldest.into_iter().take(states.len() / 4) {
            states.remove(&key);
        }
    }
}
fn rotate_from(models: &[String], index: usize) -> Vec<String> {
    if models.is_empty() {
        return Vec::new();
    }
    (0..models.len())
        .map(|offset| models[(index + offset) % models.len()].clone())
        .collect()
}
fn shuffled(models: &[String]) -> Vec<String> {
    let mut output = models.to_vec();
    output.shuffle(&mut rand::rng());
    output
}

#[cfg(test)]
#[path = "strategy_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "strategy_go_tests.rs"]
mod go_tests;
