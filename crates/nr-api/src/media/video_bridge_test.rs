use std::{
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    body::{Body, to_bytes},
    extract::{ConnectInfo, Request},
    http::{Method, StatusCode, header},
    response::Response,
};
use serde_json::Value;
use tokio::sync::Notify;

use super::super::video_bridge_queue::{CapacityExceeded, VideoExtractionQueue};
use super::{
    BROKER_HEADER, VIDEO_BRIDGE_PATH, VideoBridge, broker_fingerprint, broker_headers,
    runtime::{
        AudioEnvelope, AudioResult, ExtractError, Extractors, FocusBounds, FrameResult,
        FramesResult, SamplingMeta, SubtitleResult, calculate_frame_timestamps,
        parse_scene_change_timestamps,
    },
};

type Fut<T> = Pin<Box<dyn Future<Output = Result<T, ExtractError>> + Send>>;
type FramesHook =
    Box<dyn Fn(usize, String, Option<FocusBounds>) -> Fut<FramesResult> + Send + Sync>;

struct Hooks {
    frames: FramesHook,
    frames_calls: AtomicUsize,
    recorded: Mutex<Vec<(usize, String, Option<FocusBounds>)>>,
}

fn fake_frames_result() -> FramesResult {
    FramesResult {
        duration_seconds: 12.5,
        frames: vec![FrameResult {
            data_uri: "data:image/jpeg;base64,AAAA".into(),
            timestamp_seconds: 1.25,
        }],
        sampling: SamplingMeta {
            candidate_count: 0,
            focus_window: None,
            policy_effective: "uniform".into(),
            policy_requested: "uniform".into(),
        },
    }
}

#[async_trait::async_trait]
impl Extractors for Hooks {
    async fn frames(
        &self,
        _input: &[u8],
        frame_count: usize,
        policy: &str,
        focus: Option<FocusBounds>,
    ) -> Result<FramesResult, ExtractError> {
        self.frames_calls.fetch_add(1, Ordering::SeqCst);
        self.recorded
            .lock()
            .unwrap()
            .push((frame_count, policy.to_owned(), focus));
        (self.frames)(frame_count, policy.to_owned(), focus).await
    }
    async fn audio(&self, _input: &[u8]) -> Result<AudioEnvelope, ExtractError> {
        Ok(AudioEnvelope {
            audio: AudioResult {
                channels: 1,
                data_uri: "data:audio/wav;base64,AA".into(),
                sample_rate_hz: 16000,
            },
            duration_seconds: 3.0,
        })
    }
    async fn subtitles(&self, _input: &[u8]) -> Result<SubtitleResult, ExtractError> {
        Ok(SubtitleResult {
            duration_seconds: 3.0,
            format_name: "matroska,webm".into(),
            streams: vec![],
        })
    }
}

fn hooks(frames: FramesHook) -> Arc<Hooks> {
    Arc::new(Hooks {
        frames,
        frames_calls: AtomicUsize::new(0),
        recorded: Mutex::new(Vec::new()),
    })
}

fn ok_hooks() -> Arc<Hooks> {
    hooks(Box::new(|_, _, _| {
        Box::pin(async { Ok(fake_frames_result()) })
    }))
}

fn authed(target: &str, body: Vec<u8>) -> Request {
    let mut request = Request::builder()
        .method(Method::POST)
        .uri(format!("{VIDEO_BRIDGE_PATH}{target}"))
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(Body::from(body))
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:41234".parse::<SocketAddr>().unwrap(),
    ));
    for (name, value) in &broker_headers() {
        request.headers_mut().insert(name, value.clone());
    }
    request
}

async fn call(bridge: &VideoBridge, request: Request) -> Response {
    bridge.handle(request, std::future::pending()).await
}

async fn text(response: Response) -> String {
    String::from_utf8_lossy(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).into_owned()
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeAuthenticatesInternalLoopbackOnly
#[tokio::test]
async fn authenticates_internal_loopback_only() {
    let bridge = VideoBridge::new(ok_hooks(), None);

    let mut request = authed("?frames=3", b"video".to_vec());
    request.headers_mut().remove(BROKER_HEADER);
    assert_eq!(call(&bridge, request).await.status(), StatusCode::FORBIDDEN);

    let mut request = authed("?frames=3", b"video".to_vec());
    request.headers_mut().insert(
        BROKER_HEADER,
        "0123456789abcdef0123456789abcdef".parse().unwrap(),
    );
    assert_eq!(call(&bridge, request).await.status(), StatusCode::FORBIDDEN);

    let mut request = authed("?frames=3", b"video".to_vec());
    request.extensions_mut().insert(ConnectInfo(
        "203.0.113.7:51000".parse::<SocketAddr>().unwrap(),
    ));
    assert_eq!(call(&bridge, request).await.status(), StatusCode::FORBIDDEN);

    let mut request = authed("?frames=3", b"video".to_vec());
    *request.method_mut() = Method::GET;
    assert_eq!(call(&bridge, request).await.status(), StatusCode::NOT_FOUND);

    let response = call(&bridge, authed("?frames=3", b"video".to_vec())).await;
    let status = response.status();
    assert_eq!(status, StatusCode::OK, "{}", text(response).await);
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeRequiresOctetStream
#[tokio::test]
async fn requires_octet_stream() {
    let bridge = VideoBridge::new(ok_hooks(), None);
    let mut request = authed("?frames=3", b"video".to_vec());
    request
        .headers_mut()
        .insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
    let response = call(&bridge, request).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(text(response).await.contains("application/octet-stream"));
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeModeAndParamMatrix
#[tokio::test]
async fn mode_and_param_matrix() {
    let fakes = ok_hooks();
    let bridge = VideoBridge::new(fakes.clone(), None);
    let cases: [(&str, &str, u16); 21] = [
        (
            "subtitle probe rejects other params",
            "?subtitles=1&mode=frames",
            400,
        ),
        ("bogus mode", "?mode=bogus", 400),
        (
            "audio mode rejects frame params",
            "?mode=audio&frames=3",
            400,
        ),
        (
            "audio mode rejects sampling policy",
            "?mode=audio&samplingPolicy=uniform",
            400,
        ),
        (
            "audio mode rejects focus window",
            "?mode=audio&start=1",
            400,
        ),
        ("frame count zero", "?frames=0", 400),
        ("frame count over 16", "?frames=17", 400),
        ("frame count not digits", "?frames=abc", 400),
        ("frame count three digits", "?frames=007", 400),
        ("missing frames param", "", 400),
        (
            "bogus sampling policy",
            "?frames=3&samplingPolicy=bogus",
            400,
        ),
        ("unknown query key", "?frames=3&bogus=1", 400),
        ("non-numeric start", "?frames=3&start=abc", 400),
        ("negative start", "?frames=3&start=-1", 400),
        (
            "start above end is validated by the runtime, not the parser",
            "?frames=3&start=8&end=2",
            200,
        ),
        ("explicit frames mode", "?mode=frames&frames=2", 200),
        ("audio mode", "?mode=audio", 200),
        ("subtitle probe", "?subtitles=1", 200),
        (
            "scene-aware frames with focus window",
            "?frames=3&samplingPolicy=scene_aware&start=2&end=8",
            200,
        ),
        (
            "segment-aware frames",
            "?frames=3&samplingPolicy=segment_aware",
            200,
        ),
        ("empty start treated as unset", "?frames=3&start=&end=", 200),
    ];
    for (name, target, want) in cases {
        let response = call(&bridge, authed(target, b"video".to_vec())).await;
        let status = response.status().as_u16();
        assert_eq!(status, want, "{name}: {}", text(response).await);
    }

    let recorded = fakes.recorded.lock().unwrap().clone();
    let scene = recorded
        .iter()
        .find(|call| call.1 == "scene_aware")
        .unwrap();
    assert_eq!(scene.0, 3);
    assert_eq!(
        scene.2,
        Some(FocusBounds {
            start_seconds: 2.0,
            end_seconds: 8.0
        })
    );
    assert!(recorded.iter().any(|call| call.1 == "segment_aware"));
    assert!(recorded.iter().any(|call| call.1 == "uniform"
        && call.2
            == Some(FocusBounds {
                start_seconds: 0.0,
                end_seconds: 0.0
            })));

    let probe: Value = serde_json::from_str(
        &text(call(&bridge, authed("?subtitles=1", b"video".to_vec())).await).await,
    )
    .unwrap();
    assert_eq!(probe["fingerprint"], broker_fingerprint());

    let audio: Value = serde_json::from_str(
        &text(call(&bridge, authed("?mode=audio", b"video".to_vec())).await).await,
    )
    .unwrap();
    assert_eq!(audio["audio"]["channels"], 1);
    assert_eq!(audio["audio"]["sampleRateHz"], 16000);
    assert_eq!(audio["durationSeconds"], 3.0);

    let response = call(&bridge, authed("?frames=3", b"video".to_vec())).await;
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let frames: Value = serde_json::from_str(&text(response).await).unwrap();
    assert_eq!(frames["sampling"]["policyEffective"], "uniform");
    assert_eq!(frames["frames"].as_array().unwrap().len(), 1);
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeOversizeInputNeverCallsExtractor
#[tokio::test]
async fn oversize_input_never_calls_extractor() {
    let fakes = ok_hooks();
    let bridge = VideoBridge::new(fakes.clone(), None);

    let mut request = authed("?frames=3", b"video".to_vec());
    request.headers_mut().insert(
        header::CONTENT_LENGTH,
        ((50usize << 20) + 1).to_string().parse().unwrap(),
    );
    assert_eq!(
        call(&bridge, request).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(fakes.frames_calls.load(Ordering::SeqCst), 0);

    let mut request = authed("?frames=3", b"video".to_vec());
    request
        .headers_mut()
        .insert(header::CONTENT_LENGTH, "2".parse().unwrap());
    assert_eq!(
        call(&bridge, request).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );

    assert_eq!(
        call(&bridge, authed("?frames=3", Vec::new()))
            .await
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );

    let response = call(&bridge, authed("?frames=3", vec![b'a'; (50 << 20) + 1])).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(text(response).await.contains("invalid_request"));
    assert_eq!(fakes.frames_calls.load(Ordering::SeqCst), 0);
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeQueueCapacity503
#[tokio::test]
async fn queue_capacity_503() {
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let bridge = Arc::new(VideoBridge::new(
        hooks(Box::new(move |_, _, _| {
            let gate = gate.clone();
            Box::pin(async move {
                gate.notified().await;
                Ok(fake_frames_result())
            })
        })),
        None,
    ));
    let spawn_request = |bridge: Arc<VideoBridge>| {
        tokio::spawn(async move {
            call(&bridge, authed("?frames=1", b"video".to_vec()))
                .await
                .status()
        })
    };
    let holder = spawn_request(bridge.clone());
    wait_until(|| bridge.queue().active_count() == 1).await;
    let pending: Vec<_> = (0..4).map(|_| spawn_request(bridge.clone())).collect();
    wait_until(|| bridge.queue().pending_count() == 4).await;

    let response = call(&bridge, authed("?frames=1", b"video".to_vec())).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::RETRY_AFTER], "1");

    for _ in 0..5 {
        release.notify_one();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for task in pending {
        assert_eq!(task.await.unwrap(), StatusCode::OK);
    }
    assert_eq!(holder.await.unwrap(), StatusCode::OK);
}

async fn wait_until(condition: impl Fn() -> bool) {
    for _ in 0..1000 {
        if condition() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("condition never became true");
}

fn waiting_forever() -> Arc<Hooks> {
    hooks(Box::new(|_, _, _| {
        Box::pin(async {
            std::future::pending::<()>().await;
            Ok(fake_frames_result())
        })
    }))
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeDeadlineExceeded504
#[tokio::test]
async fn deadline_exceeded_504() {
    let bridge = VideoBridge::new(waiting_forever(), Some("1000"));
    let response = call(&bridge, authed("?frames=1", b"video".to_vec())).await;
    assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
    assert!(text(response).await.contains("deadline exceeded"));
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeClientAbort499
#[tokio::test]
async fn client_abort_499() {
    let bridge = VideoBridge::new(waiting_forever(), None);
    let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = cancel.send(());
    });
    let response = tokio::time::timeout(
        Duration::from_secs(3),
        bridge.handle(authed("?frames=1", b"video".to_vec()), async {
            let _ = cancelled.await;
        }),
    )
    .await
    .expect("handler returned after client abort");
    assert_eq!(response.status().as_u16(), 499);
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeFailureTaxonomy
#[tokio::test]
async fn failure_taxonomy() {
    type Case = (&'static str, fn() -> ExtractError, StatusCode, &'static str);
    let cases: [Case; 3] = [
        (
            "duration over the cap is an invalid request",
            || ExtractError::DurationExceeded,
            StatusCode::BAD_REQUEST,
            "duration limit",
        ),
        (
            "missing runtime binaries are unavailable",
            || ExtractError::RuntimeUnavailable("ffprobe".into()),
            StatusCode::SERVICE_UNAVAILABLE,
            "runtime is unavailable",
        ),
        (
            "anything else is an extraction failure",
            || ExtractError::Failed("ffmpeg exited 1".into()),
            StatusCode::UNPROCESSABLE_ENTITY,
            "extraction failed",
        ),
    ];
    for (name, error, status, body) in cases {
        let bridge = VideoBridge::new(
            hooks(Box::new(move |_, _, _| {
                Box::pin(async move { Err(error()) })
            })),
            None,
        );
        let response = call(&bridge, authed("?frames=1", b"video".to_vec())).await;
        assert_eq!(response.status(), status, "{name}");
        assert!(text(response).await.contains(body), "{name}");
    }
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoExtractionQueueBounds
#[tokio::test]
async fn extraction_queue_bounds() {
    // serial execution
    let queue = Arc::new(VideoExtractionQueue::new(1, 4, 100 << 20));
    let active = Arc::new(AtomicUsize::new(0));
    let overlap = Arc::new(AtomicUsize::new(0));
    let tasks: Vec<_> = (0..4)
        .map(|_| {
            let (queue, active, overlap) = (queue.clone(), active.clone(), overlap.clone());
            tokio::spawn(async move {
                queue
                    .run(1, async {
                        if active.fetch_add(1, Ordering::SeqCst) > 0 {
                            overlap.fetch_add(1, Ordering::SeqCst);
                        }
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        active.fetch_sub(1, Ordering::SeqCst);
                    })
                    .await
                    .unwrap();
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(overlap.load(Ordering::SeqCst), 0);

    // pending bound
    let queue = Arc::new(VideoExtractionQueue::new(1, 2, 100 << 20));
    let release = Arc::new(Notify::new());
    let holder = {
        let (queue, release) = (queue.clone(), release.clone());
        tokio::spawn(async move { queue.run(1, release.notified()).await })
    };
    wait_until(|| queue.active_count() == 1).await;
    let waiting: Vec<_> = (0..2)
        .map(|_| {
            let queue = queue.clone();
            tokio::spawn(async move { queue.run(1, async {}).await })
        })
        .collect();
    wait_until(|| queue.pending_count() == 2).await;
    assert_eq!(queue.run(1, async {}).await, Err(CapacityExceeded));
    release.notify_one();
    holder.await.unwrap().unwrap();
    for task in waiting {
        task.await.unwrap().unwrap();
    }

    // queued bytes bound
    let queue = Arc::new(VideoExtractionQueue::new(1, 4, 100));
    let release = Arc::new(Notify::new());
    let holder = {
        let (queue, release) = (queue.clone(), release.clone());
        tokio::spawn(async move { queue.run(1, release.notified()).await })
    };
    wait_until(|| queue.active_count() == 1).await;
    assert_eq!(queue.run(101, async {}).await, Err(CapacityExceeded));
    release.notify_one();
    holder.await.unwrap().unwrap();

    // aborted while waiting frees its pending slot
    let queue = Arc::new(VideoExtractionQueue::new(1, 4, 100 << 20));
    let release = Arc::new(Notify::new());
    let holder = {
        let (queue, release) = (queue.clone(), release.clone());
        tokio::spawn(async move { queue.run(1, release.notified()).await })
    };
    wait_until(|| queue.active_count() == 1).await;
    let aborted = tokio::time::timeout(Duration::from_millis(20), queue.run(1, async {})).await;
    assert!(aborted.is_err());
    assert_eq!(queue.pending_count(), 0);
    release.notify_one();
    holder.await.unwrap().unwrap();
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeFrameTimestamps
#[test]
fn frame_timestamps() {
    assert_eq!(
        calculate_frame_timestamps(10.0, 4),
        vec![1.25, 3.75, 6.25, 8.75]
    );
    assert_eq!(calculate_frame_timestamps(2.5, 8).len(), 2);
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeSceneTimestampParsing
#[test]
fn scene_timestamp_parsing() {
    assert_eq!(
        parse_scene_change_timestamps(
            "frame=1 pts_time:0.2\nframe=2 pts_time:1.5\nframe=3 pts_time:9.9\nframe=4 pts_time:10.5",
            10.0,
        ),
        vec![0.2, 1.5, 9.9]
    );
}

// go: internal/handlers/media/video_bridge_test.go::TestVideoBridgeRuntimeUnavailableMapping
#[tokio::test]
async fn missing_binary_maps_to_runtime_unavailable() {
    let error = super::runtime::run("9router-no-such-binary", &[])
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ExtractError::RuntimeUnavailable("9router-no-such-binary".into())
    );
}

/// Real ffmpeg extraction against a generated clip; skipped where ffmpeg is absent.
#[tokio::test]
async fn ffmpeg_extracts_frames_audio_and_subtitle_probe() {
    let dir = tempfile::tempdir().unwrap();
    let clip = dir.path().join("clip.mp4");
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=64x48:rate=5",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-shortest",
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .arg(&clip)
        .status();
    if !made.is_ok_and(|status| status.success()) {
        return;
    }
    let input = std::fs::read(&clip).unwrap();
    let extractors = super::runtime::FfmpegExtractors;
    let frames = extractors.frames(&input, 2, "uniform", None).await.unwrap();
    assert_eq!(frames.frames.len(), 2);
    assert!(
        frames.frames[0]
            .data_uri
            .starts_with("data:image/jpeg;base64,")
    );
    let audio = extractors.audio(&input).await.unwrap();
    assert_eq!(audio.audio.sample_rate_hz, 16000);
    assert!(audio.audio.data_uri.starts_with("data:audio/wav;base64,"));
    assert!(
        extractors
            .subtitles(&input)
            .await
            .unwrap()
            .streams
            .is_empty()
    );
    assert!(matches!(
        extractors.frames(b"not a video", 1, "uniform", None).await,
        Err(ExtractError::Failed(_))
    ));
}
