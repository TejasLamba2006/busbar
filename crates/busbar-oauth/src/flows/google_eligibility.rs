//! What Google says about an Antigravity account before its sign-in is stored: who it is, whether
//! its plan and region may use Antigravity, and which Cloud project it works in.

use super::{google::GoogleEndpoints, pkce_core::sha256_hex};
use busbar_providers::antigravity_profile::{AntigravityClientProfile, antigravity_user_agent_for};
use serde_json::{Value, json};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);
const SETUP_POLLS: usize = 5;
/// Accounts only the CLI knows; the API does not accept them as projects.
const LOCAL_PROJECTS: [&str; 3] = ["default-cli-project", "outside-of-project", "agy-sobi-project"];
/// Refusals of one tier that say nothing about the others.
const TIER_DENIALS: [&str; 9] = [
    "DASHER_USER",
    "INELIGIBLE_ACCOUNT",
    "NON_USER_ACCOUNT",
    "RESTRICTED_AGE",
    "RESTRICTED_NETWORK",
    "UNKNOWN_LOCATION",
    "UNSUPPORTED_CLIENT",
    "UNSUPPORTED_LOCATION",
    "VALIDATION_REQUIRED",
];
const PROJECT_ERROR: &str = "Antigravity did not confirm a valid Google Cloud project. Check your account in Antigravity and sign in again.";
const ELIGIBILITY_ERROR: &str = "Google did not confirm Antigravity access for this account, plan or region.";

pub(super) struct Account {
    pub email: String,
    /// Hash of the Google account id: an email address can move to another account.
    pub binding: String,
    pub project_id: String,
}

/// The message goes to the dashboard, so it never holds Google's response body.
type Checked<T> = Result<T, String>;

pub(super) async fn verify(
    http: &reqwest::Client,
    endpoints: &GoogleEndpoints,
    access_token: &str,
) -> Checked<Account> {
    let google = Google { http, endpoints, access_token };
    let user = google
        .send(google.http.get(format!("{}?alt=json", endpoints.user_info_url)), "identity check")
        .await?;
    let text = |key: &str| user.get(key).and_then(Value::as_str).unwrap_or_default().trim();
    let (id, email) = (text("id"), text("email"));
    let looks_like_email = email.split_once('@').is_some_and(|(name, domain)| {
        !name.is_empty() && domain.contains('.') && !email.contains(char::is_whitespace)
    });
    if user.get("verified_email") != Some(&json!(true))
        || !looks_like_email
        || id.is_empty()
        || !id.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err("Antigravity requires a verified Google account and email address.".into());
    }
    Ok(Account {
        email: email.to_owned(),
        binding: sha256_hex(&format!("antigravity-google-subject:{id}")),
        project_id: google.project().await?,
    })
}

struct Google<'a> {
    http: &'a reqwest::Client,
    endpoints: &'a GoogleEndpoints,
    access_token: &'a str,
}

impl Google<'_> {
    async fn send(&self, request: reqwest::RequestBuilder, action: &str) -> Checked<Value> {
        let response = request
            .bearer_auth(self.access_token)
            .header("x-request-source", "local")
            .timeout(TIMEOUT)
            .send()
            .await
            .map_err(|_| format!("Google could not be reached during Antigravity {action}."))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("Antigravity {action} failed (HTTP {}).", status.as_u16()));
        }
        response
            .json::<Value>()
            .await
            .ok()
            .filter(|data| data.is_object() && data.get("error").is_none_or(Value::is_null))
            .ok_or_else(|| format!("Google could not complete Antigravity {action}."))
    }

    /// A call to the Cloud Code API, which knows its client by the user agent.
    async fn code_assist(&self, request: reqwest::RequestBuilder, action: &str) -> Checked<Value> {
        let agent = antigravity_user_agent_for(AntigravityClientProfile::Ide);
        self.send(request.header(reqwest::header::USER_AGENT, agent), action).await
    }

    async fn load(&self, project: Option<&str>) -> Checked<Value> {
        let mut body = json!({"metadata": metadata(), "mode": "FULL_ELIGIBILITY_CHECK"});
        if let Some(project) = project {
            body["cloudaicompanionProject"] = json!(project);
        }
        self.code_assist(self.http.post(&self.endpoints.load_url).json(&body), "account eligibility check")
            .await
    }

    async fn project(&self) -> Checked<String> {
        let first = self.load(None).await?;
        let (paid, selected) = login_tier(&first)?;
        check_eligibility(&first, &selected)?;
        let Some(project) = read_project(&first)? else {
            return self.set_up_project(&selected).await;
        };
        if paid {
            return Ok(project);
        }
        // Some accounts name their plan only when asked about the project. A free plan is fine.
        let confirmed = self.load(Some(&project)).await?;
        let tier = match login_tier(&confirmed)?.1 {
            tier if tier.is_empty() => selected.clone(),
            tier => tier,
        };
        if tier != selected {
            check_eligibility(&first, &tier)?;
        }
        check_eligibility(&confirmed, &tier)?;
        if read_project(&confirmed)?.is_some_and(|other| other != project) {
            return Err(PROJECT_ERROR.into());
        }
        Ok(project)
    }

    /// An account that never opened Antigravity has no project until this operation makes one.
    async fn set_up_project(&self, tier: &str) -> Checked<String> {
        const ACTION: &str = "project setup";
        if tier.is_empty() {
            return Err(ELIGIBILITY_ERROR.into());
        }
        let body = json!({"tierId": tier, "metadata": metadata()});
        let mut operation =
            self.code_assist(self.http.post(&self.endpoints.onboard_url).json(&body), ACTION).await?;
        let done = |operation: &Value| operation.get("done") == Some(&json!(true));
        if !done(&operation) {
            let url = operation_url(&self.endpoints.onboard_url, operation.get("name").and_then(Value::as_str))?;
            for _ in 0..SETUP_POLLS {
                tokio::time::sleep(self.endpoints.poll_every).await;
                operation = self.code_assist(self.http.get(&url), ACTION).await?;
                if done(&operation) {
                    break;
                }
            }
        }
        if !done(&operation) {
            return Err("Antigravity project setup is still in progress. Try again later.".into());
        }
        let response = operation.get("response").unwrap_or(&Value::Null);
        let project = read_project(response)?.ok_or(PROJECT_ERROR)?;
        check_eligibility(response, tier)?;
        Ok(project)
    }
}

fn metadata() -> Value {
    let platform = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => 2,
        ("macos", _) => 1,
        ("linux", "aarch64") => 4,
        ("linux", _) => 3,
        ("windows", _) => 5,
        _ => 0,
    };
    json!({"ideType": 9, "platform": platform, "pluginType": 2})
}

/// Google spells its fields in camelCase or snake_case; a null counts as absent.
fn field<'a>(data: &'a Value, camel: &str, snake: &str) -> Option<&'a Value> {
    [camel, snake].into_iter().find_map(|key| data.get(key).filter(|value| !value.is_null()))
}

fn read_project(data: &Value) -> Checked<Option<String>> {
    let Some(project) = field(data, "cloudaicompanionProject", "cloudaicompanion_project")
        .or_else(|| field(data, "projectId", "project"))
        .filter(|value| value.as_str() != Some(""))
    else {
        return Ok(None);
    };
    let id = project.as_str().or_else(|| project.get("id")?.as_str()).ok_or(PROJECT_ERROR)?.trim();
    let id = id.strip_prefix("projects/").unwrap_or(id);
    let bytes = id.as_bytes();
    let valid = (6..=30).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[bytes.len() - 1] != b'-'
        && bytes.iter().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
        && !LOCAL_PROJECTS.contains(&id);
    if valid { Ok(Some(id.to_owned())) } else { Err(PROJECT_ERROR.into()) }
}

fn valid_tier(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn tier_id(tier: Option<&Value>) -> &str {
    tier.and_then(|tier| tier.get("id")?.as_str()).filter(|id| valid_tier(id)).unwrap_or_default()
}

/// Whether the account pays, and the tier it would use: the paid one, the current one or the default.
fn login_tier(data: &Value) -> Checked<(bool, String)> {
    let paid = tier_id(field(data, "paidTier", "paid_tier"));
    let current = tier_id(field(data, "currentTier", "current_tier"));
    let allowed = match field(data, "allowedTiers", "allowed_tiers") {
        Some(tiers) => tiers.as_array().ok_or(ELIGIBILITY_ERROR)?.as_slice(),
        None => &[],
    };
    let fallback = allowed
        .iter()
        .filter(|tier| field(tier, "isDefault", "is_default") == Some(&json!(true)))
        .map(|tier| tier_id(Some(tier)))
        .find(|id| !id.is_empty())
        .unwrap_or_default();
    let selected = [paid, current, fallback].into_iter().find(|id| !id.is_empty()).unwrap_or_default();
    Ok((!paid.is_empty(), selected.to_owned()))
}

/// Refuses the account unless every refusal Google lists is a known one for another tier.
fn check_eligibility(data: &Value, selected: &str) -> Checked<()> {
    if field(data, "projectValidationError", "project_validation_error").is_some() {
        return Err(PROJECT_ERROR.into());
    }
    for key in ["ineligibleTiers", "ineligible_tiers"] {
        let Some(tiers) = data.get(key) else { continue };
        for tier in tiers.as_array().ok_or(ELIGIBILITY_ERROR)? {
            let id = field(tier, "tierId", "tier_id").and_then(Value::as_str).unwrap_or_default();
            let reason = field(tier, "reasonCode", "reason_code").and_then(Value::as_str).unwrap_or_default();
            if selected.is_empty()
                || !valid_tier(id)
                || id.eq_ignore_ascii_case(selected)
                || !TIER_DENIALS.contains(&reason)
            {
                return Err(ELIGIBILITY_ERROR.into());
            }
        }
    }
    Ok(())
}

/// Address of a running setup. Google names it, so the name may only add plain path segments.
fn operation_url(onboard_url: &str, name: Option<&str>) -> Checked<String> {
    let url = url::Url::parse(onboard_url).map_err(|_| PROJECT_ERROR)?;
    let version = url.path().trim_start_matches('/').split([':', '/']).next().unwrap_or_default();
    let name = name.filter(|name| name.len() <= 512).ok_or(PROJECT_ERROR)?;
    let name = name.trim_start_matches('/');
    let name = name.strip_prefix(&format!("{version}/")).unwrap_or(name);
    let plain = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && part != version
            && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_.:~-".contains(&byte))
    };
    if !name.split('/').all(plain) {
        return Err(PROJECT_ERROR.into());
    }
    Ok(format!("{}/{version}/{name}", url.origin().ascii_serialization()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_counts_unless_it_is_a_known_one_for_another_tier() {
        let denied = |id: &str, reason: &str| json!({"ineligibleTiers": [{"tierId": id, "reasonCode": reason}]});
        assert!(check_eligibility(&json!({}), "free-tier").is_ok());
        assert!(check_eligibility(&denied("standard-tier", "INELIGIBLE_ACCOUNT"), "free-tier").is_ok());
        for (data, selected) in [
            (denied("free-tier", "UNSUPPORTED_LOCATION"), "free-tier"),
            (denied("FREE-TIER", "UNSUPPORTED_LOCATION"), "free-tier"),
            (denied("standard-tier", "SOMETHING_NEW"), "free-tier"),
            (denied("standard-tier", "INELIGIBLE_ACCOUNT"), ""),
            (json!({"ineligible_tiers": "all"}), "free-tier"),
            (json!({"projectValidationError": {"code": 1}}), "free-tier"),
        ] {
            assert!(check_eligibility(&data, selected).is_err(), "{data} {selected}");
        }
    }

    #[test]
    fn projects_and_tiers_are_read_strictly() {
        for (data, want) in [
            (json!({}), Ok(None)),
            (json!({"cloudaicompanionProject": ""}), Ok(None)),
            (json!({"cloudaicompanionProject": "projects/bold-star-12"}), Ok(Some("bold-star-12"))),
            (json!({"cloudaicompanion_project": {"id": "bold-star-12"}}), Ok(Some("bold-star-12"))),
            (json!({"cloudaicompanionProject": "default-cli-project"}), Err(())),
            (json!({"cloudaicompanionProject": "Bad_Project"}), Err(())),
            (json!({"cloudaicompanionProject": {"name": "x"}}), Err(())),
        ] {
            assert_eq!(read_project(&data).map_err(|_| ()), want.map(|id| id.map(str::to_owned)), "{data}");
        }
        let tiers = json!({"allowedTiers": [{"id": "standard-tier"}, {"id": "free-tier", "isDefault": true}]});
        assert_eq!(login_tier(&tiers).unwrap(), (false, "free-tier".into()));
        let paid = json!({"paidTier": {"id": "g1-pro-tier"}, "currentTier": {"id": "free-tier"}});
        assert_eq!(login_tier(&paid).unwrap(), (true, "g1-pro-tier".into()));
    }

    #[test]
    fn a_setup_name_cannot_leave_the_api() {
        let onboard = "https://cloudcode-pa.googleapis.com/v1internal:onboardUser";
        for name in ["operations/abc.1", "/v1internal/operations/abc.1"] {
            assert_eq!(
                operation_url(onboard, Some(name)).unwrap(),
                "https://cloudcode-pa.googleapis.com/v1internal/operations/abc.1"
            );
        }
        for name in [None, Some(""), Some("../x"), Some("operations//x"), Some("a?b=c"), Some("//evil.test/%2e%2e")] {
            assert!(operation_url(onboard, name).is_err(), "{name:?}");
        }
    }
}
