use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{Endpoints, Error, get_bounded, parse_reset_time};

/// The account's plan tier and when it lapses. `expires_at` is `None` when the
/// endpoint returned no parseable expiry (team/enterprise seats have none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub plan: String,
    pub expires_at: Option<DateTime<Utc>>,
}

impl Subscription {
    pub fn has_expiry(&self) -> bool {
        self.expires_at.is_some()
    }
}

struct Candidate {
    id: String,
    account_plan: String,
    entitlement_plan: String,
    expires: String,
    is_default: bool,
}

fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn first_non_empty<'a>(values: &[&'a str]) -> &'a str {
    values
        .iter()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .unwrap_or_default()
}

fn expiry_of(candidate: &Candidate) -> Option<DateTime<Utc>> {
    parse_reset_time(&Value::String(candidate.expires.clone()))
}

fn is_free(plan: &str) -> bool {
    plan.trim().eq_ignore_ascii_case("free")
}

/// An expired entitlement on a free account means the paid seat is over:
/// `subscription_plan` is the stale value. Elsewhere the entitlement wins.
fn plan_of(candidate: &Candidate, now: DateTime<Utc>) -> String {
    let entitled = first_non_empty(&[&candidate.entitlement_plan, &candidate.account_plan]);
    if is_free(&candidate.account_plan)
        && expiry_of(candidate).is_some_and(|expires| expires <= now)
    {
        return "free".into();
    }
    entitled.to_owned()
}

/// An expired free seat's date must not be drawn.
fn ended(candidate: &Candidate, now: DateTime<Utc>) -> bool {
    is_free(&candidate.account_plan) && expiry_of(candidate).is_some_and(|expires| expires <= now)
}

/// Picks the record for the signed-in workspace: exact account-id match, then
/// `is_default`, then the first paid tier, then the first record.
pub fn parse_subscription(
    body: &[u8],
    account_id: &str,
    now: DateTime<Utc>,
) -> Result<Subscription, Error> {
    let wire: Value =
        serde_json::from_slice(body).map_err(|error| Error::Decode(error.to_string()))?;
    let accounts = wire
        .get("accounts")
        .and_then(Value::as_object)
        .filter(|accounts| !accounts.is_empty())
        .ok_or_else(|| Error::Decode("no accounts in response".into()))?;
    let mut candidates = Vec::new();
    for (key, record) in accounts {
        let account = record.get("account").filter(|value| !value.is_null());
        let entitlement = record.get("entitlement").filter(|value| !value.is_null());
        if account.is_none() && entitlement.is_none() {
            continue;
        }
        let mut candidate = Candidate {
            id: key.clone(),
            account_plan: String::new(),
            entitlement_plan: String::new(),
            expires: String::new(),
            is_default: false,
        };
        if let Some(account) = account {
            candidate.account_plan =
                first_non_empty(&[str_of(account, "plan_type"), str_of(account, "planType")])
                    .to_owned();
            candidate.is_default = account
                .get("is_default")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if candidate.id.is_empty() {
                candidate.id = str_of(account, "account_id").to_owned();
            }
        }
        if let Some(entitlement) = entitlement {
            candidate.expires = first_non_empty(&[
                str_of(entitlement, "expires_at"),
                str_of(entitlement, "expiresAt"),
            ])
            .to_owned();
            candidate.entitlement_plan = str_of(entitlement, "subscription_plan").trim().to_owned();
        }
        candidates.push(candidate);
    }
    if candidates.is_empty() {
        return Err(Error::Decode("no usable account record".into()));
    }
    let matches_account = |candidate: &Candidate| {
        !account_id.is_empty() && candidate.id.eq_ignore_ascii_case(account_id)
    };
    let mut pick = candidates
        .iter()
        .find(|candidate| matches_account(candidate))
        .unwrap_or(&candidates[0]);
    let matched = matches_account(pick);
    if !matched && let Some(default) = candidates.iter().find(|candidate| candidate.is_default) {
        pick = default;
    }
    let plan = plan_of(pick, now);
    // Only when the caller's own record was not matched: a resolved-but-free
    // seat is the answer, not a reason to report someone else's plan.
    if (plan.trim().is_empty() || is_free(&plan))
        && !matched
        && let Some(paid) = candidates.iter().find(|candidate| {
            let plan = plan_of(candidate, now);
            !plan.is_empty() && !is_free(&plan)
        })
    {
        pick = paid;
    }
    Ok(Subscription {
        plan: normalize_plan(&plan_of(pick, now)),
        expires_at: if ended(pick, now) {
            None
        } else {
            expiry_of(pick)
        },
    })
}

/// Folds compact ids ("chatgptplusplan") into the dashboard's tier names.
pub fn normalize_plan(plan: &str) -> String {
    let lowered = plan.trim().to_lowercase();
    let compact: String = lowered
        .chars()
        .filter(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        .collect();
    for name in ["free", "plus", "pro", "team", "business", "enterprise"] {
        let alias = compact == name
            || compact == format!("{name}plan")
            || compact == format!("chatgpt{name}")
            || compact == format!("chatgpt{name}plan")
            || (name == "free" && matches!(compact.as_str(), "freetier" | "chatgptfreetier"));
        if alias {
            return name.into();
        }
    }
    lowered
}

/// Reads the plan and expiry for a Codex access token. The account id picks the
/// record after decoding, since the response is a multi-workspace map.
pub async fn fetch_subscription(
    client: &reqwest::Client,
    endpoints: &Endpoints,
    access_token: &str,
    account_id: &str,
) -> Result<Subscription, Error> {
    if access_token.trim().is_empty() {
        return Err(Error::MissingToken("FetchSubscription"));
    }
    let body = get_bounded(client, &endpoints.subscription, access_token).await?;
    parse_subscription(&body, account_id, Utc::now())
}
