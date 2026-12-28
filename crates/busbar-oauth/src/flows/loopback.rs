//! Fixed-port loopback listeners that finish OAuth logins server-side (Go `codex_proxy.go`).
//!
//! Codex (1455) and ChatGPT SIWC (1456) have one registered loopback redirect URI each, so the
//! login flow starts a short-lived listener on that port, lets the provider redirect into it and
//! completes the code exchange itself.

use super::pkce_core::{ExchangeError, PkceExchangeResult, exchange_fail};
use axum::{
    Router,
    http::{HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use std::{
    collections::HashMap,
    future::Future,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};
use tokio::{sync::oneshot, task::JoinHandle};

const HOST: &str = "127.0.0.1";
const IDLE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);
/// Abandoned logins must not linger forever (a stale pending also keeps the listener alive).
pub(crate) const SESSION_TTL: Duration = Duration::from_secs(30 * 60);
const STOPPED_MESSAGE: &str = "The local login listener stopped before the login completed. Close this window and click Login again.";

/// One in-flight login, keyed by the OAuth state the authorize step minted.
#[derive(Clone)]
pub(crate) struct Session {
    pub code_verifier: String,
    pub redirect_uri: String,
    pub name: String,
    /// `pending` | `done` | `error`
    pub status: &'static str,
    pub connection_id: String,
    pub email: String,
    pub err_msg: String,
    pub created_at: Instant,
    /// Binds the returned id_token to this attempt (SIWC).
    pub nonce: String,
    pub state: String,
    /// OpenAI-issued SIWC client id the callback redirect carried.
    pub client_id: String,
    /// The single `invalid_grant` re-authorization SIWC allows.
    pub retried: bool,
}

type ExchangeFuture =
    Pin<Box<dyn Future<Output = Result<PkceExchangeResult, ExchangeError>> + Send>>;
pub(crate) type ExchangeFn = Arc<dyn Fn(String, Session) -> ExchangeFuture + Send + Sync>;
/// Renews a spent attempt's verifier and nonce in place and returns the new authorize URL.
pub(crate) type ReauthorizeFn = Arc<dyn Fn(&mut Session) -> Result<String, String> + Send + Sync>;

struct Running {
    shutdown: Option<oneshot::Sender<()>>,
    idle: JoinHandle<()>,
}

#[derive(Default)]
struct Inner {
    running: Option<Running>,
    addr: Option<SocketAddr>,
    app_port: String,
    sessions: HashMap<String, Session>,
    exchange: Option<ExchangeFn>,
    reauthorize: Option<ReauthorizeFn>,
}

/// Process-wide loopback listener for one provider. `port` is a field so tests can bind an
/// ephemeral one and still exercise the real listener.
pub(crate) struct LoopbackProxy {
    port: u16,
    inner: Mutex<Inner>,
}

impl LoopbackProxy {
    pub(crate) fn new(port: u16) -> Arc<Self> {
        Arc::new(Self {
            port,
            inner: Mutex::new(Inner::default()),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(test)]
    fn addr(&self) -> Option<SocketAddr> {
        self.lock().addr
    }

    #[cfg(test)]
    fn set_handlers(&self, exchange: ExchangeFn, reauthorize: Option<ReauthorizeFn>) {
        let mut inner = self.lock();
        inner.exchange = Some(exchange);
        inner.reauthorize = reauthorize;
    }

    /// Records a pending login so the listener can complete it.
    #[cfg(test)]
    fn register(
        &self,
        state: &str,
        code_verifier: &str,
        redirect_uri: &str,
        name: &str,
    ) {
        self.register_nonce(state, code_verifier, redirect_uri, name, "");
    }

    /// The nonce rides the session, not the browser: only the server-side exchange can bind the
    /// returned id_token to the attempt that started it.
    pub(crate) fn register_nonce(
        &self,
        state: &str,
        code_verifier: &str,
        redirect_uri: &str,
        name: &str,
        nonce: &str,
    ) {
        if state.is_empty() || code_verifier.is_empty() {
            return;
        }
        self.sweep_stale_sessions();
        self.lock().sessions.insert(
            state.to_owned(),
            Session {
                code_verifier: code_verifier.to_owned(),
                redirect_uri: redirect_uri.to_owned(),
                name: name.to_owned(),
                status: "pending",
                connection_id: String::new(),
                email: String::new(),
                err_msg: String::new(),
                created_at: Instant::now(),
                nonce: nonce.to_owned(),
                state: state.to_owned(),
                client_id: String::new(),
                retried: false,
            },
        );
    }

    /// Drops sessions older than the TTL, abandoned pendings and unread results alike.
    pub(crate) fn sweep_stale_sessions(&self) {
        self.lock()
            .sessions
            .retain(|_, session| session.created_at.elapsed() < SESSION_TTL);
    }

    /// A copy, so callers never observe a torn read while the handler writes the result.
    pub(crate) fn lookup(&self, state: &str) -> Option<Session> {
        if state.is_empty() {
            return None;
        }
        self.lock().sessions.get(state).cloned()
    }

    pub(crate) fn complete(&self, state: &str, connection_id: &str, email: &str) {
        if let Some(session) = self.lock().sessions.get_mut(state) {
            session.status = "done";
            session.connection_id = connection_id.to_owned();
            session.email = email.to_owned();
        }
    }

    pub(crate) fn fail(&self, state: &str, message: &str) {
        if let Some(session) = self.lock().sessions.get_mut(state) {
            session.status = "error";
            session.err_msg = message.to_owned();
        }
    }

    pub(crate) fn clear(&self, state: &str) {
        self.lock().sessions.remove(state);
    }

    /// Binds the fixed loopback port and arms the idle timer. A taken port is reported as such
    /// rather than retried elsewhere: the redirect URI registered with OpenAI names this port.
    pub(crate) async fn start(
        self: &Arc<Self>,
        app_port: &str,
        exchange: ExchangeFn,
        reauthorize: Option<ReauthorizeFn>,
    ) -> std::io::Result<()> {
        if self.lock().running.is_some() {
            return Ok(()); // already running; the session registry is what matters
        }
        let listener = tokio::net::TcpListener::bind((HOST, self.port)).await?;
        let addr = listener.local_addr()?;
        let (shutdown, shutdown_signal) = oneshot::channel::<()>();
        let proxy = Arc::clone(self);
        let router = Router::new().fallback(move |uri: Uri| {
            let proxy = Arc::clone(&proxy);
            async move { proxy.handle(&uri).await }
        });
        tokio::spawn(async move {
            let serve = axum::serve(listener, router).with_graceful_shutdown(async move {
                let _ = shutdown_signal.await;
            });
            if let Err(error) = serve.await {
                tracing::warn!(%error, "oauth loopback proxy stopped");
            }
        });
        let idle_proxy = Arc::clone(self);
        let idle = tokio::spawn(async move {
            tokio::time::sleep(IDLE_TIMEOUT).await;
            idle_proxy.stop();
        });
        let mut inner = self.lock();
        if let Some(previous) = inner.running.replace(Running {
            shutdown: Some(shutdown),
            idle,
        }) {
            previous.idle.abort();
        }
        inner.addr = Some(addr);
        inner.app_port = app_port.to_owned();
        inner.exchange = Some(exchange);
        inner.reauthorize = reauthorize;
        Ok(())
    }

    /// Tears the listener down. A login still in flight is failed, not left pending: nothing can
    /// rebind the port mid-flow, so a pending session would make the dashboard poll forever.
    /// Shutdown is graceful, so the result page being written is not truncated.
    pub(crate) fn stop(&self) {
        let running = {
            let mut inner = self.lock();
            for session in inner.sessions.values_mut() {
                if session.status == "pending" {
                    session.status = "error";
                    session.err_msg = STOPPED_MESSAGE.to_owned();
                }
            }
            inner.running.take()
        };
        if let Some(mut running) = running {
            running.idle.abort();
            if let Some(shutdown) = running.shutdown.take() {
                let _ = shutdown.send(());
            }
        }
    }

    /// Retires the listener only once no login is still waiting on it. A stray callback must not
    /// tear down someone else's in-flight login: the port is fixed, so a dead listener is a dead
    /// login with no way back.
    fn stop_if_idle(&self) {
        let pending = self
            .lock()
            .sessions
            .values()
            .any(|session| session.status == "pending");
        if !pending {
            self.stop();
        }
    }

    /// Handles the loopback redirect. Not mounted on the main router: OpenAI redirects the
    /// browser here by port, so it has to be reachable without the dashboard session.
    pub(crate) async fn handle(&self, uri: &Uri) -> Response {
        if uri.path() != "/auth/callback" && uri.path() != "/callback" {
            return (StatusCode::NOT_FOUND, "404 page not found\n").into_response();
        }
        let query: HashMap<String, String> =
            url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        let state = query.get("state").map(String::as_str).unwrap_or_default();
        let Some(session) = self.lookup(state) else {
            // Started elsewhere (a real codex CLI, or a tab that already closed its session):
            // bounce the code to the dashboard's /callback, which can hand it to an open modal.
            let response = self.redirect_to_dashboard(uri);
            self.stop_if_idle();
            return response;
        };
        self.handle_session_callback(&query, state, session).await
    }

    async fn handle_session_callback(
        &self,
        query: &HashMap<String, String>,
        state: &str,
        mut session: Session,
    ) -> Response {
        let get = |key: &str| query.get(key).map(String::as_str).unwrap_or_default();
        if !get("error").is_empty() {
            let detail = if get("error_description").is_empty() {
                get("error")
            } else {
                get("error_description")
            };
            let message = format!("authorization denied: {detail}");
            self.fail(state, &message);
            let response = result_page(false, &message);
            self.stop_if_idle();
            return response;
        }
        let code = get("code");
        if code.is_empty() {
            let message = "no authorization code received";
            self.fail(state, message);
            let response = result_page(false, message);
            self.stop_if_idle();
            return response;
        }
        // SIWC: the callback carries the client id OpenAI issued for this host's registration.
        // It is kept even when the exchange fails: the next sign-in must reuse this registration.
        let issued = super::pkce_core::chatgpt_issued_client_id(get("client_id"));
        if !issued.is_empty() {
            session.client_id.clone_from(&issued);
            if let Some(live) = self.lock().sessions.get_mut(state) {
                live.client_id = issued;
            }
        }
        let exchange = self.lock().exchange.clone();
        let outcome = match exchange {
            None => Err(exchange_fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "loopback proxy has no exchange handler",
            )),
            // The exchange runs to completion even if the popup closes: aborting would leave the
            // account half-authorized with a burned code.
            Some(exchange) => {
                tokio::time::timeout(EXCHANGE_TIMEOUT, exchange(code.to_owned(), session.clone()))
                    .await
                    .unwrap_or_else(|_| {
                        Err(exchange_fail(
                            StatusCode::BAD_GATEWAY,
                            "token exchange timed out",
                        ))
                    })
            }
        };
        let response = match outcome {
            Ok(result) => {
                self.complete(state, &result.connection_id, &result.email);
                result_page(
                    true,
                    &format!("Connected as {}. You can close this window.", result.name),
                )
            }
            Err(fail) => {
                // A spent code is retried once with a fresh verifier and nonce on the same
                // registration, so the login stays alive instead of failing.
                if fail.code == "invalid_grant"
                    && !session.retried
                    && !session.client_id.is_empty()
                    && let Some(auth_url) = self.reauthorize_login(state)
                {
                    return redirect_response(&auth_url);
                }
                self.fail(state, &fail.message);
                result_page(false, &fail.message)
            }
        };
        self.stop_if_idle();
        response
    }

    /// Renews one spent attempt's verifier and nonce on the same state, so the modal keeps
    /// polling the login it started. The listener stays up.
    fn reauthorize_login(&self, state: &str) -> Option<String> {
        let mut inner = self.lock();
        let reauthorize = inner.reauthorize.clone();
        let live = inner.sessions.get_mut(state)?;
        live.retried = true;
        let reauthorize = reauthorize?;
        match reauthorize(live) {
            Ok(url) => Some(url),
            Err(_) => {
                live.retried = false;
                None
            }
        }
    }

    fn redirect_to_dashboard(&self, uri: &Uri) -> Response {
        let app_port = self.lock().app_port.clone();
        if app_port.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                "codex login was not started by this dashboard\n",
            )
                .into_response();
        }
        let mut target = format!("http://localhost:{app_port}/callback");
        if let Some(query) = uri.query().filter(|query| !query.is_empty()) {
            target.push('?');
            target.push_str(query);
        }
        redirect_response(&target)
    }

    #[cfg(test)]
    pub(crate) fn session_count(&self) -> usize {
        self.lock().sessions.len()
    }

    #[cfg(test)]
    pub(crate) fn backdate(&self, state: &str, age: Duration) {
        if let Some(session) = self.lock().sessions.get_mut(state) {
            session.created_at = Instant::now() - age;
        }
    }
}

fn redirect_response(target: &str) -> Response {
    match HeaderValue::try_from(target) {
        Ok(location) => (
            StatusCode::FOUND,
            [
                (header::LOCATION, location),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
        )
            .into_response(),
        Err(_) => StatusCode::BAD_REQUEST.into_response(),
    }
}

/// Escapes like Go's `html.EscapeString`.
fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('\'', "&#39;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
}

/// Renders the outcome in the popup the user is looking at. `message` carries provider error
/// text, so it is escaped, never interpolated raw.
fn result_page(ok: bool, message: &str) -> Response {
    let (title, icon, color) = if ok {
        ("You're connected", "&#10003;", "#1a7f37")
    } else {
        ("Login failed", "&#10007;", "#b3261e")
    };
    let page = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{title}</title>\n<style>body{{font-family:system-ui,-apple-system,sans-serif;display:flex;align-items:center;justify-content:center;height:100vh;margin:0;background:#f5f5f5}}\n.c{{text-align:center;padding:2rem;background:#fff;border-radius:8px;box-shadow:0 2px 10px rgba(0,0,0,.1);max-width:32rem}}\n.i{{color:{color};font-size:3rem}}h1{{margin:1rem 0;font-size:1.25rem}}p{{color:#666;word-break:break-word}}</style>\n</head><body><div class=\"c\"><div class=\"i\">{icon}</div><h1>{title}</h1><p>{}</p></div></body></html>",
        html_escape(message)
    );
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'",
            ),
        ],
        page,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flows::{
        loopback_routes::routes, pkce_core::PkceExchangeResult, redirect::CODEX_REDIRECT_URI,
    };
    use crate::test_support::test_state;
    use axum::body::Body;
    use axum::http::Request;
    use busbar_api::ApiState;
    use tower::ServiceExt;

    fn noop_exchange() -> ExchangeFn {
        Arc::new(|_code, _session| {
            Box::pin(async {
                Ok(PkceExchangeResult {
                    connection_id: String::new(),
                    name: String::new(),
                    email: String::new(),
                })
            })
        })
    }

    async fn call(proxy: &LoopbackProxy, target: &str) -> (StatusCode, Option<String>, String) {
        let response = proxy.handle(&target.parse::<Uri>().unwrap()).await;
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|value| value.to_str().unwrap().to_owned());
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (
            status,
            location,
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexProxy_strayCallbackKeepsListenerForPendingLogin
    #[tokio::test]
    async fn stray_callback_keeps_listener_for_pending_login() {
        let proxy = LoopbackProxy::new(0);
        proxy
            .start("20130", noop_exchange(), None)
            .await
            .expect("start loopback");
        proxy.register("state-live", "verifier", CODEX_REDIRECT_URI, "");
        let (status, _, _) = call(&proxy, "/auth/callback?code=abc&state=state-stray").await;
        assert_eq!(status, StatusCode::FOUND);
        assert_eq!(
            proxy.lookup("state-live").map(|s| s.status),
            Some("pending")
        );
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let url = format!(
            "http://{}/auth/callback?code=real&state=state-live",
            proxy.addr().unwrap()
        );
        let response = client
            .get(url)
            .send()
            .await
            .expect("pending login's callback still reaches the listener");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        proxy.stop();
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexProxy_sessionLifecycle
    #[test]
    fn session_lifecycle_is_visible_to_the_poller() {
        let proxy = LoopbackProxy::new(0);
        proxy.register("state-1", "verifier-1", CODEX_REDIRECT_URI, "work");
        let session = proxy.lookup("state-1").expect("registered");
        assert_eq!(
            (
                session.code_verifier.as_str(),
                session.redirect_uri.as_str(),
                session.status
            ),
            ("verifier-1", CODEX_REDIRECT_URI, "pending")
        );
        proxy.complete("state-1", "cx-abc", "dev@example.com");
        let session = proxy.lookup("state-1").unwrap();
        assert_eq!(
            (
                session.status,
                session.connection_id.as_str(),
                session.email.as_str()
            ),
            ("done", "cx-abc", "dev@example.com")
        );
        proxy.register("state-2", "verifier-2", CODEX_REDIRECT_URI, "");
        proxy.fail("state-2", "token endpoint said no");
        let session = proxy.lookup("state-2").unwrap();
        assert_eq!(
            (session.status, session.err_msg.as_str()),
            ("error", "token endpoint said no")
        );
        proxy.clear("state-1");
        assert!(proxy.lookup("state-1").is_none());
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexProxy_ignoresIncompleteRegistration
    #[test]
    fn incomplete_registrations_are_ignored() {
        let proxy = LoopbackProxy::new(0);
        proxy.register("", "verifier", CODEX_REDIRECT_URI, "");
        proxy.register("state", "", CODEX_REDIRECT_URI, "");
        assert_eq!(proxy.session_count(), 0);
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexProxy_unknownSessionRedirectsToDashboard
    #[tokio::test]
    async fn unknown_session_redirects_to_dashboard() {
        let proxy = LoopbackProxy::new(0);
        proxy.lock().app_port = "20130".into();
        let (status, location, _) = call(&proxy, "/auth/callback?code=abc&state=other").await;
        assert_eq!(status, StatusCode::FOUND);
        assert_eq!(
            location.as_deref(),
            Some("http://localhost:20130/callback?code=abc&state=other")
        );
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexProxy_rejectsNonCallbackPaths
    #[tokio::test]
    async fn non_callback_paths_are_404() {
        let proxy = LoopbackProxy::new(0);
        proxy.lock().app_port = "20130".into();
        for path in ["/", "/admin", "/auth/callbackX"] {
            assert_eq!(call(&proxy, path).await.0, StatusCode::NOT_FOUND, "{path}");
        }
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexProxy_reportsProviderDenial
    #[tokio::test]
    async fn provider_denial_is_reported_without_exchanging() {
        let proxy = LoopbackProxy::new(0);
        proxy.register("state-1", "v", CODEX_REDIRECT_URI, "");
        proxy.set_handlers(
            Arc::new(|_, _| {
                Box::pin(async {
                    panic!("exchange must not run when the provider denied the request")
                })
            }),
            None,
        );
        let (status, _, body) = call(
            &proxy,
            "/auth/callback?error=access_denied&error_description=User+said+no&state=state-1",
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("User said no"), "{body}");
        assert_eq!(proxy.lookup("state-1").unwrap().status, "error");
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexProxy_escapesProviderErrorInResultPage
    #[tokio::test]
    async fn provider_error_text_is_escaped_in_the_result_page() {
        let proxy = LoopbackProxy::new(0);
        proxy.lock().app_port = "20130".into();
        let target = format!(
            "/auth/callback?error=x&error_description={}",
            urlencoding::encode("<script>alert(1)</script>")
        );
        let (_, _, body) = call(&proxy, &target).await;
        assert!(!body.contains("<script>alert(1)</script>"), "{body}");
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexProxy_stopFailsPendingSessions
    #[test]
    fn stop_fails_pending_sessions_only() {
        let proxy = LoopbackProxy::new(0);
        proxy.register("state-pending", "verifier-1", CODEX_REDIRECT_URI, "");
        proxy.register("state-done", "verifier-2", CODEX_REDIRECT_URI, "");
        proxy.complete("state-done", "cx-abc", "dev@example.com");
        proxy.stop();
        let pending = proxy.lookup("state-pending").expect("kept for the poller");
        assert_eq!(pending.status, "error");
        assert!(!pending.err_msg.is_empty());
        assert_eq!(proxy.lookup("state-done").unwrap().status, "done");
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexProxy_sweepStaleSessions
    #[test]
    fn stale_sessions_are_swept() {
        let proxy = LoopbackProxy::new(0);
        proxy.register("state-old", "verifier", CODEX_REDIRECT_URI, "");
        proxy.backdate("state-old", SESSION_TTL + Duration::from_secs(60));
        proxy.register("state-new", "verifier", CODEX_REDIRECT_URI, "");
        proxy.sweep_stale_sessions();
        assert!(
            proxy.lookup("state-old").is_none(),
            "stale session should be swept"
        );
        assert!(
            proxy.lookup("state-new").is_some(),
            "fresh session should survive"
        );
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestIsAddrInUse
    #[tokio::test]
    async fn only_a_taken_port_reads_as_busy() {
        let first = LoopbackProxy::new(0);
        first.start("1", noop_exchange(), None).await.unwrap();
        let taken = LoopbackProxy::new(first.addr().unwrap().port());
        let error = taken
            .start("1", noop_exchange(), None)
            .await
            .expect_err("port is taken");
        assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
        assert_ne!(
            std::io::Error::other("some other failure").kind(),
            std::io::ErrorKind::AddrInUse
        );
        first.stop();
    }

    async fn dashboard_call(app: Router, uri: &str) -> (StatusCode, String) {
        let response = app
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestHandleCodexStartProxy_validations
    #[tokio::test]
    async fn start_proxy_validates_its_inputs() {
        let (state, _dir) = test_state();
        let redirect = urlencoding::encode(CODEX_REDIRECT_URI).into_owned();
        let dashboard = urlencoding::encode("http://localhost:20130/callback").into_owned();
        for (name, query) in [
            (
                "missing app_port",
                format!("state=s&code_verifier=v&redirect_uri={redirect}"),
            ),
            (
                "missing state",
                format!("app_port=20130&code_verifier=v&redirect_uri={redirect}"),
            ),
            (
                "missing code_verifier",
                format!("app_port=20130&state=s&redirect_uri={redirect}"),
            ),
            (
                "dashboard redirect_uri is refused",
                format!("app_port=20130&state=s&code_verifier=v&redirect_uri={dashboard}"),
            ),
        ] {
            let (status, body) = dashboard_call(
                routes(state.clone()),
                &format!("/api/oauth/codex/start-proxy?{query}"),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {body}");
        }
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestHandleCodexPollStatus_lifecycle
    #[tokio::test]
    async fn poll_status_reports_once_and_never_leaks_the_verifier() {
        let (state, _dir) = test_state();
        let poll = |state: ApiState, query: &'static str| async move {
            dashboard_call(
                routes(state),
                &format!("/api/oauth/chatgpt/poll-status{query}"),
            )
            .await
        };
        assert_eq!(poll(state.clone(), "").await.0, StatusCode::BAD_REQUEST);
        let (status, body) = poll(state.clone(), "?state=nope").await;
        assert!(
            status == StatusCode::OK && body.contains(r#""status":"unknown""#),
            "{body}"
        );
        let chatgpt = crate::flows::loopback_routes::chatgpt_proxy();
        chatgpt.register("poll-1", "secret-verifier", CODEX_REDIRECT_URI, "");
        let (_, body) = poll(state.clone(), "?state=poll-1").await;
        assert!(body.contains(r#""status":"pending""#), "{body}");
        assert!(
            !body.contains("secret-verifier"),
            "poll response leaked the code verifier: {body}"
        );
        chatgpt.complete("poll-1", "cx-1", "dev@example.com");
        let (_, body) = poll(state.clone(), "?state=poll-1").await;
        assert!(
            body.contains(r#""status":"done""#) && body.contains(r#""connectionId":"cx-1""#),
            "{body}"
        );
        let (_, body) = poll(state, "?state=poll-1").await;
        assert!(
            body.contains(r#""status":"unknown""#),
            "settled session is cleared after read: {body}"
        );
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestHandleCodexStopProxy_isIdempotent
    #[tokio::test]
    async fn stop_proxy_is_idempotent() {
        let (state, _dir) = test_state();
        for call_number in 0..2 {
            let (status, body) =
                dashboard_call(routes(state.clone()), "/api/oauth/codex/stop-proxy").await;
            assert!(
                status == StatusCode::OK && body.contains(r#""success":true"#),
                "call {call_number}: {status} {body}"
            );
        }
    }

    // go: internal/handlers/oauth/codex_proxy_test.go::TestCodexLoopback_completesLoginEndToEnd
    #[tokio::test]
    async fn loopback_completes_login_end_to_end() {
        use crate::test_support::{make_id_token, serve};
        use std::sync::Mutex as StdMutex;
        let (state, _dir) = test_state();
        let id_token = make_id_token(&serde_json::json!({
            "email": "dev@example.com",
            "https://api.openai.com/auth": {"chatgpt_account_id": "acct-e2e", "chatgpt_plan_type": "pro"},
        }));
        let form: Arc<StdMutex<HashMap<String, String>>> = Arc::default();
        let seen = Arc::clone(&form);
        let token_server = serve(Router::new().route(
            "/",
            axum::routing::post(move |axum::extract::Form(fields): axum::extract::Form<HashMap<String, String>>| {
                let seen = Arc::clone(&seen);
                let id_token = id_token.clone();
                async move {
                    *seen.lock().unwrap() = fields;
                    format!(r#"{{"access_token":"at-e2e","refresh_token":"rt-e2e","expires_in":3600,"id_token":"{id_token}"}}"#)
                }
            }),
        ))
        .await;
        let proxy = LoopbackProxy::new(0);
        let exchange_state = state.clone();
        proxy
            .start(
                "20130",
                Arc::new(move |code, session| {
                    let state = exchange_state.clone();
                    let token_url = token_server.clone();
                    Box::pin(async move {
                        let mut cfg = crate::flows::pkce_core::pkce_lookup("codex").unwrap();
                        cfg.token_url = token_url;
                        let mut exchange = crate::flows::pkce_core::PkceExchange::new(cfg, "codex");
                        exchange.code = code;
                        exchange.code_verifier = session.code_verifier;
                        exchange.redirect_uri = session.redirect_uri;
                        crate::flows::pkce_core::complete_pkce_exchange(&state, &exchange).await
                    })
                }),
                None,
            )
            .await
            .expect("start loopback");
        proxy.register("state-e2e", "verifier-e2e", CODEX_REDIRECT_URI, "");
        let url = format!(
            "http://{}/auth/callback?code=code-e2e&state=state-e2e",
            proxy.addr().unwrap()
        );
        let response = reqwest::get(url).await.expect("loopback request");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let page = response.text().await.unwrap();
        assert!(page.to_lowercase().contains("connected"), "{page}");
        let form = form.lock().unwrap();
        assert_eq!(
            form.get("redirect_uri").map(String::as_str),
            Some(CODEX_REDIRECT_URI)
        );
        assert_eq!(
            form.get("code_verifier").map(String::as_str),
            Some("verifier-e2e")
        );
        let stored = state.repo.get_provider_connections("codex", false).unwrap();
        assert!(
            stored
                .iter()
                .any(|c| c.data.contains("chatgptAccountId") && c.data.contains("acct-e2e")),
            "stored connection is missing the account id"
        );
        let session = proxy
            .lookup("state-e2e")
            .expect("session kept for the poller");
        assert_eq!(session.status, "done");
        assert_eq!(session.email, "dev@example.com");
        assert!(!session.connection_id.is_empty());
    }
}
