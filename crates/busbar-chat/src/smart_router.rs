//! Smart Router (System One) combo strategy: a decision model evaluates the request and orders
//! the combo's members by its choice, with per-session stickiness (Go `smart_router*.go`).
//! Everything fails open: any evaluation problem leaves the combo's own ordering in place.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use busbar_db::settings::ComboStrategy;
use parking_lot::Mutex;
use serde_json::{Map, Value};

pub const SMART_ROUTER_DEFAULT_MODEL: &str = "oc/jev-1.13-free";
pub const SMART_ROUTER_TIMEOUT: Duration = Duration::from_secs(8);
pub const SMART_MAX_STATE_CHARS: usize = 2000;
pub const SMART_STICKY_TTL: Duration = Duration::from_secs(2 * 3600);
pub const SMART_MAX_STICKY_SESSIONS: usize = 5000;
pub const SMART_DEFAULT_THRESHOLD: f64 = 0.8;

/// One parsed System One routing decision.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SmartChoice {
    pub choice: String,
    pub confidence: Option<f64>,
    pub probabilities: HashMap<String, f64>,
}

/// The routing state the combo failure loop reads to clear a pinned model that just failed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SmartRouteState {
    pub combo_name: String,
    pub session_id: String,
    pub active_model: String,
    /// The decision that produced `active_model`: strict-lock, smart-switch, retained,
    /// below-threshold, smart-choice.
    pub via: String,
    /// The score the router recorded for the decision (-1 when none).
    pub confidence: f64,
}

/// Evaluates which combo member suits a request; `None` is "no decision".
#[async_trait::async_trait]
pub trait SmartEvaluator: Send + Sync {
    async fn evaluate(
        &self,
        target_model: &str,
        state: &str,
        criteria: &Map<String, Value>,
    ) -> Option<SmartChoice>;
}

fn text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|part| match part {
                Value::String(text) => Some(text.as_str()),
                Value::Object(map) => {
                    let kind = map.get("type").and_then(Value::as_str).unwrap_or("");
                    if matches!(kind, "text" | "input_text" | "output_text") {
                        map.get("text").and_then(Value::as_str)
                    } else {
                        None
                    }
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

fn truncate_state(text: &str) -> String {
    let text = text.trim();
    if text.len() <= SMART_MAX_STATE_CHARS {
        return text.to_owned();
    }
    let mut end = SMART_MAX_STATE_CHARS;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn last_message_content(messages: &[Value]) -> Option<&Value> {
    let message = messages.last()?.as_object()?;
    message.get("content").or_else(|| message.get("text"))
}

/// Latest user turn of a request body (messages[], input[] or a string prompt), truncated to the
/// classifier cap.
pub fn extract_smart_prompt_state(body: &[u8]) -> String {
    let Ok(Value::Object(raw)) = serde_json::from_slice::<Value>(body) else {
        return String::new();
    };
    if let Some(messages) = raw.get("messages").and_then(Value::as_array)
        && !messages.is_empty()
    {
        for message in messages.iter().rev() {
            let Some(message) = message.as_object() else {
                continue;
            };
            let role = message.get("role").and_then(Value::as_str).unwrap_or("");
            let role_without_content =
                !role.is_empty() && message.get("content").is_none_or(Value::is_null);
            if role == "user" || !role_without_content {
                let text = text_of(message.get("content"));
                if !text.trim().is_empty() {
                    return truncate_state(&text);
                }
            }
        }
        return truncate_state(&text_of(last_message_content(messages)));
    }
    if let Some(input) = raw.get("input").and_then(Value::as_array)
        && !input.is_empty()
    {
        for item in input.iter().rev() {
            let Some(item) = item.as_object() else {
                continue;
            };
            if item.get("type").and_then(Value::as_str) == Some("message") {
                let text = text_of(item.get("content"));
                if !text.trim().is_empty() {
                    return truncate_state(&text);
                }
            }
        }
        return truncate_state(&text_of(last_message_content(input)));
    }
    for key in ["prompt", "input"] {
        if let Some(text) = raw.get(key).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return truncate_state(text);
        }
    }
    String::new()
}

/// The combo's model ids are the choice keys, with null descriptions.
pub fn build_smart_criteria(models: &[String]) -> Map<String, Value> {
    models
        .iter()
        .map(|model| model.trim())
        .filter(|model| !model.is_empty())
        .map(|model| (model.to_owned(), Value::Null))
        .collect()
}

/// The upstream `answers.route` object; a missing or empty choice is not a decision.
pub fn parse_smart_route_answer(raw: &[u8]) -> Option<SmartChoice> {
    let payload: Value = serde_json::from_slice(raw).ok()?;
    let route = payload.get("answers")?.get("route")?.as_object()?;
    let choice = route.get("choice")?.as_str()?.trim().to_owned();
    if choice.is_empty() {
        return None;
    }
    let probabilities = route
        .get("probabilities")
        .and_then(Value::as_object)
        .map(|probs| {
            probs
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_f64()?)))
                .collect()
        })
        .unwrap_or_default();
    Some(SmartChoice {
        choice,
        confidence: route.get("confidence").and_then(Value::as_f64),
        probabilities,
    })
}

/// The chosen model first, the rest by probability descending (ties keep original order); a
/// choice outside the combo changes nothing.
pub fn order_models_by_smart_choice(
    models: &[String],
    choice: Option<&SmartChoice>,
) -> Vec<String> {
    let mut out = models.to_vec();
    let Some(choice) = choice else { return out };
    if out.len() <= 1 || !out.contains(&choice.choice) {
        return out;
    }
    let mut others = out
        .drain(..)
        .filter(|model| *model != choice.choice)
        .collect::<Vec<_>>();
    if !choice.probabilities.is_empty() {
        let probability = |model: &String| choice.probabilities.get(model).copied().unwrap_or(0.0);
        // Stable insertion order: a strict "greater than" keeps ties in place.
        for i in 1..others.len() {
            let mut j = i;
            while j > 0 && probability(&others[j]) > probability(&others[j - 1]) {
                others.swap(j, j - 1);
                j -= 1;
            }
        }
    }
    let mut ordered = vec![choice.choice.clone()];
    ordered.extend(others);
    ordered
}

/// Confidence floor for the configured policy.
pub fn smart_switch_threshold(config: &ComboStrategy) -> f64 {
    let policy = config.smart_policy.trim().to_lowercase();
    let threshold = config.confidence_threshold.unwrap_or(0.0);
    match policy.as_str() {
        "custom" if threshold > 0.0 => threshold,
        "custom" => SMART_DEFAULT_THRESHOLD,
        "smart-switch-70" => 0.7,
        "smart-switch-90" => 0.9,
        other if other.starts_with("smart-switch") || other == "smart" || other.is_empty() => {
            if threshold > 0.0 {
                threshold
            } else {
                SMART_DEFAULT_THRESHOLD
            }
        }
        _ => SMART_DEFAULT_THRESHOLD,
    }
}

#[derive(Clone, Debug)]
struct StickyEntry {
    model: String,
    last_used: Instant,
}

/// Per-session pinned model store (upstream `getStickyComboModel` and friends).
#[derive(Default)]
pub struct SmartSticky(Mutex<HashMap<String, StickyEntry>>);

fn sticky_key(combo: &str, session: &str) -> String {
    format!("{combo}:{session}")
}

impl SmartSticky {
    /// The session's pinned model while live (TTL) and still a combo member.
    pub fn get(&self, combo: &str, session: &str, models: &[String]) -> String {
        if combo.is_empty() || session.is_empty() || models.is_empty() {
            return String::new();
        }
        let key = sticky_key(combo, session);
        let mut map = self.0.lock();
        let Some(entry) = map.get_mut(&key) else {
            return String::new();
        };
        if entry.last_used.elapsed() > SMART_STICKY_TTL || !models.contains(&entry.model) {
            map.remove(&key);
            return String::new();
        }
        entry.last_used = Instant::now();
        entry.model.clone()
    }

    pub fn set(&self, combo: &str, session: &str, model: &str) {
        if combo.is_empty() || session.is_empty() || model.is_empty() {
            return;
        }
        self.prune();
        self.0.lock().insert(
            sticky_key(combo, session),
            StickyEntry {
                model: model.to_owned(),
                last_used: Instant::now(),
            },
        );
    }

    /// Drop one session's pin, or every pin of a combo when `session` is empty (every pin when
    /// `combo` is empty).
    pub fn clear(&self, combo: &str, session: &str) {
        let mut map = self.0.lock();
        if combo.is_empty() {
            map.clear();
        } else if !session.is_empty() {
            map.remove(&sticky_key(combo, session));
        } else {
            let prefix = format!("{combo}:");
            map.retain(|key, _| !key.starts_with(&prefix));
        }
    }

    /// Drop the pin when the model it was pinned to just failed.
    pub fn clear_failed(&self, state: Option<&SmartRouteState>, failed_model: &str) {
        let Some(state) = state else { return };
        if state.session_id.is_empty()
            || state.active_model.is_empty()
            || failed_model != state.active_model
        {
            return;
        }
        self.clear(&state.combo_name, &state.session_id);
    }

    /// Bound the store: expired entries go first, then the oldest quarter at the ceiling.
    pub fn prune(&self) {
        let mut map = self.0.lock();
        if map.len() < SMART_MAX_STICKY_SESSIONS {
            return;
        }
        map.retain(|_, entry| entry.last_used.elapsed() <= SMART_STICKY_TTL);
        if map.len() < SMART_MAX_STICKY_SESSIONS {
            return;
        }
        let mut aged = map
            .iter()
            .map(|(key, entry)| (entry.last_used, key.clone()))
            .collect::<Vec<_>>();
        aged.sort();
        for (_, key) in aged.into_iter().take(map.len() / 4) {
            map.remove(&key);
        }
    }

    pub fn len(&self) -> usize {
        self.0.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.lock().is_empty()
    }

    /// Insert an entry with an explicit age (tests use it to seed expired/old pins).
    pub fn seed(&self, combo: &str, session: &str, model: &str, age: Duration) {
        self.0.lock().insert(
            sticky_key(combo, session),
            StickyEntry {
                model: model.to_owned(),
                last_used: Instant::now().checked_sub(age).unwrap_or_else(Instant::now),
            },
        );
    }
}

/// Ask the evaluator to pick the best member; never fails the turn.
pub async fn resolve_smart_choice(
    evaluator: &dyn SmartEvaluator,
    body: &[u8],
    models: &[String],
    router_model: &str,
) -> Option<SmartChoice> {
    if models.len() <= 1 {
        return None;
    }
    let state = extract_smart_prompt_state(body);
    if state.is_empty() {
        return None;
    }
    let criteria = build_smart_criteria(models);
    if criteria.is_empty() {
        return None;
    }
    // The next router model is asked only when one gives no decision.
    for target in router_models(router_model) {
        if let Some(choice) = evaluator.evaluate(target, &state, &criteria).await {
            return Some(choice);
        }
    }
    None
}

/// The router models a stored `routerModel` names, in order; the default one when it names none.
pub(crate) fn router_models(configured: &str) -> Vec<&str> {
    let models = busbar_db::settings::parse_router_models(configured);
    if models.is_empty() { vec![SMART_ROUTER_DEFAULT_MODEL] } else { models }
}

/// Order a combo's members for the smart strategy and report the routing state the failure loop
/// reads (`None` when no decision was made). A pinned session model is reused (strict lock
/// without evaluation; smart switch re-evaluated and switched only above the floor); a fresh or
/// per-turn session is ordered by the choice.
pub async fn apply_smart_routing(
    evaluator: &dyn SmartEvaluator,
    sticky: &SmartSticky,
    config: &ComboStrategy,
    session_id: &str,
    body: &[u8],
    combo_models: &[String],
    combo_name: &str,
) -> (Option<SmartRouteState>, Vec<String>) {
    let models = combo_models.to_vec();
    if models.len() <= 1 {
        return (None, models);
    }
    let mut policy = config.smart_policy.trim().to_lowercase();
    if policy.is_empty() {
        policy = "smart".into();
    }
    let session_sticky = config.session_sticky.unwrap_or(true);
    let per_turn = policy == "per-turn" || !session_sticky;
    let strict = policy == "strict";
    let threshold = smart_switch_threshold(config);
    let active = if !per_turn && !session_id.is_empty() {
        sticky.get(combo_name, session_id, &models)
    } else {
        String::new()
    };
    let state = |active_model: &str, via: &str, confidence: f64| SmartRouteState {
        combo_name: combo_name.to_owned(),
        session_id: session_id.to_owned(),
        active_model: active_model.to_owned(),
        via: via.to_owned(),
        confidence,
    };
    let pin_first = |model: &str| {
        let mut ordered = vec![model.to_owned()];
        ordered.extend(models.iter().filter(|m| m.as_str() != model).cloned());
        ordered
    };
    if !active.is_empty() && strict {
        return (Some(state(&active, "strict-lock", 0.0)), pin_first(&active));
    }
    if !active.is_empty() {
        if let Some(choice) =
            resolve_smart_choice(evaluator, body, &models, &config.router_model).await
        {
            let confidence = choice.confidence.unwrap_or(-1.0);
            if choice.choice != active && models.contains(&choice.choice) && confidence >= threshold
            {
                sticky.set(combo_name, session_id, &choice.choice);
                return (
                    Some(state(&choice.choice, "smart-switch", confidence)),
                    order_models_by_smart_choice(&models, Some(&choice)),
                );
            }
        }
        return (Some(state(&active, "retained", 0.0)), pin_first(&active));
    }
    let choice = resolve_smart_choice(evaluator, body, &models, &config.router_model).await;
    let Some(choice) = choice.filter(|choice| models.contains(&choice.choice)) else {
        return (None, models);
    };
    let confidence = choice.confidence.unwrap_or(-1.0);
    if threshold > 0.0 && confidence >= 0.0 && confidence < threshold {
        return (
            Some(state(&choice.choice, "below-threshold", confidence)),
            models,
        );
    }
    if !per_turn && !session_id.is_empty() {
        sticky.set(combo_name, session_id, &choice.choice);
    }
    (
        Some(state(&choice.choice, "smart-choice", confidence)),
        order_models_by_smart_choice(&models, Some(&choice)),
    )
}

/// URL rules of the `/v1/systemone` lane: a connection override or the provider's SystemoneURL
/// wins, else the chat base URL's `/chat/completions` is swapped for `/systemone`.
pub fn systemone_target_url(
    systemone_url: Option<&str>,
    systemone_path: Option<&str>,
    base_url: &str,
    conn_override: &str,
) -> String {
    let override_url = conn_override.trim();
    if !override_url.is_empty() && override_url.contains("/chat/completions") {
        return override_url
            .trim_end_matches('/')
            .replacen("/chat/completions", "/systemone", 1);
    }
    if !override_url.is_empty() {
        return format!(
            "{}{}",
            override_url.trim_end_matches('/'),
            systemone_path
                .filter(|p| !p.is_empty())
                .unwrap_or("/systemone")
        );
    }
    if let Some(url) = systemone_url.filter(|url| !url.is_empty()) {
        return url.to_owned();
    }
    let base = base_url.trim_end_matches('/');
    if base.contains("/chat/completions") {
        base.replacen("/chat/completions", "/systemone", 1)
    } else {
        format!("{base}/systemone")
    }
}

#[async_trait::async_trait]
impl SmartEvaluator for crate::ChatState {
    /// The evaluation call against the router model's provider, using the URL rules of the
    /// `/v1/systemone` lane. Every failure answers `None` (fail open).
    async fn evaluate(
        &self,
        target_model: &str,
        state: &str,
        criteria: &Map<String, Value>,
    ) -> Option<SmartChoice> {
        let target = crate::resolution::resolve_model(self, target_model).ok()?;
        let selected = self
            .get_best_connection(
                &target.provider,
                &target.connection_id,
                &[],
                &target.model,
                &crate::connections::SelectCtx::default(),
            )
            .ok();
        let config = busbar_providers::registry::get(&target.provider)?;
        let (api_key, conn_base) = match &selected {
            Some(selected) => (
                [&selected.data.api_key, &selected.data.access_token]
                    .into_iter()
                    .find(|key| !key.is_empty())
                    .cloned()
                    .unwrap_or_default(),
                selected.data.base_url.clone(),
            ),
            None if config.no_auth || config.default_api_key.is_some() => {
                (String::new(), String::new())
            }
            None => return None,
        };
        let api_key = if api_key.is_empty() {
            config.default_api_key.unwrap_or("").to_owned()
        } else {
            api_key
        };
        let url = systemone_target_url(
            config.systemone_url,
            config.systemone_path,
            config.base_url.unwrap_or(""),
            &conn_base,
        );
        let payload = serde_json::json!({
            "model": target.model,
            "state": state,
            "questions": {"route": {
                "type": "choice",
                "instructions": "Which of these configured models is the most appropriate for this request?",
                "criteria": criteria,
            }},
        });
        let (route, allow_private) = match &selected {
            Some(selected) => {
                let egress = crate::service::resolve_connection_egress(
                    self,
                    &selected.conn,
                    &target.provider,
                    None,
                    &busbar_db::repo::RequestMemo::new(),
                )
                .ok()?;
                (egress.route, selected.data.allow_private_networking)
            }
            None => (crate::egress::Route::Direct, false),
        };
        let client = self.egress_client(&route, &url, allow_private).await.ok()?;
        let mut request = client
            .post(url)
            .timeout(SMART_ROUTER_TIMEOUT)
            .json(&payload);
        if let Some(header) = config.auth_header
            && !api_key.is_empty()
        {
            let value = match config.auth_scheme {
                Some(busbar_providers::registry::AuthScheme::Raw) => api_key,
                _ => format!("Bearer {api_key}"),
            };
            request = request.header(header, value);
        }
        for (name, value) in config.static_headers {
            request = request.header(*name, *value);
        }
        let response = request.send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let raw = response.bytes().await.ok()?;
        parse_smart_route_answer(&raw)
    }
}
