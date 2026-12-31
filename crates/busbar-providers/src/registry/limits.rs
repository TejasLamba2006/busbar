//! What a free or promo provider allows, from `free_limits.json`. Edit that file by hand; every
//! stated limit needs the page it was read from.

use std::{collections::BTreeMap, sync::LazyLock};

use serde::{Deserialize, Serialize};

/// An empty `limits` with a `source` means the provider publishes none.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FreeLimits {
    pub limits: Vec<FreeLimit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// `YYYY-MM-DD`, the day the source was read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checked: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FreeLimit {
    pub label: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applies: Option<String>,
}

static FREE_LIMITS: LazyLock<BTreeMap<String, FreeLimits>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("free_limits.json")).expect("free_limits.json must parse")
});

/// The limits of a provider id; `None` when nobody has checked.
pub fn free_limits(id: &str) -> Option<&'static FreeLimits> {
    FREE_LIMITS.get(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::get_metadata;

    #[test]
    fn every_listed_limit_names_a_provider_its_source_and_a_readable_date() {
        for (id, entry) in FREE_LIMITS.iter() {
            assert!(get_metadata(id).is_some_and(|meta| meta.id == id), "unknown provider {id}");
            assert!(
                entry.limits.is_empty() || entry.source.as_deref().is_some_and(|url| !url.is_empty()),
                "no source for {id}"
            );
            if let Some(day) = &entry.checked {
                assert!(day.parse::<chrono::NaiveDate>().is_ok(), "bad date for {id}");
            }
        }
    }

    /// Two providers with the same numbers from different pages means one was copied.
    #[test]
    fn providers_share_limits_only_when_they_share_the_source() {
        let mut seen = BTreeMap::new();
        for (id, entry) in FREE_LIMITS.iter().filter(|(_, entry)| !entry.limits.is_empty()) {
            let limits = serde_json::to_string(&entry.limits).unwrap();
            if let Some((other, source)) = seen.insert(limits, (id, &entry.source)) {
                assert_eq!(source, &entry.source, "{other} and {id} state the same limits");
            }
        }
    }

    #[test]
    fn wellflow_limits_include_plan_requirements_and_published_bounds() {
        let wellflow = free_limits("wellflow").unwrap();
        assert_eq!(
            wellflow.source.as_deref(),
            Some("https://wellflow.dev/docs/rate-limits/")
        );
        assert!(wellflow
            .limits
            .iter()
            .any(|limit| limit.value == "10M requests per day"));
        assert!(wellflow
            .limits
            .iter()
            .any(|limit| limit.value == "10 requests per minute"));
        assert!(wellflow
            .limits
            .iter()
            .any(|limit| limit.label == "Concurrency" && limit.value == "1"));
        assert!(wellflow
            .limits
            .iter()
            .any(|limit| limit.value == "Maximum 32 MB"));
        assert!(wellflow
            .limits
            .iter()
            .any(|limit| limit.value == "Maximum 50 per account"));
        assert!(wellflow
            .limits
            .iter()
            .any(|limit| limit.value == "Discord and Telegram must be verified"));
        assert!(wellflow
            .limits
            .iter()
            .any(|limit| limit.value.contains("wellflow.dev/dashboard/profile/#plan")));
    }
}
