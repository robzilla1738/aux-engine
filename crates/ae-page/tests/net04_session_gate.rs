#![forbid(unsafe_code)]

//! End-to-end NET-04 gate test over real loopback TLS + HTTP/2:
//! 1. Form `POST /login` sets a session cookie and redirects (`302`) to `/home?welcome=1`.
//! 2. Redirect hop preserves query string and carries the session cookie.
//! 3. First navigation (`render_url_with_profile`) loads a page whose script
//!    calls `fetch('/api/me?v=1', { credentials: 'include' })` and whose
//!    `<iframe src="/embed?from=1">` loads a subdocument — all carry the cookie.
//! 4. Second navigation (`render_url_with_profile` to `/page2?tab=2`) does the
//!    same and performs **0 new TLS handshakes** (1 total connection & handshake
//!    across the entire profile session).

#[path = "../../ae-net/src/test_tls_fixture.rs"]
mod test_tls_fixture;

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use ae_base::StoragePartitionId;
use ae_net::h2::{H2Connection, H2Event, H2Role};
use ae_net::hpack::HpackField;
use ae_net::service::NetworkService;
use ae_net::tls::ALPN_H2;
use ae_net::ua::{Platform, UserAgent};
use ae_page::load::net_loader::{NetworkProfile, fetch_document_post_with_profile};
use ae_page::render::{RenderOptions, render_url_with_profile};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, ServerConfig, ServerConnection, SignatureScheme};

use test_tls_fixture::{TEST_CERT_PEM, TEST_KEY_PEM, pem_block_bytes};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Debug)]
struct PinnedVerifier {
    expected: Vec<u8>,
    schemes: Vec<SignatureScheme>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end_entity.as_ref() == self.expected.as_slice() {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::UnknownIssuer,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _m: &[u8],
        _c: &CertificateDer<'_>,
        _d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes.clone()
    }
}

fn tls_configs()
-> Result<(Arc<ServerConfig>, Arc<rustls::ClientConfig>), Box<dyn std::error::Error>> {
    let cert = CertificateDer::from(pem_block_bytes(TEST_CERT_PEM));
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pem_block_bytes(TEST_KEY_PEM)));
    let mut server_cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    server_cfg.alpn_protocols = vec![ALPN_H2.to_vec()];

    let schemes = rustls::crypto::aws_lc_rs::default_provider()
        .signature_verification_algorithms
        .supported_schemes();
    let verifier = PinnedVerifier {
        expected: pem_block_bytes(TEST_CERT_PEM),
        schemes,
    };
    let client_cfg = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    let mut client_cfg = client_cfg;
    client_cfg.alpn_protocols = vec![ALPN_H2.to_vec()];
    Ok((Arc::new(server_cfg), Arc::new(client_cfg)))
}

fn field_str(fields: &[HpackField], name: &[u8]) -> Option<String> {
    fields
        .iter()
        .find(|f| f.name == name)
        .map(|f| String::from_utf8_lossy(&f.value).into_owned())
}

fn send_h2_response(
    h2: &mut H2Connection,
    stream_id: u32,
    status: &str,
    extra: &[(&str, &str)],
    body: &[u8],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut fields = vec![HpackField::new(
        b":status".to_vec(),
        status.as_bytes().to_vec(),
    )];
    for (k, v) in extra {
        fields.push(HpackField::new(
            k.as_bytes().to_vec(),
            v.as_bytes().to_vec(),
        ));
    }
    fields.push(HpackField::new(
        b"content-length".to_vec(),
        body.len().to_string().into_bytes(),
    ));
    h2.send_headers(stream_id, fields, body.is_empty(), false)?;
    if !body.is_empty() {
        h2.send_data(stream_id, body, true)?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedRequest {
    method: String,
    path: String,
    cookie: Option<String>,
}

struct SessionServer {
    port: u16,
    stop: Arc<AtomicBool>,
    accepts: Arc<AtomicUsize>,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    handle: thread::JoinHandle<Result<(), Box<dyn std::error::Error + Send + Sync>>>,
}

fn serve_h2_route(
    h2: &mut H2Connection,
    stream_id: u32,
    method: &str,
    path: &str,
    has_sid: bool,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match (method, path) {
        ("POST", "/login") => send_h2_response(
            h2,
            stream_id,
            "302",
            &[
                (
                    "set-cookie",
                    "sid=session42; Path=/; HttpOnly; SameSite=Lax",
                ),
                ("location", "/home?welcome=1"),
            ],
            b"",
        ),
        ("GET", "/home?welcome=1") => {
            let body = if has_sid {
                "<!doctype html><title>Home</title><p>authed</p>"
            } else {
                "<!doctype html><title>Denied</title><p>no-cookie</p>"
            };
            send_h2_response(
                h2,
                stream_id,
                "200",
                &[("content-type", "text/html; charset=utf-8")],
                body.as_bytes(),
            )
        }
        ("GET", "/page1?tab=1") => send_h2_response(
            h2,
            stream_id,
            "200",
            &[("content-type", "text/html; charset=utf-8")],
            b"<!doctype html><body>\
              <iframe src=\"/embed?from=1\"></iframe>\
              <script>fetch('/api/me?v=1',{credentials:'include'});</script>\
              </body>",
        ),
        ("GET", "/page2?tab=2") => send_h2_response(
            h2,
            stream_id,
            "200",
            &[("content-type", "text/html; charset=utf-8")],
            b"<!doctype html><body>\
              <iframe src=\"/embed?from=2\"></iframe>\
              <script>fetch('/api/me?v=2',{credentials:'include'});</script>\
              </body>",
        ),
        ("GET", "/api/me?v=1" | "/api/me?v=2") => {
            let body = if has_sid {
                b"{\"ok\":true}".as_slice()
            } else {
                b"{\"ok\":false}".as_slice()
            };
            send_h2_response(
                h2,
                stream_id,
                "200",
                &[("content-type", "application/json")],
                body,
            )
        }
        ("GET", "/embed?from=1" | "/embed?from=2") => {
            let body = if has_sid {
                b"<!doctype html><p>frame-authed</p>".as_slice()
            } else {
                b"<!doctype html><p>frame-anon</p>".as_slice()
            };
            send_h2_response(
                h2,
                stream_id,
                "200",
                &[("content-type", "text/html; charset=utf-8")],
                body,
            )
        }
        _ => send_h2_response(
            h2,
            stream_id,
            "404",
            &[("content-type", "text/plain")],
            b"missing",
        ),
    }
}

fn serve_h2_connection(
    mut tcp: std::net::TcpStream,
    cfg: Arc<ServerConfig>,
    stop: &AtomicBool,
    recorded: &Mutex<Vec<RecordedRequest>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut tls = ServerConnection::new(cfg)?;
    let mut h2 = H2Connection::new(H2Role::Server);
    let mut buf = [0u8; 16384];
    while !stop.load(Ordering::Acquire) {
        let mut stream = rustls::Stream::new(&mut tls, &mut tcp);
        let n = match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                continue;
            }
            Err(_) => break,
        };
        for ev in h2.receive(&buf[..n])? {
            if let H2Event::Headers {
                stream_id, fields, ..
            } = ev
            {
                let method = field_str(&fields, b":method").unwrap_or_default();
                let path = field_str(&fields, b":path").unwrap_or_default();
                let cookie = field_str(&fields, b"cookie");
                if let Ok(mut list) = recorded.lock() {
                    list.push(RecordedRequest {
                        method: method.clone(),
                        path: path.clone(),
                        cookie: cookie.clone(),
                    });
                }
                let has_sid = cookie
                    .as_deref()
                    .is_some_and(|c| c.contains("sid=session42"));
                serve_h2_route(&mut h2, stream_id, &method, &path, has_sid)?;
            }
        }
        let out = h2.take_output();
        if !out.is_empty() {
            stream.write_all(&out)?;
            stream.flush()?;
        }
    }
    Ok(())
}

fn spawn_session_server(
    server_cfg: Arc<ServerConfig>,
) -> Result<SessionServer, Box<dyn std::error::Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    listener.set_nonblocking(true)?;
    let stop = Arc::new(AtomicBool::new(false));
    let accepts = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::new(Mutex::new(Vec::new()));

    let stop_srv = Arc::clone(&stop);
    let accepts_srv = Arc::clone(&accepts);
    let recorded_srv = Arc::clone(&recorded);
    let handle = thread::spawn(
        move || -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let mut conn_handles = Vec::new();
            while !stop_srv.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((tcp, _)) => {
                        accepts_srv.fetch_add(1, Ordering::Relaxed);
                        let _ = tcp.set_nonblocking(false);
                        let _ = tcp.set_read_timeout(Some(Duration::from_millis(50)));
                        let cfg = Arc::clone(&server_cfg);
                        let stop_conn = Arc::clone(&stop_srv);
                        let rec = Arc::clone(&recorded_srv);
                        conn_handles.push(thread::spawn(move || {
                            serve_h2_connection(tcp, cfg, &stop_conn, &rec)
                        }));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            for conn in conn_handles {
                conn.join().map_err(|_| "conn panicked")??;
            }
            Ok(())
        },
    );
    Ok(SessionServer {
        port,
        stop,
        accepts,
        recorded,
        handle,
    })
}

#[test]
fn login_post_redirect_two_navigations_fetch_and_iframe_share_cookie_and_tls() -> TestResult {
    let (server_cfg, client_cfg) = tls_configs()?;
    let server = spawn_session_server(server_cfg)?;
    let ua = UserAgent::chromium_compatible(Platform::MacOs, 140);
    let service = Arc::new(NetworkService::new(ua, client_cfg)?);
    let profile = NetworkProfile::from_service(service, StoragePartitionId::new(0));
    let base = format!("https://localhost:{}", server.port);

    // 1. Form POST login -> 302 redirect to /home?welcome=1 carrying session cookie.
    let home = fetch_document_post_with_profile(
        &profile,
        &format!("{base}/login"),
        b"user=alice&pass=secret",
        "application/x-www-form-urlencoded",
    )?;
    assert_eq!(home.final_url, format!("{base}/home?welcome=1"));
    assert!(
        home.html.contains("authed"),
        "unexpected body: {}",
        home.html
    );
    assert_eq!(home.redirect_chain, vec![format!("{base}/home?welcome=1")]);

    // 2. First navigation with credentialed fetch() and <iframe>.
    let _page1 = render_url_with_profile(
        &format!("{base}/page1?tab=1"),
        &RenderOptions::new(320.0),
        &profile,
    )?;
    let hs_after_nav1 = profile
        .service()
        .ok_or("profile owns no service")?
        .pool_stats()?
        .tcp_tls_handshakes;
    let accepts_after_nav1 = server.accepts.load(Ordering::Relaxed);
    assert_eq!(
        hs_after_nav1, 1,
        "expected 1 TLS handshake after login + nav1"
    );
    assert_eq!(accepts_after_nav1, 1, "expected 1 accepted TCP+TLS socket");

    // 3. Second navigation with credentialed fetch() and <iframe> -> 0 new TLS handshakes.
    let _page2 = render_url_with_profile(
        &format!("{base}/page2?tab=2"),
        &RenderOptions::new(320.0),
        &profile,
    )?;
    let hs_after_nav2 = profile
        .service()
        .ok_or("profile owns no service")?
        .pool_stats()?
        .tcp_tls_handshakes;
    let accepts_after_nav2 = server.accepts.load(Ordering::Relaxed);
    assert_eq!(
        hs_after_nav2 - hs_after_nav1,
        0,
        "second navigation must make 0 new TLS handshakes"
    );
    assert_eq!(
        accepts_after_nav2 - accepts_after_nav1,
        0,
        "second navigation must open 0 new TCP+TLS connections"
    );

    server.stop.store(true, Ordering::Release);
    drop(profile);
    server
        .handle
        .join()
        .map_err(|_| "server panicked")?
        .map_err(|e| e.to_string())?;

    let reqs = server.recorded.lock().map_err(|_| "lock poisoned")?.clone();
    let check_cookie = |method: &str, path: &str| {
        let matched = reqs.iter().find(|r| r.method == method && r.path == path);
        assert!(
            matched.is_some_and(|r| r.cookie.as_deref() == Some("sid=session42")),
            "expected {method} {path} to carry sid=session42; recorded={reqs:?}"
        );
    };
    for (method, path) in [
        ("GET", "/home?welcome=1"),
        ("GET", "/page1?tab=1"),
        ("GET", "/api/me?v=1"),
        ("GET", "/embed?from=1"),
        ("GET", "/page2?tab=2"),
        ("GET", "/api/me?v=2"),
        ("GET", "/embed?from=2"),
    ] {
        check_cookie(method, path);
    }
    Ok(())
}
