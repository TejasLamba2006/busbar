use axum::{
    Router,
    extract::Path,
    http::{StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use busbar_resilience::prefetch::{GuardedImageFetcher, dial_guard};
use busbar_translator::shared::image_prefetch::{
    PrefetchError, PrefetchOptions, prefetch_inline_images,
};

fn tiny_png() -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    png.extend([0u8; 120]);
    png
}

/// Redirect chain /1 -> /2 -> ... -> /`last`; `last` serves the image.
async fn serve_chain(last: u32) -> String {
    let handler = move |Path(n): Path<u32>| async move {
        if n < last {
            (
                StatusCode::FOUND,
                [(header::LOCATION, format!("/{}", n + 1))],
            )
                .into_response()
        } else {
            ([(header::CONTENT_TYPE, "image/png")], tiny_png()).into_response()
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(
        async move { axum::serve(listener, Router::new().route("/{n}", get(handler))).await },
    );
    format!("http://{address}")
}

fn body(url: &str) -> Vec<u8> {
    format!(r#"{{"model":"m","messages":[{{"role":"user","content":[{{"type":"image_url","image_url":{{"url":"{url}"}}}}]}}]}}"#).into_bytes()
}

async fn inlined(origin: &str, hops_from: u32) -> bool {
    let options = PrefetchOptions {
        allow_loopback: true,
        ..Default::default()
    };
    let fetcher = GuardedImageFetcher::new(true);
    let out =
        prefetch_inline_images(&body(&format!("{origin}/{hops_from}")), &options, &fetcher).await;
    String::from_utf8(out)
        .unwrap()
        .contains("data:image/png;base64,")
}

// go: internal/translator/image_prefetch_verify_gaps_test.go::TestPrefetch_FollowsThreeRedirects
#[tokio::test]
async fn prefetch_follows_three_redirects_and_stops_the_fourth() {
    // /1 -> /2 -> /3 -> /4: three redirects, the documented cap.
    let origin = serve_chain(4).await;
    assert!(
        inlined(&origin, 1).await,
        "three redirects must be followed, the image was not inlined"
    );
    // /1 -> ... -> /5: the fourth redirect is refused.
    let origin = serve_chain(5).await;
    assert!(
        !inlined(&origin, 1).await,
        "a fourth redirect must be refused"
    );
}

// go: internal/translator/image_prefetch_verify_gaps_test.go::TestPrefetch_DialGuardBlocksZonedLoopback
#[tokio::test]
async fn prefetch_dial_guard_blocks_zoned_loopback() {
    // The dial-time hook is the boundary that survives DNS rebinding, so it must refuse a zoned
    // literal on its own, whatever the pre-flight check did.
    assert_eq!(
        dial_guard("[::1%lo]:41249", false),
        Err(PrefetchError::SsrfBlocked)
    );
    assert_eq!(dial_guard("::1%lo", false), Err(PrefetchError::SsrfBlocked));
    assert_eq!(
        dial_guard("[fd00:ec2::254%eth0]:80", false),
        Err(PrefetchError::SsrfBlocked)
    );
    assert_eq!(
        dial_guard("100.100.100.200:80", true),
        Err(PrefetchError::SsrfBlocked)
    );
    assert_eq!(
        dial_guard("[::1%lo]:41249", true),
        Ok(()),
        "loopback is exempt only when the caller opted in"
    );
    assert_eq!(dial_guard("93.184.216.34:443", false), Ok(()));

    // A fetch aimed straight at a loopback literal never reaches the socket without the opt-in.
    let origin = serve_chain(1).await;
    let strict = GuardedImageFetcher::new(false);
    let url = url::Url::parse(&format!("{origin}/1")).unwrap();
    let result = busbar_translator::shared::image_prefetch::ImageFetcher::fetch(
        &strict,
        url,
        std::time::Duration::from_secs(5),
    )
    .await;
    assert_eq!(result.err(), Some(PrefetchError::SsrfBlocked));
}
