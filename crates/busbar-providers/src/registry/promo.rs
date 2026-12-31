//! Running promos and the dashboard tier they give. Edit [`PROMOS`] to add or end one.

use chrono::NaiveDate;
use serde::Serialize;

/// One line per promo: provider id, last day it runs (`YYYY-MM-DD`, `None` when unknown), note.
/// An ended promo may stay: it stops counting by date.
pub(super) const PROMOS: &[(&str, Promo)] = &[
    (
        "agentastic",
        Promo {
            ends_at: None,
            note: Some("Unlimited Particle-1; promo duration unpublished"),
        },
    ),
    (
        "free-pi",
        Promo {
            ends_at: None,
            note: Some(
                "Unlimited Particle-1 for signed-in CLI and Desktop users, for a limited time",
            ),
        },
    ),
    (
        "jarvislabs",
        Promo {
            ends_at: None,
            note: Some("Free $25 in Token Factory credits; claim at https://free-tokens.jarvislabs.net/"),
        },
    ),
    (
        "adaptionlabs",
        Promo {
            ends_at: None,
            note: Some("1,000 free credits on sign-up; unused credits stay on the organization balance"),
        },
    ),
    (
        "workbuddy",
        Promo {
            ends_at: None,
            note: None,
        },
    ),
    (
        "wellflow",
        Promo {
            ends_at: None,
            note: Some("Free deepseek-v4.1-flash-1017-free for an unknown period; confirm free usage daily at https://wellflow.dev/dashboard/profile/#plan under \"Free models\""),
        },
    ),
    (
        "bypassed",
        Promo {
            ends_at: None,
            note: Some("Free pass: 20M tokens per day for 7 days on deepseek-v4.1-flash-unlocked-free; two concurrent requests"),
        },
    ),
    // ("provider-id", Promo { ends_at: Some("2027-01-31"), note: Some("Free credits for new accounts") }),
];

/// Providers with a permanent free plan that the dashboard lists under another category.
/// Sources: console.groq.com/docs/rate-limits and kilo.ai.
pub(super) const FREE_TIER: &[&str] = &["groq", "kilocode"];

/// A time-limited offer on a provider that is otherwise paid.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Promo {
    pub ends_at: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
}

impl Promo {
    /// The last day of the promo; `None` when unknown or unreadable.
    pub fn last_day(&self) -> Option<NaiveDate> {
        self.ends_at.and_then(|day| day.parse().ok())
    }

    /// Runs through its last day. An unreadable date has ended, so a typo never grants a promo.
    pub fn running(&self, today: NaiveDate) -> bool {
        self.ends_at.is_none() || self.last_day().is_some_and(|last| today <= last)
    }
}

/// What the provider costs on a given day.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Free,
    Promo,
    Standard,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{Category, ProviderMeta, get_metadata};

    #[test]
    fn a_promo_runs_through_its_last_day() {
        let today: NaiveDate = "2027-01-31".parse().unwrap();
        let paid = |ends_at| ProviderMeta {
            promo: Some(Promo { ends_at, note: None }),
            ..ProviderMeta::EMPTY
        };
        assert_eq!(paid(Some("2027-02-01")).tier(today), Tier::Promo);
        assert_eq!(paid(Some("2027-01-31")).tier(today), Tier::Promo);
        assert_eq!(paid(Some("2027-01-30")).tier(today), Tier::Standard);
        assert_eq!(paid(None).tier(today), Tier::Promo);
        assert_eq!(paid(Some("31/01/2027")).tier(today), Tier::Standard);
        assert_eq!(ProviderMeta::EMPTY.tier(today), Tier::Standard);
        assert_eq!(get_metadata("groq").unwrap().tier(today), Tier::Free);
        for category in [Category::Free, Category::FreeTier] {
            let free = ProviderMeta { category, ..paid(Some("2027-01-30")) };
            assert_eq!(free.tier(today), Tier::Free);
        }
    }

    #[test]
    fn every_listed_promo_names_a_provider_and_a_readable_date() {
        for (id, promo) in PROMOS {
            assert!(get_metadata(id).is_some_and(|meta| meta.id == *id), "unknown provider {id}");
            assert!(promo.ends_at.is_none() || promo.last_day().is_some(), "bad date for {id}");
        }
    }

    #[test]
    fn provider_promos_keep_unpublished_end_dates_and_freepi_daily_allowances_distinct() {
        let today: NaiveDate = "2026-12-30".parse().unwrap();
        let agentastic = get_metadata("agentastic").unwrap();
        let free_pi = get_metadata("free-pi").unwrap();
        assert_eq!(agentastic.tier(today), Tier::Promo);
        assert!(agentastic.promo.unwrap().ends_at.is_none());
        assert_eq!(free_pi.tier(today), Tier::Promo);
        assert!(free_pi
            .notice
            .unwrap()
            .text
            .unwrap()
            .contains("server-set daily allowance, not unlimited"));
    }
}
