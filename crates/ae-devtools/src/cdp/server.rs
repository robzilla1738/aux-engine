//! Loopback HTTP/1.1 (`/json/*`) + RFC 6455 WebSocket CDP server.
//!
//! Reuses `ae_net::realtime` for RFC 6455 accept-key derivation and frame codecs.
//!
//! Spec: Chrome `DevTools` Protocol 1.3, RFC 6455.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use ae_net::realtime::{WsDecoder, WsOpcode, encode_ws_frame, websocket_accept_key};

use super::transport::CdpServerState;

const MAX_HEAD_BYTES: usize = 64 * 1024;
const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// Most simultaneous connections served; later ones get 503 and close.
const MAX_CONNECTIONS: usize = 64;
/// A client must finish sending its request head within this window.
const HEADER_DEADLINE: Duration = Duration::from_secs(5);
/// RFC 6455 close codes this server sends.
const WS_CLOSE_PROTOCOL_ERROR: u16 = 1002;
const WS_CLOSE_INVALID_UTF8: u16 = 1007;
const WS_CLOSE_TOO_BIG: u16 = 1009;

/// Handle to a running CDP HTTP + WebSocket loopback server.
#[derive(Debug)]
pub struct RunningCdpServer {
    addr: SocketAddr,
    browser_ws_url: String,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl RunningCdpServer {
    /// Bound socket address (useful when binding port `0`).
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// Advertised `ws://.../devtools/browser/<id>` debugger URL.
    #[must_use]
    pub fn browser_ws_url(&self) -> &str {
        &self.browser_ws_url
    }

    /// Signals shutdown and joins the accept thread.
    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for RunningCdpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Starts a background CDP HTTP + WebSocket server on `bind_addr`.
///
/// # Errors
/// Returns an I/O error if binding or spawning the accept thread fails.
pub fn start(bind_addr: SocketAddr, mut state: CdpServerState) -> io::Result<RunningCdpServer> {
    let listener = TcpListener::bind(bind_addr)?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    state.set_ws_host_label(addr.to_string());
    let browser_ws_url = state.browser_ws_url();
    let shared = Arc::new(Mutex::new(state));
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let join = thread::Builder::new()
        .name("ae-cdp".to_owned())
        .spawn(move || accept_loop(&listener, &shared, &stop_bg))?;

    Ok(RunningCdpServer {
        addr,
        browser_ws_url,
        stop,
        join: Some(join),
    })
}

/// Runs the CDP HTTP + WebSocket server synchronously until `stop` flips `true`.
///
/// # Errors
/// Returns an I/O error if binding fails.
pub fn serve_blocking(
    bind_addr: SocketAddr,
    mut state: CdpServerState,
    stop: &Arc<AtomicBool>,
    on_bound: impl FnOnce(SocketAddr, &str),
) -> io::Result<()> {
    let listener = TcpListener::bind(bind_addr)?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    state.set_ws_host_label(addr.to_string());
    let ws_url = state.browser_ws_url();
    on_bound(addr, &ws_url);
    let shared = Arc::new(Mutex::new(state));
    accept_loop(&listener, &shared, stop);
    Ok(())
}

fn accept_loop(
    listener: &TcpListener,
    shared: &Arc<Mutex<CdpServerState>>,
    stop: &Arc<AtomicBool>,
) {
    let local_port = listener.local_addr().map_or(0, |a| a.port());
    let active = Arc::new(AtomicUsize::new(0));
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((mut stream, _peer)) => {
                if active.load(Ordering::Acquire) >= MAX_CONNECTIONS {
                    let _ = write_http(
                        &mut stream,
                        503,
                        "text/plain; charset=utf-8",
                        "Too many concurrent DevTools connections",
                    );
                    continue;
                }
                active.fetch_add(1, Ordering::AcqRel);
                let shared_conn = Arc::clone(shared);
                let stop_conn = Arc::clone(stop);
                let active_conn = Arc::clone(&active);
                let spawned =
                    thread::Builder::new()
                        .name("ae-cdp-conn".to_owned())
                        .spawn(move || {
                            let _ = handle_connection(stream, &shared_conn, &stop_conn, local_port);
                            active_conn.fetch_sub(1, Ordering::AcqRel);
                        });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
}

struct ParsedRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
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
    state: &Arc<Mutex<CdpServerState>>,
    stop: &Arc<AtomicBool>,
    local_port: u16,
) -> io::Result<()> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(HEADER_DEADLINE));
    let req = read_http_request(&mut stream)?;
    if !host_header_is_local(req.header("host"), local_port) {
        // A browser reaching this server through a DNS name would present
        // that name here; only an IP literal or localhost (with this
        // server's port) names this server legitimately.
        return write_http(
            &mut stream,
            400,
            "text/plain; charset=utf-8",
            "Host header must be an IP literal or localhost with this server's port",
        );
    }
    let is_ws = req
        .header("upgrade")
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    if is_ws && let Some(ws_key) = req.header("sec-websocket-key").map(str::to_owned) {
        if let Some(origin) = req.header("origin") {
            let allowed = {
                let Ok(guard) = state.lock() else {
                    return Err(io::Error::other("cdp state mutex poisoned"));
                };
                guard.origin_allowed(origin)
            };
            if !allowed {
                return write_http(
                    &mut stream,
                    403,
                    "text/plain; charset=utf-8",
                    "This connection names an Origin that the server was not told to allow",
                );
            }
        }
        let target_route = {
            let Ok(guard) = state.lock() else {
                return Err(io::Error::other("cdp state mutex poisoned"));
            };
            resolve_ws_route(&guard, &req.path)
        };
        let Some(route) = target_route else {
            return write_http(
                &mut stream,
                404,
                "text/plain; charset=utf-8",
                "No such DevTools WebSocket endpoint",
            );
        };
        let default_target_id = match route {
            WsRoute::Browser => None,
            WsRoute::Page(id) => Some(id),
        };
        let trailing = req.trailing;
        return handle_websocket(
            stream,
            state,
            stop,
            default_target_id.as_deref(),
            &ws_key,
            &trailing,
        );
    }

    let response = {
        let Ok(mut guard) = state.lock() else {
            return Err(io::Error::other("cdp state mutex poisoned"));
        };
        guard.handle_http(&req.method, &req.path)
    };
    write_http(
        &mut stream,
        response.status,
        response.content_type,
        &response.body,
    )
}

/// Accepts only a Host header naming this server directly: an IP literal or
/// `localhost`, with either no port or this server's own port.
fn host_header_is_local(host: Option<&str>, local_port: u16) -> bool {
    let Some(raw) = host else {
        return false;
    };
    let raw = raw.trim();
    let (name, port) = if let Some(rest) = raw.strip_prefix('[') {
        // Bracketed IPv6 literal.
        let Some((addr, tail)) = rest.split_once(']') else {
            return false;
        };
        let port = match tail.strip_prefix(':') {
            Some(p) => Some(p),
            None if tail.is_empty() => None,
            None => return false,
        };
        (addr.to_owned(), port)
    } else if let Some((name, port)) = raw.rsplit_once(':') {
        (name.to_owned(), Some(port))
    } else {
        (raw.to_owned(), None)
    };
    if let Some(port) = port {
        match port.parse::<u16>() {
            Ok(parsed) if parsed == local_port => {}
            _ => return false,
        }
    }
    name.eq_ignore_ascii_case("localhost") || name.parse::<IpAddr>().is_ok()
}

enum WsRoute {
    Browser,
    Page(String),
}

fn resolve_ws_route(state: &CdpServerState, raw_path: &str) -> Option<WsRoute> {
    let clean = raw_path.split('?').next().unwrap_or(raw_path);
    let parts: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    match parts.as_slice() {
        ["devtools", "browser"] => Some(WsRoute::Browser),
        ["devtools", "browser", id] if *id == state.browser_id() => Some(WsRoute::Browser),
        ["devtools", "page", target_id] if state.has_target(target_id) => {
            Some(WsRoute::Page((*target_id).to_owned()))
        }
        _ => None,
    }
}

fn handle_websocket(
    mut stream: TcpStream,
    state: &Arc<Mutex<CdpServerState>>,
    stop: &Arc<AtomicBool>,
    default_target_id: Option<&str>,
    ws_key: &str,
    initial_bytes: &[u8],
) -> io::Result<()> {
    let accept = websocket_accept_key(ws_key.trim());
    let handshake = format!(
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
    );
    stream.write_all(handshake.as_bytes())?;
    stream.flush()?;

    let (event_tx, event_rx) = mpsc::channel::<String>();
    let client_id = {
        let Ok(mut guard) = state.lock() else {
            return Err(io::Error::other("cdp state mutex poisoned"));
        };
        guard.register_subscriber(event_tx)
    };
    let result = serve_ws_frames(
        &mut stream,
        state,
        stop,
        default_target_id,
        initial_bytes,
        client_id,
        &event_rx,
    );
    if let Ok(mut guard) = state.lock() {
        guard.unregister_subscriber(client_id);
    }
    result
}

#[allow(clippy::too_many_lines)]
fn serve_ws_frames(
    stream: &mut TcpStream,
    state: &Arc<Mutex<CdpServerState>>,
    stop: &Arc<AtomicBool>,
    default_target_id: Option<&str>,
    initial_bytes: &[u8],
    client_id: u64,
    event_rx: &mpsc::Receiver<String>,
) -> io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let mut decoder = WsDecoder::default();
    let mut buf = [0u8; 8192];
    let mut seeded = initial_bytes.to_vec();
    let mut frag_buf: Option<Vec<u8>> = None;

    while !stop.load(Ordering::Acquire) {
        // Deliver notifications other clients' commands produced.
        while let Ok(event) = event_rx.try_recv() {
            let bytes = encode_ws_frame(true, WsOpcode::Text, event.as_bytes(), None);
            stream.write_all(&bytes)?;
        }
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
            close_ws(stream, WS_CLOSE_PROTOCOL_ERROR, "malformed frame");
            return Ok(());
        };
        for frame in frames {
            if !frame.masked {
                // RFC 6455 §5.1: every client-to-server frame must be masked.
                close_ws(stream, WS_CLOSE_PROTOCOL_ERROR, "unmasked client frame");
                return Ok(());
            }
            match frame.opcode {
                WsOpcode::Text => {
                    if frame.fin {
                        frag_buf = None;
                        match handle_ws_text(
                            stream,
                            state,
                            stop,
                            default_target_id,
                            client_id,
                            &frame.payload,
                        )? {
                            WsTextOutcome::Continue => {}
                            WsTextOutcome::CloseServer => return Ok(()),
                            WsTextOutcome::InvalidUtf8 => {
                                close_ws(stream, WS_CLOSE_INVALID_UTF8, "text frame is not UTF-8");
                                return Ok(());
                            }
                        }
                    } else if frame.payload.len() <= MAX_WS_MESSAGE_BYTES {
                        frag_buf = Some(frame.payload);
                    } else {
                        close_ws(stream, WS_CLOSE_TOO_BIG, "message too big");
                        return Ok(());
                    }
                }
                WsOpcode::Continuation => {
                    if let Some(acc) = frag_buf.as_mut() {
                        if acc.len().saturating_add(frame.payload.len()) > MAX_WS_MESSAGE_BYTES {
                            close_ws(stream, WS_CLOSE_TOO_BIG, "message too big");
                            return Ok(());
                        }
                        acc.extend_from_slice(&frame.payload);
                        if frame.fin {
                            let payload = frag_buf.take().unwrap_or_default();
                            match handle_ws_text(
                                stream,
                                state,
                                stop,
                                default_target_id,
                                client_id,
                                &payload,
                            )? {
                                WsTextOutcome::Continue => {}
                                WsTextOutcome::CloseServer => return Ok(()),
                                WsTextOutcome::InvalidUtf8 => {
                                    close_ws(
                                        stream,
                                        WS_CLOSE_INVALID_UTF8,
                                        "text frame is not UTF-8",
                                    );
                                    return Ok(());
                                }
                            }
                        }
                    }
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
                WsOpcode::Binary | WsOpcode::Pong => {}
            }
        }
    }
    Ok(())
}

/// Sends an RFC 6455 close frame with `code` and a short reason, then ends
/// the connection.
fn close_ws(stream: &mut TcpStream, code: u16, reason: &str) {
    let mut payload = code.to_be_bytes().to_vec();
    payload.extend_from_slice(reason.as_bytes());
    let close = encode_ws_frame(true, WsOpcode::Close, &payload, None);
    let _ = stream.write_all(&close);
    let _ = stream.flush();
}

enum WsTextOutcome {
    Continue,
    CloseServer,
    InvalidUtf8,
}

fn handle_ws_text(
    stream: &mut TcpStream,
    state: &Arc<Mutex<CdpServerState>>,
    stop: &Arc<AtomicBool>,
    default_target_id: Option<&str>,
    client_id: u64,
    payload: &[u8],
) -> io::Result<WsTextOutcome> {
    let Ok(text) = std::str::from_utf8(payload) else {
        // RFC 6455 §8.1: text frames carry UTF-8; the caller closes 1007.
        return Ok(WsTextOutcome::InvalidUtf8);
    };
    let result = {
        let Ok(mut guard) = state.lock() else {
            return Ok(WsTextOutcome::CloseServer);
        };
        guard.dispatch_message_as(Some(client_id), default_target_id, text)
    };
    for ev in result.events {
        let bytes = encode_ws_frame(true, WsOpcode::Text, ev.as_bytes(), None);
        stream.write_all(&bytes)?;
    }
    let reply_bytes = encode_ws_frame(true, WsOpcode::Text, result.response.as_bytes(), None);
    stream.write_all(&reply_bytes)?;
    for ev in result.late_events {
        let bytes = encode_ws_frame(true, WsOpcode::Text, ev.as_bytes(), None);
        stream.write_all(&bytes)?;
    }
    stream.flush()?;
    if result.should_close_browser {
        stop.store(true, Ordering::Release);
        let close = encode_ws_frame(true, WsOpcode::Close, &[], None);
        let _ = stream.write_all(&close);
        let _ = stream.flush();
        return Ok(WsTextOutcome::CloseServer);
    }
    Ok(WsTextOutcome::Continue)
}

fn write_http(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let wire = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(wire.as_bytes())?;
    stream.flush()
}

fn read_http_request(stream: &mut TcpStream) -> io::Result<ParsedRequest> {
    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(idx) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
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
    let head_str = std::str::from_utf8(&raw[..head_end])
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
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_owned(), v.trim().to_owned()));
        }
    }
    Ok(ParsedRequest {
        method,
        path,
        headers,
        trailing: raw[head_end + 4..].to_vec(),
    })
}
