//! Loopback HTTP/1.1 + RFC 6455 WebSocket server hosting WebDriver Classic & BiDi.
//!
//! Reuses `ae_net::realtime` for RFC 6455 WebSocket accept-key derivation and framing.
//!
//! Spec: W3C WebDriver §6.3, W3C WebDriver BiDi §4, RFC 6455.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ae_net::realtime::{WsDecoder, WsOpcode, encode_ws_frame, websocket_accept_key};

use super::{WebDriverServerState, bidi, classic};

const MAX_HEAD_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Handle to a running WebDriver Classic + BiDi loopback server.
#[derive(Debug)]
pub struct RunningWebDriverServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl RunningWebDriverServer {
    /// Bound socket address (useful when binding port `0`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Signals shutdown and joins the accept thread.
    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for RunningWebDriverServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Starts a background WebDriver Classic + BiDi HTTP/WebSocket server on `bind_addr`.
pub fn start(
    bind_addr: SocketAddr,
    mut state: WebDriverServerState,
) -> io::Result<RunningWebDriverServer> {
    let listener = TcpListener::bind(bind_addr)?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    state.bind_addr_label = addr.to_string();
    let shared = Arc::new(Mutex::new(state));
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let join = thread::Builder::new()
        .name("ae-webdriver".to_owned())
        .spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        let shared_conn = Arc::clone(&shared);
                        let stop_conn = Arc::clone(&stop_bg);
                        let _ = handle_connection(stream, shared_conn, stop_conn);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        })?;

    Ok(RunningWebDriverServer {
        addr,
        stop,
        join: Some(join),
    })
}

/// Runs the WebDriver server synchronously on the calling thread until `stop` flips `true`.
pub fn serve_blocking(
    bind_addr: SocketAddr,
    mut state: WebDriverServerState,
    stop: &AtomicBool,
    on_bound: impl FnOnce(SocketAddr),
) -> io::Result<()> {
    let listener = TcpListener::bind(bind_addr)?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    state.bind_addr_label = addr.to_string();
    on_bound(addr);
    let shared = Arc::new(Mutex::new(state));

    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _peer)) => {
                let shared_conn = Arc::clone(&shared);
                let _ = handle_connection(stream, shared_conn, Arc::new(AtomicBool::new(false)));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
    Ok(())
}

struct ParsedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: String,
    trailing: Vec<u8>,
}

impl ParsedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn handle_connection(
    mut stream: TcpStream,
    state: Arc<Mutex<WebDriverServerState>>,
    stop: Arc<AtomicBool>,
) -> io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let req = read_http_request(&mut stream)?;
    let is_ws = req
        .header("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    if is_ws && let Some(ws_key) = req.header("sec-websocket-key").map(str::to_owned) {
        let path = req.path;
        let trailing = req.trailing;
        let _ = thread::Builder::new()
            .name("ae-webdriver-ws".to_owned())
            .spawn(move || {
                let _ = handle_websocket(stream, &state, &stop, &path, &ws_key, &trailing);
            });
        return Ok(());
    }

    let response = {
        let Ok(mut guard) = state.lock() else {
            return Err(io::Error::other("webdriver state mutex poisoned"));
        };
        classic::dispatch(&mut guard, &req.method, &req.path, &req.body)
    };
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    };
    let wire = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        response.status,
        response.body.len(),
        response.body
    );
    stream.write_all(wire.as_bytes())?;
    stream.flush()
}

fn handle_websocket(
    mut stream: TcpStream,
    state: &Arc<Mutex<WebDriverServerState>>,
    stop: &Arc<AtomicBool>,
    path: &str,
    ws_key: &str,
    initial_bytes: &[u8],
) -> io::Result<()> {
    let clean_path = path.split('?').next().unwrap_or(path);
    let parts: Vec<&str> = clean_path.split('/').filter(|s| !s.is_empty()).collect();
    let default_session_id = match parts.as_slice() {
        ["session", sid] => Some((*sid).to_owned()),
        _ => None,
    };
    let accept = websocket_accept_key(ws_key.trim());
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(handshake.as_bytes())?;
    stream.flush()?;

    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let mut decoder = WsDecoder::default();
    let mut buf = [0u8; 8192];
    let mut seeded = initial_bytes.to_vec();

    while !stop.load(Ordering::Acquire) {
        let frames = if seeded.is_empty() {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => decoder.push(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                Err(_) => break,
            }
        } else {
            let data = std::mem::take(&mut seeded);
            decoder.push(&data)
        };
        let Ok(frames) = frames else {
            let close = encode_ws_frame(true, WsOpcode::Close, &[], None);
            let _ = stream.write_all(&close);
            break;
        };
        for frame in frames {
            match frame.opcode {
                WsOpcode::Text => {
                    let Ok(text) = std::str::from_utf8(&frame.payload) else {
                        continue;
                    };
                    let (reply, events) = {
                        let Ok(mut guard) = state.lock() else {
                            return Ok(());
                        };
                        bidi::dispatch(&mut guard, default_session_id.as_deref(), text)
                    };
                    for ev in events {
                        let bytes = encode_ws_frame(true, WsOpcode::Text, ev.as_bytes(), None);
                        stream.write_all(&bytes)?;
                    }
                    let reply_bytes = encode_ws_frame(true, WsOpcode::Text, reply.as_bytes(), None);
                    stream.write_all(&reply_bytes)?;
                    stream.flush()?;
                }
                WsOpcode::Ping => {
                    let pong = encode_ws_frame(true, WsOpcode::Pong, &frame.payload, None);
                    stream.write_all(&pong)?;
                    stream.flush()?;
                }
                WsOpcode::Close => {
                    let close = encode_ws_frame(true, WsOpcode::Close, &[], None);
                    let _ = stream.write_all(&close);
                    let _ = stream.flush();
                    return Ok(());
                }
                WsOpcode::Binary | WsOpcode::Pong | WsOpcode::Continuation => {}
            }
        }
    }
    Ok(())
}

fn read_http_request(stream: &mut TcpStream) -> io::Result<ParsedRequest> {
    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(idx) = find_header_end(&raw) {
            break idx;
        }
        if raw.len() >= MAX_HEAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP request head exceeds limit",
            ));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF before HTTP headers",
            ));
        }
        raw.extend_from_slice(&chunk[..n]);
    };
    let head_bytes = &raw[..head_end];
    let head_str = std::str::from_utf8(head_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 HTTP head"))?;
    let mut lines = head_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?
        .to_owned();
    let path = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing path"))?
        .to_owned();
    let mut headers = Vec::new();
    let mut content_length = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_owned();
            let val = v.trim().to_owned();
            if key.eq_ignore_ascii_case("content-length") {
                content_length = val.parse::<usize>().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length")
                })?;
                if content_length > MAX_BODY_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "HTTP body exceeds limit",
                    ));
                }
            }
            headers.push((key, val));
        }
    }

    let mut body_bytes = raw[head_end + 4..].to_vec();
    while body_bytes.len() < content_length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF before HTTP body",
            ));
        }
        body_bytes.extend_from_slice(&chunk[..n]);
    }
    let trailing = if body_bytes.len() > content_length {
        body_bytes.split_off(content_length)
    } else {
        Vec::new()
    };
    let body = String::from_utf8(body_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 HTTP body"))?;
    Ok(ParsedRequest {
        method,
        path,
        headers,
        body,
        trailing,
    })
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}
