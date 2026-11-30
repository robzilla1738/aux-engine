//! QUIC transport vertical slice built on the audited `quinn-proto` state
//! machine: endpoint driving, handshake, stream I/O plumbing for HTTP/3,
//! and an in-memory loopback pair used by the integration tests.
//!
//! The module is runtime-agnostic — callers provide time and deliver datagrams.
//! Aux Engine implements the HTTP/3 layer above it; quinn-proto provides only
//! QUIC packet/crypto machinery (already in the approved dependency set).
//!
//! Spec: RFC 9000, RFC 9114 §3 (stream mapping).

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;

use bytes::BytesMut;
use quinn_proto::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn_proto::{
    ClientConfig, Connection, ConnectionHandle, Dir, Endpoint, EndpointConfig, ServerConfig,
    StreamId,
};

/// QUIC driver errors.
#[derive(Debug)]
pub enum QuicError {
    /// quinn-proto connection error.
    Connection(quinn_proto::ConnectionError),
    /// Connect endpoint failure.
    Connect(quinn_proto::ConnectError),
    /// Crypto configuration failure.
    Crypto(String),
    /// Stream operation failure.
    Stream(String),
}

impl fmt::Display for QuicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Connection(e) => write!(f, "QUIC connection error: {e}"),
            Self::Connect(e) => write!(f, "QUIC connect error: {e}"),
            Self::Crypto(m) => write!(f, "QUIC crypto error: {m}"),
            Self::Stream(m) => write!(f, "QUIC stream error: {m}"),
        }
    }
}
impl std::error::Error for QuicError {}

/// One QUIC endpoint with zero or one actively driven connection.
/// The vertical slice scopes to one connection per endpoint; the endpoint
/// type supports many and the API generalizes later.
pub struct QuicDriver {
    /// quinn-proto endpoint state machine.
    pub endpoint: Endpoint,
    /// Active connection state machine.
    pub connection: Connection,
    /// Connection handle for endpoint events.
    pub handle: ConnectionHandle,
    /// Whether this side is the server.
    pub is_server: bool,
}

impl std::fmt::Debug for QuicDriver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuicDriver")
            .field("is_server", &self.is_server)
            .finish_non_exhaustive()
    }
}

impl QuicDriver {
    /// Builds client and server configs from rustls configurations with `h3` ALPN.
    ///
    /// # Errors
    /// Returns crypto errors when ALPN or keying is invalid for QUIC.
    pub fn client_config(
        rustls_config: Arc<rustls::ClientConfig>,
    ) -> Result<ClientConfig, QuicError> {
        let crypto = QuicClientConfig::try_from(rustls_config)
            .map_err(|e| QuicError::Crypto(e.to_string()))?;
        Ok(ClientConfig::new(Arc::new(crypto)))
    }

    /// Server config constructor.
    ///
    /// # Errors
    /// Returns crypto errors for invalid configurations.
    pub fn server_config(
        rustls_config: Arc<rustls::ServerConfig>,
    ) -> Result<ServerConfig, QuicError> {
        let crypto = QuicServerConfig::try_from(rustls_config)
            .map_err(|e| QuicError::Crypto(e.to_string()))?;
        Ok(ServerConfig::with_crypto(Arc::new(crypto)))
    }

    /// Creates a client driver initiating a connection to `remote`.
    ///
    /// # Errors
    /// Returns connect errors.
    pub fn connect(
        now: Instant,
        client_config: ClientConfig,
        remote: SocketAddr,
        server_name: &str,
    ) -> Result<Self, QuicError> {
        let mut endpoint = Endpoint::new(Arc::new(EndpointConfig::default()), None, true, None);
        let (handle, connection) = endpoint
            .connect(now, client_config, remote, server_name)
            .map_err(QuicError::Connect)?;
        Ok(Self {
            endpoint,
            connection,
            handle,
            is_server: false,
        })
    }

    /// Creates a server endpoint without a connection; call [`QuicDriver::accept_incoming`].
    #[must_use]
    pub fn server_endpoint(server_config: Arc<ServerConfig>) -> Endpoint {
        Endpoint::new(
            Arc::new(EndpointConfig::default()),
            Some(server_config),
            true,
            None,
        )
    }

    /// Delivers a received datagram into the endpoint, returning transmit output.
    /// This is the driver input path for real socket integrations.
    pub fn handle_datagram(
        &mut self,
        now: Instant,
        remote: SocketAddr,
        data: &[u8],
    ) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut buf = Vec::with_capacity(1500);
        let bytes = BytesMut::from(data);
        if let Some(event) =
            self.endpoint
                .handle(now, remote, Some(local_ip()), None, bytes, &mut buf)
        {
            use quinn_proto::DatagramEvent::{ConnectionEvent, NewConnection, Response};
            match event {
                ConnectionEvent(handle, inner) => {
                    if handle == self.handle {
                        self.connection.handle_event(inner);
                    }
                }
                Response(transmit) => {
                    return vec![(transmit.destination, buf.drain(..transmit.size).collect())];
                }
                NewConnection(incoming) => {
                    // Vertical slice: the server test harness accepts through accept_incoming.
                    drop(incoming);
                }
            }
        }
        self.take_transmits(now)
    }

    /// Collects all pending transmits as (destination, payload) pairs.
    pub fn take_transmits(&mut self, now: Instant) -> Vec<(SocketAddr, Vec<u8>)> {
        let mut out = Vec::new();
        let mut buf = Vec::with_capacity(1500);
        while let Some(transmit) = self.connection.poll_transmit(now, 1, &mut buf) {
            out.push((transmit.destination, buf.drain(..transmit.size).collect()));
            buf.clear();
        }
        // Forward endpoint events into the connection.
        while let Some(event) = self.connection.poll_endpoint_events() {
            if let Some(inner) = self.endpoint.handle_event(self.handle, event) {
                self.connection.handle_event(inner);
            }
        }
        out
    }

    /// Drains application events once each — callers pattern-match on
    /// `quinn_proto::Event` variants (Connected, Stream, DatagramReceived...).
    pub fn next_event(&mut self) -> Option<quinn_proto::Event> {
        self.connection.poll()
    }

    /// Opens a bidirectional stream.
    ///
    /// # Errors
    /// Returns errors when stream limits prevent opening.
    pub fn open_bi(&mut self) -> Result<StreamId, QuicError> {
        self.connection
            .streams()
            .open(Dir::Bi)
            .ok_or_else(|| QuicError::Stream("local bidi stream limit".to_owned()))
    }

    /// Opens a unidirectional stream.
    ///
    /// # Errors
    /// Returns errors when stream limits prevent opening.
    pub fn open_uni(&mut self) -> Result<StreamId, QuicError> {
        self.connection
            .streams()
            .open(Dir::Uni)
            .ok_or_else(|| QuicError::Stream("local uni stream limit".to_owned()))
    }

    /// Accepts a peer-initiated bidirectional stream if any.
    #[must_use]
    pub fn accept_bi(&mut self) -> Option<StreamId> {
        self.connection.streams().accept(Dir::Bi)
    }

    /// Accepts a peer-initiated unidirectional stream if any.
    #[must_use]
    pub fn accept_uni(&mut self) -> Option<StreamId> {
        self.connection.streams().accept(Dir::Uni)
    }

    /// Writes bytes to a stream.
    ///
    /// # Errors
    /// Returns stream errors.
    pub fn stream_write(&mut self, id: StreamId, data: &[u8]) -> Result<usize, QuicError> {
        self.connection
            .send_stream(id)
            .write(data)
            .map_err(|e| QuicError::Stream(e.to_string()))
    }

    /// Finishes a stream's send side.
    ///
    /// # Errors
    /// Returns stream errors.
    pub fn stream_finish(&mut self, id: StreamId) -> Result<(), QuicError> {
        self.connection
            .send_stream(id)
            .finish()
            .map_err(|e| QuicError::Stream(e.to_string()))
    }

    /// Reads available ordered bytes from a stream (up to `buf` length).
    /// Returns bytes read; `Ok(0)` means nothing available right now.
    ///
    /// # Errors
    /// Returns stream errors for resets.
    pub fn stream_read(&mut self, id: StreamId, buf: &mut [u8]) -> Result<usize, QuicError> {
        let mut total = 0usize;
        loop {
            let mut recv = self.connection.recv_stream(id);
            let mut chunks = match recv.read(true) {
                Ok(chunks) => chunks,
                Err(quinn_proto::ReadableError::ClosedStream) => break,
                Err(err) => return Err(QuicError::Stream(err.to_string())),
            };
            match chunks.next(buf.len().saturating_sub(total)) {
                Ok(Some(chunk)) => {
                    let end = total.saturating_add(chunk.bytes.len());
                    if end <= buf.len() {
                        buf[total..end].copy_from_slice(&chunk.bytes);
                        total = end;
                    }
                    if chunk.bytes.is_empty() || total >= buf.len() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => break,
            }
        }
        Ok(total)
    }
}

fn local_ip() -> IpAddr {
    IpAddr::V4(Ipv4Addr::LOCALHOST)
}

/// A connected pair of in-memory drivers for loopback testing and embedders'
/// deterministic simulations. Datagrams are exchanged directly without sockets.
pub struct LoopbackPair {
    /// Client driver.
    pub client: QuicDriver,
    /// Server driver (created once the first client datagram arrives).
    pub server: Option<QuicDriver>,
    /// Server endpoint accepting the connection.
    server_endpoint: Option<Endpoint>,
    /// Server address reported to the client.
    server_addr: SocketAddr,
    /// Client address.
    client_addr: SocketAddr,
}

impl std::fmt::Debug for LoopbackPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopbackPair").finish_non_exhaustive()
    }
}

impl LoopbackPair {
    /// Builds a loopback pair with configs; handshake completes after pumps.
    ///
    /// # Errors
    /// Returns crypto/connect errors.
    pub fn new(
        now: Instant,
        client_config: ClientConfig,
        server_config: Arc<ServerConfig>,
    ) -> Result<Self, QuicError> {
        let server_addr = SocketAddr::new(local_ip(), 4433);
        let client_addr = SocketAddr::new(local_ip(), 5555);
        let server_endpoint = Self::server_endpoint_with(server_config);
        let client = QuicDriver::connect(now, client_config, server_addr, "localhost")?;
        Ok(Self {
            client,
            server: None,
            server_endpoint: Some(server_endpoint),
            server_addr,
            client_addr,
        })
    }

    fn server_endpoint_with(server_config: Arc<ServerConfig>) -> Endpoint {
        Endpoint::new(
            Arc::new(EndpointConfig::default()),
            Some(server_config),
            true,
            None,
        )
    }

    /// Exchanges all pending datagrams in both directions until quiescent or
    /// `iterations` rounds elapsed. Returns the number of datagrams exchanged.
    pub fn pump(&mut self, now: Instant, iterations: usize) -> usize {
        // Canonical stepping (mirrors quinn-proto's own test harness): each round
        // delivers packets both ways, then time advances to the next connection
        // wakeup deadline rather than a fixed increment.
        let mut exchanged = 0usize;
        let mut tick = now;
        let mut quiet_rounds = 0usize;
        for _ in 0..iterations {
            let mut progress = false;
            // Drive timeouts at/after their deadlines.
            if self
                .client
                .connection
                .poll_timeout()
                .is_some_and(|t| t <= tick)
            {
                self.client.connection.handle_timeout(tick);
            }
            if let Some(server) = self.server.as_mut() {
                if server.connection.poll_timeout().is_some_and(|t| t <= tick) {
                    server.connection.handle_timeout(tick);
                }
            }
            for (_dest, payload) in self.client.take_transmits(tick) {
                progress = true;
                exchanged += 1;
                let replies = self.deliver_to_server(tick, &payload);
                for reply in replies {
                    progress = true;
                    exchanged += 1;
                    drop(self.client.handle_datagram(tick, self.server_addr, &reply));
                }
            }
            if let Some(server) = self.server.as_mut() {
                for (_dest, payload) in server.take_transmits(tick) {
                    progress = true;
                    exchanged += 1;
                    drop(
                        self.client
                            .handle_datagram(tick, self.server_addr, &payload),
                    );
                }
            }
            // Advance to the earliest pending wakeup.
            let mut wakeups = Vec::new();
            if let Some(t) = self.client.connection.poll_timeout() {
                wakeups.push(t);
            }
            if let Some(server) = self.server.as_mut() {
                if let Some(t) = server.connection.poll_timeout() {
                    wakeups.push(t);
                }
            }
            if progress {
                quiet_rounds = 0;
                if let Some(next) = wakeups.into_iter().min() {
                    // Only jump forward while traffic is flowing; jumping ahead while
                    // idle fast-forwards into the idle-timeout and kills the connection.
                    if next > tick && next < tick + std::time::Duration::from_millis(50) {
                        tick = next;
                    } else {
                        tick += std::time::Duration::from_millis(1);
                    }
                } else {
                    tick += std::time::Duration::from_millis(1);
                }
            } else {
                quiet_rounds += 1;
                tick += std::time::Duration::from_millis(1);
                if quiet_rounds >= 3 {
                    break;
                }
            }
        }
        exchanged
    }

    fn deliver_to_server(&mut self, now: Instant, payload: &[u8]) -> Vec<Vec<u8>> {
        if let Some(server) = self.server.as_mut() {
            return server
                .handle_datagram(now, self.client_addr, payload)
                .into_iter()
                .map(|(_dest, bytes)| bytes)
                .collect();
        }
        // First arrival: route through the accepting endpoint.
        let Some(endpoint) = self.server_endpoint.as_mut() else {
            return Vec::new();
        };
        let mut buf = Vec::with_capacity(1500);
        let bytes = BytesMut::from(payload);
        if let Some(event) = endpoint.handle(
            now,
            self.client_addr,
            Some(local_ip()),
            None,
            bytes,
            &mut buf,
        ) {
            use quinn_proto::DatagramEvent::{ConnectionEvent, NewConnection, Response};
            match event {
                NewConnection(incoming) => {
                    if let Ok((handle, connection)) = endpoint.accept(incoming, now, &mut buf, None)
                    {
                        self.server = Some(QuicDriver {
                            endpoint: self.server_endpoint.take().unwrap_or_else(|| {
                                Endpoint::new(Arc::new(EndpointConfig::default()), None, true, None)
                            }),
                            connection,
                            handle,
                            is_server: true,
                        });
                        // The accept may have written the server's first flight into
                        // `buf`; deliver it to the client instead of dropping it.
                        if !buf.is_empty() {
                            let flight: Vec<u8> = std::mem::take(&mut buf);
                            drop(self.client.handle_datagram(now, self.server_addr, &flight));
                        }
                    }
                }
                Response(transmit) => {
                    let data: Vec<u8> = buf.drain(..transmit.size).collect();
                    drop(
                        self.client
                            .handle_datagram(now, transmit.destination, &data),
                    );
                }
                ConnectionEvent(_, _) => {}
            }
        }
        Vec::new()
    }

    /// Whether both sides report a completed handshake.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.server.as_ref().is_some_and(|server| {
            !server.connection.is_handshaking() && !self.client.connection.is_handshaking()
        })
    }
}

impl QuicDriver {
    /// Whether the connection is established.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        !self.connection.is_handshaking() && !self.connection.is_closed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_tls_fixture::{TEST_CERT_PEM, TEST_KEY_PEM, pem_block_bytes};
    use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
    use rustls::pki_types::{
        CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime,
    };
    use rustls::{DigitallySignedStruct, SignatureScheme};

    type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

    #[derive(Debug)]
    struct PinnedVerifier {
        expected: Vec<u8>,
        schemes: Vec<SignatureScheme>,
    }

    impl ServerCertVerifier for PinnedVerifier {
        fn verify_server_cert(
            &self,
            end_entity: &CertificateDer<'_>,
            _i: &[CertificateDer<'_>],
            _s: &ServerName<'_>,
            _o: &[u8],
            _n: UnixTime,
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

    fn configs() -> TestResult<(ClientConfig, Arc<ServerConfig>)> {
        let cert = CertificateDer::from(pem_block_bytes(TEST_CERT_PEM));
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pem_block_bytes(TEST_KEY_PEM)));
        let mut server_tls = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)?;
        server_tls.alpn_protocols = vec![crate::tls::ALPN_H3.to_vec()];
        let server = QuicDriver::server_config(Arc::new(server_tls))?;

        let schemes = rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes();
        let verifier = PinnedVerifier {
            expected: pem_block_bytes(TEST_CERT_PEM),
            schemes,
        };
        let mut client_tls = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth();
        client_tls.alpn_protocols = vec![crate::tls::ALPN_H3.to_vec()];
        let client = QuicDriver::client_config(Arc::new(client_tls))?;
        Ok((client, Arc::new(server)))
    }

    #[test]
    fn quic_handshake_and_stream_round_trip() -> TestResult<()> {
        let (client_config, server_config) = configs()?;
        let now = Instant::now();
        let mut pair = LoopbackPair::new(now, client_config, server_config)?;
        pair.pump(now, 40);
        // Drain handshake events; Connected must have fired on both sides.
        let mut client_connected = false;
        let mut server_connected = false;
        for _ in 0..20 {
            if matches!(
                pair.client.next_event(),
                Some(quinn_proto::Event::Connected)
            ) {
                client_connected = true;
            }
            if let Some(server) = pair.server.as_mut() {
                if matches!(server.next_event(), Some(quinn_proto::Event::Connected)) {
                    server_connected = true;
                }
            }
        }
        assert!(
            client_connected && server_connected,
            "both sides must emit Connected"
        );
        assert!(
            pair.connected(),
            "QUIC handshake must complete over loopback"
        );

        // Client opens a bidirectional stream and writes an H3-ish payload.
        let stream = pair.client.open_bi()?;
        pair.client.stream_write(stream, b"h3-request-bytes")?;
        pair.client.stream_finish(stream)?;
        pair.pump(now, 40);

        let server = pair.server.as_mut().ok_or("server missing")?;
        let accepted = server.accept_bi().ok_or("no client stream accepted")?;
        assert_eq!(accepted, stream);
        let mut buf = [0u8; 128];
        let n = server.stream_read(accepted, &mut buf)?;
        assert_eq!(&buf[..n], b"h3-request-bytes");

        // Server responds on the same stream.
        server.stream_write(accepted, b"h3-response-bytes")?;
        server.stream_finish(accepted)?;
        pair.pump(now, 40);
        let mut readback = [0u8; 128];
        let m = pair.client.stream_read(stream, &mut readback)?;
        assert_eq!(&readback[..m], b"h3-response-bytes");
        Ok(())
    }
}
