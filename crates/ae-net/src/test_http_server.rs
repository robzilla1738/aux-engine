//! Deterministic in-process HTTP/1.1 server for `ae-net` client tests.
//!
//! Test-only (`#[cfg(test)]`): the response script is fixed before the first
//! connection, the socket is bound to `127.0.0.1:0`, and each accepted
//! connection is served exactly one scripted response followed by
//! `Connection: close`. Tests therefore assert on recorded request bytes and
//! response order without depending on external processes, real DNS, or
//! scheduler timing (only [`ScriptedResponse::delayed`] intentionally spends
//! wall-clock time, to exercise client deadlines).
//!
//! Spec: RFC 9112 §9 (connection management) and RFC 9110 §15 (status codes).

use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crate::headers::Headers;
use crate::http1::{Http1Reader, HttpVersion, ResponseHead, serialize_response_head};

/// Largest request body the scripted server will buffer, mirroring the client's
/// own 64 KiB header/1 MiB test-body expectations.
const MAX_REQUEST_BODY: usize = 1024 * 1024;

/// Bounds a single connection's read so a failing test can still join the
/// server thread instead of hanging on a half-written request.
const CONNECTION_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// One scripted response, written for the next request the server accepts.
#[derive(Debug, Clone)]
pub(crate) struct ScriptedResponse {
    /// Status code written on the status line.
    pub(crate) status: u16,
    /// Optional reason phrase; `None` uses the canonical phrase for `status`.
    pub(crate) reason: Option<String>,
    /// Response fields; the server appends `Content-Length` and
    /// `Connection: close`.
    pub(crate) headers: Headers,
    /// Response body bytes.
    pub(crate) body: Vec<u8>,
    /// Delay before the response is written (deadline tests only).
    pub(crate) delay: Duration,
    /// When set, the body is written one byte at a time with this pause between
    /// bytes, so a test can prove the client's absolute deadline bounds a
    /// trickling body rather than each individual read.
    pub(crate) drip: Option<Duration>,
}

impl ScriptedResponse {
    /// A `200 OK` response carrying `body`.
    pub(crate) fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self::with_status(200, body)
    }

    /// A response with an explicit status carrying `body`.
    pub(crate) fn with_status(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            reason: None,
            headers: Headers::new(),
            body: body.into(),
            delay: Duration::ZERO,
            drip: None,
        }
    }

    /// A redirect to `location` (Fetch §4.4 HTTP-redirect fetch).
    pub(crate) fn redirect(status: u16, location: &str) -> Self {
        Self::with_status(status, Vec::new()).header("location", location)
    }

    /// Adds one response field.
    pub(crate) fn header(mut self, name: &str, value: &str) -> Self {
        drop(self.headers.append_str(name, value));
        self
    }

    /// Overrides the reason phrase.
    pub(crate) fn reason(mut self, reason: &str) -> Self {
        self.reason = Some(reason.to_owned());
        self
    }

    /// Delays the response so a client deadline can expire.
    pub(crate) fn delayed(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Writes the body one byte at a time, pausing `pause` between bytes.
    pub(crate) fn dripped(mut self, pause: Duration) -> Self {
        self.drip = Some(pause);
        self
    }
}

/// A request exactly as it arrived on the wire.
#[derive(Debug, Clone)]
pub(crate) struct RecordedRequest {
    /// Case-sensitive method token.
    pub(crate) method: String,
    /// Raw request-target.
    pub(crate) target: String,
    /// Protocol version from the request line.
    pub(crate) version: HttpVersion,
    /// Ordered request fields.
    pub(crate) headers: Headers,
    /// Request body decoded per `Content-Length` (empty when absent).
    pub(crate) body: Vec<u8>,
}

impl RecordedRequest {
    /// First value for `name`, if present.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.as_str())
    }

    /// Whether `name` appeared at least once.
    pub(crate) fn has_header(&self, name: &str) -> bool {
        self.headers.contains(name)
    }
}

/// A running scripted server bound to a loopback port.
///
/// Dropping the server stops the accept loop and joins its thread.
pub(crate) struct ScriptedServer {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedRequest>>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl ScriptedServer {
    /// Binds a loopback port and serves `responses` in order, one per
    /// connection.
    ///
    /// # Errors
    /// Returns bind errors, or the listener setup failure.
    pub(crate) fn start(responses: Vec<ScriptedResponse>) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        Self::start_on(listener, responses)
    }

    /// Serves `responses` on an already-bound listener.
    ///
    /// Tests that must know a server's address before its script is written
    /// (cross-origin redirect chains) bind the listeners first, then start the
    /// servers so each `Location` can name the other.
    ///
    /// # Errors
    /// Returns the listener setup failure.
    pub(crate) fn start_on(
        listener: TcpListener,
        responses: Vec<ScriptedResponse>,
    ) -> io::Result<Self> {
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let requests: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_requests = Arc::clone(&requests);
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = thread::spawn(move || {
            let mut script: VecDeque<ScriptedResponse> = responses.into();
            while !thread_shutdown.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((socket, _)) => match script.pop_front() {
                        Some(response) => serve(socket, response, &thread_requests),
                        None => break,
                    },
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            address,
            requests,
            shutdown,
            handle: Some(handle),
        })
    }

    /// Absolute URL for `path` on this server.
    pub(crate) fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    /// Requests received so far, in arrival order.
    pub(crate) fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }

    /// Number of requests received so far.
    pub(crate) fn request_count(&self) -> usize {
        self.requests.lock().map_or(0, |guard| guard.len())
    }
}

impl Drop for ScriptedServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            drop(handle.join());
        }
    }
}

/// Serves one request on `socket` and writes one scripted response.
fn serve(
    mut socket: TcpStream,
    response: ScriptedResponse,
    requests: &Mutex<Vec<RecordedRequest>>,
) {
    if socket.set_nonblocking(false).is_err() {
        return;
    }
    drop(socket.set_read_timeout(Some(CONNECTION_READ_TIMEOUT)));
    drop(socket.set_write_timeout(Some(CONNECTION_READ_TIMEOUT)));
    let Ok(read_side) = socket.try_clone() else {
        return;
    };
    let mut reader = Http1Reader::new(read_side);
    let Ok(head) = reader.read_request_head() else {
        return;
    };
    let declared = head
        .headers
        .content_length()
        .ok()
        .flatten()
        .unwrap_or_default();
    let Ok(length) = usize::try_from(declared) else {
        return;
    };
    if length > MAX_REQUEST_BODY {
        return;
    }
    let mut body = vec![0u8; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let recorded = RecordedRequest {
        method: head.method,
        target: head.target,
        version: head.version,
        headers: head.headers,
        body,
    };
    if let Ok(mut guard) = requests.lock() {
        guard.push(recorded);
    }

    if !response.delay.is_zero() {
        thread::sleep(response.delay);
    }

    let mut headers = response.headers;
    drop(headers.set_str("content-length", &response.body.len().to_string()));
    drop(headers.set_str("connection", "close"));
    let mut wire = serialize_response_head(&ResponseHead {
        version: HttpVersion::Http11,
        status: response.status,
        reason: response
            .reason
            .unwrap_or_else(|| canonical_reason(response.status).to_owned()),
        headers,
    });
    match response.drip {
        None => {
            wire.extend_from_slice(&response.body);
            if socket.write_all(&wire).is_ok() {
                drop(socket.flush());
            }
        }
        Some(pause) => {
            drop(socket.write_all(&wire));
            drop(socket.flush());
            for byte in &response.body {
                thread::sleep(pause);
                if socket.write_all(&[*byte]).is_err() {
                    break;
                }
                drop(socket.flush());
            }
        }
    }
    // Dropping the socket closes the connection, so the client never re-pools
    // it (RFC 9112 §9.6).
}

/// Canonical reason phrase for the statuses this server scripts.
fn canonical_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        404 => "Not Found",
        500 => "Internal Server Error",
        _ => "Scripted",
    }
}
