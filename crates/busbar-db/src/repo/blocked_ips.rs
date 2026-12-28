use super::Repo;
use crate::Result;
use crate::settings;
use serde::{Deserialize, Serialize};
use std::net::IpAddr;

pub const SCOPE_BLOCKED_IPS: &str = "blocked_ips";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockedIpEntry {
    pub ip: String,
    pub country: String,
    pub blocked_at: String,
    pub reason: String,
    pub blocked_by: String,
}

fn normalize_ip(raw: &str) -> Result<IpAddr> {
    raw.trim()
        .parse::<IpAddr>()
        .map(|ip| match ip {
            IpAddr::V6(ip) => ip
                .to_ipv4_mapped()
                .map(IpAddr::V4)
                .unwrap_or(IpAddr::V6(ip)),
            ip => ip,
        })
        .map_err(|error| crate::Error::BadRequest(format!("invalid ip {raw:?}: {error}")))
}

impl Repo {
    pub fn list_blocked_ips(&self) -> Result<Vec<BlockedIpEntry>> {
        let mut out = settings::list_kv(self.db(), SCOPE_BLOCKED_IPS)?
            .into_values()
            .filter_map(|value| serde_json::from_str::<BlockedIpEntry>(&value).ok())
            .collect::<Vec<_>>();
        out.sort_by(|left, right| left.ip.cmp(&right.ip));
        Ok(out)
    }

    pub fn block_ip(
        &self,
        ip: &str,
        country: &str,
        reason: &str,
        by: &str,
    ) -> Result<BlockedIpEntry> {
        let addr = normalize_ip(ip)?;
        if addr.is_loopback() || addr.is_unspecified() {
            return Err(crate::Error::BadRequest(format!(
                "cannot block loopback or unspecified ip {addr}"
            )));
        }
        let entry = BlockedIpEntry {
            ip: addr.to_string(),
            country: country.into(),
            blocked_at: now_iso(),
            reason: reason.into(),
            blocked_by: by.into(),
        };
        settings::set_kv(
            self.db(),
            SCOPE_BLOCKED_IPS,
            &entry.ip,
            &serde_json::to_string(&entry)?,
        )?;
        Ok(entry)
    }

    pub fn unblock_ip(&self, ip: &str) -> Result<()> {
        settings::delete_kv(self.db(), SCOPE_BLOCKED_IPS, &normalize_ip(ip)?.to_string())
    }

    pub fn is_ip_blocked(&self, ip: &str) -> Result<bool> {
        Ok(
            !settings::get_kv(self.db(), SCOPE_BLOCKED_IPS, &normalize_ip(ip)?.to_string())?
                .is_empty(),
        )
    }
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use crate::repo::fixtures;

    #[test]
    fn blocked_ips_validate_normalize_sort_and_remove() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        assert!(!repo.is_ip_blocked("203.0.113.7").expect("initial lookup"));
        assert!(
            repo.block_ip(" ::ffff:203.0.113.7 ", "US", "abuse", "admin")
                .is_ok()
        );
        assert!(
            repo.is_ip_blocked("203.0.113.7")
                .expect("normalized lookup")
        );
        assert_eq!(repo.list_blocked_ips().expect("list")[0].ip, "203.0.113.7");
        assert!(repo.block_ip("127.0.0.1", "XX", "bad", "admin").is_err());
        assert!(repo.block_ip("0.0.0.0", "XX", "bad", "admin").is_err());
        repo.unblock_ip("203.0.113.7").expect("unblock");
        assert!(!repo.is_ip_blocked("203.0.113.7").expect("final lookup"));
    }
}
