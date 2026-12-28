use serde::Deserialize;

pub const COMPRESSION_EXTRAS: &[&str] = &["code", "ml"];
pub const EXTRA_MARKERS: &[(&str, &[&str])] = &[
    ("code", &["tree-sitter", "tree-sitter-language-pack"]),
    ("ml", &["torch", "huggingface-hub"]),
];
pub const DEFAULT_URL: &str = "http://localhost:8787";
pub const DEFAULT_PORT: u16 = 8787;
const LOOPBACK: &[&str] = &["localhost", "127.0.0.1", "0.0.0.0", "::1"];

pub fn is_loopback_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed
            .split_once(']')
            .map(|(host, _)| host)
            .unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    LOOPBACK.contains(&host.to_ascii_lowercase().as_str())
}

pub fn parse_pip_list(body: &[u8]) -> InstallStatus {
    let Ok(packages) = serde_json::from_slice::<Vec<Package>>(body) else {
        return InstallStatus::default();
    };
    let mut status = InstallStatus::default();
    for package in packages {
        let name = package.name.to_ascii_lowercase();
        if name == "headroom-ai" {
            status.installed = true;
            status.version = package.version;
        }
        for (extra, markers) in EXTRA_MARKERS {
            if markers.iter().any(|marker| *marker == name) {
                if *extra == "code" {
                    status.code = true;
                }
                if *extra == "ml" {
                    status.ml = true;
                }
            }
        }
    }
    status
}

pub fn normalize_since(value: &str) -> Result<String, String> {
    use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
    if let Ok(datetime) = DateTime::parse_from_rfc3339(value) {
        return Ok(datetime
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::AutoSi, true));
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        let datetime = date
            .and_hms_opt(0, 0, 0)
            .expect("midnight is valid")
            .and_utc();
        return Ok(datetime.to_rfc3339_opts(SecondsFormat::AutoSi, true));
    }
    Err(format!("not an ISO-8601 date or datetime: {value:?}"))
}

pub fn rewrite_dashboard_html(html: &str) -> String {
    let mut result = html.to_owned();
    for path in [
        "stats",
        "health",
        "stats-history/recent",
        "transformations/feed",
    ] {
        let from = format!("fetch('/{path}");
        let to = format!("fetch('/api/headroom/proxy/{path}");
        result = result.replace(&from, &to);
    }
    result
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstallStatus {
    pub installed: bool,
    pub version: String,
    pub code: bool,
    pub ml: bool,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    #[serde(default)]
    version: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_loopback_and_remote_urls() {
        for url in [
            "http://localhost:8787",
            "http://127.0.0.1:8787",
            "http://0.0.0.0:8787",
            "http://[::1]:8787",
            "http://LOCALHOST:8787",
        ] {
            assert!(is_loopback_url(url), "{url}");
        }
        for url in [
            "http://example.com:8787",
            "http://192.168.1.10:8787",
            "not a url",
            "localhost:8787",
            "",
        ] {
            assert!(!is_loopback_url(url), "{url}");
        }
    }

    #[test]
    fn parses_installed_packages_and_rewrites_only_local_single_quoted_fetches() {
        let status = parse_pip_list(br#"[{"name":"headroom-ai","version":"0.5.0"},{"name":"tree-sitter"},{"name":"torch"}]"#);
        assert_eq!(
            status,
            InstallStatus {
                installed: true,
                version: "0.5.0".into(),
                code: true,
                ml: true
            }
        );
        assert!(!parse_pip_list(b"invalid").installed);
        assert_eq!(
            normalize_since("2026-11-29T17:00:00+07:00").unwrap(),
            "2026-11-29T10:00:00Z"
        );
        assert_eq!(
            normalize_since("2026-11-29").unwrap(),
            "2026-11-29T00:00:00Z"
        );
        assert!(normalize_since("not a date").is_err());
        assert_eq!(
            rewrite_dashboard_html(
                "fetch('/stats'); fetch('/health'); fetch('/other'); fetch('https://x.example/stats')"
            ),
            "fetch('/api/headroom/proxy/stats'); fetch('/api/headroom/proxy/health'); fetch('/other'); fetch('https://x.example/stats')"
        );
    }
}
