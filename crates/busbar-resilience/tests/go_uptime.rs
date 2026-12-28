use busbar_resilience::uptime::{Config, DEFAULT_INTERVAL, HttpPusher, Loop, Pusher};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::watch,
};

async fn serve_once(status: &str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let status = status.to_owned();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        loop {
            let count = stream.read(&mut buffer).await.unwrap();
            if count == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..count]);
            if request.windows(4).any(|part| part == b"\r\n\r\n") {
                break;
            }
        }
        let status_line = if status == "ok" {
            "200 OK"
        } else {
            "500 Internal Server Error"
        };
        stream
            .write_all(
                format!("HTTP/1.1 {status_line}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        let request = String::from_utf8(request).unwrap();
        request.lines().next().unwrap().to_owned()
    });
    (format!("http://{address}"), server)
}

struct CounterPusher {
    calls: AtomicUsize,
    fail: bool,
}

#[async_trait::async_trait]
impl Pusher for CounterPusher {
    async fn push(&self, status: &str, _: &str) -> Result<(), String> {
        assert_eq!(status, "up");
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail {
            Err("monitor unreachable".into())
        } else {
            Ok(())
        }
    }
}

fn loop_with(config: Arc<dyn Fn() -> Config + Send + Sync>, pusher: Arc<CounterPusher>) -> Loop {
    Loop::new(
        config,
        Arc::new(move || Some(pusher.clone() as Arc<dyn Pusher>)),
    )
}

// go: internal/uptime/uptime_test.go::TestConfigConfigured
#[test]
fn go_config_configured() {
    let cases = [
        (Config::default(), false),
        (
            Config {
                enabled: true,
                ..Config::default()
            },
            false,
        ),
        (
            Config {
                enabled: true,
                push_url: "   ".into(),
                ..Config::default()
            },
            false,
        ),
        (
            Config {
                push_url: "https://push.example.com/abc".into(),
                ..Config::default()
            },
            false,
        ),
        (
            Config {
                enabled: true,
                push_url: "https://push.example.com/abc".into(),
                ..Config::default()
            },
            true,
        ),
    ];
    for (config, expected) in cases {
        assert_eq!(config.configured(), expected);
    }
}

// go: internal/uptime/uptime_test.go::TestConfigInterval
#[test]
fn go_config_interval() {
    assert_eq!(Config::default().interval(), DEFAULT_INTERVAL);
    assert_eq!(
        Config {
            interval_seconds: 30,
            ..Config::default()
        }
        .interval(),
        Duration::from_secs(30)
    );
}

// go: internal/uptime/uptime_test.go::TestHTTPPusherSendsStatusWord
#[tokio::test]
async fn go_http_pusher_sends_status_word() {
    let (url, server) = serve_once("ok").await;
    let pusher = HttpPusher {
        url,
        client: reqwest::Client::new(),
    };
    pusher.push("up", "").await.unwrap();
    assert_eq!(server.await.unwrap(), "GET /up HTTP/1.1");
}

// go: internal/uptime/uptime_test.go::TestHTTPPusherSendsNote
#[tokio::test]
async fn go_http_pusher_sends_note() {
    let (url, server) = serve_once("ok").await;
    let pusher = HttpPusher {
        url,
        client: reqwest::Client::new(),
    };
    pusher.push("down", "disk full\nretry").await.unwrap();
    assert_eq!(
        server.await.unwrap(),
        "GET /down?msg=disk%20full%0Aretry HTTP/1.1"
    );
}

// go: internal/uptime/uptime_test.go::TestHTTPPusherTrimsPastedStatus
#[tokio::test]
async fn go_http_pusher_trims_pasted_status() {
    for suffix in ["/up", "/up/"] {
        let (url, server) = serve_once("ok").await;
        let pusher = HttpPusher {
            url: format!("{url}{suffix}"),
            client: reqwest::Client::new(),
        };
        pusher.push("up", "").await.unwrap();
        assert_eq!(server.await.unwrap(), "GET /up HTTP/1.1");
    }
}

// go: internal/uptime/uptime_test.go::TestHTTPPusherRejectsEmptyURL
#[tokio::test]
async fn go_http_pusher_rejects_empty_url() {
    let pusher = HttpPusher {
        url: String::new(),
        client: reqwest::Client::new(),
    };
    assert!(pusher.push("up", "").await.is_err());
}

// go: internal/uptime/uptime_test.go::TestHTTPPusherSurfacesNonOK
#[tokio::test]
async fn go_http_pusher_surfaces_non_ok() {
    let (url, server) = serve_once("error").await;
    let pusher = HttpPusher {
        url,
        client: reqwest::Client::new(),
    };
    assert!(pusher.push("up", "").await.is_err());
    server.await.unwrap();
}

// go: internal/uptime/uptime_test.go::TestLoopPushesWhenConfigured
#[tokio::test]
async fn go_loop_pushes_when_configured() {
    let pusher = Arc::new(CounterPusher {
        calls: AtomicUsize::new(0),
        fail: false,
    });
    let loop_ = loop_with(
        Arc::new(|| Config {
            enabled: true,
            push_url: "https://push.example.com/x".into(),
            interval_seconds: 1,
        }),
        pusher.clone(),
    );
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn(async move { loop_.run(rx).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while pusher.calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

// go: internal/uptime/uptime_test.go::TestLoopNoopWhenUnconfigured
#[tokio::test]
async fn go_loop_noop_when_unconfigured() {
    let pusher = Arc::new(CounterPusher {
        calls: AtomicUsize::new(0),
        fail: false,
    });
    let loop_ = loop_with(Arc::new(Config::default), pusher.clone());
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn(async move { loop_.run(rx).await });
    tokio::time::sleep(Duration::from_millis(150)).await;
    shutdown.send(true).unwrap();
    task.await.unwrap();
    assert_eq!(pusher.calls.load(Ordering::SeqCst), 0);
}

// go: internal/uptime/uptime_test.go::TestLoopReadsConfigPerTick
#[tokio::test]
async fn go_loop_reads_config_per_tick() {
    let enabled = Arc::new(AtomicBool::new(false));
    let pusher = Arc::new(CounterPusher {
        calls: AtomicUsize::new(0),
        fail: false,
    });
    let flag = enabled.clone();
    let loop_ = loop_with(
        Arc::new(move || Config {
            enabled: flag.load(Ordering::SeqCst),
            push_url: "https://push.example.com/x".into(),
            interval_seconds: 1,
        }),
        pusher.clone(),
    );
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn(async move { loop_.run(rx).await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(pusher.calls.load(Ordering::SeqCst), 0);
    enabled.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(3), async {
        while pusher.calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

// go: internal/uptime/uptime_test.go::TestLoopSurvivesPushFailure
#[tokio::test]
async fn go_loop_survives_push_failure() {
    let pusher = Arc::new(CounterPusher {
        calls: AtomicUsize::new(0),
        fail: true,
    });
    let loop_ = loop_with(
        Arc::new(|| Config {
            enabled: true,
            push_url: "https://push.example.com/x".into(),
            interval_seconds: 1,
        }),
        pusher.clone(),
    );
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn(async move { loop_.run(rx).await });
    tokio::time::timeout(Duration::from_secs(4), async {
        while pusher.calls.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    shutdown.send(true).unwrap();
    task.await.unwrap();
}

// go: internal/uptime/uptime_test.go::TestLoopStopsOnCancel
#[tokio::test]
async fn go_loop_stops_on_cancel() {
    let pusher = Arc::new(CounterPusher {
        calls: AtomicUsize::new(0),
        fail: false,
    });
    let loop_ = loop_with(
        Arc::new(|| Config {
            enabled: true,
            push_url: "https://push.example.com/x".into(),
            interval_seconds: 1,
        }),
        pusher.clone(),
    );
    let (shutdown, rx) = watch::channel(false);
    let task = tokio::spawn(async move { loop_.run(rx).await });
    tokio::time::timeout(Duration::from_secs(2), async {
        while pusher.calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    shutdown.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
}

// go: internal/uptime/uptime_test.go::TestNilLoopIsInert
#[tokio::test]
async fn go_nil_loop_is_inert() {
    let loop_ = Loop::default();
    let (_shutdown, rx) = watch::channel(true);
    tokio::time::timeout(Duration::from_secs(2), loop_.run(rx))
        .await
        .expect("an inert loop returns without waiting for a tick");
}
