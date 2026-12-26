use crate::callback::CallbackRelay;
use axum::{Router, routing::get};
use std::{
    net::{SocketAddr, TcpListener as StdTcpListener},
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::Duration,
};
use tokio::{sync::{Notify, oneshot}, task::JoinHandle};

const CALLBACK_PATH: &str = "/auth/callback-zai";

#[derive(Default)]
struct Running {
    addr: Option<SocketAddr>,
    waiters: usize,
    shutdown: Option<oneshot::Sender<()>>,
    idle: Option<JoinHandle<()>>,
    stopping: bool,
}

pub(crate) struct AutoClawLoopback {
    port: u16,
    idle_for: Duration,
    running: Mutex<Running>,
    relay: Arc<Mutex<CallbackRelay>>,
    stopped: Notify,
}

impl AutoClawLoopback {
    fn new(port: u16, idle_for: Duration, relay: Arc<Mutex<CallbackRelay>>) -> Self {
        Self {
            port,
            idle_for,
            running: Mutex::new(Running::default()),
            relay,
            stopped: Notify::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Running> {
        self.running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) async fn start(self: &Arc<Self>) -> std::io::Result<()> {
        loop {
            let stopped = self.stopped.notified();
            tokio::pin!(stopped);
            stopped.as_mut().enable();
            if let Some(result) = self.try_start() {
                return result;
            }
            stopped.await;
        }
    }

    fn try_start(self: &Arc<Self>) -> Option<std::io::Result<()>> {
        let mut running = self.lock();
        if running.stopping {
            return None;
        }
        if running.addr.is_none() {
            let result = (|| {
                let listener = StdTcpListener::bind(("127.0.0.1", self.port))?;
                listener.set_nonblocking(true)?;
                let listener = tokio::net::TcpListener::from_std(listener)?;
                let addr = listener.local_addr()?;
                let (shutdown, stopped) = oneshot::channel();
                let server = Router::new()
                    .route(CALLBACK_PATH, get(callback))
                    .with_state(Arc::clone(self));
                let owner = Arc::clone(self);
                tokio::spawn(async move {
                    let _ = axum::serve(listener, server)
                        .with_graceful_shutdown(async {
                            let _ = stopped.await;
                        })
                        .await;
                    owner.mark_stopped(addr);
                });
                running.addr = Some(addr);
                running.shutdown = Some(shutdown);
                Ok(())
            })();
            if let Err(error) = result {
                return Some(Err(error));
            }
        }
        running.waiters += 1;
        if let Some(idle) = running.idle.take() {
            idle.abort();
        }
        let weak = Arc::downgrade(self);
        let idle_for = self.idle_for;
        running.idle = Some(tokio::spawn(async move {
            tokio::time::sleep(idle_for).await;
            if let Some(server) = weak.upgrade() {
                server.stop();
            }
        }));
        Some(Ok(()))
    }

    pub(crate) fn release(&self) {
        let shutdown = {
            let mut running = self.lock();
            running.waiters = running.waiters.saturating_sub(1);
            if running.waiters != 0 {
                return;
            }
            take_running(&mut running)
        };
        if let Some(shutdown) = shutdown {
            let _ = shutdown.send(());
        }
    }

    pub(crate) fn stop(&self) {
        let shutdown = take_running(&mut self.lock());
        if let Some(shutdown) = shutdown {
            let _ = shutdown.send(());
        }
    }

    fn mark_stopped(&self, addr: SocketAddr) {
        let mut running = self.lock();
        if running.addr != Some(addr) {
            return;
        }
        running.addr = None;
        running.waiters = 0;
        running.stopping = false;
        running.shutdown = None;
        if let Some(idle) = running.idle.take() {
            idle.abort();
        }
        self.stopped.notify_waiters();
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> (Option<SocketAddr>, usize) {
        let running = self.lock();
        (running.addr, running.waiters)
    }

    #[cfg(test)]
    fn take_callback(&self, state: &str) -> bool {
        crate::callback::lock(&self.relay).take(state).is_some()
    }
}

fn take_running(running: &mut Running) -> Option<oneshot::Sender<()>> {
    if running.addr.is_none() || running.stopping {
        return None;
    }
    running.stopping = true;
    running.waiters = 0;
    if let Some(idle) = running.idle.take() {
        idle.abort();
    }
    running.shutdown.take()
}

async fn callback(
    axum::extract::State(server): axum::extract::State<Arc<AutoClawLoopback>>,
    uri: axum::http::Uri,
) -> axum::response::Response {
    let response = crate::callback::serve_page(&server.relay, &uri);
    let server = Arc::clone(&server);
    tokio::spawn(async move {
        server.release();
    });
    response
}

static DEFAULT_SERVER: LazyLock<Arc<AutoClawLoopback>> = LazyLock::new(|| {
    Arc::new(AutoClawLoopback::new(
        18432,
        Duration::from_secs(5 * 60),
        Arc::clone(&crate::callback::RELAY),
    ))
});

pub(crate) fn shared() -> Arc<AutoClawLoopback> {
    Arc::clone(&DEFAULT_SERVER)
}
#[cfg(test)]
pub(crate) fn test_server(port: u16, idle_for: Duration) -> Arc<AutoClawLoopback> {
    Arc::new(AutoClawLoopback::new(
        port,
        idle_for,
        Arc::new(Mutex::default()),
    ))
}

#[cfg(test)]
#[path = "oauth1_autoclaw_loopback.rs"]
mod tests;
