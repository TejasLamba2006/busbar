//! Outbound probe seam shared by the vendor key validators.
//!
//! Go's `validateProbeDo` is a package variable tests replace; here every probe goes through
//! [`probe_do`] and tests install a per-thread stub (`stub` module) instead of dialling out.

use std::{collections::HashMap, time::Duration};

pub(super) type Headers = HashMap<String, String>;
/// `(status, truncated body)` or the transport error text.
pub(super) type ProbeResult = Result<(u16, Vec<u8>), String>;

const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_BODY: usize = 1 << 20;

pub(super) fn headers<const N: usize>(pairs: [(&str, &str); N]) -> Headers {
    pairs
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

/// Adds the default client identity unless the caller named one in any casing.
///
/// Cloudflare-fronted catalogues answer an unset User-Agent with a 403 challenge.
pub(super) fn with_default_user_agent(mut headers: Headers) -> Headers {
    if !headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("user-agent"))
    {
        headers.insert(
            "User-Agent".into(),
            busbar_policy::constants::DEFAULT_CLIENT_USER_AGENT.into(),
        );
    }
    headers
}

tokio::task_local! {
    /// Edge relay of the connection under test; every probe call made inside goes through it.
    static RELAY: String;
}

/// Runs `probe` with its calls sent through `relay`, or directly without one.
pub(super) async fn through_relay<F: Future>(relay: Option<String>, probe: F) -> F::Output {
    match relay {
        Some(relay) => RELAY.scope(relay, probe).await,
        None => probe.await,
    }
}

/// Sends one probe request, through the relay of the connection under test when it has one.
pub(super) async fn send_probe(
    client: &reqwest::Client,
    request: reqwest::RequestBuilder,
) -> Result<reqwest::Response, String> {
    let mut request = request.build().map_err(|err| err.to_string())?;
    if let Ok(relay) = RELAY.try_with(String::clone) {
        let (url, headers) = busbar_chat::egress_client::relay_hop(&relay, request.url().as_str())?;
        *request.url_mut() = url;
        for (name, value) in headers {
            request.headers_mut().insert(name, value);
        }
    }
    client.execute(request).await.map_err(|err| err.to_string())
}

pub(super) async fn probe_do(
    client: &reqwest::Client,
    method: &str,
    url: &str,
    headers: Headers,
    body: Option<Vec<u8>>,
) -> ProbeResult {
    #[cfg(test)]
    if let Some(result) = stub::intercept(method, url, &headers, body.as_deref()) {
        return result;
    }
    let method = reqwest::Method::from_bytes(method.as_bytes()).map_err(|err| err.to_string())?;
    let mut request = client.request(method, url).timeout(PROBE_TIMEOUT);
    for (name, value) in with_default_user_agent(headers) {
        request = request.header(name, value);
    }
    if let Some(body) = body.filter(|body| !body.is_empty()) {
        request = request.body(body);
    }
    let mut response = send_probe(client, request).await?;
    let status = response.status().as_u16();
    let mut out = Vec::new();
    while out.len() < MAX_BODY {
        match response.chunk().await {
            Ok(Some(chunk)) => out.extend_from_slice(&chunk),
            Ok(None) => break,
            Err(err) => return Err(err.to_string()),
        }
    }
    out.truncate(MAX_BODY);
    Ok((status, out))
}

#[cfg(test)]
pub(super) mod stub {
    use std::{cell::RefCell, collections::HashMap, rc::Rc};

    use super::{Headers, ProbeResult};

    /// One recorded probe. Header names are lowercased so lookups ignore casing like Go's `http.Header`.
    #[derive(Clone, Debug)]
    pub(in crate::providers) struct Captured {
        pub method: String,
        pub url: String,
        pub headers: HashMap<String, String>,
        pub body: String,
    }

    impl Captured {
        pub fn header(&self, name: &str) -> &str {
            self.headers
                .get(&name.to_ascii_lowercase())
                .map_or("", String::as_str)
        }
    }

    type Respond = Rc<dyn Fn(usize, &Captured) -> ProbeResult>;

    struct Active {
        respond: Respond,
        calls: Rc<RefCell<Vec<Captured>>>,
    }

    thread_local! {
        static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
    }

    pub(in crate::providers) struct Guard {
        calls: Rc<RefCell<Vec<Captured>>>,
    }

    impl Guard {
        pub fn calls(&self) -> Vec<Captured> {
            self.calls.borrow().clone()
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            ACTIVE.with(|active| *active.borrow_mut() = None);
        }
    }

    /// Replaces the probe transport for the current test thread until the guard drops.
    pub(in crate::providers) fn with_probe_stub(
        respond: impl Fn(usize, &Captured) -> ProbeResult + 'static,
    ) -> Guard {
        let calls = Rc::new(RefCell::new(Vec::new()));
        ACTIVE.with(|active| {
            *active.borrow_mut() = Some(Active {
                respond: Rc::new(respond),
                calls: calls.clone(),
            });
        });
        Guard { calls }
    }

    /// Answers every probe with the given statuses in order, reusing the last one once exhausted.
    pub(in crate::providers) fn static_probe_stub(statuses: &[u16]) -> Guard {
        let statuses = statuses.to_vec();
        with_probe_stub(move |call, _| Ok((statuses[call.min(statuses.len() - 1)], Vec::new())))
    }

    pub(super) fn intercept(
        method: &str,
        url: &str,
        headers: &Headers,
        body: Option<&[u8]>,
    ) -> Option<ProbeResult> {
        let (respond, calls) = ACTIVE.with(|active| {
            active
                .borrow()
                .as_ref()
                .map(|active| (active.respond.clone(), active.calls.clone()))
        })?;
        let captured = Captured {
            method: method.to_owned(),
            url: url.to_owned(),
            headers: headers
                .iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
                .collect(),
            body: body
                .map(|body| String::from_utf8_lossy(body).into_owned())
                .unwrap_or_default(),
        };
        let index = {
            let mut calls = calls.borrow_mut();
            calls.push(captured.clone());
            calls.len() - 1
        };
        Some(respond(index, &captured))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // go: internal/handlers/dashboard/probe_user_agent_test.go::TestProbePathsSendNonDefaultUserAgent
    #[tokio::test]
    async fn probe_uses_default_user_agent_on_outbound_request() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, received) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut request = vec![0; 4096];
            let count = stream.read(&mut request).await.unwrap();
            let headers = String::from_utf8_lossy(&request[..count]);
            let user_agent = headers.lines().find_map(|line| line.split_once(':').filter(|(name, _)| name.eq_ignore_ascii_case("user-agent")).map(|(_, value)| value.trim().to_owned())).unwrap_or_default();
            sent.send(user_agent).unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"data\":[]}").await.unwrap();
        });
        let client = reqwest::Client::new();
        let (status, _) = probe_do(&client, "GET", &format!("http://{address}/"), headers([("Authorization", "Bearer k")]), None).await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(received.await.unwrap(), busbar_policy::constants::DEFAULT_CLIENT_USER_AGENT);
    }

    // go: internal/handlers/dashboard/probe_user_agent_test.go::TestValidateProbeDoKeepsCallerUserAgent
    #[tokio::test]
    async fn probe_preserves_caller_user_agent() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (sent, received) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut request = vec![0; 4096];
            let count = stream.read(&mut request).await.unwrap();
            let headers = String::from_utf8_lossy(&request[..count]);
            let user_agent = headers.lines().find_map(|line| line.split_once(':').filter(|(name, _)| name.eq_ignore_ascii_case("user-agent")).map(|(_, value)| value.trim().to_owned())).unwrap_or_default();
            sent.send(user_agent).unwrap();
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
        let client = reqwest::Client::new();
        let (status, _) = probe_do(&client, "GET", &format!("http://{address}/"), headers([("User-Agent", "antigravity/cli/1.5.1")]), None).await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(received.await.unwrap(), "antigravity/cli/1.5.1");
    }

    // go: internal/handlerutil/useragent_test.go::TestWithDefaultUserAgentDoesNotMutateInput
    #[test]
    fn default_user_agent_addition_does_not_mutate_headers() {
        let headers = HashMap::from([(String::from("Authorization"), String::from("Bearer k"))]);
        let result = with_default_user_agent(headers.clone());
        assert_eq!(result.get("Authorization").map(String::as_str), Some("Bearer k"));
        assert!(!headers.keys().any(|name| name.eq_ignore_ascii_case("user-agent")));
        assert_eq!(
            result.get("User-Agent").map(String::as_str),
            Some(busbar_policy::constants::DEFAULT_CLIENT_USER_AGENT)
        );
    }

    // go: internal/handlerutil/useragent_test.go::TestWithDefaultUserAgentReturnsInputWhenSet
    #[test]
    fn default_user_agent_preserves_existing_identity() {
        let headers = HashMap::from([(String::from("User-Agent"), String::from("node"))]);
        let result = with_default_user_agent(headers);
        assert_eq!(result.len(), 1);
        assert_eq!(result.get("User-Agent").map(String::as_str), Some("node"));
    }
}
