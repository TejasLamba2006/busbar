//! Dashboard notifications about new providers and promos, computed when read.
//!
//! State lives in kv scope `notifications`, which Node ignores. The master-only gate is the
//! dashboard route group's, as for the other admin routes.

use std::{collections::BTreeSet, sync::Mutex};

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::NaiveDate;
use busbar_providers::registry::Promo;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ApiState;

const SCOPE: &str = "notifications";
const KEY: &str = "state";
const KEPT: usize = 200;
const ENDING_DAYS: i64 = 7;
/// Every change is a read-modify-write of one row.
static LOCK: Mutex<()> = Mutex::new(());

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/api/notifications", get(list))
        .route("/api/notifications/read", post(mark_read))
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    /// `None` until the first run has recorded the providers silently.
    seen: Option<BTreeSet<String>>,
    /// Every `kind:provider` ever raised, so none repeats after it is trimmed from `items`.
    emitted: BTreeSet<String>,
    /// Oldest first.
    items: Vec<Item>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    kind: String,
    provider: String,
    provider_name: String,
    title: String,
    body: String,
    ends_at: Option<String>,
    created_at: String,
    read: bool,
}

/// One provider as it is today.
struct Offer<'a> {
    id: &'a str,
    name: &'a str,
    promo: Option<Promo>,
}

fn offers() -> impl Iterator<Item = Offer<'static>> {
    busbar_providers::registry::metadata()
        .filter(|meta| !meta.hidden)
        .map(|meta| Offer { id: meta.id, name: meta.name, promo: meta.promo })
}

fn load(state: &ApiState) -> Result<Stored, busbar_db::Error> {
    let raw = state.repo.get_kv(SCOPE, KEY)?;
    if raw.is_empty() {
        return Ok(Stored::default());
    }
    Ok(serde_json::from_str(&raw)?)
}

fn save(state: &ApiState, stored: &Stored) -> Result<(), busbar_db::Error> {
    state.repo.set_kv(SCOPE, KEY, &serde_json::to_string(stored)?)
}

fn raise(stored: &mut Stored, kind: &str, offer: &Offer<'_>, title: String, body: String) {
    let id = format!("{kind}:{}", offer.id);
    if !stored.emitted.insert(id.clone()) {
        return;
    }
    stored.items.push(Item {
        id,
        kind: kind.to_owned(),
        provider: offer.id.to_owned(),
        provider_name: offer.name.to_owned(),
        title,
        body,
        ends_at: offer.promo.and_then(|promo| promo.ends_at).map(str::to_owned),
        created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        read: false,
    });
}

/// Raises what happened since the last look and returns the state, saving it only if it changed.
fn sync<'a>(
    state: &ApiState,
    offers: impl Iterator<Item = Offer<'a>>,
    today: NaiveDate,
) -> Result<Stored, busbar_db::Error> {
    let mut stored = load(state)?;
    let raised = stored.emitted.len();
    let first_run = stored.seen.is_none();
    let mut seen = stored.seen.take().unwrap_or_default();
    let known = seen.len();
    for offer in offers {
        let name = offer.name;
        if seen.insert(offer.id.to_owned()) && !first_run {
            raise(&mut stored, "provider_new", &offer, format!("New provider: {name}"),
                format!("{name} is available in this version."));
        }
        let Some(promo) = offer.promo else { continue };
        if promo.running(today) {
            let ends = promo
                .ends_at
                .map_or_else(|| "End date unknown.".to_owned(), |day| format!("Ends {day}."));
            let note = promo.note.map_or_else(
                || format!("{name} is running a promo."),
                |note| format!("{}.", note.trim_end_matches('.')),
            );
            raise(&mut stored, "promo_new", &offer, format!("Promo: {name}"), format!("{note} {ends}"));
            if let Some(last) = promo.last_day()
                && (last - today).num_days() <= ENDING_DAYS
            {
                raise(&mut stored, "promo_ending", &offer, format!("Promo ending soon: {name}"),
                    format!("The {name} promo ends {last}."));
            }
        } else if stored.emitted.contains(&format!("promo_new:{}", offer.id)) {
            raise(&mut stored, "promo_ended", &offer, format!("Promo ended: {name}"),
                format!("The {name} promo has ended."));
        }
    }
    let changed = first_run || seen.len() != known || stored.emitted.len() != raised;
    stored.seen = Some(seen);
    let excess = stored.items.len().saturating_sub(KEPT);
    stored.items.drain(..excess);
    if changed {
        save(state, &stored)?;
    }
    Ok(stored)
}

fn unread(items: &[Item]) -> usize {
    items.iter().filter(|item| !item.read).count()
}

fn failed(error: busbar_db::Error) -> Response {
    crate::media::error_json::json_error(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
}

async fn list(State(state): State<ApiState>) -> Response {
    // A promo that started or ended also changes the default combos.
    super::default_combos::refresh_best_effort(&state);
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    match sync(&state, offers(), chrono::Utc::now().date_naive()) {
        Ok(mut stored) => {
            stored.items.reverse();
            Json(json!({"notifications": stored.items, "unread": unread(&stored.items)}))
                .into_response()
        }
        Err(error) => failed(error),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ReadRequest {
    ids: Option<Vec<String>>,
    all: bool,
}

async fn mark_read(State(state): State<ApiState>, body: axum::body::Bytes) -> Response {
    let request = serde_json::from_slice::<ReadRequest>(&body).unwrap_or_default();
    if request.ids.is_none() && !request.all {
        return crate::media::error_json::json_error(
            StatusCode::BAD_REQUEST,
            "send ids or all: true",
        );
    }
    let ids = request.ids.unwrap_or_default();
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let written = load(&state).and_then(|mut stored| {
        for item in &mut stored.items {
            item.read |= request.all || ids.contains(&item.id);
        }
        save(&state, &stored)?;
        Ok(unread(&stored.items))
    });
    match written {
        Ok(unread) => Json(json!({"unread": unread})).into_response(),
        Err(error) => failed(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::test_support::{call, test_state};
    use serde_json::Value;

    async fn read_list(state: &ApiState) -> Value {
        let (status, body) = call(state, "GET", "/api/notifications", None).await;
        assert_eq!(status, 200);
        body
    }

    fn promo_offer(ends_at: Option<&'static str>) -> std::iter::Once<Offer<'static>> {
        std::iter::once(Offer { id: "openai", name: "OpenAI", promo: Some(Promo { ends_at, note: None }) })
    }

    fn kinds(body: &Value) -> Vec<&str> {
        body["notifications"].as_array().unwrap().iter().map(|n| n["kind"].as_str().unwrap()).collect()
    }

    fn provider_kinds<'a>(body: &'a Value, provider: &str) -> Vec<&'a str> {
        body["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["provider"] == provider)
            .map(|item| item["kind"].as_str().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn a_first_run_is_silent_and_a_later_provider_is_reported_once() {
        let (_file, state) = test_state();
        let initial = read_list(&state).await;
        assert!(!kinds(&initial).contains(&"provider_new"));

        // Forget one provider, as if the previous version did not have it.
        let mut stored = load(&state).unwrap();
        assert!(stored.seen.as_mut().unwrap().remove("groq"));
        save(&state, &stored).unwrap();
        let body = read_list(&state).await;
        assert_eq!(provider_kinds(&body, "groq"), ["provider_new"]);
        assert_eq!(body["unread"], initial["unread"].as_u64().unwrap() + 1);
        let item = body["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["provider"] == "groq")
            .unwrap();
        assert_eq!(item["provider"], "groq");
        assert_eq!(item["endsAt"], Value::Null);
        assert_eq!(read_list(&state).await, body);

        let (status, out) = call(&state, "POST", "/api/notifications/read", Some("{}")).await;
        assert_eq!(status, 400, "{out}");
        let ids = json!({"ids":[item["id"]]}).to_string();
        let (_, out) = call(&state, "POST", "/api/notifications/read", Some(&ids)).await;
        let expected_unread = initial["unread"].as_u64().unwrap();
        assert_eq!(out["unread"], expected_unread);
        let updated = read_list(&state).await;
        let groq = updated["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["provider"] == "groq")
            .unwrap();
        assert_eq!(groq["read"], true);
    }

    #[tokio::test]
    async fn a_promo_is_new_then_ending_then_ended() {
        let (_file, state) = test_state();
        read_list(&state).await;
        let day = |text: &str| text.parse::<NaiveDate>().unwrap();
        let end = Some("2027-01-31");
        sync(&state, promo_offer(end), day("2027-01-01")).unwrap();
        assert_eq!(provider_kinds(&read_list(&state).await, "openai"), ["promo_new"]);
        for today in ["2027-01-24", "2027-01-31"] {
            sync(&state, promo_offer(end), day(today)).unwrap();
        }
        assert_eq!(provider_kinds(&read_list(&state).await, "openai"), ["promo_ending", "promo_new"]);
        for today in ["2027-02-01", "2027-02-02"] {
            sync(&state, promo_offer(end), day(today)).unwrap();
        }
        let body = read_list(&state).await;
        assert_eq!(provider_kinds(&body, "openai"), ["promo_ended", "promo_ending", "promo_new"]);
        let openai_promo = body["notifications"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["provider"] == "openai")
            .unwrap();
        assert_eq!(openai_promo["endsAt"], "2027-01-31");
        let (_, out) = call(&state, "POST", "/api/notifications/read", Some(r#"{"all":true}"#)).await;
        assert_eq!(out, json!({"unread": 0}));
    }

    #[test]
    fn only_the_newest_200_are_kept_and_a_promo_already_over_is_silent() {
        let (_file, state) = test_state();
        let today = "2027-01-01".parse().unwrap();
        sync(&state, promo_offer(Some("2026-01-01")), today).unwrap();
        assert!(load(&state).unwrap().items.is_empty());
        let ids: Vec<String> = (0..250).map(|i| format!("p{i}")).collect();
        // The first run is silent, so seed it before the providers appear.
        sync(&state, std::iter::empty(), today).unwrap();
        let many = ids.iter().map(|id| Offer { id, name: id, promo: None });
        let stored = sync(&state, many, today).unwrap();
        assert_eq!(stored.items.len(), KEPT);
        assert_eq!(stored.items.last().unwrap().provider, "p249");
    }
}
