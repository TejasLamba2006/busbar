use std::{net::SocketAddr, time::Duration};

use base64::Engine;
use reqwest::{Client, redirect::Policy};

const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

pub(super) async fn download(raw_url: &str) -> Result<Vec<u8>, String> {
    download_capped(raw_url, MAX_IMAGE_BYTES).await
}

/// [`download`] with the caller's byte cap (the uc-web lane reads up to 50 MiB, Go
/// `io.LimitReader(resp.Body, 50<<20)`).
pub(super) async fn download_capped(raw_url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let mut current =
        url::Url::parse(raw_url).map_err(|error| format!("invalid image URL: {error}"))?;
    for redirect in 0..=MAX_REDIRECTS {
        if !matches!(current.scheme(), "http" | "https")
            || current.host_str().is_none()
            || !current.username().is_empty()
            || current.password().is_some()
        {
            return Err("image URL must be an HTTP(S) URL without credentials".into());
        }
        let host = current.host_str().ok_or("image URL host is missing")?;
        let port = current.port_or_known_default().unwrap_or(443);
        let addresses = match busbar_resilience::netguard::parse_ip(host) {
            Some(address) => vec![address],
            None => tokio::net::lookup_host((host, port))
                .await
                .map_err(|error| format!("resolve image host: {error}"))?
                .map(|address| address.ip())
                .collect(),
        };
        if addresses.is_empty()
            || addresses
                .iter()
                .any(|address| busbar_resilience::netguard::is_private_ip(*address))
        {
            // Names the dial guard so callers can tell it from a generic network error.
            return Err(if redirect > 0 {
                format!("redirect refused: {current}: {}", crate::media::guard::SSRF_BLOCKED)
            } else {
                crate::media::guard::SSRF_BLOCKED.to_owned()
            });
        }
        #[cfg(test)]
        if let Some(location) = tests::scripted_redirect() {
            current = current
                .join(&location)
                .map_err(|error| format!("invalid image redirect URL: {error}"))?;
            continue;
        }
        let pinned: Vec<_> = addresses
            .into_iter()
            .map(|address| SocketAddr::new(address, port))
            .collect();
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .redirect(Policy::none())
            .resolve_to_addrs(host, &pinned)
            .build()
            .map_err(|error| format!("build guarded image client: {error}"))?;
        let mut response = client
            .get(current.as_str())
            .send()
            .await
            .map_err(|error| format!("fetch image: {error}"))?;
        if response.status().is_redirection() {
            if redirect == MAX_REDIRECTS {
                return Err("image URL exceeded redirect limit".into());
            }
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .ok_or("image redirect has no destination")?;
            current = current
                .join(location)
                .map_err(|error| format!("invalid image redirect URL: {error}"))?;
            continue;
        }
        if response.status() != reqwest::StatusCode::OK {
            return Err(format!("image fetch returned status {}", response.status()));
        }
        let mut image = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| format!("read image: {error}"))?
        {
            if image.len().saturating_add(chunk.len()) > max_bytes {
                return Err(format!("image exceeds {}MB limit", max_bytes >> 20));
            }
            image.extend_from_slice(&chunk);
        }
        return Ok(image);
    }
    Err("image URL exceeded redirect limit".into())
}

pub(crate) async fn resolve_base64(reference: &str) -> Result<String, String> {
    let reference = reference.trim();
    if reference.starts_with("data:") {
        let (_, encoded) = reference
            .split_once(',')
            .ok_or("malformed image data URI")?;
        return Ok(encoded.to_owned());
    }
    if reference.starts_with("http://") || reference.starts_with("https://") {
        return download(reference)
            .await
            .map(|image| base64::engine::general_purpose::STANDARD.encode(image));
    }
    Ok(reference.to_owned())
}

#[cfg(test)]
mod tests {
    use super::download;
    use axum::{Router, routing::get};
    use std::{
        cell::RefCell,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    thread_local! {
        static REDIRECT: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// The `Location` a stand-in public first hop answers with (Go's fake RoundTripper).
    pub(super) fn scripted_redirect() -> Option<String> {
        REDIRECT.with(|redirect| redirect.borrow_mut().take())
    }

    async fn loopback_image_server(hits: Arc<AtomicUsize>) -> String {
        let app = Router::new().fallback(get(move || {
            let hits = hits.clone();
            async move {
                hits.fetch_add(1, Ordering::SeqCst);
                ([("content-type", "image/png")], b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".as_slice())
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        format!("http://{address}")
    }

    // go: internal/handlers/media/vision_image_download_test.go::TestResolveImageInput_RefusesPrivateAndLoopback
    #[tokio::test]
    async fn resolve_image_input_refuses_private_and_loopback() {
        for url in [
            "http://127.0.0.1/img.png",
            "http://127.0.0.254/img.png",
            "http://10.0.0.1/internal.png",
            "http://192.168.1.1/admin.png",
            "http://172.16.0.5/infra.png",
            "http://169.254.169.254/latest/meta-data/",
            "http://100.64.0.1/metadata.png",
            "http://localhost/private.png",
            "http://[::1]/image.png",
            "http://[fe80::1]/link-local.png",
        ] {
            assert!(super::resolve_base64(url).await.is_err(), "{url} must be refused");
        }
    }

    // go: internal/handlers/media/vision_image_download_test.go::TestResolveImageInput_ReachableLoopbackNotDownloaded
    #[tokio::test]
    async fn resolve_image_input_reachable_loopback_not_downloaded() {
        let hits = Arc::new(AtomicUsize::new(0));
        let base = loopback_image_server(hits.clone()).await;
        assert!(
            super::resolve_base64(&format!("{base}/img.png")).await.is_err(),
            "a loopback image server must be refused"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0, "the connect-time guard was bypassed");
    }

    // go: internal/handlers/media/vision_image_download_test.go::TestResolveImageInput_RedirectToPrivateRefused
    #[tokio::test]
    async fn resolve_image_input_redirect_to_private_refused() {
        let hits = Arc::new(AtomicUsize::new(0));
        let private = loopback_image_server(hits.clone()).await;
        // The first hop is a public address that answers 302 with a Location on loopback, so the
        // per-hop redirect policy is the only thing that can refuse.
        REDIRECT.with(|redirect| *redirect.borrow_mut() = Some(format!("{private}/admin")));
        let error = super::resolve_base64("http://93.184.216.34/image.png")
            .await
            .expect_err("redirect to private address must be refused");
        assert!(error.contains("redirect refused"), "refusal must come from the redirect policy: {error}");
        assert_eq!(hits.load(Ordering::SeqCst), 0, "redirect to private address was followed");
    }

    // Redirect half of Go `TestUcResolveImageBytes_RefusesPrivateLoopbackAndRedirects` (marked on
    // `uc_web_test::resolve_image_bytes_refuses_reachable_loopback`); it needs this module's scripted first hop.
    #[tokio::test]
    async fn uc_resolve_image_bytes_refuses_redirect_to_loopback() {
        let hits = Arc::new(AtomicUsize::new(0));
        let private = loopback_image_server(hits.clone()).await;
        REDIRECT.with(|redirect| *redirect.borrow_mut() = Some(format!("{private}/admin")));
        let error = crate::media::images::uc_web_session::resolve_image_bytes("http://93.184.216.34/input.png")
            .await
            .expect_err("expected redirect to private address to be refused");
        assert!(error.message.contains("redirect refused"), "expected refusal from the redirect policy, got: {}", error.message);
        assert_eq!(hits.load(Ordering::SeqCst), 0, "redirect target received a request");
    }

    // go: internal/handlers/media/vision_image_download_test.go::TestResolveImageInput_DownloadRefusedNamesSSRF
    #[tokio::test]
    async fn resolve_image_input_download_refused_names_ssrf() {
        let error = super::resolve_base64("http://127.0.0.1/img.png").await.expect_err("expected an error");
        assert!(
            error.contains(crate::media::guard::SSRF_BLOCKED) || error.contains("SSRF"),
            "refusal must name the SSRF guard, got: {error}"
        );
    }

    #[tokio::test]
    async fn refuses_redirect_to_loopback_host() {
        use axum::http::StatusCode;
        let app = Router::new().route(
            "/image",
            get(|| async { (StatusCode::FOUND, [("location", "http://127.0.0.1/image")]) }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        assert!(download(&format!("http://{address}/image")).await.is_err());
    }

    #[tokio::test]
    async fn refuses_reachable_loopback_and_private_urls() {
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = hits.clone();
        let app = Router::new().route(
            "/image",
            get(move || {
                let seen = seen.clone();
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    "image"
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        assert!(download(&format!("http://{address}/image")).await.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        for url in [
            "http://127.0.0.1/image",
            "http://10.0.0.1/image",
            "http://169.254.169.254/latest/meta-data",
        ] {
            assert!(download(url).await.is_err(), "{url}");
        }
    }
}
