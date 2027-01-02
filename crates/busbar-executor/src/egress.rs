use url::Url;

/// Whether reqwest's configured proxy client supports this proxy URL scheme.
pub fn proxy_url_dialable(raw: &str) -> bool {
    let Ok(proxy) = Url::parse(raw.trim()) else {
        return false;
    };
    // The url crate skips extra slashes (`http:///x` -> host `x`); Go leaves the host empty.
    let empty_authority = raw
        .trim()
        .split_once("://")
        .is_some_and(|(_, rest)| rest.starts_with(['/', '?', '#']) || rest.is_empty());
    matches!(proxy.scheme(), "http" | "https" | "socks5" | "socks5h")
        && !empty_authority
        && proxy.host_str().is_some()
}

/// Host that never resolves (RFC 6761): where a request goes when the outbound proxy setting is
/// unusable and the client has no other way to fail it, so it errors instead of dialing direct.
const UNUSABLE_PROXY: &str = "http://outbound-proxy-unusable.invalid:1";

/// Puts a long-lived client behind Busbar's global outbound proxy setting. The setting is read
/// per request, so a switch needs no new client, at the price of one connection per request.
/// A connection's own proxy must be added to the builder first, so it wins.
pub fn with_outbound_proxy(builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    // The connection pool is keyed by the target alone, so an idle connection opened before the
    // setting changed would carry the next request by the old route (direct, or the old proxy).
    builder.pool_max_idle_per_host(0).proxy(reqwest::Proxy::custom(|target| {
        match crate::pool::global_proxy(target.as_str(), &crate::pool::process_env) {
            Ok(Some(url)) => Some(url),
            Ok(None) => crate::pool::system_proxy(target.as_str(), &crate::pool::process_env),
            Err(_) => Some(UNUSABLE_PROXY.to_owned()),
        }
    }))
}

/// Whether the outbound proxy setting routes `target_url` (or refuses it): no direct replay may
/// follow a failure there.
pub fn outbound_proxy_claims(target_url: &str) -> bool {
    !matches!(
        crate::pool::global_proxy(target_url, &crate::pool::process_env),
        Ok(None)
    )
}

/// A default client that honours the outbound proxy setting. It gives up on a server that goes
/// silent, so a sign-in or a model list cannot wait forever.
pub fn client() -> reqwest::Client {
    let builder = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(30))
        .read_timeout(std::time::Duration::from_secs(120));
    with_outbound_proxy(builder)
        .build()
        .unwrap_or_default()
}

/// On a system with no CA certificates (a slim container image) no HTTPS client can be built, and
/// `reqwest::Client::new()` panics. Writes the bundled Mozilla roots into the data directory and
/// points `SSL_CERT_FILE` at them, which every client in this process and its children reads.
///
/// # Safety
/// Calls `std::env::set_var`: call once from `main`, before any other thread starts.
pub unsafe fn ensure_ca_roots() -> Result<(), String> {
    // Windows and macOS ask the system to verify; only the other systems load files that may be missing.
    if cfg!(any(windows, target_os = "macos")) || reqwest::Client::builder().build().is_ok() {
        return Ok(());
    }
    if let Some(named) = std::env::var_os("SSL_CERT_FILE") {
        return Err(format!("no usable CA certificates in SSL_CERT_FILE={}", named.to_string_lossy()));
    }
    let path = busbar_core::config::resolve_data_dir().join("ca-certificates.pem");
    busbar_core::atomicfile::write_file(&path, bundled_roots_pem().as_bytes(), 0o600)
        .map_err(|error| {
            format!("no CA certificates on this system, install them (package ca-certificates): {error}")
        })?;
    // SAFETY: the caller guarantees the process is still single-threaded.
    unsafe { std::env::set_var("SSL_CERT_FILE", &path) };
    eprintln!(
        "warning: no CA certificates on this system, using the bundled ones ({}); install the package ca-certificates",
        path.display()
    );
    Ok(())
}

fn bundled_roots_pem() -> String {
    use base64::Engine as _;
    let mut pem = String::new();
    for cert in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
        let body = base64::engine::general_purpose::STANDARD.encode(cert.as_ref());
        pem.push_str("-----BEGIN CERTIFICATE-----\n");
        for line in body.as_bytes().chunks(64) {
            pem.extend(line.iter().map(|byte| char::from(*byte)));
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
    }
    pem
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_roots_are_a_certificate_file_a_client_accepts() {
        let roots = reqwest::Certificate::from_pem_bundle(bundled_roots_pem().as_bytes()).expect("PEM");
        assert_eq!(roots.len(), webpki_root_certs::TLS_SERVER_ROOT_CERTS.len());
        reqwest::Client::builder().tls_certs_only(roots).build().expect("client");
    }

    /// A client with the setting's proxy rule reads no environment by itself, so the rule must.
    #[test]
    fn the_environments_proxy_still_applies_when_the_setting_is_off() {
        let proxy = |variables: Vec<(&'static str, &'static str)>, target: &str| {
            crate::pool::system_proxy(target, &move |name: &str| {
                variables
                    .iter()
                    .find(|(known, _)| *known == name)
                    .map(|(_, value)| (*value).to_owned())
            })
        };
        let target = "https://api.example.com/v1";
        assert_eq!(proxy(vec![], target), None);
        for name in ["HTTPS_PROXY", "ALL_PROXY", "all_proxy"] {
            let found = proxy(vec![(name, "http://proxy.test:1")], target);
            assert_eq!(found.as_deref(), Some("http://proxy.test:1"), "{name}");
        }
        assert_eq!(
            proxy(vec![("ALL_PROXY", "http://proxy.test:1"), ("NO_PROXY", "localhost")], "https://localhost/"),
            None
        );
    }

    #[test]
    fn supports_http_https_and_socks_proxy_schemes() {
        for url in [
            "http://proxy.example:8080",
            "https://proxy.example",
            "socks5://proxy.example:1080",
            "socks5h://proxy.example:1080",
        ] {
            assert!(proxy_url_dialable(url), "{url}");
        }
        for url in [
            "ftp://proxy.example",
            "unix:///tmp/proxy",
            "not a URL",
            "http:///missing-host",
        ] {
            assert!(!proxy_url_dialable(url), "{url}");
        }
    }
}
