//! Shared HTTP transport with one direct client for local services.

use diagnostics::{Area, Event, Operation, Record, Route};
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use futures::StreamExt;
use llm::transport::{HttpRequest, HttpResponse, Method, StreamResponse, Transport};
use llm::{Error, Result};
use reqwest::header::{HeaderName, HeaderValue, LOCATION};

// Complete replies include speech and public files. A declared length is
// only a hint: enforce the same limit on chunked and decoded responses.
const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;
const MAX_ERROR_BYTES: usize = 64 * 1024;
const ERROR_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REDIRECTS: usize = 10;

/// How connections leave this machine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum Network {
    /// No proxy, whatever the environment or the system settings say.
    Direct,
    /// What the system says: the proxy environment variables, and on macOS and Windows
    /// the proxy in the system settings.
    #[default]
    System,
    /// The proxy given here, for every address its exclusion list does not name.
    Manual(Proxy),
}

/// A proxy chosen by hand.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Proxy {
    /// `http://`, `https://`, `socks5://` or `socks5h://` and an address.
    pub url: String,
    pub username: Option<String>,
    /// Never printed.
    pub password: Option<String>,
    /// Comma-separated hosts, domains (`.corp`), addresses and networks that bypass the
    /// proxy, in the `NO_PROXY` notation.
    pub no_proxy: Option<String>,
}

impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Proxy")
            .field("username", &self.username.is_some())
            .field("password", &self.password.is_some())
            .field("no_proxy", &self.no_proxy.is_some())
            .finish_non_exhaustive()
    }
}

/// Real HTTP over reqwest with the platform TLS stack.
#[derive(Clone)]
pub struct Http {
    /// Behind a lock so a change of network applies to every clone at once.
    client: Arc<RwLock<(reqwest::Client, Route)>>,
    logs: Option<std::path::PathBuf>,
    /// For addresses on this computer (a local model server). No proxy can reach this
    /// machine's loopback, and the system proxy's own exclusion list is not read, so these
    /// always go direct whatever the network choice.
    local: reqwest::Client,
}

impl fmt::Debug for Http {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Http")
    }
}

/// The client for a network choice.
fn build(network: &Network) -> Result<(reqwest::Client, Route)> {
    let builder = reqwest::Client::builder()
        // Sites that serve public files (avatars) expect a client that names itself.
        .user_agent(concat!(
            "sermo/",
            env!("CARGO_PKG_VERSION"),
            " (+https://github.com/alkalimc/sermo-chat)"
        ))
        // A redirect must not forward provider headers or replay a private
        // prompt. Public file downloads follow redirects explicitly below.
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(30))
        // Between chunks, not for the whole call: a thinking model can be silent for
        // minutes before its first byte.
        .read_timeout(Duration::from_secs(600));
    let (builder, route) = match network {
        // A client picks up the proxy environment variables on its own; asking for no
        // proxy is what turns that off.
        Network::Direct => (builder.no_proxy(), Route::Direct),
        Network::System => (builder, Route::System),
        Network::Manual(p) => {
            // The message never carries the address: it may hold a login.
            let bad = |_| Error::Invalid("the proxy address is not valid".into());
            let mut proxy = reqwest::Proxy::all(p.url.trim()).map_err(bad)?;
            if let Some(user) = p.username.as_deref().filter(|u| !u.is_empty()) {
                proxy = proxy.basic_auth(user, p.password.as_deref().unwrap_or_default());
            }
            proxy = proxy.no_proxy(
                p.no_proxy
                    .as_deref()
                    .and_then(reqwest::NoProxy::from_string),
            );
            // Adding a proxy also turns the system's off, so the exclusion list means
            // "go direct" and not "go to the system proxy".
            (builder.proxy(proxy), Route::Manual)
        }
    };
    builder
        .build()
        .map(|c| (c, route))
        .map_err(|e| Error::Transport(e.without_url().to_string()))
}

impl Http {
    /// Follows the system's proxy settings.
    pub fn new() -> Result<Self> {
        Self::with_network(&Network::default())
    }

    pub(crate) fn with_network(network: &Network) -> Result<Self> {
        Ok(Self {
            client: Arc::new(RwLock::new(build(network)?)),
            logs: None,
            local: build(&Network::Direct)?.0,
        })
    }

    pub(crate) fn set_network(&self, network: &Network) -> Result<()> {
        let next = build(network)?;
        *self.client.write().unwrap_or_else(|e| e.into_inner()) = next;
        Ok(())
    }

    pub(crate) fn with_logs(mut self, logs: Option<std::path::PathBuf>) -> Self {
        self.logs = logs;
        self
    }

    fn client_for(&self, url: &reqwest::Url) -> (reqwest::Client, Route) {
        if is_local(url) {
            (self.local.clone(), Route::Loopback)
        } else {
            self.client
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
        }
    }

    // A response (even 401, 404 or 405) establishes connectivity. Never send
    // credentials, a gateway path or query, or follow a redirect for a probe.
    pub(crate) async fn reachable(&self, base_url: &str) -> bool {
        let Some(url) = http_url(base_url) else {
            return false;
        };
        let Ok(origin) = reqwest::Url::parse(&url.origin().ascii_serialization()) else {
            return false;
        };
        let (client, route) = self.client_for(&origin);
        let probe = client.head(origin).timeout(Duration::from_secs(4));
        self.headers(probe, route, Operation::HttpProbe)
            .await
            .is_ok_and(|r| r.status().as_u16() != 407)
    }

    async fn headers(
        &self,
        request: reqwest::RequestBuilder,
        route: Route,
        op: Operation,
    ) -> Result<reqwest::Response> {
        let started = Instant::now();
        let result = request.send().await;
        if let Some(dir) = &self.logs {
            let status = result.as_ref().ok().map(|r| r.status().as_u16());
            let elapsed = started.elapsed().as_millis() as u64;
            // Skip fast cache fills so avatars cannot displace a failing turn.
            if !matches!(op, Operation::HttpGet)
                || elapsed >= 500
                || !matches!(status, Some(200..=399))
            {
                let event = match &result {
                    Err(e) if e.is_timeout() => Event::TimedOut,
                    Err(e) if e.is_connect() => Event::ConnectFailed,
                    Err(_) => Event::HeadersFailed,
                    Ok(_) if status == Some(429) => Event::RateLimited,
                    Ok(_) if matches!(op, Operation::HttpProbe) && status != Some(407) => {
                        Event::Completed
                    }
                    Ok(_) if matches!(status, Some(400..)) => Event::Endpoint,
                    Ok(_) => Event::Completed,
                };
                let at = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap_or_default();
                let mut row = Record::new(at.as_millis() as i64, Area::Endpoint, event);
                row.operation = Some(op);
                row.route = Some(route);
                row.http_status = status;
                row.elapsed_ms = Some(elapsed);
                diagnostics::record(dir, row);
            }
        }
        result.map_err(transport_error)
    }

    async fn start(&self, req: HttpRequest) -> Result<reqwest::Response> {
        let url =
            http_url(&req.url).ok_or_else(|| Error::Invalid("invalid HTTP address".into()))?;
        let public = req.method == Method::Get
            && req.headers.is_empty()
            && url.username().is_empty()
            && url.password().is_none();
        let (client, route) = self.client_for(&url);
        let op = match req.method {
            Method::Get => Operation::HttpGet,
            Method::Post => Operation::HttpPost,
        };
        let mut request = match req.method {
            Method::Get => client.get(url),
            Method::Post => client.post(url).body(req.body),
        };
        for (name, value) in req.headers {
            let name = HeaderName::try_from(name)
                .map_err(|_| Error::Invalid("invalid HTTP header name".into()))?;
            let mut value = HeaderValue::try_from(value)
                .map_err(|_| Error::Invalid("invalid HTTP header value".into()))?;
            // Custom key headers need the same protection as Authorization.
            value.set_sensitive(true);
            request = request.header(name, value);
        }
        let mut response = self.headers(request, route, op).await?;
        if !public {
            return Ok(response);
        }
        for _ in 0..MAX_REDIRECTS {
            let Some(url) = redirect_target(&response)? else {
                return Ok(response);
            };
            // Resolve proxy bypass for each hop. No headers are copied across.
            let (client, route) = self.client_for(&url);
            response = self
                .headers(client.get(url), route, Operation::HttpGet)
                .await?;
        }
        if redirect_target(&response)?.is_some() {
            return Err(Error::Invalid("too many HTTP redirects".into()));
        }
        Ok(response)
    }
}

fn redirect_target(response: &reqwest::Response) -> Result<Option<reqwest::Url>> {
    if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        return Ok(None);
    }
    let Some(location) = response.headers().get(LOCATION) else {
        return Ok(None);
    };
    let from = response.url();
    let to = location
        .to_str()
        .ok()
        .and_then(|target| from.join(target).ok())
        .filter(|to| {
            matches!(to.scheme(), "http" | "https")
                && (from.scheme() != "https" || to.scheme() == "https")
                && to.username().is_empty()
                && to.password().is_none()
        })
        .ok_or_else(|| Error::Invalid("invalid HTTP redirect".into()))?;
    Ok(Some(to))
}

fn transport_error(err: reqwest::Error) -> Error {
    Error::Transport(err.without_url().to_string())
}

async fn read_body(mut response: reqwest::Response) -> Result<Vec<u8>> {
    if !response.status().is_success() {
        // Preserve the status (and hence retry policy) even if an intermediary
        // stalls, truncates its error page or streams a large response.
        let mut preview = Vec::new();
        let _ = tokio::time::timeout(ERROR_TIMEOUT, async {
            while let Ok(Some(chunk)) = response.chunk().await {
                let count = chunk.len().min(MAX_ERROR_BYTES - preview.len());
                preview.extend_from_slice(&chunk[..count]);
                if preview.len() == MAX_ERROR_BYTES {
                    break;
                }
            }
        })
        .await;
        return Ok(preview);
    }

    let too_large = || Error::Decode("HTTP response exceeds 64 MiB".into());
    if response
        .content_length()
        .is_some_and(|n| n > MAX_BODY_BYTES as u64)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if chunk.len() > MAX_BODY_BYTES - body.len() {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[async_trait]
impl Transport for Http {
    async fn send(&self, req: HttpRequest) -> Result<HttpResponse> {
        let resp = self.start(req).await?;
        let status = resp.status().as_u16();
        let retry_after = retry_after(&resp);
        Ok(HttpResponse {
            status,
            body: read_body(resp).await?,
            retry_after,
        })
    }

    async fn open(&self, req: HttpRequest) -> Result<StreamResponse> {
        let resp = self.start(req).await?;
        let status = resp.status().as_u16();
        let retry_after = retry_after(&resp);
        let chunks = if resp.status().is_success() {
            futures::stream::try_unfold(resp, |mut resp| async move {
                let chunk = resp.chunk().await.map_err(transport_error)?;
                Ok(chunk.map(|bytes| (bytes.to_vec(), resp)))
            })
            .boxed()
        } else {
            futures::stream::iter([read_body(resp).await]).boxed()
        };
        Ok(StreamResponse {
            status,
            chunks,
            retry_after,
        })
    }
}

/// Proxy bypass, transport and reachability use the same URL parser.
fn http_url(url: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(url).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

fn host(url: &reqwest::Url) -> Option<&str> {
    // Strip URL brackets before giving IPv6 literals to the TCP resolver.
    Some(
        url.host_str()?
            .trim_start_matches('[')
            .trim_end_matches(']'),
    )
}

#[cfg(test)]
fn is_loopback(url: &str) -> bool {
    http_url(url).as_ref().is_some_and(is_local)
}

fn is_local(url: &reqwest::Url) -> bool {
    host(url).is_some_and(api::endpoints::loopback_host)
}

/// `Retry-After` in seconds. The date form is not read: the delay it would give is not
/// worth a date parser here.
fn retry_after(resp: &reqwest::Response) -> Option<u64> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A server on this machine that answers one request with `body` and sends back the
    /// request line it saw. Nothing leaves the loopback interface.
    async fn serve(body: &'static str) -> (u16, tokio::task::JoinHandle<String>) {
        serve_reply(format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        ))
        .await
    }

    async fn serve_reply(reply: String) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = conn.read(&mut buf).await.unwrap();
            let head = String::from_utf8_lossy(&buf[..n]).into_owned();
            conn.write_all(reply.as_bytes()).await.unwrap();
            head
        });
        (port, seen)
    }

    fn get(url: String) -> HttpRequest {
        HttpRequest {
            method: Method::Get,
            url,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn manual(port: u16, no_proxy: Option<&str>) -> Network {
        Network::Manual(Proxy {
            url: format!("http://127.0.0.1:{port}"),
            username: Some("me".into()),
            password: Some("hunter2".into()),
            no_proxy: no_proxy.map(str::to_owned),
        })
    }

    #[tokio::test]
    async fn redirects_are_only_followed_for_public_files() {
        let http = Http::with_network(&Network::Direct).unwrap();
        for (method, with_key) in [
            (Method::Get, true),
            (Method::Post, false),
            (Method::Get, false),
        ] {
            let (target, seen) = serve("asset").await;
            let (port, redirect) = serve_reply(format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{target}/file\r\nContent-Length: 0\r\n\r\n"
            )).await;
            let mut request = get(format!("http://127.0.0.1:{port}/request"));
            request.method = method;
            if method == Method::Post {
                request.body = b"private prompt".to_vec();
            }
            if with_key {
                request
                    .headers
                    .push(("x-api-key".into(), "test-only".into()));
            }
            let reply = http.send(request).await.unwrap();
            redirect.await.unwrap();
            if with_key || method == Method::Post {
                assert_eq!(reply.status, 307);
                assert!(!seen.is_finished());
                seen.abort();
            } else {
                assert_eq!(reply.body, b"asset");
                assert!(seen.await.unwrap().starts_with("GET /file HTTP/1.1"));
            }
        }
    }

    #[tokio::test]
    async fn whole_replies_reject_an_excessive_length_before_reading_the_body() {
        let http = Http::with_network(&Network::Direct).unwrap();
        let (port, seen) = serve_reply(format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        ))
        .await;
        let error = http
            .send(get(format!("http://127.0.0.1:{port}/")))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Decode(_)));
        assert!(!error.retryable());
        seen.await.unwrap();
    }

    #[tokio::test]
    async fn error_previews_are_bounded_and_truncation_preserves_retry_policy() {
        let http = Http::with_network(&Network::Direct).unwrap();
        let body = "x".repeat(MAX_ERROR_BYTES + 1);
        let (port, seen) = serve_reply(format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        ))
        .await;
        let reply = http
            .send(get(format!("http://127.0.0.1:{port}/")))
            .await
            .unwrap();
        assert_eq!(reply.status, 400);
        assert_eq!(reply.body.len(), MAX_ERROR_BYTES);
        seen.await.unwrap();

        let (port, seen) = serve_reply(
            "HTTP/1.1 429 Busy\r\nRetry-After: 3600\r\nContent-Length: 10\r\n\r\ncut".into(),
        )
        .await;
        let mut reply = http
            .open(get(format!("http://127.0.0.1:{port}/")))
            .await
            .unwrap();
        assert_eq!(reply.status, 429);
        assert_eq!(reply.retry_after, Some(3600));
        assert_eq!(reply.chunks.next().await.unwrap().unwrap(), b"cut");
        assert!(reply.chunks.next().await.is_none());
        seen.await.unwrap();
    }

    #[tokio::test]
    async fn stalled_error_pages_cannot_delay_a_failure_for_the_model_read_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut conn, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 4096];
            let _ = conn.read(&mut buffer).await.unwrap();
            conn.write_all(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 99\r\n\r\nbad")
                .await
                .unwrap();
            std::future::pending::<()>().await;
        });
        let http = Http::with_network(&Network::Direct).unwrap();
        let response = tokio::time::timeout(
            ERROR_TIMEOUT + Duration::from_secs(5),
            http.send(get(format!("http://{address}/"))),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!((response.status, response.body), (401, b"bad".to_vec()));
        server.abort();
    }

    #[tokio::test]
    async fn a_broken_success_stream_reports_its_failure_once() {
        let http = Http::with_network(&Network::Direct).unwrap();
        let (port, seen) = serve_reply("HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n".into()).await;
        let mut reply = http
            .open(get(format!("http://127.0.0.1:{port}/")))
            .await
            .unwrap();
        assert!(matches!(
            reply.chunks.next().await,
            Some(Err(Error::Transport(_)))
        ));
        assert!(reply.chunks.next().await.is_none());
        seen.await.unwrap();
    }

    #[tokio::test]
    async fn a_manual_proxy_receives_the_request_with_its_login() {
        let (port, seen) = serve("via proxy").await;
        let http = Http::with_network(&manual(port, None)).unwrap();
        // The host does not exist: only the proxy can have answered.
        let reply = http
            .send(get("http://models.invalid/v1/models".into()))
            .await
            .unwrap();
        assert_eq!(reply.body, b"via proxy");
        let head = seen.await.unwrap().to_lowercase();
        assert!(head.starts_with("get http://models.invalid/v1/models http/1.1"));
        // "me:hunter2" in base64.
        assert!(head.contains("proxy-authorization: basic bwu6ahvudgvymg=="));
    }

    #[tokio::test]
    async fn the_exclusion_list_goes_direct_and_not_to_the_system_proxy() {
        let (proxy, never) = serve("via proxy").await;
        let (target, seen) = serve("direct").await;
        let http = Http::with_network(&manual(proxy, Some("127.0.0.1"))).unwrap();
        let reply = http
            .send(get(format!("http://127.0.0.1:{target}/x")))
            .await
            .unwrap();
        assert_eq!(reply.body, b"direct");
        // Origin form: the target saw a request for itself, not one meant for a proxy.
        assert!(seen.await.unwrap().starts_with("GET /x HTTP/1.1"));
        never.abort();
    }

    #[tokio::test]
    async fn this_computer_goes_direct_even_through_a_proxy_with_no_exclusions() {
        let (proxy, never) = serve("via proxy").await;
        let (target, seen) = serve("direct").await;
        let http = Http::with_network(&manual(proxy, None)).unwrap();
        let reply = http
            .send(get(format!("http://127.0.0.1:{target}/v1/chat")))
            .await
            .unwrap();
        assert_eq!(reply.body, b"direct");
        assert!(seen.await.unwrap().starts_with("GET /v1/chat HTTP/1.1"));
        never.abort();
    }

    // Use a child process so proxy variables cannot race other tests.
    #[test]
    fn system_proxy_is_shared_by_probes_and_requests() {
        const CHILD: &str = "SERMO_TEST_PROXY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    let dir = std::env::temp_dir()
                        .join(format!("sermo-test-proxy-{}", std::process::id()))
                        .join("logs");
                    std::fs::create_dir(dir.parent().unwrap()).unwrap();
                    let http = Http::new().unwrap().with_logs(Some(dir.clone()));
                    assert!(
                        http.reachable(
                            "http://user:secret@unresolved.invalid:8080/private?key=hidden"
                        )
                        .await
                    );
                    assert_eq!(
                        http.send(get("http://unresolved.invalid/models".into()))
                            .await
                            .unwrap()
                            .status,
                        200
                    );
                    assert!(!http.reachable("http://unresolved.invalid/v1").await);
                    let rows = diagnostics::recent(&dir);
                    assert_eq!(rows.len(), 2);
                    assert!(matches!(rows[0].route, Some(Route::System)));
                    assert_eq!(rows[0].http_status, Some(407));
                    assert!(matches!(rows[0].event, Event::Endpoint));
                    assert_eq!(rows[1].http_status, Some(405));
                    let raw = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
                    for private in ["secret", "hidden", "unresolved", "private"] {
                        assert!(!raw.contains(private));
                    }
                    std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
                    http.set_network(&Network::Direct).unwrap();
                    assert!(matches!(
                        http.client_for(&http_url("http://unresolved.invalid").unwrap())
                            .1,
                        Route::Direct
                    ));
                });
            return;
        }
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let proxy = format!("http://{}", server.local_addr().unwrap());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        for key in [
            "no_proxy",
            "NO_PROXY",
            "all_proxy",
            "ALL_PROXY",
            "REQUEST_METHOD",
        ] {
            child.env_remove(key);
        }
        let proxy_task = std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            for (request, status) in [
                (
                    "HEAD http://unresolved.invalid:8080/ ",
                    "405 Method Not Allowed",
                ),
                ("GET http://unresolved.invalid/models ", "200 OK"),
                (
                    "HEAD http://unresolved.invalid/ ",
                    "407 Proxy Authentication Required",
                ),
            ] {
                let (mut conn, _) = server.accept().unwrap();
                conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(&conn);
                let mut raw = String::new();
                while !raw.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut raw).unwrap() > 0);
                }
                assert!(
                    raw.starts_with(request)
                        && !raw.contains("secret")
                        && !raw.contains("hidden")
                        && !raw.to_lowercase().contains("authorization")
                );
                write!(
                    conn,
                    "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            }
        });
        assert!(
            child
                .arg("system_proxy_is_shared_by_probes_and_requests")
                .env(CHILD, "1")
                .env("http_proxy", &proxy)
                .env("HTTP_PROXY", proxy)
                .status()
                .unwrap()
                .success()
        );
        proxy_task.join().unwrap();
    }

    #[test]
    fn loopback_addresses_are_recognised() {
        for url in [
            "http://localhost:8083/v1",
            "http://LOCALHOST./v1",
            "http://api.localhost/v1",
            "http://127.0.0.1:1/",
            "http://127.8.9.10/",
            "http://[::1]:8083/v1",
            "http://[::ffff:127.0.0.1]:8083/v1",
        ] {
            assert!(is_loopback(url), "{url}");
        }
        for url in [
            "https://api.example.com/v1",
            "http://localhost.example.com/",
            "http://10.0.0.1/",
            "http://[::2]/",
            "not a url",
        ] {
            assert!(!is_loopback(url), "{url}");
        }
    }

    #[tokio::test]
    async fn a_change_of_network_applies_to_clones_already_made() {
        let (port, seen) = serve("via proxy").await;
        let http = Http::with_network(&Network::Direct).unwrap();
        let clone = http.clone();
        http.set_network(&manual(port, None)).unwrap();
        let reply = clone
            .send(get("http://models.invalid/".into()))
            .await
            .unwrap();
        assert_eq!(reply.body, b"via proxy");
        seen.await.unwrap();
    }

    #[test]
    fn a_bad_proxy_is_refused_without_repeating_its_address() {
        let bad = Network::Manual(Proxy {
            url: "not a url with secret".into(),
            username: None,
            password: None,
            no_proxy: None,
        });
        let e = Http::with_network(&bad).unwrap_err().to_string();
        assert!(!e.contains("secret"), "{e}");
    }

    #[test]
    fn logins_are_hidden_when_a_proxy_is_printed() {
        let Network::Manual(mut proxy) = manual(1, None) else {
            panic!()
        };
        for address in [
            "http://me:hunter2@proxy.example:8080/path",
            "invalid?token=hunter2",
        ] {
            proxy.url = address.into();
            assert!(!format!("{proxy:?}").contains("hunter2"));
        }
    }
}
