//! Live TLS loopback integration tests: rustls server + client over real TCP,
//! exercising HTTP/1.1 and HTTP/2 (ALPN-negotiated) through the full client.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, ServerConfig, ServerConnection, SignatureScheme, StreamOwned};

use crate::client::{FetchRequest, HttpClient, NegotiatedProtocol};
use crate::headers::Headers;
use crate::partition::NetworkPartitionKey;
use crate::test_tls_fixture::{TEST_CERT_PEM, TEST_KEY_PEM, pem_block_bytes};
use crate::ua::{Platform, UserAgent};

use ae_base::{SiteKey, StoragePartitionId};
use ae_url::{Host, Origin};

type TestResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn partition() -> TestResult<NetworkPartitionKey> {
    Ok(NetworkPartitionKey::new(
        StoragePartitionId::new(1),
        SiteKey::new("https", "localhost")?,
        SiteKey::new("https", "localhost")?,
        Origin::new_tuple("https", Host::parse("localhost", false)?, None),
    ))
}

/// Test-only verifier accepting exactly the embedded self-signed certificate.
/// This mirrors certificate pinning — it never accepts arbitrary certificates.
#[derive(Debug)]
struct PinnedTestCertVerifier {
    expected: Vec<u8>,
    schemes: Vec<SignatureScheme>,
}

impl ServerCertVerifier for PinnedTestCertVerifier {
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

pub(crate) fn test_server_config(alpn: &[&[u8]]) -> TestResult<Arc<ServerConfig>> {
    let cert = CertificateDer::from(pem_block_bytes(TEST_CERT_PEM));
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pem_block_bytes(TEST_KEY_PEM)));
    let mut config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)?;
    config.alpn_protocols = alpn.iter().map(|p| (*p).to_vec()).collect();
    Ok(Arc::new(config))
}

pub(crate) fn test_client_config() -> Arc<rustls::ClientConfig> {
    let schemes = rustls::crypto::aws_lc_rs::default_provider()
        .signature_verification_algorithms
        .supported_schemes();
    let verifier = PinnedTestCertVerifier {
        expected: pem_block_bytes(TEST_CERT_PEM),
        schemes,
    };
    let mut config = rustls::ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = vec![
        crate::tls::ALPN_H2.to_vec(),
        crate::tls::ALPN_HTTP11.to_vec(),
    ];
    Arc::new(config)
}

/// Runs one TLS fetch end-to-end where the server speaks HTTP/1.1 or HTTP/2
/// according to `server_alpn` and the negotiated protocol must match `expected`.
fn tls_fetch_round_trip(server_alpn: &[&[u8]], expected: NegotiatedProtocol) -> TestResult<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let server_config = test_server_config(server_alpn)?;
    let serve_h2 = server_alpn.contains(&crate::tls::ALPN_H2);
    let server = thread::spawn(move || -> TestResult<()> {
        let (stream, _) = listener.accept()?;
        let conn = ServerConnection::new(server_config)?;
        let mut tls = StreamOwned::new(conn, stream);
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock)?;
        }
        if serve_h2 {
            let mut h2 = crate::h2::H2Connection::new(crate::h2::H2Role::Server);
            tls.write_all(&h2.take_output())?;
            tls.flush()?;
            serve_h2_once(&mut tls, &mut h2)?;
        } else {
            serve_h1_once(&mut tls)?;
        }
        tls.conn.send_close_notify();
        tls.flush()?;
        Ok(())
    });

    // The client connects to 127.0.0.1 but the cert covers localhost/127.0.0.1 IP SAN.
    let client_config = test_client_config();
    let mut client = HttpClient::with_tls_config(
        UserAgent::chromium_compatible(Platform::Linux, 131),
        client_config,
    );
    let url = format!("https://{addr}/secure");
    let response = client.fetch(&FetchRequest::get(&url, partition()?))?;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"tls-body");
    assert_eq!(response.protocol, expected);
    server
        .join()
        .map_err(|_| std::io::Error::other("server panicked"))??;
    Ok(())
}

fn serve_h1_once<S: Read + Write>(stream: &mut S) -> TestResult<()> {
    let mut reader = crate::http1::Http1Reader::new(&mut *stream);
    let _head = reader.read_request_head()?;
    let body = b"tls-body".to_vec();
    let mut headers = Headers::new();
    drop(headers.append_str("content-length", &body.len().to_string()));
    let mut wire = crate::http1::serialize_response_head(&crate::http1::ResponseHead {
        version: crate::http1::HttpVersion::Http11,
        status: 200,
        reason: "OK".to_owned(),
        headers,
    });
    wire.extend_from_slice(&body);
    stream.write_all(&wire)?;
    stream.flush()?;
    Ok(())
}

fn serve_h2_once<S: Read + Write>(
    stream: &mut S,
    h2: &mut crate::h2::H2Connection,
) -> TestResult<()> {
    use crate::h2::H2Event;
    use crate::hpack::HpackField;
    let mut buf = [0u8; 8192];
    let mut responded = false;
    for _ in 0..50 {
        if responded {
            return Ok(());
        }
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        for event in h2.receive(&buf[..n])? {
            if let H2Event::Headers {
                stream_id, fields, ..
            } = event
                && fields.iter().any(|f| f.name == b":method")
            {
                {
                    responded = true;
                    let body = b"tls-body".to_vec();
                    h2.send_headers(
                        stream_id,
                        vec![
                            HpackField::new(b":status".to_vec(), b"200".to_vec()),
                            HpackField::new(
                                b"content-length".to_vec(),
                                body.len().to_string().into_bytes(),
                            ),
                        ],
                        false,
                        false,
                    )?;
                    h2.send_data(stream_id, &body, true)?;
                }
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

#[test]
fn live_tls_loopback_http1() -> TestResult<()> {
    tls_fetch_round_trip(&[crate::tls::ALPN_HTTP11], NegotiatedProtocol::Http11)
}

#[test]
fn live_tls_loopback_h2_alpn() -> TestResult<()> {
    tls_fetch_round_trip(
        &[crate::tls::ALPN_H2, crate::tls::ALPN_HTTP11],
        NegotiatedProtocol::Http2,
    )
}

#[test]
fn live_tls_loopback_h2_connection_reuse() -> TestResult<()> {
    // Two sequential fetches over H2: the second must reuse the pooled connection
    // (server only accepts ONE TCP connection; if the pool fails the second fetch
    // errors on connect).
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let server_config = test_server_config(&[crate::tls::ALPN_H2])?;
    let server = thread::spawn(move || -> TestResult<()> {
        let (stream, _) = listener.accept()?;
        let conn = ServerConnection::new(server_config)?;
        let mut tls = StreamOwned::new(conn, stream);
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock)?;
        }
        let mut h2 = crate::h2::H2Connection::new(crate::h2::H2Role::Server);
        tls.write_all(&h2.take_output())?;
        tls.flush()?;
        for _ in 0..2 {
            serve_h2_once(&mut tls, &mut h2)?;
        }
        tls.conn.send_close_notify();
        tls.flush()?;
        Ok(())
    });
    let client_config = test_client_config();
    let mut client = HttpClient::with_tls_config(
        UserAgent::chromium_compatible(Platform::Linux, 131),
        client_config,
    );
    let url = format!("https://{addr}/one");
    let first = client.fetch(&FetchRequest::get(&url, partition()?))?;
    assert_eq!(first.protocol, NegotiatedProtocol::Http2);
    assert!(client.pool.idle_len() >= 1);
    let second = client.fetch(&FetchRequest::get(&url, partition()?))?;
    assert_eq!(second.body, b"tls-body");
    server
        .join()
        .map_err(|_| std::io::Error::other("server panicked"))??;
    Ok(())
}

#[test]
fn live_tls_loopback_h2_goaway_unprocessed_stream_retries_immediately() -> TestResult<()> {
    // Spec: RFC 9113 §6.8 — when a server sends GOAWAY with last_stream_id < stream_id
    // (e.g. an edge server draining before processing stream 1), the client must NOT
    // block waiting for an idle socket close; it must fail immediately and retry on a
    // fresh connection.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let server_config = test_server_config(&[crate::tls::ALPN_H2])?;
    let server = thread::spawn(move || -> TestResult<()> {
        // Connection 1: send SETTINGS + GOAWAY(last_stream_id=0, NO_ERROR),
        // then hold the socket open so a client that ignores last_stream_id
        // would hang until its read timeout fires.
        let (stream1, _) = listener.accept()?;
        let conn1 = ServerConnection::new(Arc::clone(&server_config))?;
        let mut tls1 = StreamOwned::new(conn1, stream1);
        while tls1.conn.is_handshaking() {
            tls1.conn.complete_io(&mut tls1.sock)?;
        }
        let mut h2_1 = crate::h2::H2Connection::new(crate::h2::H2Role::Server);
        let mut out = h2_1.take_output();
        let goaway = crate::h2::H2Frame::new(0x7, 0, 0, vec![0, 0, 0, 0, 0, 0, 0, 0])?;
        out.extend_from_slice(&goaway.serialize());
        tls1.write_all(&out)?;
        tls1.flush()?;

        // Connection 2 (automatic retry): serve 200 OK while holding tls1 open.
        let (stream2, _) = listener.accept()?;
        let conn2 = ServerConnection::new(server_config)?;
        let mut tls2 = StreamOwned::new(conn2, stream2);
        while tls2.conn.is_handshaking() {
            tls2.conn.complete_io(&mut tls2.sock)?;
        }
        let mut h2_2 = crate::h2::H2Connection::new(crate::h2::H2Role::Server);
        tls2.write_all(&h2_2.take_output())?;
        tls2.flush()?;
        serve_h2_once(&mut tls2, &mut h2_2)?;
        tls2.conn.send_close_notify();
        tls2.flush()?;
        drop(tls1);
        Ok(())
    });

    let client_config = test_client_config();
    let mut client = HttpClient::with_tls_config(
        UserAgent::chromium_compatible(Platform::Linux, 131),
        client_config,
    );
    client.timeouts.read = std::time::Duration::from_secs(2);
    client.timeouts.total = Some(std::time::Duration::from_secs(5));
    let url = format!("https://{addr}/goaway-retry");
    let response = client.fetch(&FetchRequest::get(&url, partition()?))?;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"tls-body");
    assert_eq!(response.protocol, NegotiatedProtocol::Http2);
    server
        .join()
        .map_err(|_| std::io::Error::other("server panicked"))??;
    Ok(())
}

#[test]
fn live_tls_loopback_unnotified_eof_retries_idempotent_get_and_not_post() -> TestResult<()> {
    // Spec: RFC 9110 §9.2.2 — if a peer drops a fresh TLS connection without
    // sending close_notify before replying, an idempotent GET retries once on
    // a fresh connection, while a non-idempotent POST must NOT retry.
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let server_config = test_server_config(&[crate::tls::ALPN_H2])?;
    let server = thread::spawn(move || -> TestResult<()> {
        // Connection 1 (GET): handshake, read request bytes, drop without close_notify.
        {
            let (stream, _) = listener.accept()?;
            let conn = ServerConnection::new(Arc::clone(&server_config))?;
            let mut tls = StreamOwned::new(conn, stream);
            while tls.conn.is_handshaking() {
                tls.conn.complete_io(&mut tls.sock)?;
            }
            let mut buf = [0u8; 4096];
            let _ = tls.read(&mut buf);
        }
        // Connection 2 (GET retry): serve 200 OK.
        {
            let (stream, _) = listener.accept()?;
            let conn = ServerConnection::new(Arc::clone(&server_config))?;
            let mut tls = StreamOwned::new(conn, stream);
            while tls.conn.is_handshaking() {
                tls.conn.complete_io(&mut tls.sock)?;
            }
            let mut h2 = crate::h2::H2Connection::new(crate::h2::H2Role::Server);
            tls.write_all(&h2.take_output())?;
            tls.flush()?;
            serve_h2_once(&mut tls, &mut h2)?;
            tls.conn.send_close_notify();
            tls.flush()?;
        }
        // Connection 3 (POST): handshake, read request bytes, drop without close_notify.
        {
            let (stream, _) = listener.accept()?;
            let conn = ServerConnection::new(server_config)?;
            let mut tls = StreamOwned::new(conn, stream);
            while tls.conn.is_handshaking() {
                tls.conn.complete_io(&mut tls.sock)?;
            }
            let mut buf = [0u8; 4096];
            let _ = tls.read(&mut buf);
        }
        Ok(())
    });

    let client_config = test_client_config();
    let mut client = HttpClient::with_tls_config(
        UserAgent::chromium_compatible(Platform::Linux, 131),
        client_config,
    );
    let get_url = format!("https://{addr}/eof-get");
    let response = client.fetch(&FetchRequest::get(&get_url, partition()?))?;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"tls-body");

    // Clear pool so POST uses a fresh connection (Connection 3).
    client.pool.clear_partition(&partition()?);
    let mut post = FetchRequest::get(&format!("https://{addr}/eof-post"), partition()?);
    post.method = "POST".to_owned();
    post.body = b"payload".to_vec();
    let post_res = client.fetch(&post);
    assert!(
        matches!(post_res, Err(crate::client::ClientError::Transport(_))),
        "POST must not retry on ambiguous unnotified TLS EOF, got {post_res:?}"
    );
    server
        .join()
        .map_err(|_| std::io::Error::other("server panicked"))??;
    Ok(())
}

#[test]
fn phase_trace_records_dns_connect_tls_and_fetch() -> TestResult<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let addr = listener.local_addr()?;
    let server_config = test_server_config(&[crate::tls::ALPN_HTTP11])?;
    let server = thread::spawn(move || -> TestResult<()> {
        let (stream, _) = listener.accept()?;
        let conn = ServerConnection::new(server_config)?;
        let mut tls = StreamOwned::new(conn, stream);
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock)?;
        }
        serve_h1_once(&mut tls)?;
        tls.conn.send_close_notify();
        tls.flush()?;
        Ok(())
    });
    let client_config = test_client_config();
    let mut client = HttpClient::with_tls_config(
        UserAgent::chromium_compatible(Platform::Linux, 131),
        client_config,
    );
    let request = FetchRequest::get(&format!("https://{addr}/secure"), partition()?);
    let (result, trace) = ae_base::phase_trace::collect_page(|| client.fetch(&request));
    let response = result?;
    assert_eq!(response.status, 200);
    assert_eq!(response.body, b"tls-body");
    server
        .join()
        .map_err(|_| std::io::Error::other("server panicked"))??;

    use ae_base::phase_trace::Phase as TracePhase;
    assert_eq!(trace.phase_count(TracePhase::Dns), 1);
    assert_eq!(trace.phase_count(TracePhase::Connect), 1);
    assert_eq!(trace.phase_count(TracePhase::Tls), 1);
    assert_eq!(trace.phase_count(TracePhase::Fetch), 1);
    assert!(trace.phase_total_ns(TracePhase::Fetch) > 0);
    let json = trace.to_json();
    for name in ["dns", "connect", "tls", "fetch"] {
        assert!(
            json.contains(&format!("\"{name}\":{{\"count\":1")),
            "missing {name} in {json}"
        );
    }
    Ok(())
}
