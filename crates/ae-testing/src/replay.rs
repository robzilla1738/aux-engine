//! Deterministic recorded-response replay corpus and local HTTP replay server.
//!
//! The corpus file is a text document of recorded network responses (status,
//! content type, base64 body) plus the explicit page list. [`ReplayServer`]
//! serves exactly those bytes on a loopback port with no live network access;
//! unknown paths answer a deterministic 404.

use std::collections::BTreeMap;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Header identifying the recorded replay corpus format.
pub const CORPUS_HEADER: &str = "aux-engine-replay-corpus/1";

/// Maximum request head bytes the replay server buffers for one request.
const MAX_REQUEST_HEAD: usize = 64 * 1024;

/// One recorded HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedResponse {
    /// Recorded HTTP status.
    pub status: u16,
    /// Recorded `Content-Type` value.
    pub content_type: String,
    /// Recorded response body bytes.
    pub body: Vec<u8>,
}

/// Parsed recorded replay corpus.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayCorpus {
    /// Explicit page paths in corpus order (whole-corpus denominator).
    pub pages: Vec<String>,
    /// Recorded responses keyed by request path (query excluded).
    pub responses: BTreeMap<String, RecordedResponse>,
}

impl ReplayCorpus {
    /// Parses the text corpus format.
    ///
    /// # Errors
    /// Returns a message naming the malformed line or header.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        let header = lines
            .next()
            .ok_or_else(|| "replay corpus is empty".to_owned())?;
        if header.trim() != CORPUS_HEADER {
            return Err(format!(
                "unsupported replay corpus header '{header}' (expected {CORPUS_HEADER})"
            ));
        }
        let mut corpus = Self::default();
        for (index, line) in lines.enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line_number = index + 2;
            let mut fields = line.split_whitespace();
            match fields.next() {
                Some("PAGE") => {
                    let path = fields
                        .next()
                        .ok_or_else(|| format!("line {line_number}: PAGE is missing a path"))?;
                    if fields.next().is_some() {
                        return Err(format!("line {line_number}: PAGE has extra fields"));
                    }
                    corpus.pages.push(path.to_owned());
                }
                Some("RESPONSE") => {
                    let path = fields
                        .next()
                        .ok_or_else(|| format!("line {line_number}: RESPONSE is missing a path"))?;
                    let status_text = fields.next().ok_or_else(|| {
                        format!("line {line_number}: RESPONSE is missing a status")
                    })?;
                    let status = status_text
                        .parse::<u16>()
                        .map_err(|_| format!("line {line_number}: invalid HTTP status"))?;
                    let content_type = fields.next().ok_or_else(|| {
                        format!("line {line_number}: RESPONSE is missing Content-Type")
                    })?;
                    let body_text = fields
                        .next()
                        .ok_or_else(|| format!("line {line_number}: RESPONSE is missing a body"))?;
                    if fields.next().is_some() {
                        return Err(format!("line {line_number}: RESPONSE has extra fields"));
                    }
                    let body = decode_base64(body_text)
                        .map_err(|error| format!("line {line_number}: {error}"))?;
                    corpus.responses.insert(
                        path.to_owned(),
                        RecordedResponse {
                            status,
                            content_type: content_type.to_owned(),
                            body,
                        },
                    );
                }
                Some(other) => {
                    return Err(format!("line {line_number}: unknown record type '{other}'"));
                }
                None => {}
            }
        }
        if corpus.pages.is_empty() {
            return Err("replay corpus has no PAGE entries".to_owned());
        }
        Ok(corpus)
    }

    /// Loads a corpus from disk.
    ///
    /// # Errors
    /// Returns an I/O or parse error message.
    pub fn from_path(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("cannot read replay corpus {}: {error}", path.display()))?;
        Self::parse(&text)
    }

    /// Looks up the recorded response for a request target (query stripped).
    #[must_use]
    pub fn response(&self, target: &str) -> Option<&RecordedResponse> {
        let path = target.split('?').next().unwrap_or(target);
        self.responses.get(path)
    }
}

/// Decodes standard base64 with optional `=` padding.
///
/// # Errors
/// Returns a message when a character is outside the base64 alphabet or the
/// length is malformed.
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut accumulator = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        if byte == b'=' {
            continue;
        }
        let value = match byte {
            b'A'..=b'Z' => u32::from(byte - b'A'),
            b'a'..=b'z' => u32::from(byte - b'a') + 26,
            b'0'..=b'9' => u32::from(byte - b'0') + 52,
            b'+' => 62,
            b'/' => 63,
            other => {
                return Err(format!(
                    "invalid base64 byte 0x{other:02x} in replay corpus"
                ));
            }
        };
        accumulator = (accumulator << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((accumulator >> bits) & 0xFF).unwrap_or(0));
        }
    }
    if bits >= 6 {
        return Err("truncated base64 group in replay corpus".to_owned());
    }
    Ok(out)
}

/// Local deterministic HTTP/1.1 server replaying recorded responses.
pub struct ReplayServer {
    address: SocketAddr,
    shutdown: Arc<AtomicBool>,
    requests: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for ReplayServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReplayServer")
            .field("address", &self.address)
            .field("requests", &self.requests.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

impl ReplayServer {
    /// Binds loopback on an ephemeral port and replays `corpus` responses.
    ///
    /// # Errors
    /// Returns the listener bind or non-blocking setup error.
    pub fn start(corpus: &ReplayCorpus) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(AtomicU64::new(0));
        let responses = Arc::new(corpus.responses.clone());
        let worker_shutdown = Arc::clone(&shutdown);
        let worker_requests = Arc::clone(&requests);
        let handle = thread::spawn(move || {
            while !worker_shutdown.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        let responses = Arc::clone(&responses);
                        let requests = Arc::clone(&worker_requests);
                        let shutdown = Arc::clone(&worker_shutdown);
                        thread::spawn(move || {
                            serve_connection(socket, &responses, &requests, &shutdown);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            address,
            shutdown,
            requests,
            handle: Some(handle),
        })
    }

    /// Bound loopback address.
    #[must_use]
    pub const fn address(&self) -> SocketAddr {
        self.address
    }

    /// Base URL suitable for joining page paths.
    #[must_use]
    pub fn base_url(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Number of requests served so far.
    #[must_use]
    pub fn request_count(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }
}

impl Drop for ReplayServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_connection(
    mut socket: TcpStream,
    responses: &BTreeMap<String, RecordedResponse>,
    requests: &AtomicU64,
    shutdown: &AtomicBool,
) {
    let _ = socket.set_nonblocking(false);
    // Small loopback responses otherwise stall on Nagle + delayed ACK when
    // headers and body are written as separate packets.
    let _ = socket.set_nodelay(true);
    let _ = socket.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = socket.set_write_timeout(Some(Duration::from_secs(2)));
    while !shutdown.load(Ordering::Relaxed) {
        let Some(head) = read_request_head(&mut socket) else {
            return;
        };
        let mut lines = head.lines();
        let Some(request_line) = lines.next() else {
            return;
        };
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or("GET");
        let target = parts.next().unwrap_or("/");
        let content_length = lines
            .filter_map(|line| line.split_once(':'))
            .find_map(|(name, value)| {
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        if content_length > 0 {
            let mut body = vec![0u8; content_length];
            if socket.read_exact(&mut body).is_err() {
                return;
            }
        }
        requests.fetch_add(1, Ordering::Relaxed);
        let path = request_target_path(target);
        let response = responses
            .get(path)
            .cloned()
            .unwrap_or_else(|| RecordedResponse {
                status: 404,
                content_type: "text/plain".to_owned(),
                body: b"missing".to_vec(),
            });
        let reason = if response.status == 200 {
            "OK"
        } else {
            "Error"
        };
        let head = format!(
            "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: keep-alive\r\nCache-Control: no-store\r\n\r\n",
            response.status,
            response.content_type,
            response.body.len()
        );
        let mut wire = head.into_bytes();
        if !method.eq_ignore_ascii_case("HEAD") {
            wire.extend_from_slice(&response.body);
        }
        if socket.write_all(&wire).is_err() {
            return;
        }
        if socket.flush().is_err() {
            return;
        }
    }
}

fn read_request_head(socket: &mut TcpStream) -> Option<String> {
    let mut buffer = Vec::new();
    let mut byte = [0u8; 1];
    while buffer.len() < MAX_REQUEST_HEAD {
        match socket.read(&mut byte) {
            Ok(1) => {
                buffer.push(byte[0]);
                if buffer.ends_with(b"\r\n\r\n") {
                    return Some(String::from_utf8_lossy(&buffer).into_owned());
                }
            }
            Ok(_) | Err(_) => return None,
        }
    }
    None
}

fn request_target_path(target: &str) -> &str {
    let path = if let Some(rest) = target
        .strip_prefix("http://")
        .or_else(|| target.strip_prefix("https://"))
    {
        rest.find('/').map_or("/", |index| &rest[index..])
    } else {
        target
    };
    path.split('?').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = concat!(
        "aux-engine-replay-corpus/1\n",
        "PAGE /p/000.html\n",
        "PAGE /p/001.html\n",
        "RESPONSE /p/000.html 200 text/html PGh0bWw+PC9odG1sPg==\n",
        "RESPONSE /assets/app.js 200 text/javascript YWxlcnQoMSk7\n",
    );

    #[test]
    fn parses_pages_and_recorded_bodies() -> Result<(), String> {
        let corpus = ReplayCorpus::parse(SAMPLE)?;
        assert_eq!(corpus.pages, vec!["/p/000.html", "/p/001.html"]);
        let response = corpus
            .response("/p/000.html?cache=bust")
            .ok_or("missing page response")?;
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type, "text/html");
        assert_eq!(response.body, b"<html></html>");
        assert_eq!(decode_base64("YQ==")?, b"a");
        assert!(ReplayCorpus::parse("wrong\n").is_err());
        assert!(ReplayCorpus::parse("aux-engine-replay-corpus/1\nPAGE\n").is_err());
        Ok(())
    }

    // Loopback TCP scheduling and timing are host-integration tests;
    // Miri's socket/time model does not reliably schedule the server thread.
    #[cfg(not(miri))]
    #[test]
    fn local_server_serves_recorded_bytes_and_deterministic_404() -> Result<(), String> {
        let corpus = ReplayCorpus::parse(SAMPLE)?;
        let server = ReplayServer::start(&corpus).map_err(|error| error.to_string())?;
        let mut stream = TcpStream::connect(server.address()).map_err(|error| error.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .map_err(|error| error.to_string())?;
        stream
            .write_all(b"GET /p/000.html?x=1 HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .map_err(|error| error.to_string())?;
        let first = read_response(&mut stream)?;
        assert!(first.starts_with("HTTP/1.1 200 OK"));
        assert!(first.ends_with("<html></html>"));
        // Same persistent connection serves a second request.
        stream
            .write_all(b"GET /missing HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .map_err(|error| error.to_string())?;
        let second = read_response(&mut stream)?;
        assert!(second.starts_with("HTTP/1.1 404 Error"));
        assert!(second.ends_with("missing"));
        assert_eq!(server.request_count(), 2);
        Ok(())
    }

    #[cfg(not(miri))]
    #[test]
    fn small_replay_responses_do_not_wait_for_nagle_delayed_ack() -> Result<(), String> {
        let corpus = ReplayCorpus::parse(SAMPLE)?;
        let server = ReplayServer::start(&corpus).map_err(|error| error.to_string())?;
        let started = std::time::Instant::now();
        for _ in 0..20 {
            let mut stream =
                TcpStream::connect(server.address()).map_err(|error| error.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .map_err(|error| error.to_string())?;
            stream
                .write_all(b"GET /assets/app.js HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .map_err(|error| error.to_string())?;
            let response = read_response(&mut stream)?;
            assert!(response.ends_with("alert(1);"));
        }
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "small loopback responses stalled for {:?}",
            started.elapsed()
        );
        Ok(())
    }

    // Decoding the full recorded corpus under Miri takes minutes and exercises
    // no unsafe/provenance-relevant code; normal tests and CI still run it.
    #[cfg(not(miri))]
    #[test]
    fn committed_corpus_has_three_hundred_pages_and_recorded_responses() -> Result<(), String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tools/perf/replay-corpus/300-pages.tsv");
        let corpus = ReplayCorpus::from_path(&path)?;
        assert_eq!(corpus.pages.len(), 300);
        assert!(corpus.responses.len() >= 300);
        for page in &corpus.pages {
            assert!(corpus.responses.contains_key(page), "missing {page}");
        }
        let html = corpus.response("/p/299.html").ok_or("missing final page")?;
        let text = String::from_utf8_lossy(&html.body);
        assert!(text.contains("Replay page 299"));
        Ok(())
    }

    #[cfg(not(miri))]
    fn read_response(stream: &mut TcpStream) -> Result<String, String> {
        let mut data = Vec::new();
        let mut buffer = [0u8; 512];
        loop {
            let read = stream
                .read(&mut buffer)
                .map_err(|error| error.to_string())?;
            if read == 0 {
                break;
            }
            data.extend_from_slice(&buffer[..read]);
            let text = String::from_utf8_lossy(&data);
            if let Some((head, body)) = text.split_once("\r\n\r\n")
                && let Some(length) = head.lines().find_map(|line| {
                    line.split_once(':').and_then(|(name, value)| {
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                })
                && body.len() >= length
            {
                return Ok(text.into_owned());
            }
        }
        Err(format!(
            "incomplete response: {}",
            String::from_utf8_lossy(&data)
        ))
    }
}
