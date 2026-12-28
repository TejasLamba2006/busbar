use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// Process and daemon operations live behind this boundary for host integration.
pub trait HeadroomProcessManager: Send + Sync {
    fn run(
        &self,
        program: &str,
        args: &[String],
        timeout: Duration,
    ) -> Result<ProcessOutput, String>;
    fn start(
        &self,
        data_dir: &str,
        port: u16,
        code_aware: bool,
        kompress: bool,
    ) -> Result<i32, String>;
    fn stop(&self, data_dir: &str) -> Result<(), String>;
    fn managed_pid(&self, data_dir: &str) -> Result<Option<i32>, String>;
}

pub fn parse_port(url: &str) -> Option<u16> {
    let authority = url.split_once("://")?.1.split('/').next()?;
    let (_, port) = authority.rsplit_once(':')?;
    let port = port.parse::<u16>().ok()?;
    (port != 0).then_some(port)
}

pub fn is_loopback_url(url: &str) -> bool {
    let host = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or("")
        .split('/')
        .next()
        .unwrap_or("")
        .rsplit_once(':')
        .map_or_else(
            || {
                url.split_once("://")
                    .map(|(_, host)| host.split('/').next().unwrap_or(""))
                    .unwrap_or("")
            },
            |(host, _)| host,
        );
    matches!(
        host.to_ascii_lowercase().as_str(),
        "localhost" | "127.0.0.1" | "::1" | "[::1]"
    )
}

pub fn normalize_engine(engine: &str) -> &'static str {
    if engine.trim().eq_ignore_ascii_case("external") {
        "external"
    } else {
        "builtin"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_explicit_valid_port() {
        assert_eq!(parse_port("http://localhost:8787/api"), Some(8787));
        assert_eq!(parse_port("https://host:65536/"), None);
        assert_eq!(parse_port("http://localhost/"), None);
    }
}
