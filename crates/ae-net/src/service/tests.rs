use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ae_base::phase_trace::{self, Phase};
use ae_base::{SiteKey, StoragePartitionId};
use ae_url::{Host, Origin};
use mio::net::{TcpListener as MioTcpListener, TcpStream as MioTcpStream};
use mio::{Events, Interest, Poll, Token};
use rustls::ServerConnection;

use super::*;
use crate::address::AddressSpace;
use crate::h2::{ERROR_CANCEL, H2Connection, H2Event, H2Role};
use crate::hpack::HpackField;
use crate::tls::ALPN_H2;
use crate::tls_loopback_tests::{test_client_config, test_server_config};

fn test_ua() -> UserAgent {
    UserAgent::chromium_compatible(crate::ua::Platform::MacOs, 140)
}

fn make_partition(
    id: u64,
    scheme: &str,
    host: &str,
    port: Option<u16>,
) -> Result<NetworkPartitionKey, Box<dyn std::error::Error>> {
    let site = SiteKey::new(scheme, host)?;
    let origin = Origin::new_tuple(scheme, Host::parse(host, false)?, port);
    Ok(NetworkPartitionKey::new(
        StoragePartitionId::new(id),
        site.clone(),
        site,
        origin,
    ))
}

fn localhost_tls_configs()
-> Result<(Arc<rustls::ServerConfig>, Arc<rustls::ClientConfig>), Box<dyn std::error::Error>> {
    let server_cfg =
        test_server_config(&[ALPN_H2, crate::tls::ALPN_HTTP11]).map_err(|e| e.to_string())?;
    let client_cfg = test_client_config();
    Ok((server_cfg, client_cfg))
}

fn collect_body(
    rx: &Receiver<LoadEvent>,
    timeout: Duration,
) -> Result<(ResponseHead, Vec<u8>), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + timeout;
    let mut head = None;
    let mut body = Vec::new();
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err("timed out waiting for LoadEvent".into());
        }
        match rx.recv_timeout(rem)? {
            LoadEvent::Redirect { .. } => {}
            LoadEvent::Head { head: h, .. } => head = Some(h),
            LoadEvent::Data { chunk, .. } => body.extend_from_slice(&chunk),
            LoadEvent::End { .. } => {
                return Ok((head.ok_or("End before Head")?, body));
            }
            LoadEvent::Failed { error, .. } => return Err(format!("load failed: {error}").into()),
        }
    }
}

#[test]
fn idle_reactor_blocks_with_zero_wakeups() -> Result<(), Box<dyn std::error::Error>> {
    let service = NetworkService::with_platform_tls(test_ua())?;
    thread::sleep(Duration::from_millis(20));
    let before = service.poll_iterations();
    thread::sleep(Duration::from_millis(200));
    let after = service.poll_iterations();
    assert_eq!(
        before, after,
        "idle reactor woke up unexpectedly: before={before} after={after}"
    );
    assert_eq!(service.active_loads(), 0);
    Ok(())
}

#[test]
fn thousand_concurrent_loopback_requests_on_one_reactor_thread()
-> Result<(), Box<dyn std::error::Error>> {
    const TOTAL: usize = 1000;
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr: SocketAddr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let served = Arc::new(AtomicUsize::new(0));
    let served_srv = Arc::clone(&served);

    let server = thread::spawn(move || -> std::io::Result<()> {
        let mut poll = Poll::new()?;
        let mut events = Events::with_capacity(1024);
        let mut listener = MioTcpListener::from_std(listener);
        poll.registry()
            .register(&mut listener, Token(0), Interest::READABLE)?;
        let mut conns: HashMap<usize, (MioTcpStream, Vec<u8>, Vec<u8>, usize)> = HashMap::new();
        let mut next_tok = 1usize;
        let mut buf = [0u8; 4096];

        while !stop_srv.load(Ordering::Acquire) {
            poll.poll(&mut events, Some(Duration::from_millis(10)))?;
            for ev in &events {
                if ev.token() == Token(0) {
                    loop {
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                let tok = next_tok;
                                next_tok += 1;
                                poll.registry().register(
                                    &mut stream,
                                    Token(tok),
                                    Interest::READABLE,
                                )?;
                                conns.insert(tok, (stream, Vec::new(), Vec::new(), 0));
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(e) => return Err(e),
                        }
                    }
                    continue;
                }
                let tok = ev.token().0;
                let mut done = false;
                if let Some((stream, req, resp, off)) = conns.get_mut(&tok) {
                    if ev.is_readable() && resp.is_empty() {
                        loop {
                            match stream.read(&mut buf) {
                                Ok(0) => {
                                    done = true;
                                    break;
                                }
                                Ok(n) => {
                                    req.extend_from_slice(&buf[..n]);
                                    if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n")
                                    {
                                        let head = String::from_utf8_lossy(&req[..pos]);
                                        let path = head
                                            .lines()
                                            .next()
                                            .and_then(|l| l.split_whitespace().nth(1))
                                            .unwrap_or("/");
                                        let body = format!("ok:{path}");
                                        *resp = format!(
                                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                            body.len()
                                        )
                                        .into_bytes();
                                        poll.registry().reregister(
                                            stream,
                                            Token(tok),
                                            Interest::WRITABLE,
                                        )?;
                                        break;
                                    }
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                Err(_) => {
                                    done = true;
                                    break;
                                }
                            }
                        }
                    }
                    if !resp.is_empty() && !done {
                        while *off < resp.len() {
                            match stream.write(&resp[*off..]) {
                                Ok(0) => {
                                    done = true;
                                    break;
                                }
                                Ok(n) => *off += n,
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                                Err(_) => {
                                    done = true;
                                    break;
                                }
                            }
                        }
                        if *off >= resp.len() {
                            served_srv.fetch_add(1, Ordering::Relaxed);
                            done = true;
                        }
                    }
                }
                if done && let Some((mut stream, _, _, _)) = conns.remove(&tok) {
                    let _ = poll.registry().deregister(&mut stream);
                }
            }
        }
        Ok(())
    });

    let service = NetworkService::with_platform_tls(test_ua())?;
    let reactor_tid = service.reactor_thread_id();
    let partition = make_partition(1, "http", "127.0.0.1", Some(addr.port()))?;

    let mut handles = Vec::with_capacity(TOTAL);
    for i in 0..TOTAL {
        let url = format!("http://{addr}/item-{i}");
        let (id, rx) = service.start(RequestDescriptor::get(&url, partition.clone()))?;
        handles.push((i, id, rx));
    }
    assert_eq!(service.reactor_thread_id(), reactor_tid);

    for (i, _id, rx) in handles {
        let (head, body) = collect_body(&rx, Duration::from_secs(20))?;
        assert_eq!(head.status, 200, "request {i} status");
        assert_eq!(
            String::from_utf8(body)?,
            format!("ok:/item-{i}"),
            "request {i} body mismatch"
        );
    }
    assert_eq!(service.active_loads(), 0);
    assert_eq!(served.load(Ordering::Relaxed), TOTAL);
    stop.store(true, Ordering::Release);
    server.join().map_err(|_| "server panicked")??;
    Ok(())
}

#[test]
fn cancel_closes_http1_socket_within_5ms() -> Result<(), Box<dyn std::error::Error>> {
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let (eof_tx, eof_rx) = mpsc::channel();
    let server = thread::spawn(move || -> std::io::Result<()> {
        let (mut stream, _) = listener.accept()?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut req_buf = [0u8; 4096];
        let _ = stream.read(&mut req_buf)?;
        stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\nhello")?;
        stream.flush()?;
        let mut drain = [0u8; 64];
        loop {
            match stream.read(&mut drain) {
                Ok(0) => {
                    let _ = eof_tx.send(Instant::now());
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        Ok(())
    });

    let service = NetworkService::with_platform_tls(test_ua())?;
    let partition = make_partition(2, "http", "127.0.0.1", Some(addr.port()))?;
    let mut desc = RequestDescriptor::get(&format!("http://{addr}/slow"), partition);
    desc.initial_credit = 0;
    let (id, rx) = service.start(desc)?;

    // Wait for Head so the socket is open and stalled in zero-credit idle state.
    loop {
        match rx.recv_timeout(Duration::from_secs(2))? {
            LoadEvent::Head { .. } => break,
            LoadEvent::Failed { error, .. } => return Err(format!("unexpected: {error}").into()),
            _ => {}
        }
    }
    // Allow the reactor to finish deregistering the zero-credit socket and park
    // in `poll.poll`, then verify it stays completely asleep with zero wakeups.
    thread::sleep(Duration::from_millis(15));
    let polls_before = service.poll_iterations();
    thread::sleep(Duration::from_millis(120));
    let polls_after = service.poll_iterations();
    assert_eq!(
        polls_before, polls_after,
        "paused/zero-credit load busy-spun reactor: {polls_before} -> {polls_after}"
    );

    let start = Instant::now();
    service.cancel(id)?;
    let failed_at = loop {
        match rx.recv_timeout(Duration::from_secs(1))? {
            LoadEvent::Failed {
                error: LoadError::Cancelled,
                ..
            } => break Instant::now(),
            LoadEvent::Failed { error, .. } => return Err(format!("wrong error: {error}").into()),
            _ => {}
        }
    };
    let eof_at = eof_rx.recv_timeout(Duration::from_secs(1))?;
    let cancel_ms = failed_at.duration_since(start).as_secs_f64() * 1000.0;
    let eof_ms = eof_at.duration_since(start).as_secs_f64() * 1000.0;
    assert!(
        cancel_ms <= 5.0 && eof_ms <= 5.0,
        "cancel exceeded 5 ms budget: event={cancel_ms:.3}ms eof={eof_ms:.3}ms"
    );
    assert_eq!(service.active_loads(), 0);
    server.join().map_err(|_| "server panicked")??;
    Ok(())
}

#[test]
fn cancel_resets_h2_stream_within_5ms() -> Result<(), Box<dyn std::error::Error>> {
    let (server_cfg, client_cfg) = localhost_tls_configs()?;
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let (rst_tx, rst_rx) = mpsc::channel();

    let server = thread::spawn(
        move || -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let (mut tcp, _) = listener.accept()?;
            let _ = tcp.set_nodelay(true);
            tcp.set_read_timeout(Some(Duration::from_secs(2)))?;
            let mut tls = ServerConnection::new(server_cfg)?;
            let mut h2 = H2Connection::new(H2Role::Server);
            let mut sent_headers = false;
            let mut buf = [0u8; 16384];
            let mut stream_id = 0u32;

            loop {
                let mut io_conn = rustls::Stream::new(&mut tls, &mut tcp);
                let n = match io_conn.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
                    Err(_) => break,
                };
                let events = h2.receive(&buf[..n])?;
                for ev in events {
                    match ev {
                        H2Event::Headers { stream_id: sid, .. } if !sent_headers => {
                            stream_id = sid;
                            h2.send_headers(
                                sid,
                                vec![HpackField::new(b":status".to_vec(), b"200".to_vec())],
                                false,
                                false,
                            )?;
                            sent_headers = true;
                        }
                        H2Event::StreamReset {
                            stream_id: sid,
                            error_code,
                        } if sid == stream_id => {
                            let _ = rst_tx.send((error_code, Instant::now()));
                            return Ok(());
                        }
                        _ => {}
                    }
                }
                let out = h2.take_output();
                if !out.is_empty() {
                    io_conn.write_all(&out)?;
                    io_conn.flush()?;
                }
            }
            Ok(())
        },
    );

    let service = NetworkService::new(test_ua(), client_cfg)?;
    let partition = make_partition(3, "https", "localhost", Some(addr.port()))?;
    let (id, rx) = service.start(RequestDescriptor::get(
        &format!("https://localhost:{}/stall", addr.port()),
        partition,
    ))?;

    loop {
        match rx.recv_timeout(Duration::from_secs(3))? {
            LoadEvent::Head { head, .. } => {
                assert_eq!(head.protocol, NegotiatedProtocol::Http2);
                assert_eq!(head.status, 200);
                break;
            }
            LoadEvent::Failed { error, .. } => return Err(format!("unexpected: {error}").into()),
            _ => {}
        }
    }

    let start = Instant::now();
    service.cancel(id)?;
    let (code, rst_at) = rst_rx.recv_timeout(Duration::from_secs(2))?;
    let rst_ms = rst_at.duration_since(start).as_secs_f64() * 1000.0;
    assert_eq!(code, ERROR_CANCEL);
    assert!(rst_ms <= 5.0, "H2 RST_STREAM exceeded 5 ms: {rst_ms:.3}ms");
    // The RST reaches the peer before the reactor finishes dropping its
    // bookkeeping for the cancelled load; give the in-process bookkeeping a
    // bounded moment to settle before checking it.
    let deadline = Instant::now() + Duration::from_secs(1);
    while service.active_loads() != 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(service.active_loads(), 0);
    server
        .join()
        .map_err(|_| "server panicked")?
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn credit_backpressure_and_pause_control_delivery() -> Result<(), Box<dyn std::error::Error>> {
    const PAYLOAD_LEN: usize = 65_536;
    let payload: Vec<u8> = (0..PAYLOAD_LEN)
        .map(|i| u8::try_from(i % 251).unwrap_or(0))
        .collect();
    let payload_srv = payload.clone();
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;

    let server = thread::spawn(move || -> std::io::Result<()> {
        let (mut stream, _) = listener.accept()?;
        let mut req = [0u8; 2048];
        let _ = stream.read(&mut req)?;
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload_srv.len()
        );
        stream.write_all(header.as_bytes())?;
        stream.write_all(&payload_srv)?;
        stream.flush()?;
        Ok(())
    });

    let service = NetworkService::with_platform_tls(test_ua())?;
    let partition = make_partition(4, "http", "127.0.0.1", Some(addr.port()))?;
    let mut desc = RequestDescriptor::get(&format!("http://{addr}/stream"), partition);
    desc.initial_credit = 0;
    let (id, rx) = service.start(desc)?;

    match rx.recv_timeout(Duration::from_secs(2))? {
        LoadEvent::Head { head, .. } => assert_eq!(head.status, 200),
        other => return Err(format!("expected Head, got {other:?}").into()),
    }
    assert!(
        rx.recv_timeout(Duration::from_millis(80)).is_err(),
        "zero-credit load must not emit Data"
    );

    let mut received = Vec::new();
    service.credit(id, 1024)?;
    match rx.recv_timeout(Duration::from_secs(2))? {
        LoadEvent::Data { chunk, .. } => {
            assert_eq!(chunk.len(), 1024);
            received.extend_from_slice(&chunk);
        }
        other => return Err(format!("expected 1024-byte Data, got {other:?}").into()),
    }
    service.pause(id)?;
    assert!(
        rx.recv_timeout(Duration::from_millis(60)).is_err(),
        "paused load must not emit Data"
    );

    service.credit(id, PAYLOAD_LEN)?;
    loop {
        match rx.recv_timeout(Duration::from_secs(2))? {
            LoadEvent::Data { chunk, .. } => received.extend_from_slice(&chunk),
            LoadEvent::End { .. } => break,
            other => return Err(format!("unexpected event: {other:?}").into()),
        }
    }
    assert_eq!(received, payload);
    server.join().map_err(|_| "server panicked")??;
    Ok(())
}

#[test]
fn h2_backpressure_withholds_window_update_until_credit() -> Result<(), Box<dyn std::error::Error>>
{
    let (server_cfg, client_cfg) = localhost_tls_configs()?;
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let payload = vec![0x42u8; 32 * 1024];
    let payload_srv = payload.clone();
    let (wu_tx, wu_rx) = mpsc::channel();

    let server = thread::spawn(
        move || -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let (mut tcp, _) = listener.accept()?;
            tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
            let mut tls = ServerConnection::new(server_cfg)?;
            let mut h2 = H2Connection::new(H2Role::Server);
            let mut buf = [0u8; 16384];
            let mut sent = false;

            loop {
                let mut io_conn = rustls::Stream::new(&mut tls, &mut tcp);
                let n = match io_conn.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => break,
                };
                for ev in h2.receive(&buf[..n])? {
                    match ev {
                        H2Event::Headers { stream_id, .. } if !sent => {
                            h2.send_headers(
                                stream_id,
                                vec![HpackField::new(b":status".to_vec(), b"200".to_vec())],
                                false,
                                false,
                            )?;
                            let _ = h2.send_data(stream_id, &payload_srv[..16_384], false);
                            let _ = h2.send_data(stream_id, &payload_srv[16_384..], true);
                            sent = true;
                        }
                        H2Event::WindowUpdate {
                            stream_id,
                            increment,
                        } if stream_id == 0 && increment < 1_000_000 => {
                            let _ = wu_tx.send(increment);
                        }
                        _ => {}
                    }
                }
                let out = h2.take_output();
                if !out.is_empty() {
                    io_conn.write_all(&out)?;
                    io_conn.flush()?;
                }
            }
            Ok(())
        },
    );

    let service = NetworkService::new(test_ua(), client_cfg)?;
    let partition = make_partition(5, "https", "localhost", Some(addr.port()))?;
    let mut desc = RequestDescriptor::get(
        &format!("https://localhost:{}/h2-bp", addr.port()),
        partition,
    );
    desc.initial_credit = 0;
    let (id, rx) = service.start(desc)?;

    match rx.recv_timeout(Duration::from_secs(3))? {
        LoadEvent::Head { head, .. } => assert_eq!(head.protocol, NegotiatedProtocol::Http2),
        other => return Err(format!("expected Head, got {other:?}").into()),
    }
    assert!(
        rx.recv_timeout(Duration::from_millis(80)).is_err(),
        "zero-credit H2 load must not emit Data"
    );
    assert!(
        wu_rx.recv_timeout(Duration::from_millis(80)).is_err(),
        "H2 WINDOW_UPDATE must be withheld until credit is granted"
    );

    service.credit(id, 4096)?;
    let mut received = Vec::new();
    match rx.recv_timeout(Duration::from_secs(2))? {
        LoadEvent::Data { chunk, .. } => {
            assert_eq!(chunk.len(), 4096);
            received.extend_from_slice(&chunk);
        }
        other => return Err(format!("expected Data, got {other:?}").into()),
    }
    let inc = wu_rx.recv_timeout(Duration::from_secs(2))?;
    assert_eq!(inc, 4096);

    service.credit(id, payload.len())?;
    loop {
        match rx.recv_timeout(Duration::from_secs(2))? {
            LoadEvent::Data { chunk, .. } => received.extend_from_slice(&chunk),
            LoadEvent::End { .. } => break,
            other => return Err(format!("unexpected: {other:?}").into()),
        }
    }
    assert_eq!(received, payload);
    drop(service);
    server
        .join()
        .map_err(|_| "server panicked")?
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn shared_partition_cookies_and_cross_origin_redirect_isolation()
-> Result<(), Box<dyn std::error::Error>> {
    let listener_a = StdTcpListener::bind("127.0.0.1:0")?;
    let addr_a = listener_a.local_addr()?;
    let listener_b = StdTcpListener::bind("127.0.0.1:0")?;
    let addr_b = listener_b.local_addr()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_a = Arc::clone(&stop);

    let srv_a = thread::spawn(move || -> std::io::Result<()> {
        for stream in listener_a.incoming().flatten() {
            if stop_a.load(Ordering::Acquire) {
                break;
            }
            let mut s = stream;
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf)?;
            let req = String::from_utf8_lossy(&buf[..n]);
            let path = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/");
            let cookie = req
                .lines()
                .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                .map(|l| l[7..].trim().to_owned())
                .unwrap_or_default();
            let resp = match path {
                "/login" => {
                    "HTTP/1.1 200 OK\r\nSet-Cookie: sid=alpha; Path=/\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_owned()
                }
                "/Bounce" => {
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://{addr_b}/echo\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                }
                _ => {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{cookie}",
                        cookie.len()
                    )
                }
            };
            let _ = s.write_all(resp.as_bytes());
        }
        Ok(())
    });

    let srv_b = thread::spawn(move || -> std::io::Result<()> {
        let (mut s, _) = listener_b.accept()?;
        let mut buf = [0u8; 4096];
        let n = s.read(&mut buf)?;
        let req = String::from_utf8_lossy(&buf[..n]);
        let has_auth = req
            .lines()
            .any(|l| l.to_ascii_lowercase().starts_with("authorization:"));
        let has_cookie = req
            .lines()
            .any(|l| l.to_ascii_lowercase().starts_with("cookie:"));
        let body = format!("auth={has_auth};cookie={has_cookie}");
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(resp.as_bytes())?;
        Ok(())
    });

    let service = NetworkService::with_platform_tls(test_ua())?;
    let p1 = make_partition(10, "http", "127.0.0.1", Some(addr_a.port()))?;
    let p2 = make_partition(20, "http", "127.0.0.1", Some(addr_a.port()))?;

    let mut login = RequestDescriptor::get(&format!("http://{addr_a}/login"), p1.clone());
    login.client_origin = Some(p1.origin.clone());
    let (_, rx) = service.start(login)?;
    assert_eq!(collect_body(&rx, Duration::from_secs(2))?.0.status, 200);

    // Same partition sees stored cookie.
    let mut check1 = RequestDescriptor::get(&format!("http://{addr_a}/whoami"), p1.clone());
    check1.client_origin = Some(p1.origin.clone());
    let (_, rx) = service.start(check1)?;
    let (_, body) = collect_body(&rx, Duration::from_secs(2))?;
    assert_eq!(String::from_utf8(body)?, "sid=alpha");

    // Different StoragePartitionId sees empty jar.
    let mut check2 = RequestDescriptor::get(&format!("http://{addr_a}/whoami"), p2.clone());
    check2.client_origin = Some(p2.origin.clone());
    let (_, rx) = service.start(check2)?;
    let (_, body) = collect_body(&rx, Duration::from_secs(2))?;
    assert_eq!(String::from_utf8(body)?, "");

    // Direct query uses the exact same single cookie-selection implementation.
    assert_eq!(
        service.select_cookies(
            p1.clone(),
            &format!("http://{addr_a}/whoami"),
            Some(p1.origin.clone()),
            Vec::new(),
            false,
            "GET",
            crate::cache::now_unix(),
        )?,
        Some("sid=alpha".to_owned())
    );

    // Cross-origin redirect strips Authorization and Cookie headers.
    let mut bounce = RequestDescriptor::get(&format!("http://{addr_a}/Bounce"), p1.clone());
    bounce.client_origin = Some(p1.origin);
    drop(bounce.headers.append_str("authorization", "Bearer secret"));
    let (_, rx) = service.start(bounce)?;
    let mut saw_redirect = false;
    let mut redir_body = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(2))? {
            LoadEvent::Redirect { status, .. } => {
                assert_eq!(status, 302);
                saw_redirect = true;
            }
            LoadEvent::Data { chunk, .. } => redir_body.extend_from_slice(&chunk),
            LoadEvent::End { .. } => break,
            LoadEvent::Head { .. } => {}
            LoadEvent::Failed { error, .. } => return Err(format!("bounce failed: {error}").into()),
        }
    }
    assert!(saw_redirect);
    // RFC 6265bis: cookies are host+scheme scoped (not port scoped), so
    // `127.0.0.1:a -> 127.0.0.1:b` strips origin-scoped `Authorization` while
    // keeping same-site host cookies.
    assert_eq!(String::from_utf8(redir_body)?, "auth=false;cookie=true");

    // Priority command updates cleanly without disturbing active/idle state.
    let (pri_id, pri_rx) = service.start(RequestDescriptor::get(
        &format!("http://{addr_a}/whoami"),
        p2,
    ))?;
    service.set_priority(pri_id, RequestPriority::new(0, true))?;
    assert_eq!(collect_body(&pri_rx, Duration::from_secs(2))?.0.status, 200);

    stop.store(true, Ordering::Release);
    drop(std::net::TcpStream::connect(addr_a));
    srv_a.join().map_err(|_| "srv_a panicked")??;
    srv_b.join().map_err(|_| "srv_b panicked")??;
    Ok(())
}

#[test]
fn h2_reset_stream_emits_rst_frame_on_cancel() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = H2Connection::new(H2Role::Client);
    let sid = client.start_stream(
        crate::h2::request_headers("GET", "https", "example.test", "/", None),
        false,
    )?;
    let opening = client.take_output();
    let mut server = H2Connection::new(H2Role::Server);
    let _ = server.receive(&opening)?;

    client.reset_stream(sid, ERROR_CANCEL)?;
    let wire = client.take_output();
    let events = server.receive(&wire)?;
    assert!(events.iter().any(|ev| matches!(
        ev,
        H2Event::StreamReset { stream_id, error_code } if *stream_id == sid && *error_code == ERROR_CANCEL
    )));
    Ok(())
}

type SrvResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

fn field_str(fields: &[HpackField], name: &[u8]) -> Option<String> {
    fields
        .iter()
        .find(|f| f.name == name)
        .and_then(|f| std::str::from_utf8(&f.value).ok())
        .map(str::to_owned)
}

fn send_simple_h2_response(
    h2: &mut H2Connection,
    stream_id: u32,
    status: &str,
    body: &[u8],
) -> Result<(), crate::h2::H2Error> {
    h2.send_headers(
        stream_id,
        vec![
            HpackField::new(b":status".to_vec(), status.as_bytes().to_vec()),
            HpackField::new(
                b"content-length".to_vec(),
                body.len().to_string().into_bytes(),
            ),
        ],
        body.is_empty(),
        false,
    )?;
    if !body.is_empty() {
        h2.send_data(stream_id, body, true)?;
    }
    Ok(())
}

#[test]
fn h2_multiplexes_100_parallel_streams_on_one_connection() -> Result<(), Box<dyn std::error::Error>>
{
    const STREAMS: usize = 100;
    let (server_cfg, client_cfg) = localhost_tls_configs()?;
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_srv = Arc::clone(&accepts);

    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let server = thread::spawn(move || -> SrvResult {
        let (mut tcp, _) = listener.accept()?;
        accepts_srv.fetch_add(1, Ordering::Relaxed);
        tcp.set_read_timeout(Some(Duration::from_secs(5)))?;
        let mut tls = ServerConnection::new(server_cfg)?;
        let mut h2 = H2Connection::new(H2Role::Server);
        let mut pending: Vec<(u32, String)> = Vec::new();
        let mut responded = 0usize;
        let mut buf = vec![0u8; 32 * 1024];

        // Queue all 100 requests before replying to prove true concurrency on 1 socket.
        while responded < STREAMS {
            let mut io_conn = rustls::Stream::new(&mut tls, &mut tcp);
            let n = io_conn.read(&mut buf)?;
            if n == 0 {
                break;
            }
            for ev in h2.receive(&buf[..n])? {
                if let H2Event::Headers {
                    stream_id, fields, ..
                } = ev
                {
                    let path = field_str(&fields, b":path").unwrap_or_default();
                    pending.push((stream_id, path));
                }
            }
            if pending.len() == STREAMS && responded == 0 {
                for (sid, path) in pending.drain(..) {
                    let body = format!("ok:{path}");
                    send_simple_h2_response(&mut h2, sid, "200", body.as_bytes())?;
                    responded += 1;
                }
            }
            let out = h2.take_output();
            if !out.is_empty() {
                io_conn.write_all(&out)?;
                io_conn.flush()?;
            }
        }
        // Keep the connection open until the client snapshots `h2_idle_connections`.
        while !stop_srv.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    });

    let service = NetworkService::new(test_ua(), client_cfg)?;
    let partition = make_partition(30, "https", "localhost", Some(addr.port()))?;
    let (loads, trace) = phase_trace::collect_page(|| -> Result<(), Box<dyn std::error::Error>> {
        let mut rxs = Vec::with_capacity(STREAMS);
        for i in 0..STREAMS {
            let url = format!("https://localhost:{}/s-{i}", addr.port());
            let (_, rx) = service.start(RequestDescriptor::get(&url, partition.clone()))?;
            rxs.push((i, rx));
        }

        for (i, rx) in rxs {
            let (head, body) = collect_body(&rx, Duration::from_secs(10))?;
            assert_eq!(head.protocol, NegotiatedProtocol::Http2);
            assert_eq!(head.status, 200);
            assert_eq!(String::from_utf8(body)?, format!("ok:/s-{i}"));
        }
        Ok(())
    });
    loads?;
    // Every request resolves and transfers, but only the first one connects.
    assert_eq!(trace.phase_count(Phase::Dns), STREAMS);
    assert_eq!(trace.phase_count(Phase::Connect), 1);
    assert_eq!(trace.phase_count(Phase::Tls), 1);
    assert_eq!(trace.phase_count(Phase::Fetch), STREAMS);
    assert!(trace.phase_total_ns(Phase::Tls) > 0);
    assert!(trace.phase_self_ns(Phase::Fetch) < trace.phase_total_ns(Phase::Fetch));
    let stats = service.pool_stats()?;
    assert_eq!(accepts.load(Ordering::Relaxed), 1);
    assert_eq!(stats.tcp_tls_handshakes, 1);
    assert_eq!(stats.h2_connections_established, 1);
    assert_eq!(stats.streams_opened, STREAMS as u64);
    assert_eq!(stats.streams_reused, (STREAMS - 1) as u64);
    assert_eq!(stats.h2_idle_connections, 1);
    stop.store(true, Ordering::Release);
    drop(service);
    server
        .join()
        .map_err(|_| "server panicked")?
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn h2_coalesces_matching_san_origins_and_isolates_partitions()
-> Result<(), Box<dyn std::error::Error>> {
    let (server_cfg, client_cfg) = localhost_tls_configs()?;
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_srv = Arc::clone(&accepts);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);

    let server = thread::spawn(move || -> SrvResult {
        listener.set_nonblocking(true)?;
        let mut workers = Vec::new();
        while !stop_srv.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut tcp, _)) => {
                    accepts_srv.fetch_add(1, Ordering::Relaxed);
                    let cfg = Arc::clone(&server_cfg);
                    workers.push(thread::spawn(move || -> SrvResult {
                        tcp.set_nonblocking(false)?;
                        tcp.set_read_timeout(Some(Duration::from_millis(500)))?;
                        let mut tls = ServerConnection::new(cfg)?;
                        let mut h2 = H2Connection::new(H2Role::Server);
                        let mut buf = [0u8; 16384];
                        loop {
                            let mut io_conn = rustls::Stream::new(&mut tls, &mut tcp);
                            match io_conn.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => {
                                    for ev in h2.receive(&buf[..n])? {
                                        if let H2Event::Headers {
                                            stream_id, fields, ..
                                        } = ev
                                        {
                                            let auth = field_str(&fields, b":authority")
                                                .unwrap_or_default();
                                            let path =
                                                field_str(&fields, b":path").unwrap_or_default();
                                            let body = format!("{auth}{path}");
                                            send_simple_h2_response(
                                                &mut h2,
                                                stream_id,
                                                "200",
                                                body.as_bytes(),
                                            )?;
                                        }
                                    }
                                    let out = h2.take_output();
                                    if !out.is_empty() {
                                        io_conn.write_all(&out)?;
                                        io_conn.flush()?;
                                    }
                                }
                                Err(e)
                                    if e.kind() == std::io::ErrorKind::WouldBlock
                                        || e.kind() == std::io::ErrorKind::TimedOut =>
                                {
                                    break;
                                }
                                Err(_) => break,
                            }
                        }
                        Ok(())
                    }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(Box::new(e)),
            }
        }
        for w in workers {
            let _ = w.join();
        }
        Ok(())
    });

    let service = NetworkService::new(test_ua(), client_cfg)?;
    let p1 = make_partition(31, "https", "localhost", Some(addr.port()))?;
    let p2 = make_partition(32, "https", "localhost", Some(addr.port()))?;

    // First request establishes TLS/H2 for `localhost`.
    let (_, rx) = service.start(RequestDescriptor::get(
        &format!("https://localhost:{}/doc", addr.port()),
        p1.clone(),
    ))?;
    let (_, body) = collect_body(&rx, Duration::from_secs(3))?;
    assert_eq!(
        String::from_utf8(body)?,
        format!("localhost:{}/doc", addr.port())
    );

    // 12 requests to `127.0.0.1` (same IP + cert SAN + partition) must coalesce onto conn #1.
    let mut coalesced_rxs = Vec::new();
    for i in 0..12 {
        let (_, rx) = service.start(RequestDescriptor::get(
            &format!("https://127.0.0.1:{}/asset-{i}", addr.port()),
            p1.clone(),
        ))?;
        coalesced_rxs.push((i, rx));
    }
    for (i, rx) in coalesced_rxs {
        let (_, body) = collect_body(&rx, Duration::from_secs(3))?;
        assert_eq!(
            String::from_utf8(body)?,
            format!("127.0.0.1:{}/asset-{i}", addr.port())
        );
    }
    let mid_stats = service.pool_stats()?;
    assert_eq!(accepts.load(Ordering::Relaxed), 1);
    assert_eq!(mid_stats.tcp_tls_handshakes, 1);
    assert_eq!(mid_stats.streams_coalesced, 12);

    // Different StoragePartitionId must NEVER coalesce onto p1's socket.
    let (_, rx_p2) = service.start(RequestDescriptor::get(
        &format!("https://127.0.0.1:{}/isolated", addr.port()),
        p2,
    ))?;
    let (_, body_p2) = collect_body(&rx_p2, Duration::from_secs(3))?;
    assert_eq!(
        String::from_utf8(body_p2)?,
        format!("127.0.0.1:{}/isolated", addr.port())
    );
    assert_eq!(accepts.load(Ordering::Relaxed), 2);
    assert_eq!(service.pool_stats()?.tcp_tls_handshakes, 2);

    drop(service);
    stop.store(true, Ordering::Release);
    server
        .join()
        .map_err(|_| "server panicked")?
        .map_err(|e| e.to_string())?;
    Ok(())
}

struct ServiceTempDir(std::path::PathBuf);

impl ServiceTempDir {
    fn new(label: &str) -> std::io::Result<Self> {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ae-net08-svc-{label}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for ServiceTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    path: String,
    headers: Vec<(String, String)>,
}

impl RecordedHttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

type RequestLog = Arc<std::sync::Mutex<Vec<RecordedHttpRequest>>>;

fn spawn_recording_http_server<F>(
    handler: F,
) -> std::io::Result<(
    SocketAddr,
    RequestLog,
    Arc<AtomicBool>,
    thread::JoinHandle<()>,
)>
where
    F: Fn(&RecordedHttpRequest) -> Vec<u8> + Send + Sync + 'static,
{
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log_srv = Arc::clone(&log);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        while !stop_srv.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut sock, _)) => {
                    let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut buf = vec![0u8; 8192];
                    let mut total = 0usize;
                    while total < buf.len() {
                        match sock.read(&mut buf[total..]) {
                            Ok(0) => break,
                            Ok(n) => {
                                total += n;
                                if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                                thread::sleep(Duration::from_millis(1));
                            }
                            Err(_) => break,
                        }
                    }
                    let text = String::from_utf8_lossy(&buf[..total]);
                    let mut lines = text.split("\r\n");
                    let path = lines
                        .next()
                        .and_then(|req| req.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_owned();
                    let headers = lines
                        .take_while(|line| !line.is_empty())
                        .filter_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            Some((k.trim().to_ascii_lowercase(), v.trim().to_owned()))
                        })
                        .collect();
                    let req = RecordedHttpRequest { path, headers };
                    let resp = handler(&req);
                    if let Ok(mut guard) = log_srv.lock() {
                        guard.push(req);
                    }
                    let _ = sock.write_all(&resp);
                    let _ = sock.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(_) => break,
            }
        }
    });
    Ok((addr, log, stop, handle))
}

#[test]
fn network_service_warm_reload_sends_zero_fresh_and_304_for_stale()
-> Result<(), Box<dyn std::error::Error>> {
    const LM: &str = "Sun, 06 Nov 1994 08:49:37 GMT";
    let (addr, log, stop, srv) = spawn_recording_http_server(|req| match req.path.as_str() {
        "/fresh.css" => {
            let body = b"body{color:black}";
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nCache-Control: max-age=3600\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes()
            .into_iter()
            .chain(body.iter().copied())
            .collect()
        }
        "/stale.js" => {
            if req.header("if-none-match") == Some("\"etag-v1\"") {
                b"HTTP/1.1 304 Not Modified\r\nCache-Control: max-age=3600\r\nETag: \"etag-v1\"\r\nConnection: close\r\n\r\n".to_vec()
            } else {
                let body = b"console.log(1);";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nCache-Control: max-age=0\r\nETag: \"etag-v1\"\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes()
                .into_iter()
                .chain(body.iter().copied())
                .collect()
            }
        }
        "/lm.txt" => {
            if req.header("if-modified-since") == Some(LM) {
                format!(
                    "HTTP/1.1 304 Not Modified\r\nCache-Control: max-age=3600\r\nLast-Modified: {LM}\r\nConnection: close\r\n\r\n"
                )
                .into_bytes()
            } else {
                let body = b"last-modified-body";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nLast-Modified: {LM}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes()
                .into_iter()
                .chain(body.iter().copied())
                .collect()
            }
        }
        "/nostore.json" => {
            let body = b"{\"ok\":true}";
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes()
            .into_iter()
            .chain(body.iter().copied())
            .collect()
        }
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    })?;

    let dir = ServiceTempDir::new("warm-reload")?;
    let tls = test_client_config();
    let partition = make_partition(7, "http", "127.0.0.1", Some(addr.port()))?;

    // Cold load: all 4 resources hit the server.
    {
        let svc = NetworkService::with_disk_cache(
            test_ua(),
            Arc::clone(&tls),
            dir.0.clone(),
            1024 * 1024,
            4 * 1024 * 1024,
        )?;
        for (path, expected) in [
            ("/fresh.css", &b"body{color:black}"[..]),
            ("/stale.js", &b"console.log(1);"[..]),
            ("/lm.txt", &b"last-modified-body"[..]),
            ("/nostore.json", &b"{\"ok\":true}"[..]),
        ] {
            let (_, rx) = svc.start(RequestDescriptor::get(
                &format!("http://{addr}{path}"),
                partition.clone(),
            ))?;
            let (head, body) = collect_body(&rx, Duration::from_secs(3))?;
            assert_eq!(head.status, 200);
            assert!(!head.from_cache, "{path} cold load must hit network");
            assert_eq!(body, expected);
        }
    }
    let cold_count = log.lock().map_err(|_| "lock poisoned")?.len();
    assert_eq!(cold_count, 4);

    // Warm reload on a brand-new NetworkService instance using the same disk dir.
    let svc2 = NetworkService::with_disk_cache(
        test_ua(),
        tls,
        dir.0.clone(),
        1024 * 1024,
        4 * 1024 * 1024,
    )?;
    for (path, expected, expect_cache) in [
        ("/fresh.css", &b"body{color:black}"[..], true),
        ("/stale.js", &b"console.log(1);"[..], true),
        ("/lm.txt", &b"last-modified-body"[..], true),
        ("/nostore.json", &b"{\"ok\":true}"[..], false),
    ] {
        let (_, rx) = svc2.start(RequestDescriptor::get(
            &format!("http://{addr}{path}"),
            partition.clone(),
        ))?;
        let (head, body) = collect_body(&rx, Duration::from_secs(3))?;
        assert_eq!(head.status, 200);
        assert_eq!(head.from_cache, expect_cache, "{path}");
        assert_eq!(body, expected);
    }

    let warm_requests: Vec<RecordedHttpRequest> = log
        .lock()
        .map_err(|_| "lock poisoned")?
        .iter()
        .skip(cold_count)
        .cloned()
        .collect();
    assert_eq!(
        warm_requests
            .iter()
            .filter(|r| r.path == "/fresh.css")
            .count(),
        0,
        "fresh item must send 0 requests on warm reload"
    );
    let stale_req = warm_requests
        .iter()
        .find(|r| r.path == "/stale.js")
        .ok_or("expected conditional request for /stale.js")?;
    assert_eq!(stale_req.header("if-none-match"), Some("\"etag-v1\""));
    let lm_req = warm_requests
        .iter()
        .find(|r| r.path == "/lm.txt")
        .ok_or("expected conditional request for /lm.txt")?;
    assert_eq!(lm_req.header("if-modified-since"), Some(LM));
    assert_eq!(
        warm_requests
            .iter()
            .filter(|r| r.path == "/nostore.json")
            .count(),
        1
    );

    stop.store(true, Ordering::Release);
    srv.join().map_err(|_| "server panicked")?;
    Ok(())
}

#[test]
fn h2_retries_421_misdirected_uncoalesced_and_goaway_and_refused_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let (server_cfg, client_cfg) = localhost_tls_configs()?;
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let server = thread::spawn(move || -> SrvResult {
        // Accept connections concurrently so retried /b, /refuse, and /goaway never block on conn 1.
        listener.set_nonblocking(true)?;
        let conn_idx = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::new();
        while !stop_srv.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut tcp, _)) => {
                    let my_idx = conn_idx.fetch_add(1, Ordering::Relaxed);
                    let cfg = Arc::clone(&server_cfg);
                    let stop_w = Arc::clone(&stop_srv);
                    workers.push(thread::spawn(move || -> SrvResult {
                        tcp.set_nonblocking(false)?;
                        tcp.set_read_timeout(Some(Duration::from_millis(800)))?;
                        let mut tls = ServerConnection::new(cfg)?;
                        let mut h2 = H2Connection::new(H2Role::Server);
                        let mut buf = [0u8; 16384];
                        let mut first_stream = 0u32;
                        let mut refused_once = false;
                        loop {
                            let mut io_conn = rustls::Stream::new(&mut tls, &mut tcp);
                            let n = match io_conn.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => n,
                                Err(e)
                                    if e.kind() == std::io::ErrorKind::WouldBlock
                                        || e.kind() == std::io::ErrorKind::TimedOut =>
                                {
                                    if stop_w.load(Ordering::Acquire) {
                                        break;
                                    }
                                    continue;
                                }
                                Err(_) => break,
                            };
                            for ev in h2.receive(&buf[..n])? {
                                if let H2Event::Headers {
                                    stream_id, fields, ..
                                } = ev
                                {
                                    let path = field_str(&fields, b":path").unwrap_or_default();
                                    let auth =
                                        field_str(&fields, b":authority").unwrap_or_default();
                                    if my_idx == 0 {
                                        match path.as_str() {
                                            "/a" => {
                                                first_stream = stream_id;
                                                send_simple_h2_response(
                                                    &mut h2, stream_id, "200", b"ok:/a",
                                                )?;
                                            }
                                            "/b" if auth.starts_with("127.0.0.1") => {
                                                send_simple_h2_response(
                                                    &mut h2,
                                                    stream_id,
                                                    "421",
                                                    b"misdirected",
                                                )?;
                                            }
                                            "/refuse" => {
                                                if refused_once {
                                                    send_simple_h2_response(
                                                        &mut h2,
                                                        stream_id,
                                                        "200",
                                                        b"retried:/refuse",
                                                    )?;
                                                } else {
                                                    refused_once = true;
                                                    h2.reset_stream(
                                                        stream_id,
                                                        crate::h2::ERROR_REFUSED_STREAM,
                                                    )?;
                                                }
                                            }
                                            "/goaway" => {
                                                h2.send_goaway(
                                                    first_stream,
                                                    crate::h2::ERROR_NO_ERROR,
                                                    b"drain",
                                                );
                                            }
                                            _ => {
                                                send_simple_h2_response(
                                                    &mut h2, stream_id, "200", b"other",
                                                )?;
                                            }
                                        }
                                    } else {
                                        let body = format!("retried:{path}");
                                        send_simple_h2_response(
                                            &mut h2,
                                            stream_id,
                                            "200",
                                            body.as_bytes(),
                                        )?;
                                    }
                                }
                            }
                            let out = h2.take_output();
                            if !out.is_empty() {
                                io_conn.write_all(&out)?;
                                io_conn.flush()?;
                            }
                        }
                        Ok(())
                    }));
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => return Err(Box::new(e)),
            }
        }
        for w in workers {
            let _ = w.join();
        }
        Ok(())
    });

    let service = NetworkService::new(test_ua(), client_cfg)?;
    let p = make_partition(33, "https", "localhost", Some(addr.port()))?;

    let (_, rx_a) = service.start(RequestDescriptor::get(
        &format!("https://localhost:{}/a", addr.port()),
        p.clone(),
    ))?;
    assert_eq!(
        String::from_utf8(collect_body(&rx_a, Duration::from_secs(3))?.1)?,
        "ok:/a"
    );

    // 421 Misdirected Request retries uncoalesced onto a new connection.
    let (_, rx_b) = service.start(RequestDescriptor::get(
        &format!("https://127.0.0.1:{}/b", addr.port()),
        p.clone(),
    ))?;
    assert_eq!(
        String::from_utf8(collect_body(&rx_b, Duration::from_secs(3))?.1)?,
        "retried:/b"
    );

    // RST_STREAM(REFUSED_STREAM) retries transparently.
    let (_, rx_r) = service.start(RequestDescriptor::get(
        &format!("https://localhost:{}/refuse", addr.port()),
        p.clone(),
    ))?;
    assert_eq!(
        String::from_utf8(collect_body(&rx_r, Duration::from_secs(3))?.1)?,
        "retried:/refuse"
    );

    // GOAWAY(last_stream_id < stream_id) retries transparently.
    let (_, rx_g) = service.start(RequestDescriptor::get(
        &format!("https://localhost:{}/goaway", addr.port()),
        p,
    ))?;
    assert_eq!(
        String::from_utf8(collect_body(&rx_g, Duration::from_secs(3))?.1)?,
        "retried:/goaway"
    );

    let stats = service.pool_stats()?;
    assert_eq!(stats.streams_retried_misdirected, 1);
    assert_eq!(stats.streams_retried_refused, 1);
    assert_eq!(stats.streams_retried_goaway, 1);
    drop(service);
    stop.store(true, Ordering::Release);
    server
        .join()
        .map_err(|_| "server panicked")?
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn network_service_clear_site_data_clears_origin_cache_and_cookies()
-> Result<(), Box<dyn std::error::Error>> {
    let (addr, log, stop, srv) = spawn_recording_http_server(|req| {
        match req.path.as_str() {
        "/cached.txt" => {
            let body = b"secret-cached";
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nCache-Control: max-age=3600\r\nSet-Cookie: sid=1; Path=/\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes()
            .into_iter()
            .chain(body.iter().copied())
            .collect()
        }
        "/logout" => b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nClear-Site-Data: \"cache\", \"cookies\"\r\nConnection: close\r\n\r\n".to_vec(),
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    }
    })?;

    let dir = ServiceTempDir::new("csd")?;
    let svc = NetworkService::with_disk_cache(
        test_ua(),
        test_client_config(),
        dir.0.clone(),
        1024 * 1024,
        4 * 1024 * 1024,
    )?;
    let partition = make_partition(9, "http", "127.0.0.1", Some(addr.port()))?;
    let cached_url = format!("http://{addr}/cached.txt");

    let (_, rx1) = svc.start(RequestDescriptor::get(&cached_url, partition.clone()))?;
    assert!(!collect_body(&rx1, Duration::from_secs(3))?.0.from_cache);

    let (_, rx2) = svc.start(RequestDescriptor::get(&cached_url, partition.clone()))?;
    assert!(collect_body(&rx2, Duration::from_secs(3))?.0.from_cache);

    let (_, rx_logout) = svc.start(RequestDescriptor::get(
        &format!("http://{addr}/logout"),
        partition.clone(),
    ))?;
    assert_eq!(
        collect_body(&rx_logout, Duration::from_secs(3))?.0.status,
        200
    );

    let (_, rx3) = svc.start(RequestDescriptor::get(&cached_url, partition))?;
    assert!(
        !collect_body(&rx3, Duration::from_secs(3))?.0.from_cache,
        "Clear-Site-Data cache must evict origin entry"
    );

    let requests = log.lock().map_err(|_| "lock poisoned")?;
    let last_cached = requests
        .iter()
        .rev()
        .find(|r| r.path == "/cached.txt")
        .ok_or("missing final /cached.txt request")?;
    assert!(
        last_cached.header("cookie").is_none(),
        "Clear-Site-Data cookies must clear origin cookie"
    );
    drop(requests);

    stop.store(true, Ordering::Release);
    srv.join().map_err(|_| "server panicked")?;
    Ok(())
}

#[test]
fn h2_sends_rfc9218_priority_header_and_priority_update_frame()
-> Result<(), Box<dyn std::error::Error>> {
    let (server_cfg, client_cfg) = localhost_tls_configs()?;
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let (hdr_tx, hdr_rx) = mpsc::channel();
    let (upd_tx, upd_rx) = mpsc::channel();

    let server = thread::spawn(move || -> SrvResult {
        let (mut tcp, _) = listener.accept()?;
        tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut tls = ServerConnection::new(server_cfg)?;
        let mut h2 = H2Connection::new(H2Role::Server);
        let mut buf = [0u8; 16384];
        loop {
            let mut io_conn = rustls::Stream::new(&mut tls, &mut tcp);
            let n = match io_conn.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            for ev in h2.receive(&buf[..n])? {
                match ev {
                    H2Event::Headers {
                        stream_id, fields, ..
                    } => {
                        let prio = field_str(&fields, b"priority");
                        let _ = hdr_tx.send(prio);
                        h2.send_headers(
                            stream_id,
                            vec![HpackField::new(b":status".to_vec(), b"200".to_vec())],
                            false,
                            false,
                        )?;
                    }
                    H2Event::PriorityUpdate {
                        stream_id,
                        priority,
                    } => {
                        let _ = upd_tx.send(priority.serialize());
                        h2.send_data(stream_id, b"done", true)?;
                    }
                    _ => {}
                }
            }
            let out = h2.take_output();
            if !out.is_empty() {
                io_conn.write_all(&out)?;
                io_conn.flush()?;
            }
        }
        Ok(())
    });

    let service = NetworkService::new(test_ua(), client_cfg)?;
    let p = make_partition(34, "https", "localhost", Some(addr.port()))?;
    let mut desc = RequestDescriptor::get(&format!("https://localhost:{}/prio", addr.port()), p);
    desc.priority = RequestPriority::new(2, true);
    let (id, rx) = service.start(desc)?;
    assert_eq!(
        hdr_rx.recv_timeout(Duration::from_secs(2))?,
        Some("u=2, i".to_owned())
    );
    match rx.recv_timeout(Duration::from_secs(2))? {
        LoadEvent::Head { head, .. } => assert_eq!(head.status, 200),
        other => return Err(format!("expected Head, got {other:?}").into()),
    }
    service.set_priority(id, RequestPriority::new(0, false))?;
    assert_eq!(upd_rx.recv_timeout(Duration::from_secs(2))?, "u=0");
    let mut body = Vec::new();
    loop {
        match rx.recv_timeout(Duration::from_secs(2))? {
            LoadEvent::Data { chunk, .. } => body.extend_from_slice(&chunk),
            LoadEvent::End { .. } => break,
            other => return Err(format!("unexpected event: {other:?}").into()),
        }
    }
    assert_eq!(body, b"done");
    drop(service);
    server
        .join()
        .map_err(|_| "server panicked")?
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn h2_liveness_ping_closes_unresponsive_connection() -> Result<(), Box<dyn std::error::Error>> {
    let (server_cfg, client_cfg) = localhost_tls_configs()?;
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;

    let server = thread::spawn(move || -> SrvResult {
        let (mut tcp, _) = listener.accept()?;
        tcp.set_read_timeout(Some(Duration::from_secs(2)))?;
        let mut tls = ServerConnection::new(server_cfg)?;
        let mut h2 = H2Connection::new(H2Role::Server);
        let mut buf = [0u8; 16384];
        let mut served = false;
        while !served {
            let mut io_conn = rustls::Stream::new(&mut tls, &mut tcp);
            let n = io_conn.read(&mut buf)?;
            if n == 0 {
                break;
            }
            for ev in h2.receive(&buf[..n])? {
                if let H2Event::Headers { stream_id, .. } = ev {
                    send_simple_h2_response(&mut h2, stream_id, "200", b"hi")?;
                    served = true;
                }
            }
            let out = h2.take_output();
            if !out.is_empty() {
                io_conn.write_all(&out)?;
                io_conn.flush()?;
            }
        }
        // Black-hole subsequent PINGs by sleeping without calling h2.receive().
        thread::sleep(Duration::from_millis(400));
        Ok(())
    });

    let limits = PoolLimits {
        idle_ping_interval: Duration::from_millis(50),
        ping_timeout: Duration::from_millis(80),
        max_idle_lifetime: Duration::from_secs(10),
        ..PoolLimits::default()
    };
    let service = NetworkService::with_limits(test_ua(), client_cfg, limits)?;
    let p = make_partition(35, "https", "localhost", Some(addr.port()))?;
    let (_, rx) = service.start(RequestDescriptor::get(
        &format!("https://localhost:{}/ping", addr.port()),
        p,
    ))?;
    assert_eq!(collect_body(&rx, Duration::from_secs(2))?.1, b"hi");

    thread::sleep(Duration::from_millis(260));
    let stats = service.pool_stats()?;
    assert!(stats.liveness_pings_sent >= 1, "expected PING probe");
    assert_eq!(stats.liveness_timeouts, 1, "expected PING timeout eviction");
    assert_eq!(stats.h2_idle_connections, 0);
    drop(service);
    server
        .join()
        .map_err(|_| "server panicked")?
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn network_service_normalizes_fragment_uri_for_cache_and_invalidation()
-> Result<(), Box<dyn std::error::Error>> {
    let (addr, log, stop, srv) = spawn_recording_http_server(|req| match req.path.as_str() {
        "/frag.txt" => {
            let body = b"frag-cached";
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nCache-Control: max-age=3600\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes()
            .into_iter()
            .chain(body.iter().copied())
            .collect()
        }
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    })?;

    let svc = NetworkService::new(test_ua(), test_client_config())?;
    let partition = make_partition(10, "http", "127.0.0.1", Some(addr.port()))?;
    let (_, rx1) = svc.start(RequestDescriptor::get(
        &format!("http://{addr}/frag.txt#sec"),
        partition.clone(),
    ))?;
    assert!(!collect_body(&rx1, Duration::from_secs(3))?.0.from_cache);

    let (_, rx2) = svc.start(RequestDescriptor::get(
        &format!("http://{addr}/frag.txt#sec"),
        partition.clone(),
    ))?;
    assert!(
        collect_body(&rx2, Duration::from_secs(3))?.0.from_cache,
        "fragment URI must hit normalized cache key"
    );
    assert_eq!(log.lock().map_err(|_| "lock poisoned")?.len(), 1);

    let mut post =
        RequestDescriptor::get(&format!("http://{addr}/frag.txt#other"), partition.clone());
    post.method = "POST".to_owned();
    let (_, rx_post) = svc.start(post)?;
    let _ = collect_body(&rx_post, Duration::from_secs(3))?;

    let (_, rx3) = svc.start(RequestDescriptor::get(
        &format!("http://{addr}/frag.txt#again"),
        partition,
    ))?;
    assert!(
        !collect_body(&rx3, Duration::from_secs(3))?.0.from_cache,
        "POST with fragment must invalidate normalized cache key"
    );
    assert_eq!(log.lock().map_err(|_| "lock poisoned")?.len(), 3);

    stop.store(true, Ordering::Release);
    srv.join().map_err(|_| "server panicked")?;
    Ok(())
}

#[test]
fn h2_max_concurrent_streams_queues_in_priority_order() -> Result<(), Box<dyn std::error::Error>> {
    let (server_cfg, client_cfg) = localhost_tls_configs()?;
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let (order_tx, order_rx) = mpsc::channel();

    let server = thread::spawn(move || -> SrvResult {
        let (mut tcp, _) = listener.accept()?;
        tcp.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut tls = ServerConnection::new(server_cfg)?;
        let mut h2 = H2Connection::new(H2Role::Server);
        // Advertise MAX_CONCURRENT_STREAMS = 1 so excess requests queue in the pool.
        h2.send_settings(&[(0x3, 1)]);
        let mut buf = [0u8; 16384];
        let mut seen = 0usize;
        while seen < 3 {
            let mut io_conn = rustls::Stream::new(&mut tls, &mut tcp);
            let n = io_conn.read(&mut buf)?;
            if n == 0 {
                break;
            }
            for ev in h2.receive(&buf[..n])? {
                if let H2Event::Headers {
                    stream_id, fields, ..
                } = ev
                {
                    let path = field_str(&fields, b":path").unwrap_or_default();
                    let _ = order_tx.send(path.clone());
                    send_simple_h2_response(&mut h2, stream_id, "200", path.as_bytes())?;
                    seen += 1;
                }
            }
            let out = h2.take_output();
            if !out.is_empty() {
                io_conn.write_all(&out)?;
                io_conn.flush()?;
            }
        }
        Ok(())
    });

    let limits = PoolLimits {
        max_streams_per_connection: 1,
        ..PoolLimits::default()
    };
    let service = NetworkService::with_limits(test_ua(), client_cfg, limits)?;
    let p = make_partition(36, "https", "localhost", Some(addr.port()))?;
    let mut r1 = RequestDescriptor::get(
        &format!("https://localhost:{}/first", addr.port()),
        p.clone(),
    );
    r1.priority = RequestPriority::new(3, false);
    let mut r2 =
        RequestDescriptor::get(&format!("https://localhost:{}/low", addr.port()), p.clone());
    r2.priority = RequestPriority::new(7, false);
    let mut r3 = RequestDescriptor::get(&format!("https://localhost:{}/high", addr.port()), p);
    r3.priority = RequestPriority::new(0, false);

    let (_, rx1) = service.start(r1)?;
    let (_, rx2) = service.start(r2)?;
    let (_, rx3) = service.start(r3)?;
    assert_eq!(collect_body(&rx1, Duration::from_secs(3))?.1, b"/first");
    assert_eq!(collect_body(&rx2, Duration::from_secs(3))?.1, b"/low");
    assert_eq!(collect_body(&rx3, Duration::from_secs(3))?.1, b"/high");
    let order = vec![
        order_rx.recv_timeout(Duration::from_secs(1))?,
        order_rx.recv_timeout(Duration::from_secs(1))?,
        order_rx.recv_timeout(Duration::from_secs(1))?,
    ];
    // All 3 waiters queued before handshake finished, so RFC 9218 urgency order
    // (0 -> 3 -> 7) wins strictly: /high, /first, /low.
    assert_eq!(order, vec!["/high", "/first", "/low"]);
    drop(service);
    server
        .join()
        .map_err(|_| "server panicked")?
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn network_service_does_not_leak_revalidation_validators_across_redirects()
-> Result<(), Box<dyn std::error::Error>> {
    let seen_redir = Arc::new(AtomicUsize::new(0));
    let seen_redir_srv = Arc::clone(&seen_redir);
    let (addr, log, stop, srv) = spawn_recording_http_server(move |req| match req.path.as_str() {
        "/redir" => {
            if seen_redir_srv.fetch_add(1, Ordering::AcqRel) == 0 {
                let body = b"initial";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nCache-Control: max-age=0\r\nETag: \"orig\"\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes()
                .into_iter()
                .chain(body.iter().copied())
                .collect()
            } else {
                b"HTTP/1.1 302 Found\r\nLocation: /target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        }
        "/target" => {
            let body = b"target-body";
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes()
            .into_iter()
            .chain(body.iter().copied())
            .collect()
        }
        _ => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    })?;

    let svc = NetworkService::new(test_ua(), test_client_config())?;
    let partition = make_partition(11, "http", "127.0.0.1", Some(addr.port()))?;
    let (_, rx1) = svc.start(RequestDescriptor::get(
        &format!("http://{addr}/redir"),
        partition.clone(),
    ))?;
    assert_eq!(collect_body(&rx1, Duration::from_secs(3))?.1, b"initial");

    let (_, rx2) = svc.start(RequestDescriptor::get(
        &format!("http://{addr}/redir"),
        partition,
    ))?;
    assert_eq!(
        collect_body(&rx2, Duration::from_secs(3))?.1,
        b"target-body"
    );

    let requests = log.lock().map_err(|_| "lock poisoned")?;
    let reval = requests
        .iter()
        .skip(1)
        .find(|r| r.path == "/redir")
        .ok_or("missing revalidation /redir request")?;
    assert_eq!(reval.header("if-none-match"), Some("\"orig\""));
    let target = requests
        .iter()
        .find(|r| r.path == "/target")
        .ok_or("missing /target request")?;
    assert_eq!(
        target.header("if-none-match"),
        None,
        "If-None-Match must not leak across redirects"
    );
    assert_eq!(
        target.header("if-modified-since"),
        None,
        "If-Modified-Since must not leak across redirects"
    );
    drop(requests);

    stop.store(true, Ordering::Release);
    srv.join().map_err(|_| "server panicked")?;
    Ok(())
}

#[test]
fn request_target_preserves_query_string_across_redirects() -> Result<(), Box<dyn std::error::Error>>
{
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen);
    let server = thread::spawn(move || -> std::io::Result<()> {
        for _ in 0..2 {
            let (mut s, _) = listener.accept()?;
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf)?;
            let req = String::from_utf8_lossy(&buf[..n]);
            let target = req
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .unwrap_or("/")
                .to_owned();
            if let Ok(mut list) = seen_srv.lock() {
                list.push(target.clone());
            }
            let resp = if target == "/hop-1?a=1" {
                "HTTP/1.1 302 Found\r\nLocation: /hop-2?secret=1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            } else if target == "/hop-2?secret=1" {
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            };
            let _ = s.write_all(resp.as_bytes());
        }
        Ok(())
    });

    let service = NetworkService::with_platform_tls(test_ua())?;
    let partition = make_partition(37, "http", "127.0.0.1", Some(addr.port()))?;
    let (_, rx) = service.start(RequestDescriptor::get(
        &format!("http://{addr}/hop-1?a=1"),
        partition,
    ))?;
    let (head, body) = collect_body(&rx, Duration::from_secs(3))?;
    assert_eq!(head.status, 200);
    assert_eq!(body, b"ok");
    drop(service);
    server.join().map_err(|_| "server panicked")??;
    assert_eq!(
        *seen.lock().map_err(|_| "lock poisoned")?,
        vec!["/hop-1?a=1", "/hop-2?secret=1"]
    );
    Ok(())
}

/// Commands reach a load while its connection attempts are still racing. The
/// attempts keep their own poll registrations, which a command must not undo.
#[test]
fn a_command_during_connect_keeps_the_attempts_alive() -> Result<(), Box<dyn std::error::Error>> {
    let listener = StdTcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            thread::spawn(move || {
                let mut request = [0_u8; 2048];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            });
        }
    });
    let service = NetworkService::with_platform_tls(test_ua())?;
    let url = format!("http://127.0.0.1:{port}/");
    for round in 0..50 {
        let partition = make_partition(1, "http", "127.0.0.1", Some(port))?;
        let (id, events) = service.start(RequestDescriptor::get(&url, partition))?;
        service.pause(id)?;
        service.credit(id, 64 * 1024)?;
        let (_, body) = collect_body(&events, Duration::from_secs(5))
            .map_err(|error| format!("round {round}: {error}"))?;
        assert_eq!(body, b"ok");
    }
    Ok(())
}

#[test]
fn a_cached_response_keeps_the_address_space_it_came_from() -> Result<(), Box<dyn std::error::Error>>
{
    let (addr, log, stop, srv) = spawn_recording_http_server(|req| {
        let (status, cache) = match req.header("if-none-match") {
            Some(_) => ("304 Not Modified", "max-age=600"),
            None if req.path == "/stale" => ("200 OK", "max-age=0"),
            None => ("200 OK", "max-age=600"),
        };
        let body = if status == "200 OK" { "page" } else { "" };
        format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\n\
             ETag: \"1\"\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes()
    })?;
    let dir = ServiceTempDir::new("address-space")?;
    let partition = make_partition(9, "http", "127.0.0.1", Some(addr.port()))?;
    let open = || {
        NetworkService::with_disk_cache(
            test_ua(),
            test_client_config(),
            dir.0.clone(),
            1024 * 1024,
            4 * 1024 * 1024,
        )
    };
    let get = |service: &NetworkService,
               path: &str,
               limit: Option<AddressSpace>|
     -> Result<(ResponseHead, Vec<u8>), Box<dyn std::error::Error>> {
        let mut desc = RequestDescriptor::get(&format!("http://{addr}{path}"), partition.clone());
        desc.address_space_limit = limit;
        let (_, rx) = service.start(desc)?;
        collect_body(&rx, Duration::from_secs(5))
    };
    {
        let service = open()?;
        for path in ["/fresh", "/stale"] {
            let (head, _) = get(&service, path, None)?;
            assert_eq!(head.address_space, Some(AddressSpace::Loopback), "{path}");
        }
    }
    let restarted = open()?;
    for path in ["/fresh", "/stale"] {
        let (head, body) = get(&restarted, path, None)?;
        assert!(head.from_cache, "{path}");
        assert_eq!(head.address_space, Some(AddressSpace::Loopback), "{path}");
        assert_eq!(body, b"page", "{path}");
    }
    let asked = log.lock().map_err(|_| "lock poisoned")?.len();
    // Nor is it handed to a request that may not reach where it came from.
    let limited = get(&restarted, "/fresh", Some(AddressSpace::Public));
    let refusal = limited
        .err()
        .ok_or("a cached response got past the limit")?;
    assert!(refusal.to_string().contains("Loopback"), "{refusal}");
    assert_eq!(log.lock().map_err(|_| "lock poisoned")?.len(), asked);
    stop.store(true, Ordering::SeqCst);
    let _ = srv.join();
    Ok(())
}
