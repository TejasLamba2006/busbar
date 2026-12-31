//! Live speech through the production router and server: the key in the address, the key's own
//! concurrency slot, the usage row and a clean end on shutdown.
#[path = "it/common.rs"]
mod common;

use std::time::Duration;

use common::Env;
use futures::{SinkExt, StreamExt};
use serde_json::{Map, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::net::TcpListener;
use tokio_tungstenite::{
    accept_async, connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest, http::HeaderValue},
};

#[tokio::test]
async fn a_live_stream_passes_the_real_middleware() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", upstream.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((stream, _)) = upstream.accept().await {
            tokio::spawn(async move {
                let mut socket = accept_async(stream).await.unwrap();
                while let Some(Ok(message)) = socket.next().await {
                    if message.is_text() || message.is_binary() {
                        let _ = socket.send(message).await;
                    }
                }
            });
        }
    });

    let env = Env::new();
    env.add_connection_data("live-soniox", "soniox", "soniox", json!({"apiKey": "up-live", "baseUrl": base}));
    let (_, key) = env.limit_key("live").await;
    let mut limits = Map::new();
    limits.insert("rateLimitEnabled".into(), json!(true));
    limits.insert("defaultConcurrency".into(), json!(1));
    env.repo.update_settings_raw(&limits).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = listener.local_addr().unwrap();
    let app = busbar_server::build_router(env.state.clone());
    let mut stop = env.state.shutdown.subscribe();
    let server = tokio::spawn(busbar_server::serve_with_limits(
        listener,
        app,
        busbar_server::ConnectionLimits::default(),
        async move {
            let _ = stop.recv().await;
        },
    ));

    let url = |key: &str| format!("ws://{gateway}/v1/audio/transcriptions/stream?model=soniox/stt-rt-v6&key={key}");
    let status = |refused: Error| match refused {
        Error::Http(response) => response.status().as_u16(),
        other => panic!("{other}"),
    };
    assert_eq!(status(connect_async(url("sk-wrong")).await.unwrap_err()), 401);
    let (mut client, _) = connect_async(url(&key)).await.expect("opened");
    // The slot of the key is held by the open socket, not only by the request that opened it.
    assert_eq!(status(connect_async(url(&key)).await.unwrap_err()), 429);
    client.send(Message::Binary(vec![1, 2, 3].into())).await.unwrap();
    assert_eq!(client.next().await.unwrap().unwrap(), Message::Binary(vec![1, 2, 3].into()));

    env.state.cancel();
    let close = tokio::time::timeout(Duration::from_secs(10), client.next()).await.expect("closed");
    let Some(Ok(Message::Close(Some(frame)))) = close else { panic!("{close:?}") };
    assert_eq!(u16::from(frame.code), 1001);
    busbar_api::media::live_streams_closed().await;
    server.await.unwrap().unwrap();

    let rows = env.usage_rows().await;
    let served: Vec<_> = rows.iter().filter(|row| row.status == "success").collect();
    assert_eq!(served.len(), 1, "{rows:#?}");
    assert_eq!(
        (served[0].provider.as_str(), served[0].model.as_str(), served[0].connection_id.as_str(), served[0].endpoint.as_str()),
        ("soniox", "stt-rt-v6", "live-soniox", "/v1/audio/transcriptions/stream"),
    );
    assert!(!format!("{rows:?}").contains(&key));
}

#[tokio::test]
async fn without_a_key_a_foreign_website_cannot_open_a_stream() {
    let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", upstream.local_addr().unwrap());
    let dialled = Arc::new(AtomicUsize::new(0));
    let count = dialled.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = upstream.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut socket = accept_async(stream).await.unwrap();
                while socket.next().await.is_some_and(|message| message.is_ok()) {}
            });
        }
    });

    let env = Env::new();
    env.add_connection_data("open-soniox", "soniox", "soniox", json!({"apiKey": "up-open", "baseUrl": base}));
    let (_, key) = env.limit_key("open").await;
    let mut off = Map::new();
    off.insert("requireApiKey".into(), json!(false));
    env.repo.update_settings_raw(&off).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway = listener.local_addr().unwrap();
    let app = busbar_server::build_router(env.state.clone());
    tokio::spawn(busbar_server::serve_with_limits(
        listener,
        app,
        busbar_server::ConnectionLimits::default(),
        std::future::pending(),
    ));
    let connect = async |query: &str, origin: Option<&str>| {
        let mut request = format!("ws://{gateway}/v1/audio/transcriptions/stream?model=soniox/stt-rt-v6{query}")
            .into_client_request()
            .unwrap();
        if let Some(origin) = origin {
            request.headers_mut().insert("origin", HeaderValue::from_str(origin).unwrap());
        }
        connect_async(request).await.map(|_| ())
    };

    // The key gate already treats a remote website as not local. A page served by another program
    // on this machine passes it, and is stopped by the origin check of the route.
    for (origin, status) in [("https://evil.example", 401), ("http://localhost:3999", 403)] {
        for query in ["", "&key=sk-wrong"] {
            let Err(Error::Http(refused)) = connect(query, Some(origin)).await else {
                panic!("{origin} opened a stream{query}");
            };
            assert_eq!(refused.status().as_u16(), status, "{origin}{query}");
        }
    }
    assert_eq!(dialled.load(Ordering::SeqCst), 0);
    connect("", None).await.expect("a local program");
    connect(&format!("&key={key}"), Some("https://app.example")).await.expect("a page with its key");
    assert_eq!(dialled.load(Ordering::SeqCst), 2);
}
