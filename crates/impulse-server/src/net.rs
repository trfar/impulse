//! HTTP abstraction. The protocol layer builds [`Request`] structs; the caller
//! injects a [`Net`] implementation. This keeps the whole crate testable with
//! canned responses and zero network (chilpa's pattern).

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use futures_util::StreamExt as _;

use crate::error::NetError;

/// A stream of response body chunks, as produced by a streaming [`Net::stream`].
/// Boxed and `'static` so the [`Net`] trait stays object-safe. Items are the
/// raw bytes of the body; the audio path drains these into a bounded buffer so
/// the whole file is never resident.
pub type ChunkStream = Pin<Box<dyn Stream<Item = Result<Bytes, NetError>> + Send + 'static>>;

/// An HTTP method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

/// A fully-formed HTTP request the [`Net`] implementation should send.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: Method::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn post(url: impl Into<String>) -> Self {
        Self {
            method: Method::Post,
            url: url.into(),
            headers: Vec::new(),
            body: None,
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn with_json_body(mut self, json: &str) -> Self {
        self.body = Some(json.as_bytes().to_vec());
        self.headers
            .push(("Content-Type".into(), "application/json".into()));
        self
    }
}

/// An HTTP response.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    /// Parse the body as JSON.
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> Result<T, NetError> {
        serde_json::from_slice(&self.body).map_err(|e| NetError::Decode(e.to_string()))
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// The injectable network boundary. Production uses [`ReqwestNet`]; tests use
/// a canned-response fake. The future is boxed so the trait stays object-safe
/// without pulling in `async_trait`.
pub trait Net: Send + Sync {
    fn send(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Reply, NetError>> + Send + '_>>;

    /// Stream a response body chunk by chunk instead of buffering it whole
    /// (the audio path). Implementations verify the response status *before*
    /// yielding the first chunk, so an error status surfaces as `Err` here
    /// rather than mid-stream.
    fn stream(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<ChunkStream, NetError>> + Send + '_>>;
}

/// Production [`Net`] backed by reqwest (rustls TLS).
pub struct ReqwestNet {
    client: reqwest::Client,
    /// Total cap for ordinary JSON requests (auth, albums, artists, images).
    request_timeout: Duration,
    /// Cap on waiting for the response headers of a streamed request.
    stream_header_timeout: Duration,
}

// Timeout rationale: a hung or half-dead server (e.g. a tailscale peer that
// accepts the TCP connection but never answers, or one that stalls mid-track)
// must never wedge playback or the UI thread forever. Audio streams are
// long-lived, so the body uses an idle (per-read) timeout rather than a total
// deadline; `connect_timeout` only covers TCP/TLS setup and cannot catch a
// server that connects but never sends headers, hence the separate header cap.
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_STREAM_HEADER_TIMEOUT: Duration = Duration::from_secs(30);

/// Render a reqwest error together with its source chain. The top-level
/// `Display` is often just "builder error"; the actual cause (e.g. "URL scheme
/// is not allowed", "relative URL without a base") lives in `source()`. Without
/// this, a malformed server URL surfaces as an opaque one-word error.
fn transport_msg(e: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(cause) = src {
        s.push_str(": ");
        s.push_str(&cause.to_string());
        src = cause.source();
    }
    s
}

impl ReqwestNet {
    pub fn new() -> Result<Self, NetError> {
        Self::build(
            DEFAULT_CONNECT_TIMEOUT,
            DEFAULT_REQUEST_TIMEOUT,
            DEFAULT_STREAM_IDLE_TIMEOUT,
            DEFAULT_STREAM_HEADER_TIMEOUT,
        )
    }

    #[cfg(test)]
    fn with_timeouts(
        connect: Duration,
        request: Duration,
        read_idle: Duration,
        stream_header: Duration,
    ) -> Result<Self, NetError> {
        Self::build(connect, request, read_idle, stream_header)
    }

    fn build(
        connect: Duration,
        request: Duration,
        read_idle: Duration,
        stream_header: Duration,
    ) -> Result<Self, NetError> {
        let client = reqwest::Client::builder()
            .connect_timeout(connect)
            .read_timeout(read_idle)
            .build()
            .map_err(|e| NetError::Transport(transport_msg(&e)))?;
        Ok(Self {
            client,
            request_timeout: request,
            stream_header_timeout: stream_header,
        })
    }
}

impl Default for ReqwestNet {
    fn default() -> Self {
        Self::new().expect("reqwest client builds")
    }
}

impl Net for ReqwestNet {
    fn send(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Reply, NetError>> + Send + '_>> {
        // Clone the client (cheap Arc) and copy the timeout so the future
        // owns everything and is not tied to the `&self` borrow.
        let client = self.client.clone();
        let request_timeout = self.request_timeout;
        Box::pin(async move {
            let method = match request.method {
                Method::Get => reqwest::Method::GET,
                Method::Post => reqwest::Method::POST,
                Method::Delete => reqwest::Method::DELETE,
            };
            let mut builder = client
                .request(method, &request.url)
                .timeout(request_timeout);
            for (name, value) in &request.headers {
                builder = builder.header(name.clone(), value.clone());
            }
            if let Some(body) = request.body {
                builder = builder.body(body);
            }
            let response = builder
                .send()
                .await
                .map_err(|e| NetError::Transport(transport_msg(&e)))?;
            let status = response.status().as_u16();
            let headers = response
                .headers()
                .iter()
                .map(|(k, v)| {
                    (
                        k.as_str().to_string(),
                        v.to_str().unwrap_or_default().to_string(),
                    )
                })
                .collect();
            let body = response
                .bytes()
                .await
                .map_err(|e| NetError::Transport(transport_msg(&e)))?
                .to_vec();
            Ok(Reply {
                status,
                headers,
                body,
            })
        })
    }

    fn stream(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<ChunkStream, NetError>> + Send + '_>> {
        let client = self.client.clone();
        let header_timeout = self.stream_header_timeout;
        Box::pin(async move {
            let method = match request.method {
                Method::Get => reqwest::Method::GET,
                Method::Post => reqwest::Method::POST,
                Method::Delete => reqwest::Method::DELETE,
            };
            let mut builder = client.request(method, &request.url);
            for (name, value) in &request.headers {
                builder = builder.header(name.clone(), value.clone());
            }
            // `connect_timeout` only covers TCP/TLS setup: a server that
            // accepts the connection but never sends response headers would
            // otherwise wedge stream warmup forever. Cap the wait explicitly.
            // The body itself is covered by the client's idle read timeout.
            let response = match tokio::time::timeout(header_timeout, builder.send()).await {
                Ok(result) => result.map_err(|e| NetError::Transport(transport_msg(&e)))?,
                Err(_) => {
                    return Err(NetError::Transport(format!(
                        "timed out after {header_timeout:?} waiting for response headers"
                    )))
                }
            };
            let status = response.status();
            if !status.is_success() {
                // Best-effort: drain a little of the error body for context.
                let detail = response
                    .bytes()
                    .await
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default();
                return Err(NetError::Transport(format!(
                    "unexpected status {status}: {detail}"
                )));
            }
            Ok(response
                .bytes_stream()
                .map(|r| r.map_err(|e| NetError::Transport(transport_msg(&e))))
                .boxed())
        })
    }
}

/// A canned-response [`Net`] for tests. Returns replies in order; repeats the
/// last one if exhausted.
#[cfg(test)]
pub struct FakeNet {
    replies: std::sync::Mutex<Vec<Reply>>,
    pub seen: std::sync::Mutex<Vec<Request>>,
}

#[cfg(test)]
impl FakeNet {
    pub fn new(replies: Vec<Reply>) -> Self {
        Self {
            replies: std::sync::Mutex::new(replies),
            seen: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[cfg(test)]
impl Net for FakeNet {
    fn send(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<Reply, NetError>> + Send + '_>> {
        self.seen.lock().unwrap().push(request);
        let reply = {
            let mut replies = self.replies.lock().unwrap();
            if replies.len() > 1 {
                replies.remove(0)
            } else {
                replies.first().cloned().unwrap_or_else(|| Reply {
                    status: 200,
                    headers: Vec::new(),
                    body: Vec::new(),
                })
            }
        };
        Box::pin(async move { Ok(reply) })
    }

    fn stream(
        &self,
        request: Request,
    ) -> Pin<Box<dyn Future<Output = Result<ChunkStream, NetError>> + Send + '_>> {
        self.seen.lock().unwrap().push(request);
        let reply = {
            let mut replies = self.replies.lock().unwrap();
            if replies.len() > 1 {
                replies.remove(0)
            } else {
                replies.first().cloned().unwrap_or_else(|| Reply {
                    status: 200,
                    headers: Vec::new(),
                    body: Vec::new(),
                })
            }
        };
        Box::pin(async move {
            if reply.status == 401 || reply.status == 403 {
                return Err(NetError::Transport(format!(
                    "unexpected status {}",
                    reply.status
                )));
            }
            if !(200..300).contains(&reply.status) {
                return Err(NetError::Transport(format!(
                    "unexpected status {}",
                    reply.status
                )));
            }
            // Slice the canned body into fixed-size chunks to exercise the
            // same multi-chunk path production takes.
            const CHUNK: usize = 7;
            let chunks: Vec<Result<Bytes, NetError>> = reply
                .body
                .chunks(CHUNK)
                .map(|c| Ok(Bytes::from(c.to_vec())))
                .collect();
            Ok(futures_util::stream::iter(chunks).boxed())
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_building_with_headers_and_body() {
        let request = Request::post("http://example.com/api")
            .with_header("Authorization", "MediaBrowser Token=\"tok\"")
            .with_json_body(r#"{"username":"test","password":"pass"}"#);

        assert_eq!(request.method, Method::Post);
        assert_eq!(request.url, "http://example.com/api");
        // with_json_body adds Content-Type automatically, so we have 2 headers total.
        assert_eq!(request.headers.len(), 2);
        assert!(request
            .headers
            .contains(&("Authorization".into(), "MediaBrowser Token=\"tok\"".into())));
        assert!(request
            .headers
            .contains(&("Content-Type".into(), "application/json".into())));
        assert!(request.body.is_some());
        let body = request.body.unwrap();
        assert_eq!(body, br#"{"username":"test","password":"pass"}"#);
    }

    #[test]
    fn request_get_no_body() {
        let request =
            Request::get("http://example.com/api").with_header("Authorization", "Bearer tok");

        assert_eq!(request.method, Method::Get);
        assert_eq!(request.url, "http://example.com/api");
        assert_eq!(request.headers.len(), 1);
        assert!(request.body.is_none());
    }

    #[cfg(test)]
    use crate::net::FakeNet;
    use crate::net::Reply;

    #[test]
    fn net_trait_fake_replies_in_order() {
        let fake = FakeNet::new(vec![
            Reply {
                status: 200,
                headers: vec![],
                body: b"first".to_vec(),
            },
            Reply {
                status: 404,
                headers: vec![],
                body: b"not found".to_vec(),
            },
        ]);

        let request1 = Request::get("http://example.com/1");
        let request2 = Request::get("http://example.com/2");

        // Use block_on to run the async send.
        let rt = tokio::runtime::Runtime::new().unwrap();

        let reply1 = rt.block_on(fake.send(request1)).unwrap();
        assert_eq!(reply1.status, 200);
        assert_eq!(reply1.body, b"first");

        let reply2 = rt.block_on(fake.send(request2)).unwrap();
        assert_eq!(reply2.status, 404);
        assert_eq!(reply2.body, b"not found");

        // Third request repeats the last reply.
        let reply3 = rt
            .block_on(fake.send(Request::get("http://example.com/3")))
            .unwrap();
        assert_eq!(reply3.status, 404);
        assert_eq!(reply3.body, b"not found");
    }

    /// A listener that accepts connections and holds them open without ever
    /// responding — the "hung server" that must not wedge playback forever.
    fn spawn_blackhole_server() -> String {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                // Hold each accepted socket open forever so the client waits
                // for a response that never comes.
                std::thread::spawn(move || {
                    let _held = stream;
                    loop {
                        std::thread::sleep(Duration::from_secs(3600));
                    }
                });
            }
        });
        format!("http://{addr}")
    }

    /// A server that reads the request, sends valid headers plus a sliver of
    /// body, then stalls with the connection held open. (It must read the
    /// request first: a server that writes before reading upsets hyper's
    /// dispatch with a spurious "unexpected message".)
    fn spawn_stalling_body_server() -> String {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 1000000\r\n\r\npartial-body-data",
                );
                let _ = stream.flush();
                // Hold the connection open: the body stalls mid-stream.
                std::thread::spawn(move || {
                    let _held = stream;
                    loop {
                        std::thread::sleep(Duration::from_secs(3600));
                    }
                });
            }
        });
        format!("http://{addr}")
    }

    fn test_net() -> ReqwestNet {
        // Short timeouts so the regression tests run in milliseconds.
        ReqwestNet::with_timeouts(
            Duration::from_secs(1),
            Duration::from_millis(200),
            Duration::from_millis(200),
            Duration::from_millis(200),
        )
        .unwrap()
    }

    #[test]
    fn send_gives_up_on_server_that_never_responds() {
        let url = spawn_blackhole_server();
        let net = test_net();
        let rt = tokio::runtime::Runtime::new().unwrap();

        let started = std::time::Instant::now();
        let result = rt.block_on(net.send(Request::get(format!("{url}/api/x"))));
        let elapsed = started.elapsed();

        assert!(result.is_err(), "hung server must surface an error");
        assert!(
            elapsed < Duration::from_secs(10),
            "hung server must fail fast, took {elapsed:?}"
        );
    }

    #[test]
    fn stream_gives_up_waiting_for_response_headers() {
        let url = spawn_blackhole_server();
        let net = test_net();
        let rt = tokio::runtime::Runtime::new().unwrap();

        let started = std::time::Instant::now();
        let result = rt.block_on(net.stream(Request::get(format!("{url}/audio/x"))));
        let elapsed = started.elapsed();

        let err = match result {
            Ok(_) => panic!("header-less server must fail the stream open"),
            Err(err) => err,
        };
        let msg = err.to_string();
        assert!(
            msg.contains("timed out"),
            "error should mention the timeout, got: {msg}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "stream open must fail fast, took {elapsed:?}"
        );
    }

    #[test]
    fn stream_body_stall_surfaces_as_error() {
        let url = spawn_stalling_body_server();
        let net = test_net();
        let rt = tokio::runtime::Runtime::new().unwrap();

        // Keep the whole exchange in one `block_on`: the connection must stay
        // driven for the body reads that follow the header phase.
        rt.block_on(async {
            let mut stream = match net.stream(Request::get(format!("{url}/audio/x"))).await {
                Ok(stream) => stream,
                Err(err) => panic!("headers arrive, so the stream opens: {err}"),
            };

            // Drain chunks; once the server stalls, the idle read timeout must
            // surface an error instead of hanging the feeder forever.
            let mut saw_error = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                let next = tokio::time::timeout_at(deadline, stream.next()).await;
                match next {
                    Ok(Some(Ok(_chunk))) => continue,
                    Ok(Some(Err(_))) => {
                        saw_error = true;
                        break;
                    }
                    // EOF or our own guard firing: the stall never surfaced.
                    Ok(None) | Err(_) => break,
                }
            }
            assert!(
                saw_error,
                "a stalled stream body must surface a read-timeout error"
            );
        });
    }
}
