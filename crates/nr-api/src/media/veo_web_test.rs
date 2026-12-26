//! Go `internal/handlers/media/veoaifree_web_test.go`: a loopback fake of the WordPress site (the
//! Go suite serves TLS; here `allow_private_hosts` also admits the fake's `http://` artifact URLs).

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use axum::{
        Router,
        body::Body,
        extract::State,
        http::{StatusCode, Uri},
        response::Response,
        routing::any,
    };
    use base64::Engine;
    use serde_json::Value;

    use crate::media::{
        images::veo_web::{self, Session, VeoEndpoints, aspect, assert_public_host, fetch_nonce},
        test_support::serve,
    };

    type Ajax = Box<dyn Fn(&HashMap<String, String>) -> String + Send + Sync>;
    type Artifact = Box<dyn Fn(&str) -> Response + Send + Sync>;

    struct Site {
        ajax: Ajax,
        artifact: Artifact,
        forms: Mutex<Vec<String>>,
    }

    fn plain(status: u16, content_type: &str, body: Vec<u8>) -> Response {
        Response::builder()
            .status(status)
            .header("content-type", content_type)
            .body(Body::from(body))
            .unwrap()
    }

    async fn site_handler(State(site): State<Arc<Site>>, uri: Uri, body: String) -> Response {
        match uri.path() {
            "/" => Response::builder()
                .header("set-cookie", "wp_session=abc; Path=/")
                .body(Body::from(r#"<html> config = {"nonce":"deadbeef01"}; </html>"#))
                .unwrap(),
            "/wp-admin/admin-ajax.php" => {
                let fields: HashMap<String, String> =
                    url::form_urlencoded::parse(body.as_bytes()).into_owned().collect();
                site.forms.lock().unwrap().push(body);
                plain(200, "text/plain", (site.ajax)(&fields).into_bytes())
            }
            path => (site.artifact)(path),
        }
    }

    /// Serves the fake site; `base` is its origin so handlers can name artifact URLs.
    async fn fake_site(ajax: Ajax, artifact: Artifact) -> (Arc<Site>, VeoEndpoints) {
        let site = Arc::new(Site { ajax, artifact, forms: Mutex::default() });
        let address = serve(Router::new().fallback(any(site_handler)).with_state(site.clone())).await;
        let base = format!("http://{address}");
        let endpoints = VeoEndpoints {
            ajax_url: format!("{base}/wp-admin/admin-ajax.php"),
            base_url: base,
            poll_interval: Duration::from_millis(10),
            ready_wait: Duration::from_millis(1),
            allow_private_hosts: true,
            client: veo_web::no_redirect_client(),
        };
        (site, endpoints)
    }

    fn not_found() -> Artifact {
        Box::new(|_| plain(404, "text/plain", vec![]))
    }

    async fn json_body(response: Response) -> (StatusCode, Value, String) {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null), String::from_utf8_lossy(&bytes).into_owned())
    }

    // go: internal/handlers/media/veoaifree_web_test.go::TestVeoFreeAspect
    #[test]
    fn aspect_ratio_matches_reference_size_semantics() {
        for (size, prefix, want) in [
            ("1792x1024", "VIDEO_ASPECT_RATIO", "VIDEO_ASPECT_RATIO_LANDSCAPE"),
            ("9:16", "VIDEO_ASPECT_RATIO", "VIDEO_ASPECT_RATIO_PORTRAIT"),
            ("portrait", "IMAGE_ASPECT_RATIO", "IMAGE_ASPECT_RATIO_PORTRAIT"),
            ("1:1", "IMAGE_ASPECT_RATIO", "IMAGE_ASPECT_RATIO_SQUARE"),
            ("square", "IMAGE_ASPECT_RATIO", "IMAGE_ASPECT_RATIO_SQUARE"),
            ("", "VIDEO_ASPECT_RATIO", "VIDEO_ASPECT_RATIO_LANDSCAPE"),
        ] {
            assert_eq!(aspect(size, prefix), want, "aspect({size:?}, {prefix})");
        }
    }

    // go: internal/handlers/media/veoaifree_web_test.go::TestVeoFreeSessionAndNonce
    #[tokio::test]
    async fn session_and_nonce() {
        let (_site, endpoints) = fake_site(Box::new(|_| String::new()), not_found()).await;
        let mut session = Session::default();
        let nonce = fetch_nonce(&endpoints, &mut session).await.expect("nonce");
        assert_eq!(nonce, "deadbeef01");
        assert!(
            session.cookie_header().contains("wp_session=abc"),
            "session cookie not merged: {:?}",
            session.cookie_header()
        );
    }

    // go: internal/handlers/media/veoaifree_web_test.go::TestHandleVeoFreeWebImage
    #[tokio::test]
    async fn image_posts_the_banana_generator_form_and_maps_parts() {
        let (site, endpoints) =
            fake_site(Box::new(|_| "https://cdn.example/a.png, aGVsbG8=".to_owned()), not_found()).await;
        let (status, _, body) = json_body(veo_web::image_lane(&endpoints, br#"{"prompt":"a cat","size":"9:16"}"#).await).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let form = site.forms.lock().unwrap().last().cloned().expect("ajax form");
        for want in ["actionType=banan-image-generator", "aspectRatioIMG=IMAGE_ASPECT_RATIO_PORTRAIT", "nonce=deadbeef01"] {
            assert!(form.contains(want), "ajax form = {form:?}, missing {want}");
        }
        assert!(form.contains("action=veo_video_generator"), "ajax form = {form:?}");
        assert!(body.contains(r#""url":"https://cdn.example/a.png""#), "client body = {body}");
        assert!(body.contains(r#""b64_json":"aGVsbG8=""#), "client body = {body}");
    }

    #[tokio::test]
    async fn image_refusals_answer_502_with_the_reason() {
        let (_site, endpoints) = fake_site(Box::new(|_| "0".to_owned()), not_found()).await;
        let (status, json, _) = json_body(veo_web::image_lane(&endpoints, br#"{"prompt":"a cat"}"#).await).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(json["error"]["message"], "veoaifree image generation failed: 0");
        let (status, json, _) = json_body(veo_web::image_lane(&endpoints, br#"{"prompt":"  "}"#).await).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(json["error"]["message"], "missing required field: prompt");
    }

    // go: internal/handlers/media/veoaifree_web_test.go::TestHandleVeoFreeWebVideo
    #[tokio::test]
    async fn video_polls_until_ready_then_downloads_the_mp4() {
        let mp4: Vec<u8> = [b"aaaaftyp".as_slice(), &[0; 16]].concat();
        let polls = Arc::new(AtomicUsize::new(0));
        let artifact_tries = Arc::new(AtomicUsize::new(0));
        let base = Arc::new(Mutex::new(String::new()));
        let (poll_count, address) = (polls.clone(), base.clone());
        let ajax: Ajax = Box::new(move |form| match form.get("actionType").map(String::as_str) {
            Some("full-video-generate") => "SCENEDATA-1".to_owned(),
            Some("final-video-results") => {
                assert_eq!(form["sceneData"], "SCENEDATA-1");
                if poll_count.fetch_add(1, Ordering::SeqCst) < 1 {
                    "0".to_owned()
                } else {
                    format!("processing, {}/artifacts/v.mp4", address.lock().unwrap())
                }
            }
            other => panic!("unexpected action {other:?}"),
        });
        let (tries, served) = (artifact_tries.clone(), mp4.clone());
        let artifact: Artifact = Box::new(move |path| {
            if path != "/artifacts/v.mp4" {
                return plain(404, "text/plain", vec![]);
            }
            // 404 once (retryable), then the bytes.
            if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                return plain(404, "text/plain", vec![]);
            }
            plain(200, "video/mp4", served.clone())
        });
        let (site, endpoints) = fake_site(ajax, artifact).await;
        *base.lock().unwrap() = endpoints.base_url.clone();

        let (status, json, text) =
            json_body(super::super::veo_video::video_lane(&endpoints, br#"{"prompt":"a dance"}"#).await).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert_eq!(polls.load(Ordering::SeqCst), 2, "the rejected answer must be retried");
        assert_eq!(artifact_tries.load(Ordering::SeqCst), 2, "the not-ready artifact must be retried");
        let data = json["data"].as_array().expect("data");
        assert_eq!(data.len(), 1, "client body = {text}");
        let decoded = base64::engine::general_purpose::STANDARD.decode(data[0]["b64_json"].as_str().unwrap()).unwrap();
        assert_eq!(decoded, mp4, "artifact bytes mismatch");
        assert_eq!(data[0]["mime_type"], "video/mp4");
        let forms = site.forms.lock().unwrap();
        assert!(forms[0].contains("aspectRatio=VIDEO_ASPECT_RATIO_LANDSCAPE") && forms[0].contains("totalVariations=1"), "{forms:?}");
    }

    // go: internal/handlers/media/veoaifree_web_test.go::TestVeoFreeArtifactGuards
    #[tokio::test]
    async fn artifact_guards() {
        // A private artifact host is refused (production endpoints: the guard is on).
        let production = VeoEndpoints::production();
        for host in ["127.0.0.1", "10.0.0.5", "[::1]", "::ffff:127.0.0.1", "169.254.169.254", "0.0.0.0"] {
            assert!(assert_public_host(&production, host).await.is_err(), "{host} must be refused");
        }
        assert!(assert_public_host(&production, "93.184.216.34").await.is_ok(), "a public literal passes");

        // A non-mp4 artifact is refused.
        let html: Artifact = Box::new(|_| plain(200, "text/html", b"<html>not a video</html>".to_vec()));
        let (_site, endpoints) = fake_site(Box::new(|_| String::new()), html).await;
        let error = veo_web::download(&endpoints, &mut Session::default(), &format!("{}/x.mp4", endpoints.base_url))
            .await
            .expect_err("html artifact must be refused");
        assert!(error.to_string().contains("unsupported content type"), "{error}");

        // An octet-stream body without the ftyp magic is refused too.
        let junk: Artifact = Box::new(|_| plain(200, "application/octet-stream", vec![7; 64]));
        let (_site, endpoints) = fake_site(Box::new(|_| String::new()), junk).await;
        let error = veo_web::download(&endpoints, &mut Session::default(), &format!("{}/x.mp4", endpoints.base_url))
            .await
            .expect_err("non-mp4 bytes must be refused");
        assert!(error.to_string().contains("not a valid MP4"), "{error}");

        // Plain http is refused while the guard is on.
        let error = veo_web::download(&production, &mut Session::default(), "http://example.com/x.mp4")
            .await
            .expect_err("plain http must be refused");
        assert!(error.to_string().contains("HTTPS"), "{error}");
    }

    #[tokio::test]
    async fn artifact_redirects_are_followed_by_hand_and_bounded() {
        let mp4: Vec<u8> = [b"aaaaftyp".as_slice(), &[0; 8]].concat();
        let served = mp4.clone();
        let artifact: Artifact = Box::new(move |path| match path {
            "/start" => redirect("/hop1"),
            "/hop1" => redirect("/hop2"),
            "/hop2" => plain(200, "video/mp4", served.clone()),
            "/loop" => redirect("/loop"),
            _ => plain(404, "text/plain", vec![]),
        });
        let (_site, endpoints) = fake_site(Box::new(|_| String::new()), artifact).await;
        let fetched = veo_web::download(&endpoints, &mut Session::default(), &format!("{}/start", endpoints.base_url))
            .await
            .expect("two redirects are within the limit");
        assert_eq!(fetched, mp4);
        let error = veo_web::download(&endpoints, &mut Session::default(), &format!("{}/loop", endpoints.base_url))
            .await
            .expect_err("a redirect loop must stop");
        assert!(error.to_string().contains("redirect limit"), "{error}");
    }

    fn redirect(location: &str) -> Response {
        Response::builder().status(302).header("location", location).body(Body::empty()).unwrap()
    }
}
